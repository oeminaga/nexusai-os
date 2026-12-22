//! Device user store — pure codec + rules (2026-11-15, USB MTP recording
//! export spec §0 "Device user management").
//!
//! Before this, `rbac::UserRegistry` was RAM-only, keyed by a bare `u32`,
//! and nothing ever registered a user, so "unique user identification"
//! (HIPAA §164.312(a)(2)(i), SOC 2 CC6.1, ISO 27001 A.5.16) had no data
//! behind it.  This leaf owns everything about the persisted form that can
//! be decided without I/O, so it is host-tested (`tests/user_store_tests.rs`):
//!
//! * the `/etc/agentic/users.db` byte format (`encode` / `decode`) — magic
//!   `NXUSR001`, an id high-water mark (ids are never reused, so an audit
//!   row's `user_id` always means one person), records, and an HMAC-SHA256
//!   trailer under a device key the caller derives.  Review 2026-11-16: a
//!   plain digest only caught corruption — anything able to write the file
//!   through the FS API (an operator after `fs acl set`, SFTP) could flip a
//!   role byte and recompute it.  The TOTP secret is additionally
//!   keystore-wrapped by the caller (bound to id + name), so this module only
//!   ever sees the wrapped blob;
//! * username and role rules, base32 (RFC 4648) and the `otpauth://` URI
//!   (HMAC-SHA256 TOTP, see `auth/mfa.rs` — `algorithm=SHA256` is REQUIRED
//!   or authenticator apps compute SHA-1 codes);
//! * the bootstrap and last-admin rules, so a device can neither be claimed
//!   remotely when empty nor lock itself out of user management.
//!
//! `decode` fails closed on ANY defect: a partially trusted user table is
//! worse than none (the store then loads zero users and says so).

use alloc::string::String;
use alloc::vec::Vec;
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// File magic + format version.
pub const MAGIC: &[u8; 8] = b"NXUSR001";
/// Equal to `auth::step_up::MAX_ENROLMENTS`: every user has a TOTP slot.
pub const MAX_USERS: usize = 32;
/// Longest username (bytes).
pub const MAX_NAME: usize = 32;
/// Highest assignable user id.  0 is the system principal and `u32::MAX`
/// is the "unknown user" sentinel (timing-equalisation, `fs_acl` rows).
pub const MAX_USER_ID: u32 = 0x7FFF_FFFF;
/// `rbac::Role::Admin` discriminant.
pub const ROLE_ADMIN: u8 = 0;

const DIGEST_LEN: usize = 32;

/// Whole store file: the id high-water mark plus the users.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserFile {
    /// Next id to hand out; never decreases, survives removals.
    pub next_id: u32,
    pub records: Vec<UserRecord>,
}

impl UserFile {
    /// Hand out the next never-used id (`None` once `MAX_USER_ID` is spent).
    pub fn allocate_id(&mut self) -> Option<u32> {
        if self.next_id == 0 || self.next_id > MAX_USER_ID {
            return None;
        }
        let id = self.next_id;
        self.next_id += 1;
        Some(id)
    }
}

fn mac(key: &[u8; 32], body: &[u8]) -> [u8; DIGEST_LEN] {
    // new_from_slice only fails for invalid key lengths; HMAC takes any.
    let mut m = <HmacSha256 as Mac>::new_from_slice(key).expect("hmac accepts any key length");
    m.update(body);
    m.finalize().into_bytes().into()
}

/// One persisted user.  `role` is the `rbac::Role` discriminant;
/// `totp_wrapped` is the `keystore::wrap` blob of the 32-byte TOTP secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserRecord {
    pub name: String,
    pub id: u32,
    pub role: u8,
    pub salt: [u8; 16],
    pub hash: [u8; 32],
    pub totp_wrapped: Vec<u8>,
    /// False until the user proved their authenticator with one valid code.
    pub active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameError {
    Empty,
    TooLong,
    BadChar,
    BadFirst,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecError {
    BadMagic,
    Truncated,
    Digest,
    TooMany,
    BadName,
    BadRole,
    Duplicate,
}

/// `[a-z0-9._-]`, 1..=32 bytes, starting with a letter.  Lowercase only, so
/// `Alice` and `alice` can never be two accounts.
pub fn validate_username(name: &str) -> Result<(), NameError> {
    let b = name.as_bytes();
    if b.is_empty() {
        return Err(NameError::Empty);
    }
    if b.len() > MAX_NAME {
        return Err(NameError::TooLong);
    }
    if !b
        .iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-'))
    {
        return Err(NameError::BadChar);
    }
    if !b[0].is_ascii_lowercase() {
        return Err(NameError::BadFirst);
    }
    Ok(())
}

const ROLES: [&str; 5] = ["admin", "clinician", "patient", "auditor", "researcher"];

/// Console role label → `rbac::Role` discriminant.
pub fn role_code(label: &str) -> Option<u8> {
    ROLES.iter().position(|r| *r == label).map(|i| i as u8)
}

/// `rbac::Role` discriminant → console label.
pub fn role_label(code: u8) -> Option<&'static str> {
    ROLES.get(code as usize).copied()
}

/// Serialize `file` (caller guarantees it is valid; `decode` is the gate on
/// the way back in).
pub fn encode(file: &UserFile, key: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(file.records.len() as u16).to_le_bytes());
    out.extend_from_slice(&file.next_id.to_le_bytes());
    for r in &file.records {
        out.push(r.name.len() as u8);
        out.extend_from_slice(r.name.as_bytes());
        out.extend_from_slice(&r.id.to_le_bytes());
        out.push(r.role);
        out.extend_from_slice(&r.salt);
        out.extend_from_slice(&r.hash);
        out.extend_from_slice(&(r.totp_wrapped.len() as u16).to_le_bytes());
        out.extend_from_slice(&r.totp_wrapped);
        out.push(u8::from(r.active));
    }
    let tag = mac(key, &out);
    out.extend_from_slice(&tag);
    out
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], CodecError> {
        let end = self.pos.checked_add(n).ok_or(CodecError::Truncated)?;
        let s = self.b.get(self.pos..end).ok_or(CodecError::Truncated)?;
        self.pos = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, CodecError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, CodecError> {
        let s = self.take(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Result<u32, CodecError> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
}

/// Parse and validate a whole store file.  MAC first (integrity +
/// authenticity), then every field (validity); any defect rejects the whole
/// file.
pub fn decode(bytes: &[u8], key: &[u8; 32]) -> Result<UserFile, CodecError> {
    if bytes.len() < MAGIC.len() + 2 + 4 + DIGEST_LEN {
        return Err(CodecError::Truncated);
    }
    if &bytes[..MAGIC.len()] != MAGIC {
        return Err(CodecError::BadMagic);
    }
    let (body, digest) = bytes.split_at(bytes.len() - DIGEST_LEN);
    let want = mac(key, body);
    // Constant-time compare: the tag is a secret-keyed value.
    let diff = want.iter().zip(digest).fold(0u8, |a, (x, y)| a | (x ^ y));
    if diff != 0 {
        return Err(CodecError::Digest);
    }
    let mut r = Reader {
        b: body,
        pos: MAGIC.len(),
    };
    let count = r.u16()? as usize;
    let next_id = r.u32()?;
    if count > MAX_USERS {
        return Err(CodecError::TooMany);
    }
    let mut out: Vec<UserRecord> = Vec::with_capacity(count);
    for _ in 0..count {
        let name_len = r.u8()? as usize;
        let name = core::str::from_utf8(r.take(name_len)?).map_err(|_| CodecError::BadName)?;
        validate_username(name).map_err(|_| CodecError::BadName)?;
        let id = r.u32()?;
        if id == 0 || id > MAX_USER_ID || id >= next_id {
            return Err(CodecError::BadName);
        }
        let role = r.u8()?;
        if role_label(role).is_none() {
            return Err(CodecError::BadRole);
        }
        let mut salt = [0u8; 16];
        salt.copy_from_slice(r.take(16)?);
        let mut hash = [0u8; 32];
        hash.copy_from_slice(r.take(32)?);
        let wlen = r.u16()? as usize;
        let totp_wrapped = r.take(wlen)?.to_vec();
        let active = match r.u8()? {
            0 => false,
            1 => true,
            _ => return Err(CodecError::Truncated),
        };
        if out.iter().any(|u| u.name == name || u.id == id) {
            return Err(CodecError::Duplicate);
        }
        out.push(UserRecord {
            name: name.into(),
            id,
            role,
            salt,
            hash,
            totp_wrapped,
            active,
        });
    }
    if r.pos != body.len() {
        return Err(CodecError::Truncated);
    }
    Ok(UserFile {
        next_id,
        records: out,
    })
}

/// RFC 4648 base32, no padding (authenticator apps accept unpadded).
pub fn base32_encode(bytes: &[u8]) -> String {
    const ALPHA: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for &b in bytes {
        acc = (acc << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHA[((acc >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHA[((acc << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// Authenticator enrolment URI (rendered as a QR on the screen).
pub fn otpauth_uri(name: &str, secret: &[u8]) -> String {
    alloc::format!(
        "otpauth://totp/NexusAI:{name}?secret={}&issuer=NexusAI&algorithm=SHA256&digits=6&period=30",
        base32_encode(secret)
    )
}

/// What the boot-time load found.  Security review 2026-11-16: an
/// unreadable or corrupt file must not look like "no users" — that read as
/// empty and let the bootstrap mint an admin over the damaged file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreState {
    /// `load` has not run (or has not finished).
    NotLoaded,
    /// No file on disk: a genuinely fresh device.
    Absent,
    /// File decoded; this many users.
    Loaded(usize),
    /// File present but unreadable/corrupt/unwrappable.  Read-only until an
    /// operator repairs or formats it.
    Failed,
}

/// Who issued a `user` verb.  `Agent` = an LLM-driven line (agent bridge,
/// delegated script) even though it runs on the console's `CliState` —
/// review 2026-11-16 (#2): it must never inherit the local console's trust.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    LocalConsole,
    Remote,
    Agent,
}

/// `user` verbs are people's identities: never agent-drivable (the agent
/// would also read the TOTP secret out of the captured output).
pub fn verbs_allowed(caller: Caller) -> bool {
    caller != Caller::Agent
}

fn has_active_admin(records: &[UserRecord]) -> bool {
    records.iter().any(|r| r.active && r.role == ROLE_ADMIN)
}

/// First-account rule: with no WORKING (active) admin, an Admin may be
/// created without credentials — only at the local console, never remotely
/// or by an agent, and never on a FAILED store (which also reads as empty).
/// "No active admin" rather than "no users" (review 2026-11-16 #5): an
/// unconfirmed bootstrap or an unfinished `reset-mfa` must stay recoverable
/// without `format fs`, which would destroy recordings and audit evidence.
pub fn bootstrap_allowed(
    state: StoreState,
    records: &[UserRecord],
    caller: Caller,
    role: u8,
) -> bool {
    matches!(state, StoreState::Absent | StoreState::Loaded(_))
        && !has_active_admin(records)
        && caller == Caller::LocalConsole
        && role == ROLE_ADMIN
}

/// `confirm` only activates a PENDING user; on an active one it would just
/// feed codes to that user's lockout counter (review 2026-11-16 #3).
pub fn confirm_allowed(record: &UserRecord) -> bool {
    !record.active
}

/// No mutation may overwrite a store that failed to load or was never
/// loaded: the damaged file is evidence, and a blind rewrite would also drop
/// every user it held.
pub fn mutation_allowed(state: StoreState) -> bool {
    matches!(state, StoreState::Absent | StoreState::Loaded(_))
}

/// False when removing (or deactivating, `reset-mfa`) `name` would leave no
/// ACTIVE Admin (a pending admin
/// cannot sign in, so it does not count): the device would be locked out of
/// user management for good.
pub fn removal_allowed(records: &[UserRecord], name: &str) -> bool {
    let is_active_admin = |r: &UserRecord| r.active && r.role == ROLE_ADMIN;
    match records.iter().find(|r| r.name == name) {
        Some(target) if is_active_admin(target) => {
            records.iter().filter(|r| is_active_admin(r)).count() > 1
        }
        _ => true,
    }
}
