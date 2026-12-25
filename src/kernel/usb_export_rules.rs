//! Pure rules of the USB recording export (2026-11-16 — spec
//! docs/superpowers/specs/2026-11-15-usb-mtp-recording-export-design.md
//! §4-§7, plan docs/superpowers/plans/2026-11-16-mtp-export-service.md
//! Task 3).  Host-tested in `tests/usb_export_rules_tests.rs`.
//!
//! * `Settings` — the site decision (sharing on/off, AE-2, CMS certificate or plain),
//!   persisted in `/etc/agentic/usb_export.conf`.  Default = disabled +
//!   encrypted; a file that fails its HMAC decodes as None and the service
//!   falls back to that default (fail-safe: never to plain).
//! * `ExportEntry` manifest — what `rec export` deliberately released, with
//!   the sha256 the per-file audit rows cite (computed once at export, so
//!   streaming never re-reads a whole file), in `/etc/agentic/export.db`.
//! * `export_allowed` — Admin and Clinician only.  Patient holds
//!   `ExportPatientData` but recordings carry no patient association, so a
//!   patient would see everyone's exports (user decision 2026-11-15).
//! * `passphrase_from` — 150 random bits as 6 groups of 5 symbols from a
//!   32-letter alphabet without i/l/o/u (no modulo bias: 32 divides 256).
//! * `expiry` — automatic logoff, HIPAA §164.312(a)(2)(iii): 10 minutes
//!   idle, 60 minutes total.
//!
//! Both files carry an HMAC-SHA256 trailer under a device-derived key (like
//! `users.db`, review 2026-11-16 #7): a file rewritten through some other
//! path is refused, not trusted.

use alloc::string::String;
use alloc::vec::Vec;
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;
const DIGEST_LEN: usize = 32;

/// v1 record (enabled + mode only); still decoded, never written.
pub const SETTINGS_MAGIC: &[u8; 8] = b"NXUSBX01";
/// v2 record: adds scope + transport (USB read-only drive, 2026-11-21).
pub const SETTINGS_MAGIC_V2: &[u8; 8] = b"NXUSBX02";
/// Data folders the `home` scope may expose (read-only, plain, Admin only).
pub const HOME_ROOTS: [&str; 5] = ["/rec", "/export", "/videos", "/var/medical", "/sandbox"];
pub const MANIFEST_MAGIC: &[u8; 8] = b"NXEXP001";
pub const MAX_EXPORTS: usize = 256;
pub const MAX_NAME: usize = 64;

pub const IDLE_S: u64 = 600;
pub const MAX_S: u64 = 3600;
/// Cap on preparing the AE-2/GCM tags of a mass-storage session (spec
/// "Encryption", 2026-11-21): past it the session ends `PrepareTimeout`.
pub const PREPARE_MAX_S: u64 = 1800;

pub const PASSPHRASE_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

fn mac(key: &[u8; 32], body: &[u8]) -> [u8; DIGEST_LEN] {
    let mut m = <HmacSha256 as Mac>::new_from_slice(key).expect("hmac accepts any key length");
    m.update(body);
    m.finalize().into_bytes().into()
}

/// Split off and check the trailer (constant-time compare).
fn checked_body<'a>(bytes: &'a [u8], magic: &[u8; 8], key: &[u8; 32]) -> Option<&'a [u8]> {
    if bytes.len() < magic.len() + DIGEST_LEN || &bytes[..magic.len()] != magic {
        return None;
    }
    let (body, digest) = bytes.split_at(bytes.len() - DIGEST_LEN);
    let want = mac(key, body);
    let diff = want.iter().zip(digest).fold(0u8, |a, (x, y)| a | (x ^ y));
    (diff == 0).then_some(body)
}

fn seal(mut body: Vec<u8>, key: &[u8; 32]) -> Vec<u8> {
    let tag = mac(key, &body);
    body.extend_from_slice(&tag);
    body
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportMode {
    Encrypted,
    Plain,
    /// CMS AuthEnvelopedData to the verified bundle's recipients. The wire
    /// discriminant exists without `cert-bundle` so old settings stay readable;
    /// the operational mode is gated by `usb_export`.
    Cert,
}

impl ExportMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Encrypted => "encrypted",
            Self::Plain => "plain",
            Self::Cert => "cert",
        }
    }
}

/// What the drive shows: `Released` = only `rec export` files; `Home` = the
/// `HOME_ROOTS` data folders (plain mode and Admin only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Released,
    Home,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Self::Released => "released",
            Self::Home => "home",
        }
    }
}

/// USB function that carries it: mass storage (default) or MTP fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Msc,
    Mtp,
}

impl Transport {
    pub fn label(self) -> &'static str {
        match self {
            Self::Msc => "msc",
            Self::Mtp => "mtp",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub mode: ExportMode,
    pub scope: Scope,
    pub transport: Transport,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: ExportMode::Encrypted,
            scope: Scope::Released,
            transport: Transport::Msc,
        }
    }
}

pub fn encode_settings(s: &Settings, key: &[u8; 32]) -> Vec<u8> {
    let mut b = Vec::with_capacity(8 + 4 + DIGEST_LEN);
    b.extend_from_slice(SETTINGS_MAGIC_V2);
    b.push(u8::from(s.enabled));
    b.push(match s.mode {
        ExportMode::Encrypted => 0,
        ExportMode::Plain => 1,
        ExportMode::Cert => 2,
    });
    b.push(match s.scope {
        Scope::Released => 0,
        Scope::Home => 1,
    });
    b.push(match s.transport {
        Transport::Msc => 0,
        Transport::Mtp => 1,
    });
    seal(b, key)
}

/// Accepts v2 and the v1 records already on boards (v1 = Released + Msc).
pub fn decode_settings(bytes: &[u8], key: &[u8; 32]) -> Option<Settings> {
    let (body, v2) = if let Some(b) = checked_body(bytes, SETTINGS_MAGIC_V2, key) {
        (b, true)
    } else {
        (checked_body(bytes, SETTINGS_MAGIC, key)?, false)
    };
    if body.len() != SETTINGS_MAGIC.len() + if v2 { 4 } else { 2 } {
        return None;
    }
    let enabled = match body[8] {
        0 => false,
        1 => true,
        _ => return None,
    };
    let mode = match body[9] {
        0 => ExportMode::Encrypted,
        1 => ExportMode::Plain,
        2 => ExportMode::Cert,
        _ => return None,
    };
    let (scope, transport) = if v2 {
        (
            match body[10] {
                0 => Scope::Released,
                1 => Scope::Home,
                _ => return None,
            },
            match body[11] {
                0 => Transport::Msc,
                1 => Transport::Mtp,
                _ => return None,
            },
        )
    } else {
        (Scope::Released, Transport::Msc)
    };
    Some(Settings {
        enabled,
        mode,
        scope,
        transport,
    })
}

/// `path` is the root or under it at a `/` boundary (`/recx` is not `/rec`).
///
/// Security boundary (review fix 1): the leaf itself rejects non-absolute
/// paths, empty segments (`//`, trailing `/`) and `.` / `..` segments, so a
/// caller that forgot to canonicalise cannot escape the allowlist.
pub fn home_path_allowed(path: &str) -> bool {
    let Some(rel) = path.strip_prefix('/') else {
        return false;
    };
    if rel
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return false;
    }
    HOME_ROOTS.iter().any(|r| {
        path.strip_prefix(r)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// Home exposes unencrypted data, so it needs plain mode.
pub fn scope_allowed(scope: Scope, mode: ExportMode) -> bool {
    scope == Scope::Released || mode == ExportMode::Plain
}

/// Only an Admin session ever sees `Home`; everyone else gets `Released`.
pub fn session_scope(configured: Scope, is_admin: bool) -> Scope {
    if is_admin {
        configured
    } else {
        Scope::Released
    }
}

/// May this file leave under `mode`? The caller computes `layout_ok` from the
/// AE-2 layout or CMS's GCM counter bound, keeping this leaf standalone.
/// Plain has no encrypted-layout limit.
pub fn export_file_allowed(mode: ExportMode, name: &str, layout_ok: bool) -> bool {
    valid_export_name(name) && (mode == ExportMode::Plain || layout_ok)
}

/// The kind of a file for the event log: a word of this list, never a piece of
/// the name.  A person chose the name and it can be a patient's.
pub fn file_kind(name: &str) -> &'static str {
    const KINDS: [&str; 20] = [
        "wav", "mp4", "h264", "mjpeg", "nxsr", "png", "jpg", "jpeg", "ppm", "bmp", "txt", "csv",
        "json", "pdf", "zip", "dcm", "log", "bin", "sig", "chain",
    ];
    let base = name.rsplit('/').next().unwrap_or("");
    let Some((_, ext)) = base.rsplit_once('.') else {
        return "none";
    };
    KINDS
        .into_iter()
        .find(|k| ext.eq_ignore_ascii_case(k))
        .unwrap_or("other")
}

/// What `/var/log/audit.log` says about one file of the shared drive or the
/// export area: its kind, its size and `rest`.  No path and no name, and no
/// hash of one, which could be guessed.
pub fn file_event_detail(name: &str, size: Option<u64>, rest: &str) -> String {
    let mut s = String::from("kind:");
    s.push_str(file_kind(name));
    if let Some(n) = size {
        s.push_str(&alloc::format!("/size:{n}"));
    }
    if !rest.is_empty() {
        s.push('/');
        s.push_str(rest);
    }
    s
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportEntry {
    pub name: String,
    pub size: u64,
    /// SHA-256 of the plaintext, computed once by `rec export`.
    pub sha256: [u8; 32],
    pub exported_unix: u64,
    /// User id of who exported it.
    pub by: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestError {
    BadMagic,
    Truncated,
    Digest,
    TooMany,
    Duplicate,
    BadName,
}

/// Names that may leave as files: ASCII `[A-Za-z0-9._-]`, 1..=64 bytes,
/// not starting with '.' (no hidden files, no path components; ASCII also
/// because the AE-2 entry name is stored without the UTF-8 flag).
pub fn valid_export_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

/// Seal the manifest.  Does not police content — the service validates
/// before it writes, and `decode_manifest` re-checks every rule.
pub fn encode_manifest(entries: &[ExportEntry], key: &[u8; 32]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(MANIFEST_MAGIC);
    b.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for e in entries {
        b.push(e.name.len() as u8);
        b.extend_from_slice(e.name.as_bytes());
        b.extend_from_slice(&e.size.to_le_bytes());
        b.extend_from_slice(&e.sha256);
        b.extend_from_slice(&e.exported_unix.to_le_bytes());
        b.extend_from_slice(&e.by.to_le_bytes());
    }
    seal(b, key)
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], ManifestError> {
        let end = self.pos.checked_add(n).ok_or(ManifestError::Truncated)?;
        let s = self.b.get(self.pos..end).ok_or(ManifestError::Truncated)?;
        self.pos = end;
        Ok(s)
    }
    fn u64(&mut self) -> Result<u64, ManifestError> {
        let s = self.take(8)?;
        Ok(u64::from_le_bytes(
            s.try_into().map_err(|_| ManifestError::Truncated)?,
        ))
    }
}

pub fn decode_manifest(bytes: &[u8], key: &[u8; 32]) -> Result<Vec<ExportEntry>, ManifestError> {
    if bytes.len() < MANIFEST_MAGIC.len() + 2 + DIGEST_LEN {
        return Err(ManifestError::Truncated);
    }
    if &bytes[..8] != MANIFEST_MAGIC {
        return Err(ManifestError::BadMagic);
    }
    let body = checked_body(bytes, MANIFEST_MAGIC, key).ok_or(ManifestError::Digest)?;
    let mut r = Reader { b: body, pos: 8 };
    let count = {
        let s = r.take(2)?;
        u16::from_le_bytes([s[0], s[1]]) as usize
    };
    if count > MAX_EXPORTS {
        return Err(ManifestError::TooMany);
    }
    let mut out: Vec<ExportEntry> = Vec::with_capacity(count);
    for _ in 0..count {
        let n = r.take(1)?[0] as usize;
        let name = core::str::from_utf8(r.take(n)?).map_err(|_| ManifestError::BadName)?;
        if !valid_export_name(name) {
            return Err(ManifestError::BadName);
        }
        if out.iter().any(|e| e.name == name) {
            return Err(ManifestError::Duplicate);
        }
        let size = r.u64()?;
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(r.take(32)?);
        let exported_unix = r.u64()?;
        let by = {
            let s = r.take(4)?;
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        };
        out.push(ExportEntry {
            name: name.into(),
            size,
            sha256,
            exported_unix,
            by,
        });
    }
    if r.pos != body.len() {
        return Err(ManifestError::Truncated);
    }
    Ok(out)
}

/// `role_code` is the `rbac::Role` discriminant (admin=0, clinician=1, …,
/// same table as `user_store_codec::role_code`).
pub fn export_allowed(role_code: u8) -> bool {
    role_code == 0 || role_code == 1
}

pub fn passphrase_from(random: &[u8; 30]) -> String {
    let mut s = String::with_capacity(35);
    for (i, b) in random.iter().enumerate() {
        if i > 0 && i % 5 == 0 {
            s.push('-');
        }
        s.push(PASSPHRASE_ALPHABET[(b & 31) as usize] as char);
    }
    s
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    Stopped,
    Idle,
    MaxDuration,
    Unplugged,
    UserRemoved,
    CredentialsReset,
    Disabled,
    /// Mass storage: the AE-2/GCM tags were not ready within `PREPARE_MAX_S`.
    PrepareTimeout,
    /// Mass storage: the host ejected the medium (START STOP UNIT LoEj).
    Ejected,
}

impl EndReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Idle => "idle",
            Self::MaxDuration => "max_duration",
            Self::Unplugged => "unplugged",
            Self::UserRemoved => "user_removed",
            Self::CredentialsReset => "credentials_reset",
            Self::Disabled => "disabled",
            Self::PrepareTimeout => "prepare_timeout",
            Self::Ejected => "ejected",
        }
    }
}

/// Monotonic seconds.  The maximum duration is checked first, so steady
/// activity cannot keep a session alive past `MAX_S`.  A clock behind the
/// start (impossible for a monotonic source) never expires anything.
pub fn expiry(started_s: u64, last_s: u64, now_s: u64) -> Option<EndReason> {
    if now_s.saturating_sub(started_s) >= MAX_S {
        Some(EndReason::MaxDuration)
    } else if now_s.saturating_sub(last_s) >= IDLE_S {
        Some(EndReason::Idle)
    } else {
        None
    }
}

/// Mass storage preparation (spec "Encryption"): the idle / total timers
/// have not started yet, only this cap runs.
pub fn prepare_expired(prep_started_s: u64, now_s: u64) -> bool {
    now_s.saturating_sub(prep_started_s) >= PREPARE_MAX_S
}

/// The whole automatic-logoff decision of a session (final-review fix,
/// 2026-11-21). `preparing` = start of the current AE-2/GCM preparation, if
/// the session is `Preparing`; `timers` = the idle / total timers run (from
/// the first ready medium).  The preparation cap applies while preparing.
/// The idle timer is PAUSED while preparing: the PC can only poll TEST UNIT
/// READY on BECOMING READY then, and that wait is not the user being idle
/// (a mid-session re-presentation of a large export would otherwise end the
/// session as idle); the maximum duration still runs.
pub fn session_expiry(
    started_s: u64,
    last_s: u64,
    now_s: u64,
    preparing: Option<u64>,
    timers: bool,
) -> Option<EndReason> {
    if let Some(p) = preparing {
        if prepare_expired(p, now_s) {
            return Some(EndReason::PrepareTimeout);
        }
        if timers && now_s.saturating_sub(started_s) >= MAX_S {
            return Some(EndReason::MaxDuration);
        }
        return None;
    }
    if timers {
        expiry(started_s, last_s, now_s)
    } else {
        None
    }
}

/// Start of the preparation cap when a (re-)presentation enters
/// `Preparing`: a session already preparing keeps its original start, so
/// a stream of manifest changes cannot postpone `PREPARE_MAX_S` forever.
pub fn prepare_started(current: Option<u64>, now_s: u64) -> u64 {
    current.unwrap_or(now_s)
}

/// What `usb share status` reports as the transport: the function the
/// running gadget presents (fixed at its start), else the setting (what the
/// next plug will present).
pub fn shown_transport(running: Option<Transport>, setting: Transport) -> Transport {
    running.unwrap_or(setting)
}

/// Per-session read accounting: one `object_read` audit row per object
/// (written before its first byte), totals for `session_end`.
pub struct ReadTally {
    seen: Vec<u32>,
    bytes: u64,
}

impl Default for ReadTally {
    fn default() -> Self {
        Self::new()
    }
}

impl ReadTally {
    pub fn new() -> Self {
        Self {
            seen: Vec::new(),
            bytes: 0,
        }
    }
    /// True the first time `handle` is read in this session.
    pub fn first_read(&mut self, handle: u32) -> bool {
        if self.seen.contains(&handle) {
            false
        } else {
            self.seen.push(handle);
            true
        }
    }
    pub fn add_bytes(&mut self, n: u64) {
        self.bytes = self.bytes.saturating_add(n);
    }
    pub fn files(&self) -> usize {
        self.seen.len()
    }
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// Who may run the device-side export verbs (review 2026-11-16 I-3): the
/// spec signs in "on the device" and shows the passphrase only there, so
/// `usb share start|enable|disable|selftest`, `usb export mode|reset` and
/// `rec export|unexport` need the local console — never SSH, never an
/// agent (an agent-driven line runs on the console's state, so `agent` is
/// checked separately).  `usb share status|stop` stay open: stopping is
/// always safe.
pub fn device_verb_allowed(local_console: bool, agent: bool) -> bool {
    local_console && !agent
}

/// MTP object handles of one session, each bound to ONE export — its name,
/// plaintext sha256 and export time (review 2026-11-16 I-1).  An unexport +
/// re-export of the same name is a different object: the old handle stops
/// resolving at once, and the new file gets a fresh handle (so a fresh
/// salt / keystream and its own `object_read` row).  Handles are never
/// reused within a session.
pub struct HandleTable {
    slots: Vec<(u32, String, [u8; 32], u64)>,
    next: u32,
}

impl Default for HandleTable {
    fn default() -> Self {
        Self::new()
    }
}

fn same_export(slot: &(u32, String, [u8; 32], u64), e: &ExportEntry) -> bool {
    slot.1 == e.name && slot.2 == e.sha256 && slot.3 == e.exported_unix
}

impl HandleTable {
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            next: 1,
        }
    }

    /// Re-sync with the manifest: keep handles whose export is unchanged,
    /// drop the rest (returned, so per-object state can be discarded), add
    /// fresh handles for new exports, in manifest order.
    pub fn refresh(&mut self, manifest: &[ExportEntry]) -> Vec<u32> {
        let mut dropped = Vec::new();
        self.slots.retain(|s| {
            let keep = manifest.iter().any(|e| same_export(s, e));
            if !keep {
                dropped.push(s.0);
            }
            keep
        });
        for e in manifest {
            if !self.slots.iter().any(|s| same_export(s, e)) {
                self.slots
                    .push((self.next, e.name.clone(), e.sha256, e.exported_unix));
                self.next = self.next.saturating_add(1);
            }
        }
        dropped
    }

    pub fn handles(&self) -> Vec<u32> {
        self.slots.iter().map(|s| s.0).collect()
    }

    /// Index into `manifest` of the export behind `handle`, only while that
    /// exact export is still there.
    pub fn lookup(&self, handle: u32, manifest: &[ExportEntry]) -> Option<usize> {
        let slot = self.slots.iter().find(|s| s.0 == handle)?;
        manifest.iter().position(|e| same_export(slot, e))
    }
}
