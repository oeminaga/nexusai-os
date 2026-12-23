//! Redundancy group protocol (2026-12-09): N NexusAI OS instances agree on
//! ONE leader that owns the device's outputs.
//!
//! Sans-IO and clock-free: the caller passes the time and the inputs, and
//! carries out the outputs.  No alloc, no dependencies, no unsafe.
//!
//! What this is NOT: a safety mechanism.  Identical members fail together
//! on a repeatable software fault, and members on one board share its
//! hardware.  It is an availability feature (spec
//! `docs/superpowers/specs/2026-12-09-redundancy-group-design.md`); the
//! safety MCU stays the alarm authority.
#![no_std]
#![forbid(unsafe_code)]

pub mod decl;
mod group;
mod log;
pub mod wire;

pub use group::Group;

/// Most members one declaration can name.
pub const MAX_MEMBERS: usize = 7;
/// Outputs one `step` can produce.
pub const OUT_CAP: usize = 32;
/// Entries the in-memory ring holds; also the most that may be uncommitted.
pub const LOG_CAP: usize = 64;
/// Longest entry body.
pub const ENTRY_MAX: usize = 96;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum EntryKind {
    /// First entry of every term; body = the new leader's member number.
    RoleChange = 1,
    Fence = 2,
    Config = 3,
    /// A member's audit chain head at a term change.
    AuditHead = 4,
}

impl EntryKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            1 => Self::RoleChange,
            2 => Self::Fence,
            3 => Self::Config,
            4 => Self::AuditHead,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Entry {
    pub term: u64,
    pub index: u64,
    pub kind: EntryKind,
    pub len: u8,
    pub body: [u8; ENTRY_MAX],
}

impl Entry {
    pub fn body(&self) -> &[u8] {
        &self.body[..(self.len as usize).min(ENTRY_MAX)]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProposeError {
    NotLeader,
    TooLong,
    /// Too many entries wait for a majority.
    Full,
}

/// A member's number in the signed declaration (1..=255; 0 is never used).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MemberId(pub u8);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Follower,
    Candidate,
    Leader,
    /// Votes and answers heartbeats, never leads, owns no outputs.
    Witness,
    /// Out of the group for this boot (bad declaration, duplicate id).
    Alone,
}

/// Who breaks a tie.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WitnessKind {
    None,
    /// The vendor's switch-over hardware; counts as one extra voter.
    VendorArbiter,
    /// One of the members is a witness.
    Member(MemberId),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Timing {
    pub heartbeat_ms: u32,
    /// A leader that has not heard a majority for this long releases the
    /// outputs.  Must be shorter than `elect_min_ms`.
    pub lease_ms: u32,
    pub elect_min_ms: u32,
    pub elect_max_ms: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub me: MemberId,
    pub members: [Option<MemberId>; MAX_MEMBERS],
    pub witness: WitnessKind,
    /// A line that resets or powers off the peer is declared.
    pub has_fence: bool,
    pub timing: Timing,
    pub decl_hash: [u8; 32],
}

/// The highest term a member accepts or votes in.  An election adds one, so
/// no real group comes near it; a frame that names more is damaged or hostile
/// and is ignored whole.  Without the limit one such frame was adopted and
/// stored, and the next election overflowed: a panic, or a wrap to term 0
/// where members could vote again (fuzz-nightly 2026-12-23).
pub const TERM_MAX: u64 = 1 << 63;

/// How far above its own term a member follows a message.  A member that was
/// away for years is still within it (one election per second for 136 years).
/// Without it one frame naming `TERM_MAX` ended elections for good, because
/// the term is stored; now that takes 2^31 frames.  The price: after such
/// an attack a member with a blank store (term 0) may be too far behind to
/// follow the group until the others' stored state is reset too.
pub const TERM_JUMP_MAX: u64 = 1 << 32;

/// What must survive a restart: a member that forgets its vote can vote
/// twice in one term.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Persisted {
    pub term: u64,
    pub voted_for: Option<MemberId>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Msg {
    /// `stamp` is the leader's send time; the lease is counted from it, not
    /// from when the answer arrives.
    Heartbeat {
        term: u64,
        commit: u64,
        stamp: u64,
    },
    HeartbeatAck {
        term: u64,
        stamp: u64,
    },
    /// `pre` asks "would you vote for me" without changing any term, so a
    /// member that was cut off cannot disturb a working group.
    VoteReq {
        term: u64,
        last_index: u64,
        last_term: u64,
        pre: bool,
    },
    VoteAck {
        term: u64,
        granted: bool,
        pre: bool,
    },
    /// One entry per message; `entry: None` only tells the commit index.
    Append {
        term: u64,
        prev_index: u64,
        prev_term: u64,
        commit: u64,
        entry: Option<Entry>,
    },
    /// `ok`: the log matches up to `index`.  Not ok: try again at or below
    /// `index + 1`.
    AppendAck {
        term: u64,
        index: u64,
        ok: bool,
    },
}

impl Msg {
    /// Could a correct member have sent this to a member at `own` term?  The
    /// term is within both limits, and an entry is never newer than the
    /// leader that sends it (a restart would find such a log damaged).
    pub(crate) fn plausible(&self, own: u64) -> bool {
        let limit = own.saturating_add(TERM_JUMP_MAX).min(TERM_MAX);
        match *self {
            Msg::Heartbeat { term, .. }
            | Msg::HeartbeatAck { term, .. }
            | Msg::VoteReq { term, .. }
            | Msg::VoteAck { term, .. }
            | Msg::AppendAck { term, .. } => term <= limit,
            Msg::Append {
                term,
                prev_term,
                entry,
                ..
            } => term <= limit && entry.is_none_or(|e| prev_term <= e.term && e.term <= term),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Input {
    Tick,
    Recv {
        from: MemberId,
        msg: Msg,
    },
    /// The vendor arbiter's current verdict.  Repeat it at least once per
    /// lease; a verdict older than the lease counts as no verdict.
    ArbiterSays {
        leader: MemberId,
    },
    FenceDone {
        member: MemberId,
        ok: bool,
    },
    StepDown,
    /// Operator command.  Refused while the leader is still heard.
    ManualTakeover,
    /// Answer to `Output::NeedEntry`: an entry from the stored log that the
    /// ring no longer holds, with the term of the entry before it.
    Supply {
        to: MemberId,
        prev_term: u64,
        entry: Entry,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Output {
    Send {
        to: MemberId,
        msg: Msg,
    },
    ClaimOutputs,
    ReleaseOutputs,
    Fence {
        member: MemberId,
    },
    /// Write this before carrying out any later output of the same step.
    Persist(Persisted),
    Event(Event),
    /// Append to the stored log (its index is always the next one).
    StoreEntry(Entry),
    /// Drop stored entries after this index (never a committed one).
    TruncateTo(u64),
    /// Everything up to this index is agreed by a majority of members.
    Committed(u64),
    /// A member is further behind than the ring reaches: read this entry
    /// from the stored log and hand it back with `Input::Supply`.
    NeedEntry {
        to: MemberId,
        index: u64,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    BecameLeader,
    LostLeadership,
    PeerLost(MemberId),
    PeerBack(MemberId),
    DuplicateId,
    WitnessLost,
    TakeoverRefused,
    /// The leader could not write the entry that opens its term, so the
    /// group log makes no progress until a member catches up.  It still
    /// owns the outputs; the kernel shows this as a degraded group.
    LogStalled,
}

/// Fixed buffer for one step's outputs.  A full buffer drops the newest
/// output and counts it; `ReleaseOutputs` is always written first in a
/// step, so it is never the one dropped.
pub struct OutBuf {
    items: [Option<Output>; OUT_CAP],
    len: usize,
    dropped: u32,
}

impl OutBuf {
    pub const fn new() -> Self {
        Self {
            items: [None; OUT_CAP],
            len: 0,
            dropped: 0,
        }
    }
    pub fn clear(&mut self) {
        self.len = 0;
    }
    pub fn push(&mut self, o: Output) {
        if self.len < OUT_CAP {
            self.items[self.len] = Some(o);
            self.len += 1;
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn dropped(&self) -> u32 {
        self.dropped
    }
    pub fn iter(&self) -> impl Iterator<Item = Output> + '_ {
        self.items[..self.len].iter().flatten().copied()
    }
}

impl Default for OutBuf {
    fn default() -> Self {
        Self::new()
    }
}
