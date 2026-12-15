//! Pure time-trust policy for the kernel wall clock (UCF TIME-001).
//!
//! Everything that decides *whether* a time value may be believed lives here
//! so it can be exhaustively host-tested (`tests/kernel_unit_tests.rs`
//! `time_policy_tests`): the quality flag, the SNTP wire format and its
//! validation, NTP era disambiguation, the floor/step/quorum decision,
//! multi-source agreement, resync backoff and the persisted-floor record.
//! No kernel imports.
//!
//! Gap review 2026-09-29 (networking-15, platform-boot-time-power-v03/-v04):
//! the old ntp.rs accepted the first reply from anyone whose seconds fell in
//! 2020..2050, could not check the origin timestamp, rejected every post-2036
//! value and claimed "rejects jumps > 1 day" without implementing it.

const SECS_PER_DAY: u64 = 86_400;

/// How the current wall-clock value was obtained.  Recorded with every audit
/// entry and security-log line so an auditor can tell trusted time from a
/// battery-backed guess or an operator entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TimeQuality {
    Unset = 0,
    Rtc = 1,
    Ntp = 2,
    Manual = 3,
}

impl TimeQuality {
    pub const fn as_str(self) -> &'static str {
        match self {
            TimeQuality::Unset => "unset",
            TimeQuality::Rtc => "rtc",
            TimeQuality::Ntp => "ntp",
            TimeQuality::Manual => "manual",
        }
    }
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => TimeQuality::Rtc,
            2 => TimeQuality::Ntp,
            3 => TimeQuality::Manual,
            _ => TimeQuality::Unset,
        }
    }
    pub const fn is_set(self) -> bool {
        !matches!(self, TimeQuality::Unset)
    }
}

// ── Packed wall stamp (audit chain v2) ──────────────────────────────────────
/// Bits 0..56 = Unix seconds, bits 56..64 = `TimeQuality`.  0 = unset.
pub const STAMP_SECS_MASK: u64 = (1u64 << 56) - 1;

pub const fn pack_stamp(unix_secs: Option<u64>, q: TimeQuality) -> u64 {
    match unix_secs {
        Some(s) if q.is_set() => ((q as u64) << 56) | (s & STAMP_SECS_MASK),
        _ => 0,
    }
}

pub const fn unpack_stamp(stamp: u64) -> (Option<u64>, TimeQuality) {
    let q = TimeQuality::from_u8((stamp >> 56) as u8);
    if q.is_set() {
        (Some(stamp & STAMP_SECS_MASK), q)
    } else {
        (None, TimeQuality::Unset)
    }
}

// ── SNTP wire format (RFC 4330 §4-§5) ───────────────────────────────────────
pub const SNTP_PORT: u16 = 123;
pub const SNTP_PACKET_LEN: usize = 48;
/// Seconds from 1900-01-01 (NTP era 0) to 1970-01-01.
pub const NTP_UNIX_OFFSET: u64 = 2_208_988_800;
/// Replies slower than this are discarded: half the RTT is the worst-case
/// asymmetric-path error SNTP cannot detect.
pub const MAX_RTT_MS: u64 = 2_000;

/// Client request (LI=0, VN=4, Mode=3).  The transmit timestamp carries a
/// random nonce; the server echoes it as the originate timestamp, which is
/// the only anti-spoofing check plain SNTP offers (RFC 4330 §5).
pub fn sntp_request(nonce: [u8; 8]) -> [u8; SNTP_PACKET_LEN] {
    let mut p = [0u8; SNTP_PACKET_LEN];
    p[0] = (4 << 3) | 3;
    p[40..48].copy_from_slice(&nonce);
    p
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SntpReject {
    Short,
    NotServerMode,
    BadVersion,
    KissOfDeath,
    BadStratum,
    Unsynchronized,
    OriginMismatch,
    ZeroTransmit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SntpReply {
    pub stratum: u8,
    pub transmit_secs: u32,
    pub transmit_frac: u32,
}

pub fn sntp_parse_reply(resp: &[u8], nonce: [u8; 8]) -> Result<SntpReply, SntpReject> {
    if resp.len() < SNTP_PACKET_LEN {
        return Err(SntpReject::Short);
    }
    let li = resp[0] >> 6;
    let vn = (resp[0] >> 3) & 0x7;
    let mode = resp[0] & 0x7;
    let stratum = resp[1];
    if mode != 4 {
        return Err(SntpReject::NotServerMode);
    }
    if !(3..=4).contains(&vn) {
        return Err(SntpReject::BadVersion);
    }
    if stratum == 0 {
        return Err(SntpReject::KissOfDeath); // RFC 4330 §8
    }
    if stratum > 15 {
        return Err(SntpReject::BadStratum);
    }
    if li == 3 {
        return Err(SntpReject::Unsynchronized);
    }
    if resp[24..32] != nonce[..] {
        return Err(SntpReject::OriginMismatch);
    }
    let transmit_secs = u32::from_be_bytes([resp[40], resp[41], resp[42], resp[43]]);
    let transmit_frac = u32::from_be_bytes([resp[44], resp[45], resp[46], resp[47]]);
    if transmit_secs == 0 && transmit_frac == 0 {
        return Err(SntpReject::ZeroTransmit);
    }
    Ok(SntpReply {
        stratum,
        transmit_secs,
        transmit_frac,
    })
}

/// RFC 4330 §3 / RFC 5905 §6: the 32-bit NTP seconds field repeats every
/// 2^32 s (era 0 ends 2036-02-07T06:28:16Z).  Pick the era that places the
/// value within ±2^31 s (~68 y) of `pivot_unix` (the trusted floor).
pub fn ntp_seconds_to_unix(ntp_secs: u32, pivot_unix: u64) -> Option<u64> {
    const ERA: u64 = 1 << 32;
    const HALF: u64 = 1 << 31;
    let pivot_ntp = pivot_unix.checked_add(NTP_UNIX_OFFSET)?;
    let mut cand = ((pivot_ntp >> 32) << 32) | u64::from(ntp_secs);
    if cand + HALF < pivot_ntp {
        cand += ERA;
    } else if cand > pivot_ntp + HALF && cand >= ERA {
        cand -= ERA;
    }
    cand.checked_sub(NTP_UNIX_OFFSET)
}

/// Unix ms the server transmit timestamp corresponds to on reply arrival:
/// T3 + RTT/2 (symmetric-path assumption, RFC 4330 §5).
pub fn sample_unix_ms(reply: &SntpReply, pivot_unix: u64, rtt_ms: u64) -> Option<u64> {
    let secs = ntp_seconds_to_unix(reply.transmit_secs, pivot_unix)?;
    let frac_ms = (u64::from(reply.transmit_frac) * 1_000) >> 32;
    Some(secs.checked_mul(1_000)? + frac_ms + rtt_ms / 2)
}

// ── Plausibility / step / quorum ────────────────────────────────────────────
/// Nothing further than 20 years ahead of the floor is believable.
pub const MAX_AHEAD_OF_FLOOR_S: u64 = 631_152_000;
/// A single (unquorate) NTP source may slew an already-set clock by at most
/// one day; larger steps need agreement.
pub const MAX_UNQUORATE_STEP_S: u64 = SECS_PER_DAY;
/// Two samples agree when they are within this window.
pub const AGREEMENT_WINDOW_MS: u64 = 2_000;
/// The in-memory floor trails the last accepted NTP time by this slack so
/// ordinary jitter never trips `BelowFloor`.
pub const FLOOR_SLACK_S: u64 = SECS_PER_DAY;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub unix_secs: u64,
    pub source: TimeQuality,
    /// Number of sources that agreed on this value (1 for RTC/manual).
    pub agreeing: u8,
    /// `min(2, configured servers)` for NTP; 1 for RTC/manual.
    pub required_quorum: u8,
    /// Servers that answered at all (NTP); 1 for RTC/manual.  When more
    /// answered than agreed, the sources disagree and the unquorate-slew path
    /// is closed (review 2026-09-29: a falseticker queried first otherwise
    /// stepped an already-set clock by up to a day).
    pub responders: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Decision {
    Accept = 0,
    BelowFloor = 1,
    TooFarAhead = 2,
    NeedsQuorum = 3,
    RtcNotAuthoritative = 4,
    InvalidSource = 5,
}

impl Decision {
    pub const fn as_str(self) -> &'static str {
        match self {
            Decision::Accept => "accept",
            Decision::BelowFloor => "below-floor",
            Decision::TooFarAhead => "too-far-ahead",
            Decision::NeedsQuorum => "needs-quorum",
            Decision::RtcNotAuthoritative => "rtc-not-authoritative",
            Decision::InvalidSource => "invalid-source",
        }
    }
}

/// Decide whether `c` may become the wall clock, given the current clock
/// (`Some((unix_secs, quality))`, or `None` when unset) and the floor.
pub fn evaluate(c: &Candidate, current: Option<(u64, TimeQuality)>, floor_unix: u64) -> Decision {
    if !c.source.is_set() {
        return Decision::InvalidSource;
    }
    if c.unix_secs < floor_unix {
        return Decision::BelowFloor;
    }
    if c.unix_secs > floor_unix.saturating_add(MAX_AHEAD_OF_FLOOR_S) {
        return Decision::TooFarAhead;
    }
    match c.source {
        // The RTC only seeds an unset clock at boot; it never overrides NTP.
        TimeQuality::Rtc => {
            if current.is_some() {
                Decision::RtcNotAuthoritative
            } else {
                Decision::Accept
            }
        }
        TimeQuality::Ntp => {
            if c.agreeing >= c.required_quorum.max(1) {
                return Decision::Accept;
            }
            if c.responders > c.agreeing {
                return Decision::NeedsQuorum;
            }
            match current {
                Some((now, _)) if now.abs_diff(c.unix_secs) <= MAX_UNQUORATE_STEP_S => {
                    Decision::Accept
                }
                _ => Decision::NeedsQuorum,
            }
        }
        // Operator-attested (audited); floor and 20-year bounds still apply.
        TimeQuality::Manual => Decision::Accept,
        TimeQuality::Unset => Decision::InvalidSource,
    }
}

const MAX_SAMPLES: usize = 8;

/// Largest set of samples within `AGREEMENT_WINDOW_MS` of one member;
/// returns (median of that set, its size).  Ties keep the first cluster.
pub fn agree(samples_ms: &[u64]) -> Option<(u64, u8)> {
    let mut best: Option<(u64, u8)> = None;
    for &center in samples_ms.iter().take(MAX_SAMPLES) {
        let mut members = [0u64; MAX_SAMPLES];
        let mut n = 0usize;
        for &s in samples_ms.iter().take(MAX_SAMPLES) {
            if s.abs_diff(center) <= AGREEMENT_WINDOW_MS {
                members[n] = s;
                n += 1;
            }
        }
        members[..n].sort_unstable();
        let cand = (members[n / 2], n as u8);
        if best.is_none_or(|(_, c)| cand.1 > c) {
            best = Some(cand);
        }
    }
    best
}

// ── Resync scheduling ───────────────────────────────────────────────────────
pub const RESYNC_INTERVAL_MS: u64 = 3_600_000;
pub const FIRST_RETRY_MS: u64 = 60_000;
/// First automatic sync is deferred this long after boot so DHCP/DNS settle
/// and an operator (or test harness) can issue `time auto off` first.
pub const FIRST_SYNC_DELAY_MS: u64 = 60_000;

pub fn next_sync_delay_ms(consecutive_failures: u32) -> u64 {
    if consecutive_failures == 0 {
        return RESYNC_INTERVAL_MS;
    }
    let shift = (consecutive_failures - 1).min(6);
    (FIRST_RETRY_MS << shift).min(RESYNC_INTERVAL_MS)
}

// ── Persisted floor record ──────────────────────────────────────────────────
// Layout: "NXTF" | unix_secs u64 LE | CRC-32/IEEE of the first 12 bytes.
// The CRC detects corruption only; EFS2 data integrity (and therefore
// tamper-resistance of this file) is the EFS2 workstream's (storage-fs-ota-v02).
pub const FLOOR_RECORD_LEN: usize = 16;
/// Rewrite the floor file only when it would advance by ≥ 1 h (flash wear).
pub const FLOOR_PERSIST_STEP_S: u64 = 3_600;
const FLOOR_MAGIC: [u8; 4] = *b"NXTF";

pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

pub fn encode_floor(unix_secs: u64) -> [u8; FLOOR_RECORD_LEN] {
    let mut r = [0u8; FLOOR_RECORD_LEN];
    r[..4].copy_from_slice(&FLOOR_MAGIC);
    r[4..12].copy_from_slice(&unix_secs.to_le_bytes());
    let c = crc32_ieee(&r[..12]);
    r[12..16].copy_from_slice(&c.to_le_bytes());
    r
}

pub fn decode_floor(rec: &[u8]) -> Option<u64> {
    if rec.len() != FLOOR_RECORD_LEN || rec[..4] != FLOOR_MAGIC[..] {
        return None;
    }
    let c = u32::from_le_bytes([rec[12], rec[13], rec[14], rec[15]]);
    if crc32_ieee(&rec[..12]) != c {
        return None;
    }
    let mut v = [0u8; 8];
    v.copy_from_slice(&rec[4..12]);
    Some(u64::from_le_bytes(v))
}

pub fn floor_should_persist(persisted: u64, new_floor: u64) -> bool {
    new_floor >= persisted.saturating_add(FLOOR_PERSIST_STEP_S)
}
