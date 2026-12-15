//! Redundancy group storage formats (2026-12-09, pure leaf).
//!
//! Two files under `/etc/agentic/group/` (kernel-write-only):
//!
//! - `state.bin`: the term and vote (`Persisted`) and the commit index.  A
//!   member that forgets its vote can vote twice in one term, so the glue
//!   writes this BEFORE a granted vote leaves, and a member whose write
//!   fails does not vote.  Unreadable = start at term 0 with no vote, which
//!   is only safe because a member that lost its state also waits a full
//!   election timeout before it answers anyone (`nxgroup` stickiness).
//! - `log.bin`: fixed-size records, appended in index order.  A torn or
//!   damaged record ends the trusted prefix: everything after it is
//!   dropped and the leader sends it again.
//!
//! The member a device plays is the declared member whose address (or
//! second address) is one of the device's own: one image serves every
//! board, and a board moved to another address stops being that member.
//!
//! Integrity is a checksum, not a tag: these files sit on the device's own
//! encrypted volume, and what they protect against is a torn write.

use nxgroup::decl::Decl;
use nxgroup::{Entry, EntryKind, MemberId, Persisted, Role, ENTRY_MAX};

const STATE_MAGIC: &[u8; 4] = b"NXGS";
pub const STATE_LEN: usize = 4 + 8 + 1 + 1 + 8 + 4;
const REC_MAGIC: u8 = 0xA7;
/// magic, kind, len, reserved, term, index, body, crc
pub const RECORD_LEN: usize = 4 + 8 + 8 + ENTRY_MAX + 4;

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

pub fn encode_state(p: Persisted, commit: u64) -> [u8; STATE_LEN] {
    let mut b = [0u8; STATE_LEN];
    b[..4].copy_from_slice(STATE_MAGIC);
    b[4..12].copy_from_slice(&p.term.to_le_bytes());
    b[12] = u8::from(p.voted_for.is_some());
    b[13] = p.voted_for.map_or(0, |m| m.0);
    b[14..22].copy_from_slice(&commit.to_le_bytes());
    let c = crc32(&b[..22]);
    b[22..].copy_from_slice(&c.to_le_bytes());
    b
}

pub fn decode_state(b: &[u8]) -> Option<(Persisted, u64)> {
    if b.len() != STATE_LEN || &b[..4] != STATE_MAGIC {
        return None;
    }
    if crc32(&b[..22]).to_le_bytes() != b[22..] {
        return None;
    }
    let term = u64::from_le_bytes(b[4..12].try_into().ok()?);
    let voted_for = match (b[12], b[13]) {
        (0, 0) => None,
        (1, m) if m != 0 => Some(MemberId(m)),
        _ => return None,
    };
    let commit = u64::from_le_bytes(b[14..22].try_into().ok()?);
    Some((Persisted { term, voted_for }, commit))
}

pub fn encode_entry(e: &Entry) -> [u8; RECORD_LEN] {
    let mut b = [0u8; RECORD_LEN];
    b[0] = REC_MAGIC;
    b[1] = e.kind as u8;
    b[2] = e.len.min(ENTRY_MAX as u8);
    b[4..12].copy_from_slice(&e.term.to_le_bytes());
    b[12..20].copy_from_slice(&e.index.to_le_bytes());
    b[20..20 + ENTRY_MAX].copy_from_slice(&e.body);
    let c = crc32(&b[..RECORD_LEN - 4]);
    b[RECORD_LEN - 4..].copy_from_slice(&c.to_le_bytes());
    b
}

fn decode_entry(b: &[u8]) -> Option<Entry> {
    if b.len() != RECORD_LEN || b[0] != REC_MAGIC || b[3] != 0 {
        return None;
    }
    if crc32(&b[..RECORD_LEN - 4]).to_le_bytes() != b[RECORD_LEN - 4..] {
        return None;
    }
    let len = b[2];
    if len as usize > ENTRY_MAX {
        return None;
    }
    let mut body = [0u8; ENTRY_MAX];
    body.copy_from_slice(&b[20..20 + ENTRY_MAX]);
    Some(Entry {
        term: u64::from_le_bytes(b[4..12].try_into().ok()?),
        index: u64::from_le_bytes(b[12..20].try_into().ok()?),
        kind: EntryKind::from_u8(b[1])?,
        len,
        body,
    })
}

/// The trusted prefix of a stored log, and whether anything was dropped.
/// Records must be 1, 2, 3, ... with terms that never go down.
pub fn decode_log(file: &[u8]) -> (alloc::vec::Vec<Entry>, bool) {
    let mut out = alloc::vec::Vec::new();
    let mut last_term = 0;
    for rec in file.chunks(RECORD_LEN) {
        match decode_entry(rec) {
            Some(e) if e.index == out.len() as u64 + 1 && e.term >= last_term => {
                last_term = e.term;
                out.push(e);
            }
            _ => return (out, true),
        }
    }
    (out, false)
}

/// The declared member this device is, by its own IPv4 address.
pub fn member_for_address(d: &Decl, ip: [u8; 4]) -> Option<MemberId> {
    if ip == [0; 4] {
        return None;
    }
    (0..d.member_count())
        .filter_map(|i| d.member(i))
        .find(|m| m.ipv4 == ip || m.ipv4_second == Some(ip))
        .map(|m| m.id)
}

/// The role as the console and the screen say it.  "Standby", never
/// "backup ready": a standby has the software, not a guarantee.
pub fn status_role_word(role: Role, owns: bool) -> &'static str {
    match (role, owns) {
        (Role::Leader, true) => "leader (owns outputs)",
        (Role::Leader, false) => "leader (waiting to claim outputs)",
        (Role::Follower | Role::Candidate, _) => "standby",
        (Role::Witness, _) => "witness",
        (Role::Alone, _) => "alone (not in the group)",
    }
}

/// After a release, what may still leave the held queue (final review C1,
/// 2026-12-09): only disk outputs.  A held `ClaimOutputs` replayed after
/// its own release made a member own the outputs while the protocol said it
/// did not (split brain); stale `Send`s of the lost term are dropped too.
pub fn drop_stale_on_release(held: &mut alloc::collections::VecDeque<nxgroup::Output>) {
    held.retain(|o| {
        matches!(
            o,
            nxgroup::Output::Persist(_)
                | nxgroup::Output::StoreEntry(_)
                | nxgroup::Output::TruncateTo(_)
                | nxgroup::Output::Committed(_)
        )
    });
}
