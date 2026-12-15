//! The group declaration as the kernel reads it: `NXGR0001`, a fixed
//! little-endian layout packed from the developer's `redundancy.json` by
//! `tools/nxgroup.py`.  The kernel checks its NXSC signature before it
//! ever gets here; this parser still trusts nothing.
//!
//! ```text
//! 0   8  magic "NXGR0001"
//! 8   1  version (1)
//! 9   1  member count (2..=7)
//! 10  1  witness: 0 none, 1 vendor arbiter, 2 member, 3 safety MCU
//! 11  1  witness member number (kind 2), else 0
//! 12  16 heartbeat, lease, election min, election max (u32 ms each)
//! 28  4  service IPv4 address the leader owns
//! 32  1  listeners the leader owns: bit 0 FHIR, 1 MLLP, 2 DICOM, 3 11073
//! 33  1  display owned by the leader (0/1)
//! 34  1  storage: 0 separate, 1 shared
//! 35  1  reserved
//! 36  20 lines: fence, alive, select, power-good, reserved;
//!        each {present, bus, pin, active level}
//! 56  16 group name, ASCII, zero padded
//! 72  .  members, 48 bytes each: number, kind (0 board, 1 slice),
//!        failure domain, reserved, IPv4, second IPv4 (0 = none),
//!        certificate SHA-256, 4 reserved
//! ```
//!
//! Refusal codes `GR01`..`GR10` are stable and shared with the host tool.

use crate::{Config, MemberId, Timing, WitnessKind, MAX_MEMBERS};

const MAGIC: &[u8; 8] = b"NXGR0001";
const FIXED: usize = 72;
const MEMBER: usize = 48;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeclError {
    GR01Magic,
    GR02Version,
    GR03Truncated,
    GR04MemberCount,
    GR05DuplicateId,
    GR06UnknownMe,
    /// The safety MCU as witness is reserved, not built; also a witness
    /// member that is not in the list.
    GR07WitnessUnsupported,
    GR08SharedStorageNoFence,
    GR09Timing,
    /// Same-board slices are a later design.
    GR10SliceUnsupported,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MemberDecl {
    pub id: MemberId,
    pub domain: u8,
    pub ipv4: [u8; 4],
    pub ipv4_second: Option<[u8; 4]>,
    pub cert_fp: [u8; 32],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LineDecl {
    pub bus: u8,
    pub pin: u8,
    pub active_high: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Storage {
    Separate,
    Shared,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PeerHwDecl {
    pub fence: Option<LineDecl>,
    pub alive: Option<LineDecl>,
    pub select: Option<LineDecl>,
    pub power_ok: Option<LineDecl>,
    pub storage: Storage,
}

pub const LISTENER_FHIR: u8 = 1;
pub const LISTENER_MLLP: u8 = 2;
pub const LISTENER_DICOM: u8 = 4;
pub const LISTENER_11073: u8 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OutputsDecl {
    pub service_ipv4: [u8; 4],
    pub listeners: u8,
    pub display: bool,
}

/// A checked view of the bytes.
#[derive(Clone, Copy, Debug)]
pub struct Decl<'a> {
    b: &'a [u8],
    n: usize,
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn ip_at(b: &[u8], at: usize) -> [u8; 4] {
    [b[at], b[at + 1], b[at + 2], b[at + 3]]
}

impl<'a> Decl<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, DeclError> {
        if bytes.len() < 8 {
            return Err(DeclError::GR03Truncated);
        }
        if &bytes[..8] != MAGIC {
            return Err(DeclError::GR01Magic);
        }
        if bytes.len() < FIXED {
            return Err(DeclError::GR03Truncated);
        }
        if bytes[8] != 1 {
            return Err(DeclError::GR02Version);
        }
        let n = bytes[9] as usize;
        if !(2..=MAX_MEMBERS).contains(&n) {
            return Err(DeclError::GR04MemberCount);
        }
        if bytes.len() != FIXED + MEMBER * n {
            return Err(DeclError::GR03Truncated);
        }
        let d = Self { b: bytes, n };
        for i in 0..n {
            let at = FIXED + MEMBER * i;
            let id = bytes[at];
            if id == 0 || (0..i).any(|j| bytes[FIXED + MEMBER * j] == id) {
                return Err(DeclError::GR05DuplicateId);
            }
            if bytes[at + 1] != 0 {
                return Err(DeclError::GR10SliceUnsupported);
            }
        }
        match bytes[10] {
            0 | 1 => {}
            2 if (0..n).any(|i| bytes[FIXED + MEMBER * i] == bytes[11]) => {}
            _ => return Err(DeclError::GR07WitnessUnsupported),
        }
        let t = d.timing();
        let sane = t.heartbeat_ms > 0
            && u64::from(t.heartbeat_ms) * 3 <= u64::from(t.lease_ms)
            && t.lease_ms < t.elect_min_ms
            && t.elect_min_ms <= t.elect_max_ms;
        if !sane {
            return Err(DeclError::GR09Timing);
        }
        match (bytes[34], d.line(0)) {
            (0, _) | (1, Some(_)) => {}
            _ => return Err(DeclError::GR08SharedStorageNoFence),
        }
        Ok(d)
    }

    fn timing(&self) -> Timing {
        Timing {
            heartbeat_ms: u32_at(self.b, 12),
            lease_ms: u32_at(self.b, 16),
            elect_min_ms: u32_at(self.b, 20),
            elect_max_ms: u32_at(self.b, 24),
        }
    }

    fn line(&self, i: usize) -> Option<LineDecl> {
        let at = 36 + 4 * i;
        (self.b[at] != 0).then(|| LineDecl {
            bus: self.b[at + 1],
            pin: self.b[at + 2],
            active_high: self.b[at + 3] != 0,
        })
    }

    /// The group name; empty if it is not ASCII.
    pub fn group(&self) -> &'a str {
        let raw = &self.b[56..72];
        let end = raw.iter().position(|c| *c == 0).unwrap_or(raw.len());
        match core::str::from_utf8(&raw[..end]) {
            Ok(s) if s.is_ascii() => s,
            _ => "",
        }
    }

    pub fn member_count(&self) -> usize {
        self.n
    }

    pub fn member(&self, i: usize) -> Option<MemberDecl> {
        if i >= self.n {
            return None;
        }
        let at = FIXED + MEMBER * i;
        let second = ip_at(self.b, at + 8);
        let mut cert_fp = [0u8; 32];
        cert_fp.copy_from_slice(&self.b[at + 12..at + 44]);
        Some(MemberDecl {
            id: MemberId(self.b[at]),
            domain: self.b[at + 2],
            ipv4: ip_at(self.b, at + 4),
            ipv4_second: (second != [0; 4]).then_some(second),
            cert_fp,
        })
    }

    pub fn witness(&self) -> WitnessKind {
        match self.b[10] {
            1 => WitnessKind::VendorArbiter,
            2 => WitnessKind::Member(MemberId(self.b[11])),
            _ => WitnessKind::None,
        }
    }

    pub fn peer_hw(&self) -> PeerHwDecl {
        PeerHwDecl {
            fence: self.line(0),
            alive: self.line(1),
            select: self.line(2),
            power_ok: self.line(3),
            storage: if self.b[34] == 1 {
                Storage::Shared
            } else {
                Storage::Separate
            },
        }
    }

    pub fn outputs(&self) -> OutputsDecl {
        OutputsDecl {
            service_ipv4: ip_at(self.b, 28),
            listeners: self.b[32] & 0x0f,
            display: self.b[33] != 0,
        }
    }

    /// The bytes the declaration hash is taken over (all of them).
    pub fn bytes(&self) -> &'a [u8] {
        self.b
    }

    /// `decl_hash` = SHA-256 of `bytes()`, computed by the caller.
    pub fn config_for(&self, me: MemberId, decl_hash: [u8; 32]) -> Result<Config, DeclError> {
        let mut members = [None; MAX_MEMBERS];
        let mut found = false;
        for (i, slot) in members.iter_mut().enumerate().take(self.n) {
            let id = MemberId(self.b[FIXED + MEMBER * i]);
            found |= id == me;
            *slot = Some(id);
        }
        if !found {
            return Err(DeclError::GR06UnknownMe);
        }
        Ok(Config {
            me,
            members,
            witness: self.witness(),
            has_fence: self.line(0).is_some(),
            timing: self.timing(),
            decl_hash,
        })
    }
}
