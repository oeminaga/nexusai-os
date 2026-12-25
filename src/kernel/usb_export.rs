//! USB recording export service (2026-11-16 — spec
//! docs/superpowers/specs/2026-11-15-usb-mtp-recording-export-design.md
//! §4-§8, plan docs/superpowers/plans/2026-11-16-mtp-export-service.md
//! Tasks 4-5).  Feature `usb-mtp`, default off.
//!
//! Owns the deliberate "what may leave the device" step (`rec export`
//! copies `/rec/<name>` to `/export/<name>` once and records its sha256 in
//! the HMAC-sealed manifest), the site settings, the one export session
//! (sign-in-gated except certificate auto-start), and streamed MTP reads
//! (`mtp_proto::ExportStore` is implemented by `View`).
//!
//! HIPAA mapping, so later edits keep it:
//! * §164.312(a)(1) access control — `start_session` needs a user that
//!   `user_store::verify_credentials` just accepted (password + TOTP), a
//!   role in `rules::export_allowed` (Admin / Clinician), and sharing
//!   enabled by an Admin.  Before that `View::visible()` is false and the
//!   PC sees no storage at all.
//! * (a)(2)(iii) automatic logoff — `rules::expiry` (10 min idle, 60 min
//!   total) is checked on every PC operation and on status; `user remove`,
//!   `reset-password` and `reset-mfa` end that user's session
//!   (`revoke_user`, deferred from plan 1).
//! * (b) audit — `AuditAction::UsbExport` chain rows plus a structured
//!   `audit.log` event per export / unexport / settings change / session
//!   start / denial / end, and one `object_read` per object per session
//!   written BEFORE its first byte is served (plan ruling: a crash
//!   mid-transfer cannot leave a byte unaccounted).  No password, code or
//!   passphrase is ever in a row.
//! * (e)(2)(ii) encryption / HITECH safe harbor — encrypted mode (default)
//!   serves WinZip AE-2 AES-256 packages (`zip_aes`) keyed by a per-session
//!   random passphrase. Certificate mode serves CMS AuthEnvelopedData with a
//!   random per-file GCM content key wrapped to every usable bundle recipient.
//!   Keys live only in RAM and are zeroized on session end; no encrypted or
//!   plain copy is written.
//!
//! Locking: one `spin::Mutex` around the whole service; every PC operation
//! takes it briefly.  The responder is never called with it held (the
//! loopback calls `View`, which locks per call).
//!
//! Mass storage (2026-11-21, USB read-only drive — spec
//! docs/superpowers/specs/2026-11-21-usb-readonly-drive-design.md, plan
//! Task 6): the second front end to the same session.  A session started
//! while `settings.transport` is `Msc` also carries an emulated exFAT
//! volume (`exfat_view::Volume`) of its scope — `released` (the manifest,
//! `<name>.zip` in AE-2 mode or CMS `.p7m` in certificate mode) or `home`
//! (`rules::HOME_ROOTS`, plain mode and an Admin only) — served through
//! `msc_medium` / `msc_read` by `usb_msc_transport`. The medium is absent
//! before sign-in (or an automatic certificate start) and after the end;
//! every file's `object_read` row is written (once per session) before the
//! first READ touching its clusters returns a byte; reads take this lock per
//! call. Encrypted sessions first compute every AE-2/GCM authentication tag
//! (`Phase::Preparing`, ≤ 4 MiB per `tick`, the PC sees BECOMING READY)
//! because readers may fetch the trailer first; the
//! idle / total timers start when the medium is first ready, preparation is
//! capped at `rules::PREPARE_MAX_S`.  `rec export|unexport` and `refresh`
//! during a session re-present: the medium reads absent for at least one
//! host command, then comes back with a new volume serial — the volume
//! never changes under a mounted medium.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use sha2::{Digest, Sha256};
use spin::Mutex;
use zeroize::Zeroize;
#[cfg(feature = "cert-bundle")]
use zeroize::Zeroizing;

use crate::drivers::uart::Uart;
use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::auth::session::{Session, SessionToken, PEER_BINDING_LOCAL_USB, SESSION_TABLE};
use crate::kernel::exfat_view::{self, Volume};
use crate::kernel::fs;
use crate::kernel::logging::{log_event, LogCategory, LogEvent, LogOutcome};
use crate::kernel::msc_scsi::Medium;
use crate::kernel::mtp_proto::{self, ExportStore, ObjectMeta};
use crate::kernel::rbac::Role;
#[cfg(feature = "cert-bundle")]
use crate::kernel::usb_export_cert::{self as cert_rules, CertModeError, UsableRecipient};
use crate::kernel::usb_export_rules::{
    self as rules, EndReason, ExportEntry, ExportMode, ReadTally, Scope, Settings, Transport,
};
use crate::kernel::user_store::VerifiedUser;
use crate::kernel::zip_aes;

pub const EXPORT_DIR: &str = "/export";
pub const MANIFEST_PATH: &str = "/etc/agentic/export.db";
pub const SETTINGS_PATH: &str = "/etc/agentic/usb_export.conf";
/// Recorded in the `settings` audit event when plain mode is switched on.
pub const PLAIN_ATTESTATION: &str = "site workstations are full-disk encrypted";
/// `PLAIN_ATTESTATION` in audit.log field form (64-byte, `[A-Za-z0-9-_.:/]`).
const ATTEST_TAG: &str = "attest:site-workstations-full-disk-encrypted";

const COPY_CHUNK: usize = 64 * 1024;
const MANIFEST_MAX_BYTES: usize = 32 * 1024;
const STREAM_CHUNK: usize = 4096;
/// AE-2/GCM tag preparation per `tick` call (cooperative, like the
/// `stream_object` chunks — the main loop keeps running between slices).
const PREPARE_SLICE: u64 = 4 << 20;
const PREPARE_CHUNK: usize = 64 * 1024;
/// Slice budget one AE-2 key derivation counts as.  PBKDF2-HMAC-SHA1 x1000
/// (2000 SHA-1 compressions) costs about what hashing ~128 KiB does, and the
/// tag pass is AES-CTR + HMAC-SHA1 per byte, so 256 KiB is a conservative
/// equivalent: at most 16 new files per 4 MiB slice.
const KEY_DERIVE_COST: u64 = 256 * 1024;
/// Mass-storage ids of `home` files sit above every MTP handle (handles
/// count up from 1 per session), so one `ReadTally` serves both.
const HOME_ID_BASE: u32 = 0x8000_0000;
/// EFS2 holds at most 4096 inodes (`fs::MAX_FILES`): one listing buffer
/// that size sees a whole directory.
const HOME_LIST_MAX: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportError {
    Disabled,
    RoleNotAllowed,
    NotAdmin,
    NotFound,
    /// The access rules (`fs acl`) close the recording (2026-12-25).
    Closed,
    BadName,
    AlreadyExported,
    NotExported,
    TooLarge,
    Busy,
    NoSession,
    Store,
    Corrupt,
    /// `home` scope refused outside plain mode (spec "home gate").
    NeedsPlain,
    NeedsClock,
    NoTrustBundle,
    BundleExpired,
    NoWorkstation,
    NoRecovery,
    CertTooLarge,
    CertPreparation,
    /// degraded-review I-2/I-4 (2026-11-27): persistence is OFF (the volume
    /// did not mount): an export would be staged in RAM and the manifest
    /// and audit rows lost at power-off — refused, as is sharing.
    PersistenceOff,
}

impl ExportError {
    /// Short form for audit.log fields.
    pub fn code(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::RoleNotAllowed => "role",
            Self::NotAdmin => "not_admin",
            Self::NotFound => "not_found",
            Self::Closed => "acl",
            Self::BadName => "bad_name",
            Self::AlreadyExported => "already_exported",
            Self::NotExported => "not_exported",
            Self::TooLarge => "too_large",
            Self::Busy => "busy",
            Self::NoSession => "no_session",
            Self::Store => "storage",
            Self::Corrupt => "corrupt",
            Self::NeedsPlain => "needs_plain",
            Self::NeedsClock => "clock_unset",
            Self::NoTrustBundle => "no_bundle",
            Self::BundleExpired => "bundle_expired",
            Self::NoWorkstation => "no_workstation",
            Self::NoRecovery => "no_recovery",
            Self::CertTooLarge => "cert_too_large",
            Self::CertPreparation => "cert_prepare",
            Self::PersistenceOff => "persistence_off",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Disabled => "usb: sharing is disabled",
            Self::RoleNotAllowed => "usb: role not allowed to export",
            // Same wording as `user_store::UserError::NotAdmin`.
            Self::NotAdmin => "user: needs an admin",
            Self::NotFound => "rec: no such recording",
            Self::Closed => "rec: denied by ACL (see `fs acl list`)",
            Self::BadName => "rec: name not exportable (A-Z a-z 0-9 . _ -, at most 64)",
            Self::AlreadyExported => "rec: already exported",
            Self::NotExported => "rec: not exported",
            Self::TooLarge => "rec: too large for encrypted export (4 GiB limit)",
            Self::Busy => "usb: a share session is already active",
            Self::NoSession => "usb: no share session",
            Self::Store => "usb: storage error",
            Self::Corrupt => "usb: export manifest corrupt, exports disabled",
            Self::NeedsPlain => "usb: home scope needs plain mode",
            Self::NeedsClock => "cert mode needs the clock set",
            Self::NoTrustBundle => "no trust bundle — cert load first",
            Self::BundleExpired => "trust bundle expired — run `cert sync` at the console, or `cert load` a new bundle offline",
            Self::NoWorkstation => "no usable workstation certificate",
            Self::NoRecovery => "no usable recovery certificate",
            Self::CertTooLarge => "rec: too large for certificate export",
            Self::CertPreparation => "usb: certificate export preparation failed",
            Self::PersistenceOff => {
                "usb: refused - storage is OFF (the volume did not mount); nothing is exported or shared"
            }
        }
    }
}

#[cfg(feature = "cert-bundle")]
impl From<CertModeError> for ExportError {
    fn from(error: CertModeError) -> Self {
        match error {
            CertModeError::NeedsClock => Self::NeedsClock,
            CertModeError::NoBundle => Self::NoTrustBundle,
            CertModeError::BundleExpired => Self::BundleExpired,
            CertModeError::NoWorkstation => Self::NoWorkstation,
            CertModeError::NoRecovery => Self::NoRecovery,
        }
    }
}

/// Per-object state of the live session (encrypted mode).
struct Obj {
    handle: u32,
    salt: [u8; 16],
    keys: zip_aes::EntryKeys,
    mac: Option<zip_aes::TagState>,
    /// Ciphertext bytes fed into `mac` so far (sequential reads feed it as
    /// they stream; anything else is caught up when the tag is needed).
    mac_pos: u64,
    tag: Option<[u8; 10]>,
}

/// Wrapped content keys are intentional CMS output, but their intermediate
/// DER buffers still get the same end-of-session erasure as the content key.
#[cfg(feature = "cert-bundle")]
struct WrappedRecipients(Vec<crate::kernel::cms_env::RecipientInfo>);

#[cfg(feature = "cert-bundle")]
impl Drop for WrappedRecipients {
    fn drop(&mut self) {
        for recipient in &mut self.0 {
            recipient.der.zeroize();
        }
    }
}

#[cfg(feature = "cert-bundle")]
const CERT_INDEX_HANDLE: u32 = 0x7fff_ffff;
const CERT_INDEX_NAME: &str = "INDEX.p7m";

#[cfg(feature = "cert-bundle")]
enum CertSource {
    Recording(String),
    /// The only plaintext index copy is session-RAM and erases on replacement
    /// or drop, exactly like the content keys and wrapped-recipient scratch.
    Index(Zeroizing<Vec<u8>>),
}

#[cfg(feature = "cert-bundle")]
struct CertObj {
    handle: u32,
    source: CertSource,
    content_key: Zeroizing<[u8; 32]>,
    iv: Zeroizing<[u8; 12]>,
    layout: crate::kernel::cms_env::Layout,
    header: Zeroizing<Vec<u8>>,
    recipients: WrappedRecipients,
    mac: Option<crate::kernel::cms_env::TagState>,
    mac_pos: u64,
    tag: Option<[u8; 16]>,
}

#[cfg(feature = "cert-bundle")]
impl CertObj {
    fn plain_len(&self) -> u64 {
        match &self.source {
            CertSource::Recording(_) => self.layout.tag_start - self.layout.content_start,
            CertSource::Index(plain) => plain.len() as u64,
        }
    }

    fn read_plain(&self, offset: u64, out: &mut [u8]) -> Result<(), ExportError> {
        match &self.source {
            CertSource::Recording(path) => read_exact_at(path, offset, out),
            CertSource::Index(plain) => {
                let start = usize::try_from(offset).map_err(|_| ExportError::Store)?;
                let end = start.checked_add(out.len()).ok_or(ExportError::Store)?;
                let source = plain.get(start..end).ok_or(ExportError::Store)?;
                out.copy_from_slice(source);
                Ok(())
            }
        }
    }
}

/// Mass-storage presentation of the live session.
enum Phase {
    /// AE-2/GCM tags still being computed: `prep[next..]` lacks one. The PC
    /// sees BECOMING READY; `started_s` feeds `rules::prepare_expired`.
    Preparing { next: usize, started_s: u64 },
    /// `volume` (if it could be built) is presented.
    Ready,
}

struct Live {
    user_id: u32,
    user: String,
    token: Option<SessionToken>,
    mode: ExportMode,
    /// Fixed at session start (`rules::session_scope`); never changes live.
    scope: Scope,
    /// This session has a drive: the running gadget's function is mass
    /// storage (fixed at its start), or, with no gadget running (QEMU
    /// loopback), `settings.transport == Msc` at session start.
    msc: bool,
    phase: Phase,
    volume: Option<Volume>,
    /// Automatic certificate starts announce success only after the first
    /// complete volume is ready. Manual sessions keep their existing audit.
    start_announced: bool,
    /// Volume serial of the current presentation (new every build).
    serial: u32,
    /// Handles whose tag `Phase::Preparing` computes, in order.
    prep: Vec<u32>,
    /// `home` snapshot at presentation: (id, absolute path, size).
    home: Vec<(u32, String, u64)>,
    /// Fix round 1 (finding 1): every `home` path keeps ONE id for the
    /// whole session, across re-presentations, because `tally` is keyed by
    /// id — renumbering would let a file inherit another's "already read"
    /// and leave without its `object_read` row.  New paths take
    /// `home_next`; ids are never reused within a session.
    home_ids: alloc::collections::BTreeMap<String, u32>,
    home_next: u32,
    /// Wall time at session start, the date fallback (None: no clock).
    started_unix: Option<u64>,
    /// Idle / total timers running (from the first ready medium; at once
    /// for an MTP-only or plain session).
    timers: bool,
    started_s: u64,
    last_s: u64,
    /// RAM only, never persisted / logged / sent; zeroized on drop.
    passphrase: String,
    /// (handle, manifest name), stable for the whole session.
    /// Handles bound to one export each (name + sha256 + time; review I-1).
    handles: rules::HandleTable,
    objs: Vec<Obj>,
    #[cfg(feature = "cert-bundle")]
    cert_recipients: Vec<UsableRecipient>,
    #[cfg(feature = "cert-bundle")]
    cert_objs: Vec<CertObj>,
    tally: ReadTally,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.passphrase.zeroize();
    }
}

struct Svc {
    loaded: bool,
    corrupt: bool,
    settings: Settings,
    manifest: Vec<ExportEntry>,
    session: Option<Live>,
    last_end: Option<EndReason>,
    /// MTP events for the interrupt-IN endpoint (plan 3 Task 4), oldest
    /// first, at most `EVENT_DEPTH`; drained by `take_event`.
    events: Vec<u16>,
    /// `tick` rate limit (counter ticks of the next due run).
    next_tick: u64,
    /// Session generation, bumped at every start and end (review fix
    /// 2026-11-16): an `ObjectCursor` is bound to the generation that
    /// audited it, so a cursor left over from an ended session can never
    /// serve bytes under the next one (no `object_read` row of its own, and
    /// handle numbers restart per session).
    gen: u64,
    /// Mass storage: bumped whenever the presented medium changes (session
    /// start / end, re-presentation).  `msc_seen` = the epoch the host last
    /// saw as ready (`msc_medium`); `msc_read` serves only while they match,
    /// so a READ that straddles a change stops at its next chunk.
    msc_epoch: u64,
    msc_seen: Option<u64>,
    /// The host's last view was a ready medium: the next change must show
    /// it absent for one command first (msc_scsi review note b — a
    /// Ready→Ready switch would change a mounted volume).
    msc_last_ready: bool,
    msc_hold: bool,
    /// Fix round 1 (finding 3): a loopback "host" (`usb share selftest
    /// msc` run with no session) is attached and will drive the next
    /// session's preparation itself, between its own TEST UNIT READY polls
    /// — `tick` leaves `Preparing` alone meanwhile, so the QEMU scenario
    /// sees BECOMING READY without any wall-clock race.  Cleared by that
    /// loopback's first in-session run, at session end, and whenever the
    /// DWC3 gadget starts (a real PC never waits on it).
    loop_hold: bool,
}

/// Queued events kept; a PC that never drains them (none attached) only
/// ever sees the newest state changes.
const EVENT_DEPTH: usize = 4;

static SVC: Mutex<Option<Svc>> = Mutex::new(None);

/// `settings.enabled`, mirrored whenever the settings load or change
/// (final-review Important 2): the Type-C role tick reads sharing from here
/// instead of `status()`, so pump context never takes this module's lock
/// and never runs `check_expiry` (its audit / fs writes).  Expiry runs from
/// the main-loop `tick()`.
static SHARING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Lock-free mirror of `settings.mode == Cert` for the plug-in path. Like
/// `SHARING`, this avoids taking the export lock from the Type-C pump.
static CERT_MODE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The function the DWC3 gadget is running (fix round 1, finding 2): 0 =
/// no gadget, 1 = mass storage, 2 = MTP.  Set by the gadget at `start`,
/// cleared when it halts; atomic so the gadget never takes this module's
/// lock for it (lock order gadget → transport → usb_export).
static GADGET_FN: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Gadget `start` (`Some`) / halt (`None`).  A start also drops a loopback
/// hold: a real PC never waits on the in-kernel test host.
pub fn note_gadget_function(t: Option<Transport>) {
    let v = match t {
        None => 0,
        Some(Transport::Msc) => 1,
        Some(Transport::Mtp) => 2,
    };
    GADGET_FN.store(v, core::sync::atomic::Ordering::Release);
    if t.is_some() {
        with(|s| s.loop_hold = false);
    }
}

/// The DWC3 gadget is running (configured or not): a real PC may be on
/// the cable, so the mass-storage loopback must stay out (fix round 2).
pub fn gadget_running() -> bool {
    gadget_function().is_some()
}

fn gadget_function() -> Option<Transport> {
    match GADGET_FN.load(core::sync::atomic::Ordering::Acquire) {
        1 => Some(Transport::Msc),
        2 => Some(Transport::Mtp),
        _ => None,
    }
}

/// Sharing enabled (lock-free; see `SHARING`).
pub fn sharing_enabled() -> bool {
    SHARING.load(core::sync::atomic::Ordering::Acquire)
}

/// Certificate mode (lock-free), for Task 4's automatic plug-in start hook.
pub fn cert_mode() -> bool {
    CERT_MODE.load(core::sync::atomic::Ordering::Acquire)
}

/// The sole sign-in bypass: certificate mode on the mass-storage transport.
/// Certificate-mode MTP deliberately continues through `VerifiedUser`.
pub fn automatic_cert_msc() -> bool {
    let (mode, transport) = with(|s| (s.settings.mode, s.settings.transport));
    #[cfg(feature = "cert-bundle")]
    {
        cert_rules::automatic_cert_session(mode, transport)
    }
    #[cfg(not(feature = "cert-bundle"))]
    {
        mode == ExportMode::Cert && transport == Transport::Msc
    }
}

fn mirror_sharing(s: &Settings) {
    SHARING.store(s.enabled, core::sync::atomic::Ordering::Release);
    CERT_MODE.store(
        s.mode == ExportMode::Cert,
        core::sync::atomic::Ordering::Release,
    );
}

fn with<R>(f: impl FnOnce(&mut Svc) -> R) -> R {
    let mut g = SVC.lock();
    let svc = g.get_or_insert_with(|| Svc {
        loaded: false,
        corrupt: false,
        settings: Settings::default(),
        manifest: Vec::new(),
        session: None,
        last_end: None,
        events: Vec::new(),
        next_tick: 0,
        gen: 0,
        msc_epoch: 0,
        msc_seen: None,
        msc_last_ready: false,
        msc_hold: false,
        loop_hold: false,
    });
    f(svc)
}

fn manifest_key() -> [u8; 32] {
    crate::kernel::key_hierarchy::derive_key_32(b"usb-export-manifest-v1")
}

fn settings_key() -> [u8; 32] {
    crate::kernel::key_hierarchy::derive_key_32(b"usb-export-conf-v1")
}

fn now_s() -> u64 {
    crate::kernel::wallclock::monotonic_secs()
}

fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

fn export_path(name: &str) -> String {
    format!("{EXPORT_DIR}/{name}")
}

/// May this export be shown and served?  The copy follows its own rule and
/// that of its recording (`fs_write_policy::operator_read_allowed`).
fn export_open(name: &str) -> bool {
    crate::kernel::fs_acl::read_allowed(&export_path(name))
}

/// Certificate mode serves the whole set or nothing: its index names every
/// recording, so one closed recording stops all of it.
#[cfg(feature = "cert-bundle")]
fn cert_set_open(manifest: &[ExportEntry]) -> bool {
    manifest.iter().all(|e| export_open(&e.name))
}

/// One chain row + one structured event.  `detail` never carries a
/// password, code or passphrase.  `/var/log/audit.log` caps each field at
/// 64 bytes and maps anything outside `[A-Za-z0-9-_.:/]` to '_' (logging
/// `sanitize_field`), so the sha256 rides in `target` (exactly 64 hex
/// chars) and `detail` stays a compact `a:b/c:d` string; the chain row's
/// `data_hash` is the CRC32 of `target` + " " + `detail`, 0 when they name a
/// patient (`audit_path`).  Neither may hold a file name: [`file_event`].
fn event(
    user_id: u32,
    user: &str,
    action: &'static str,
    result: AuditResult,
    target: &str,
    detail: &str,
) {
    chain_row(user_id, action, result, &format!("{target} {detail}"));
    log_line(user, action, result, target, detail);
}

/// The same for ONE FILE.  A person chose its name, which can be a patient's:
/// the log line gets what the device made (`target`: the content's sha256 or
/// the file's number in this session; `detail`: kind, size, result), on every
/// build and whatever the name looks like.  `chain_text` names the file for the
/// chained row's checksum alone (`audit_path` decides there).
fn file_event(
    (user_id, user): (u32, &str),
    action: &'static str,
    result: AuditResult,
    chain_text: &str,
    target: &str,
    detail: &str,
) {
    chain_row(user_id, action, result, chain_text);
    log_line(user, action, result, target, detail);
}

fn chain_row(user_id: u32, action: &'static str, result: AuditResult, text: &str) {
    let resource = match action {
        "export" => "usb_export/export",
        "unexport" => "usb_export/unexport",
        "settings" => "usb_export/settings",
        "session_start" => "usb_export/session_start",
        "session_denied" => "usb_export/session_denied",
        "object_read" => "usb_export/object_read",
        "session_end" => "usb_export/session_end",
        "reset" => "usb_export/reset",
        _ => "usb_export",
    };
    audit_log(
        user_id,
        AuditAction::UsbExport,
        resource,
        result,
        // A file of the shared drive may be named after a patient.
        crate::kernel::audit_path::path_hash_if(false, text),
    );
}

fn log_line(user: &str, action: &'static str, result: AuditResult, target: &str, detail: &str) {
    let actor = if user == "auto(cert)" {
        String::from(user)
    } else {
        format!("usb-export:{user}")
    };
    log_event(LogEvent {
        tick: crate::kernel::metrics::uptime_ticks(),
        category: LogCategory::Security,
        actor: &actor,
        action,
        target,
        outcome: match result {
            AuditResult::Success => LogOutcome::Success,
            AuditResult::Failure => LogOutcome::Failure,
            AuditResult::Denied => LogOutcome::Denied,
        },
        reason: detail,
    });
}

fn persist_settings(s: &Settings) -> Result<(), ExportError> {
    let mut key = settings_key();
    let bytes = rules::encode_settings(s, &key);
    key.zeroize();
    fs::upsert_file_path(SETTINGS_PATH, &bytes)
        .map(|_| ())
        .map_err(|_| ExportError::Store)
}

fn persist_manifest(m: &[ExportEntry]) -> Result<(), ExportError> {
    let mut key = manifest_key();
    let bytes = rules::encode_manifest(m, &key);
    key.zeroize();
    fs::upsert_file_path(MANIFEST_PATH, &bytes)
        .map(|_| ())
        .map_err(|_| ExportError::Store)
}

/// Boot: settings (a missing or tampered file = disabled + encrypted, never
/// plain) and the manifest (unreadable = exports disabled, fail closed:
/// nothing is served and the file is never overwritten blind).
pub fn load(uart: &mut Uart) {
    let mut buf = vec![0u8; MANIFEST_MAX_BYTES];
    let settings = match fs::read_file_path(SETTINGS_PATH, &mut buf) {
        Ok(n) => {
            let mut key = settings_key();
            let s = rules::decode_settings(&buf[..n], &key);
            key.zeroize();
            if s.is_none() {
                uart.write_line("usb export: settings unreadable, using defaults");
            }
            s.unwrap_or_default()
        }
        Err(_) => Settings::default(),
    };
    let (manifest, corrupt) = match fs::read_file_path(MANIFEST_PATH, &mut buf) {
        Ok(n) => {
            let mut key = manifest_key();
            let m = rules::decode_manifest(&buf[..n], &key);
            key.zeroize();
            match m {
                Ok(m) => (m, false),
                Err(_) => (Vec::new(), true),
            }
        }
        Err(_) => (Vec::new(), false),
    };
    let line = if corrupt {
        String::from(ExportError::Corrupt.message())
    } else {
        format!(
            "usb export: sharing {}, mode {}, {} exported",
            if settings.enabled {
                "enabled"
            } else {
                "disabled"
            },
            settings.mode.label(),
            manifest.len()
        )
    };
    with(|s| {
        s.loaded = true;
        s.corrupt = corrupt;
        s.settings = settings;
        mirror_sharing(&s.settings);
        s.manifest = manifest;
    });
    uart.write_line(&line);
}

fn ready(s: &Svc) -> Result<(), ExportError> {
    // degraded-review I-2/I-4 (2026-11-27): every export, share session and
    // the automatic certificate session pass here first.
    if crate::kernel::persistence_policy::refused(
        crate::kernel::persistence_policy::PersistOp::Export,
        crate::kernel::fs::persist_state(),
    ) {
        return Err(ExportError::PersistenceOff);
    }
    if !s.loaded || s.corrupt {
        Err(ExportError::Corrupt)
    } else {
        Ok(())
    }
}

fn may_export(by: &VerifiedUser) -> Result<(), ExportError> {
    if rules::export_allowed(by.role as u8) {
        Ok(())
    } else {
        Err(ExportError::RoleNotAllowed)
    }
}

fn require_admin(by: &VerifiedUser) -> Result<(), ExportError> {
    if by.role == Role::Admin {
        Ok(())
    } else {
        Err(ExportError::NotAdmin)
    }
}

/// Re-read the active bundle for every mode change and session start. A new
/// bundle loaded after `usb export mode cert` therefore cannot leave a stale
/// recipient set in a new session.
#[cfg(feature = "cert-bundle")]
fn cert_recipient_gate(notes: bool) -> Result<Vec<UsableRecipient>, ExportError> {
    // CMS recipients are currently RSA-OAEP or P-256 ECDH only. Do not label
    // that channel PQ-safe: certificate mode is available solely in an
    // explicit migration build. AE-2 encrypted export stays available.
    if !crate::kernel::crypto_policy::ALLOW_CLASSICAL {
        crate::kernel::console_log::status_note(
            "usb: certificate mode refused (RSA/P-256 recipients require migration build)",
        );
        return Err(ExportError::CertPreparation);
    }
    let now = crate::kernel::wallclock::now_unix_secs();
    let all = if now.is_some() {
        crate::kernel::cert_bundle_svc::recipients()
    } else {
        Vec::new()
    };
    let bundle_valid =
        now.is_some() && !all.is_empty() && crate::kernel::cert_bundle_svc::bundle_valid_now();
    if let Some(error) = cert_rules::state_refusal(now, !all.is_empty(), bundle_valid) {
        return Err(error.into());
    }
    let revoked = crate::kernel::cert_bundle_svc::revoked_serials();
    let (usable, skipped) = cert_rules::usable_recipients(&all, &revoked, now.unwrap_or(0));
    if notes {
        for note in skipped {
            crate::kernel::console_log::status_note(&format!(
                "usb: certificate recipient {} skipped: {}",
                note.name,
                note.reason.label()
            ));
        }
    }
    if let Some(error) = cert_rules::recipient_refusal(&usable) {
        return Err(error.into());
    }
    Ok(usable)
}

#[cfg(feature = "cert-bundle")]
fn check_cert_sizes(manifest: &[ExportEntry]) -> Result<(), ExportError> {
    if manifest
        .iter()
        .any(|entry| entry.size > crate::kernel::cms_env::MAX_CONTENT_LEN)
    {
        Err(ExportError::CertTooLarge)
    } else {
        Ok(())
    }
}

fn outcome<T>(r: &Result<T, ExportError>) -> AuditResult {
    match r {
        Ok(_) => AuditResult::Success,
        Err(ExportError::RoleNotAllowed | ExportError::NotAdmin | ExportError::Closed) => {
            AuditResult::Denied
        }
        Err(_) => AuditResult::Failure,
    }
}

/// Copy `/rec/<name>` into `/export/<name>` (64 KiB chunks, sha256 while
/// copying) and record it.  Any failure removes the partial copy.
pub fn export(name: &str, by: &VerifiedUser) -> Result<ExportEntry, ExportError> {
    let r = with(|s| {
        ready(s)?;
        may_export(by)?;
        if !rules::valid_export_name(name) {
            return Err(ExportError::BadName);
        }
        if !export_open(name) {
            return Err(ExportError::Closed);
        }
        if s.manifest.iter().any(|e| e.name == name) {
            return Err(ExportError::AlreadyExported);
        }
        if s.manifest.len() >= rules::MAX_EXPORTS {
            return Err(ExportError::Store);
        }
        let src = format!("/rec/{name}");
        let size = match fs::stat_path(&src) {
            Ok((fs::NodeType::File, n)) => n,
            _ => return Err(ExportError::NotFound),
        };
        // Plain mode has no 4 GiB limit; CMS uses GCM's independent counter
        // bound instead of the AE-2 layout's bound.
        #[cfg(feature = "cert-bundle")]
        let layout_ok = if s.settings.mode == ExportMode::Cert {
            if size > crate::kernel::cms_env::MAX_CONTENT_LEN {
                return Err(ExportError::CertTooLarge);
            }
            true
        } else {
            zip_aes::layout(name, size).is_some()
        };
        #[cfg(not(feature = "cert-bundle"))]
        let layout_ok = zip_aes::layout(name, size).is_some();
        if !rules::export_file_allowed(s.settings.mode, name, layout_ok) {
            return Err(ExportError::TooLarge);
        }
        fs::create_dir_path(EXPORT_DIR).map_err(|_| ExportError::Store)?;
        let dst = export_path(name);
        // A stale file not in the manifest (e.g. an interrupted export).
        let _ = fs::delete_path(&dst);
        let copied = copy_hashing(&src, &dst, size);
        let sha256 = match copied {
            Ok(h) => h,
            Err(e) => {
                let _ = fs::delete_path(&dst);
                return Err(e);
            }
        };
        let entry = ExportEntry {
            name: name.into(),
            size,
            sha256,
            exported_unix: crate::kernel::wallclock::now_unix_secs().unwrap_or(0),
            by: by.id,
        };
        s.manifest.push(entry.clone());
        if let Err(e) = persist_manifest(&s.manifest) {
            s.manifest.pop();
            let _ = fs::delete_path(&dst);
            return Err(e);
        }
        // A live drive re-presents with the new file (spec "What appears").
        // The manifest change is durable; any live presentation failure is
        // separately torn down and audited by `represent`.
        let _ = represent(s);
        Ok(entry)
    });
    let (target, chain, detail) = match &r {
        Ok(e) => {
            let sha = hex(&e.sha256);
            let chain = format!("{sha} {name}/size:{}", e.size);
            (sha, chain, rules::file_event_detail(name, Some(e.size), ""))
        }
        Err(e) => {
            let err = format!("err:{}", e.code());
            (
                String::from("usb_export"),
                format!("usb_export {name}/{err}"),
                rules::file_event_detail(name, None, &err),
            )
        }
    };
    file_event(
        (by.id, &by.name),
        "export",
        outcome(&r),
        &chain,
        &target,
        &detail,
    );
    r
}

/// Proof of life for the watchdog during long copies / MAC catch-ups (review
/// 2026-11-16 I-2): a multi-GiB recording outlasts MAIN_LOOP_STALL_SECS, and
/// the 5B no-BL31 chain never delivers the timer-IRQ pet.
fn progress() {
    crate::kernel::fault::note_checkpoint(
        crate::kernel::fault_policy::ProgressSource::LongOperation,
        crate::arch::aarch64::counter_value(),
    );
}

fn copy_hashing(src: &str, dst: &str, size: u64) -> Result<[u8; 32], ExportError> {
    fs::create_file_path(dst, &[]).map_err(|_| ExportError::Store)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; COPY_CHUNK];
    let mut off = 0u64;
    loop {
        let n = fs::read_file_chunk_path(src, off as usize, &mut buf)
            .map_err(|_| ExportError::Store)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        fs::append_file_path(dst, &buf[..n]).map_err(|_| ExportError::Store)?;
        off += n as u64;
        progress();
    }
    if off != size {
        // The recording changed while it was copied.
        return Err(ExportError::Store);
    }
    Ok(h.finalize().into())
}

pub fn unexport(name: &str, by: &VerifiedUser) -> Result<(), ExportError> {
    let r = with(|s| {
        ready(s)?;
        may_export(by)?;
        let idx = s
            .manifest
            .iter()
            .position(|e| e.name == name)
            .ok_or(ExportError::NotExported)?;
        let gone = s.manifest.remove(idx);
        let was = (hex(&gone.sha256), gone.size);
        if let Err(e) = persist_manifest(&s.manifest) {
            s.manifest.insert(idx, gone);
            return Err(e);
        }
        let _ = fs::delete_path(&export_path(name));
        // The manifest change is durable; any live presentation failure is
        // separately torn down and audited by `represent`.
        let _ = represent(s);
        Ok(was)
    });
    let (target, chain, detail) = match &r {
        Ok((sha, size)) => (
            sha.clone(),
            format!("usb_export {name}"),
            rules::file_event_detail(name, Some(*size), ""),
        ),
        Err(e) => {
            let err = format!("err:{}", e.code());
            (
                String::from("usb_export"),
                format!("usb_export {name}/{err}"),
                rules::file_event_detail(name, None, &err),
            )
        }
    };
    file_event(
        (by.id, &by.name),
        "unexport",
        outcome(&r),
        &chain,
        &target,
        &detail,
    );
    r.map(|_| ())
}

/// Clear the export area: every file under /export and the manifest
/// (review 2026-11-16 I-4).  Admin only, refused during a session.  Works
/// on a corrupt manifest too — it is the recovery that does not need
/// `format fs CONFIRM` (which would also wipe every recording).  Returns
/// the number of files removed.
pub fn reset(by: &VerifiedUser) -> Result<usize, ExportError> {
    let r = with(|s| {
        require_admin(by)?;
        if !s.loaded {
            return Err(ExportError::Corrupt);
        }
        check_expiry(s);
        if s.session.is_some() {
            return Err(ExportError::Busy);
        }
        let mut removed = 0usize;
        if let Ok(Some(dir)) = fs::resolve_path(EXPORT_DIR) {
            let mut entries = [fs::DirListEntry::empty(); 64];
            loop {
                let n = fs::list_dir(dir, &mut entries).map_err(|_| ExportError::Store)?;
                let mut progressed = false;
                for e in entries.iter().take(n) {
                    if e.node_type != fs::NodeType::File {
                        continue;
                    }
                    let Ok(name) = core::str::from_utf8(&e.name[..e.name_len as usize]) else {
                        continue;
                    };
                    if fs::delete_path(&export_path(name)).is_ok() {
                        removed += 1;
                        progressed = true;
                    }
                }
                if !progressed {
                    break;
                }
            }
        }
        persist_manifest(&[])?;
        s.manifest.clear();
        s.corrupt = false;
        Ok(removed)
    });
    let detail = match &r {
        Ok(n) => format!("files:{n}"),
        Err(e) => format!("err:{}", e.code()),
    };
    event(by.id, &by.name, "reset", outcome(&r), "usb_export", &detail);
    r
}

/// (name, size, sha256) of every export no access rule closes, in manifest order.
pub fn exported() -> Vec<(String, u64, [u8; 32])> {
    with(|s| {
        s.manifest
            .iter()
            .filter(|e| export_open(&e.name))
            .map(|e| (e.name.clone(), e.size, e.sha256))
            .collect()
    })
}

pub fn mode() -> ExportMode {
    with(|s| s.settings.mode)
}

pub fn set_enabled(on: bool, by: &VerifiedUser) -> Result<(), ExportError> {
    let r = with(|s| {
        require_admin(by)?;
        let mut next = s.settings;
        next.enabled = on;
        persist_settings(&next)?;
        s.settings = next;
        mirror_sharing(&s.settings);
        if !on {
            end(s, EndReason::Disabled);
        }
        Ok(())
    });
    event(
        by.id,
        &by.name,
        "settings",
        outcome(&r),
        "usb_export",
        &format!("enabled:{}", u8::from(on)),
    );
    r
}

/// Refused while a session is live: the session's mode is fixed at its
/// start (a mid-session switch would change what an open object IS).
pub fn set_mode(mode: ExportMode, by: &VerifiedUser) -> Result<(), ExportError> {
    let r = with(|s| {
        require_admin(by)?;
        check_expiry(s);
        if s.session.is_some() {
            return Err(ExportError::Busy);
        }
        if mode == ExportMode::Cert {
            #[cfg(feature = "cert-bundle")]
            cert_recipient_gate(false)?;
            #[cfg(not(feature = "cert-bundle"))]
            return Err(ExportError::NoTrustBundle);
        }
        let mut next = s.settings;
        next.mode = mode;
        // `home` is plain-only (spec "home gate"): either encrypted form
        // returns to `released` in the same audited change.
        if matches!(mode, ExportMode::Encrypted | ExportMode::Cert) {
            next.scope = Scope::Released;
        }
        persist_settings(&next)?;
        s.settings = next;
        mirror_sharing(&s.settings);
        Ok(())
    });
    // The attestation text rides in `target` (39 chars, fits the field).
    let (target, detail) = match mode {
        ExportMode::Plain => (ATTEST_TAG, "mode:plain"),
        ExportMode::Encrypted => ("usb_export", "mode:encrypted/scope:released"),
        ExportMode::Cert => ("usb_export", "mode:cert/scope:released"),
    };
    let detail = match &r {
        Ok(()) => String::from(detail),
        Err(e) => format!("{detail}/err:{}", e.code()),
    };
    event(by.id, &by.name, "settings", outcome(&r), target, &detail);
    r
}

pub fn scope() -> Scope {
    with(|s| s.settings.scope)
}

pub fn transport() -> Transport {
    with(|s| s.settings.transport)
}

/// What the drive shows (spec "home gate"): Admin only, refused during a
/// session (a switch would change what an open session may read without a
/// new session start), and `home` only in plain mode (its attestation covers it).
pub fn set_scope(scope: Scope, by: &VerifiedUser) -> Result<(), ExportError> {
    let r = with(|s| {
        require_admin(by)?;
        check_expiry(s);
        if s.session.is_some() {
            return Err(ExportError::Busy);
        }
        if !rules::scope_allowed(scope, s.settings.mode) {
            return Err(ExportError::NeedsPlain);
        }
        let mut next = s.settings;
        next.scope = scope;
        persist_settings(&next)?;
        s.settings = next;
        Ok(())
    });
    let detail = match &r {
        Ok(()) => format!("scope:{}", scope.label()),
        Err(e) => format!("scope:{}/err:{}", scope.label(), e.code()),
    };
    event(
        by.id,
        &by.name,
        "settings",
        outcome(&r),
        "usb_export",
        &detail,
    );
    r
}

/// The USB function the gadget presents from its next start (mass storage
/// by default, MTP as the fallback until board gate G4).  Admin only,
/// refused during a session and while the gadget runs (fix round 1: the
/// running function was fixed at its start, and a session signed in later
/// must present what the PC sees).
pub fn set_transport(t: Transport, by: &VerifiedUser) -> Result<(), ExportError> {
    let r = with(|s| {
        require_admin(by)?;
        check_expiry(s);
        if s.session.is_some() || gadget_function().is_some() {
            return Err(ExportError::Busy);
        }
        let mut next = s.settings;
        next.transport = t;
        persist_settings(&next)?;
        s.settings = next;
        Ok(())
    });
    let detail = match &r {
        Ok(()) => format!("transport:{}", t.label()),
        Err(e) => format!("transport:{}/err:{}", t.label(), e.code()),
    };
    event(
        by.id,
        &by.name,
        "settings",
        outcome(&r),
        "usb_export",
        &detail,
    );
    r
}

/// Audit a refused sign-in (bad credentials are found by the caller,
/// before a `VerifiedUser` exists).
pub fn note_denied(user: &str, reason: &str) {
    event(
        0,
        user,
        "session_denied",
        AuditResult::Denied,
        "usb_export",
        &format!("reason:{reason}"),
    );
}

/// Start the one export session. `Some(passphrase)` only in AE-2 encrypted
/// mode. `by = None` is the certificate-only automatic path used by Task 4's
/// plug-in hook; it never registers a device-user session token.
fn start_session_inner(by: Option<&VerifiedUser>) -> Result<Option<String>, ExportError> {
    let automatic = by.is_none();
    let mut failure_noted = false;
    let mut failure_audited = false;
    let r = with(|s| {
        ready(s)?;
        if !s.settings.enabled {
            return Err(ExportError::Disabled);
        }
        if let Some(by) = by {
            may_export(by)?;
        }
        check_expiry(s);
        if s.session.is_some() {
            return Err(ExportError::Busy);
        }
        let mode = s.settings.mode;
        #[cfg(feature = "cert-bundle")]
        let cert_recipients = if mode == ExportMode::Cert {
            cert_recipient_gate(true)?
        } else {
            Vec::new()
        };
        #[cfg(not(feature = "cert-bundle"))]
        if mode == ExportMode::Cert {
            return Err(ExportError::NoTrustBundle);
        }
        // The size refusal still precedes token creation, random draws and
        // every recipient wrap, but never masks a clock/bundle/recipient
        // refusal. GCM's counter bound is independent of AE-2's 4 GiB.
        #[cfg(feature = "cert-bundle")]
        if mode == ExportMode::Cert {
            check_cert_sizes(&s.manifest)?;
        }
        let now = now_s();
        let token = if let Some(by) = by {
            let token = SESSION_TABLE
                .register(Session::new(by.id, now))
                .map_err(|_| ExportError::Store)?;
            if SESSION_TABLE
                .bind_peer(&token, PEER_BINDING_LOCAL_USB)
                .is_err()
            {
                SESSION_TABLE.revoke(&token);
                return Err(ExportError::Store);
            }
            Some(token)
        } else {
            None
        };
        let passphrase = match mode {
            ExportMode::Encrypted => {
                let mut rnd = [0u8; 30];
                crate::kernel::rng::getrandom(&mut rnd);
                let p = rules::passphrase_from(&rnd);
                rnd.zeroize();
                p
            }
            ExportMode::Plain | ExportMode::Cert => String::new(),
        };
        // Only an Admin session ever sees `home`, and only in plain mode.
        let scope = if mode == ExportMode::Cert {
            Scope::Released
        } else {
            let scope = rules::session_scope(
                s.settings.scope,
                by.is_some_and(|by| by.role == Role::Admin),
            );
            if rules::scope_allowed(scope, mode) {
                scope
            } else {
                Scope::Released
            }
        };
        // What the PC can actually see: the running gadget's function
        // (fixed at its start), else the setting (QEMU loopback, no PC yet).
        let msc = gadget_function().unwrap_or(s.settings.transport) == Transport::Msc;
        if automatic && (mode != ExportMode::Cert || !msc) {
            if let Some(token) = &token {
                SESSION_TABLE.revoke(token);
            }
            return Err(ExportError::Disabled);
        }
        let user_id = by.map_or(0, |by| by.id);
        let user = by.map_or_else(|| String::from("auto(cert)"), |by| by.name.clone());
        let mut live = Live {
            user_id,
            user,
            token,
            mode,
            scope,
            msc,
            phase: Phase::Ready,
            volume: None,
            start_announced: !automatic,
            serial: 0,
            prep: Vec::new(),
            home: Vec::new(),
            home_ids: alloc::collections::BTreeMap::new(),
            home_next: HOME_ID_BASE,
            started_unix: crate::kernel::wallclock::now_unix_secs(),
            // MTP-only: the timers run from session start, as before.
            timers: !msc,
            started_s: now,
            last_s: now,
            passphrase,
            handles: rules::HandleTable::new(),
            objs: Vec::new(),
            #[cfg(feature = "cert-bundle")]
            cert_recipients,
            #[cfg(feature = "cert-bundle")]
            cert_objs: Vec::new(),
            tally: ReadTally::new(),
        };
        refresh_handles(&mut live, &s.manifest);
        #[cfg(feature = "cert-bundle")]
        if mode == ExportMode::Cert {
            if let Err((object, error)) = prepare_cert_objects(&mut live, &s.manifest) {
                crate::kernel::console_log::status_note(&format!(
                    "usb: export preparation failed for {}: {}",
                    crate::kernel::private_line::shown(&object),
                    error.message()
                ));
                failure_noted = true;
                if let Some(token) = &live.token {
                    SESSION_TABLE.revoke(token);
                }
                return Err(error);
            }
        }
        let shown = (mode == ExportMode::Encrypted).then(|| live.passphrase.clone());
        #[cfg(feature = "cert-bundle")]
        let fingerprints = live
            .cert_recipients
            .iter()
            .map(|recipient| recipient.fingerprint)
            .collect::<Vec<_>>();
        #[cfg(not(feature = "cert-bundle"))]
        let fingerprints = Vec::new();
        s.session = Some(live);
        s.gen = s.gen.wrapping_add(1);
        queue_event(s, mtp_proto::EV_STORE_ADDED);
        if let Err(error) = represent(s) {
            failure_noted = true;
            failure_audited = true;
            return Err(error);
        }
        Ok((shown, scope, mode, fingerprints))
    });
    let actor_id = by.map_or(0, |by| by.id);
    let actor = by.map_or("auto(cert)", |by| by.name.as_str());
    match &r {
        Ok((_, scope, mode, fingerprints)) if !automatic => {
            event(
                actor_id,
                actor,
                "session_start",
                AuditResult::Success,
                "usb_export",
                &format!(
                    "role:{}/mode:{}/scope:{}",
                    by.map_or("auto", |by| by.role.as_str()),
                    mode.label(),
                    scope.label()
                ),
            );
            // One fingerprint per row keeps all 16 recipients visible despite
            // audit.log's 64-byte field cap. Each is the first 16 hex digits,
            // exactly the shape used by `cert status`.
            for fingerprint in fingerprints {
                event(
                    actor_id,
                    actor,
                    "session_start",
                    AuditResult::Success,
                    &hex(&fingerprint[..8]),
                    "recipient",
                );
            }
        }
        Ok(_) => {}
        Err(e) => {
            if automatic && !failure_noted {
                crate::kernel::console_log::status_note(e.message());
            }
            if !failure_audited {
                event(
                    actor_id,
                    actor,
                    "session_denied",
                    if automatic {
                        AuditResult::Denied
                    } else {
                        outcome(&r)
                    },
                    "usb_export",
                    &format!("reason:{}", e.code()),
                );
            }
        }
    }
    r.map(|(shown, _, _, _)| shown)
}

pub fn start_session(by: &VerifiedUser) -> Result<Option<String>, ExportError> {
    start_session_inner(Some(by))
}

/// Called from the existing plug-in path only after the cert + MSC decision.
/// Gates and CMS object creation precede installation; GHASH preparation may
/// remain cooperative. Success is audited and announced only when Ready.
pub fn start_auto_cert_session() -> Result<(), ExportError> {
    start_session_inner(None).map(|_| ())
}

/// End the live session (token revoked, keys and passphrase dropped).
fn end(s: &mut Svc, reason: EndReason) -> bool {
    let Some(live) = s.session.take() else {
        return false;
    };
    if let Some(token) = &live.token {
        SESSION_TABLE.revoke(token);
    }
    event(
        live.user_id,
        &live.user,
        "session_end",
        AuditResult::Success,
        "usb_export",
        &format!(
            "{}/files:{}/bytes:{}",
            reason.label(),
            live.tally.files(),
            live.tally.bytes()
        ),
    );
    s.last_end = Some(reason);
    s.gen = s.gen.wrapping_add(1);
    // The volume and every key went with `live`: the drive is gone.
    present_changed(s);
    s.loop_hold = false;
    queue_event(s, mtp_proto::EV_STORE_REMOVED);
    true
}

/// Fail a presentation attempt permanently. A partial certificate volume is
/// never a valid result, and a later refresh cannot resurrect the session.
fn fail_session(s: &mut Svc, object: String, error: ExportError) -> ExportError {
    crate::kernel::console_log::status_note(&format!(
        "usb: export preparation failed for {}: {}",
        crate::kernel::private_line::shown(&object),
        error.message()
    ));
    let Some(live) = s.session.take() else {
        return error;
    };
    if let Some(token) = &live.token {
        SESSION_TABLE.revoke(token);
    }
    event(
        live.user_id,
        &live.user,
        "session_denied",
        AuditResult::Denied,
        &object,
        &format!("reason:{}", error.code()),
    );
    s.gen = s.gen.wrapping_add(1);
    present_changed(s);
    s.loop_hold = false;
    queue_event(s, mtp_proto::EV_STORE_REMOVED);
    error
}

#[cfg(feature = "cert-bundle")]
fn cert_object_label(manifest: &[ExportEntry], live: &Live, handle: u32) -> String {
    if handle == CERT_INDEX_HANDLE {
        return String::from(CERT_INDEX_NAME);
    }
    live.handles.lookup(handle, manifest).map_or_else(
        || format!("certificate handle {handle}"),
        cert_rules::neutral_name,
    )
}

/// The automatic start is successful only when the PC can mount a complete
/// volume. Until this point the session may be Preparing but has no Success
/// audit row and no board success line.
#[cfg(feature = "cert-bundle")]
fn announce_auto_ready(live: &mut Live) {
    if live.start_announced || live.user != "auto(cert)" || !live.msc || live.volume.is_none() {
        return;
    }
    live.start_announced = true;
    event(
        0,
        "auto(cert)",
        "session_start",
        AuditResult::Success,
        "usb_export",
        &format!(
            "role:auto/mode:{}/scope:{}",
            live.mode.label(),
            live.scope.label()
        ),
    );
    for recipient in &live.cert_recipients {
        event(
            0,
            "auto(cert)",
            "session_start",
            AuditResult::Success,
            &hex(&recipient.fingerprint[..8]),
            "recipient",
        );
    }
    crate::kernel::console_log::status_note(cert_rules::CERT_AUTO_STATUS);
}

fn queue_event(s: &mut Svc, code: u16) {
    if s.events.len() >= EVENT_DEPTH {
        s.events.remove(0);
    }
    s.events.push(code);
}

/// The oldest queued MTP event code (`EV_STORE_ADDED` after a session
/// starts, `EV_STORE_REMOVED` after it ends), for the interrupt-IN
/// endpoint (`usb_mtp_transport::next_event`).
pub fn take_event() -> Option<u16> {
    with(|s| (!s.events.is_empty()).then(|| s.events.remove(0)))
}

/// Main-loop hook (plan 3 Task 4, every board incl. QEMU): automatic logoff
/// runs even while no PC operation and no `status` call arrives, so an idle
/// session ends on time.  Rate-limited to once a second here; the caller
/// may call it every loop iteration.
///
/// Mass storage (2026-11-21): while a session is `Preparing`, every call
/// (not only the 1 s ones) computes up to `PREPARE_SLICE` bytes of AE-2/GCM
/// tags (unless an attached loopback drives them, `loop_hold`).
///
/// Final-review fix (2026-11-21): also called by `ui_engine::poll` on every
/// step of the registered USB sign-in window, which parks the main loop for
/// the whole session; never from a USB pump (it takes this module's lock).
pub fn tick() {
    let now = crate::arch::aarch64::counter_value();
    with(|s| {
        if now >= s.next_tick {
            s.next_tick = now + crate::arch::aarch64::counter_frequency_hz();
            check_expiry(s);
        }
        // Fix round 2: a running gadget means a real host — never wait on
        // the loopback then, whatever `loop_hold` says.
        if !s.loop_hold || gadget_running() {
            prepare_slice(s, PREPARE_SLICE);
        }
    });
}

/// Automatic logoff: end an idle / over-long session, or one whose AE-2/GCM
/// preparation outlasted `rules::PREPARE_MAX_S`. Not activity. The idle /
/// total timers run only once the medium was ready (spec "Encryption").
fn check_expiry(s: &mut Svc) {
    let now = now_s();
    // Final-review fix (2026-11-21): one pure decision
    // (`rules::session_expiry`); the idle timer is paused while preparing.
    let due = s.session.as_ref().and_then(|l| {
        let preparing = match l.phase {
            Phase::Preparing { started_s, .. } => Some(started_s),
            Phase::Ready => None,
        };
        rules::session_expiry(l.started_s, l.last_s, now, preparing, l.timers)
    });
    if let Some(r) = due {
        end(s, r);
    }
}

pub fn stop(reason: EndReason) -> bool {
    with(|s| end(s, reason))
}

/// Called by `user_store` when a user is removed or their credentials are
/// reset: a signed-in session of that user ends now.
pub fn revoke_user(user_id: u32, reason: EndReason) {
    with(|s| {
        if s.session.as_ref().is_some_and(|l| l.user_id == user_id) {
            end(s, reason);
        }
    });
}

pub struct Status {
    pub user: Option<String>,
    pub mode: ExportMode,
    pub enabled: bool,
    pub files: usize,
    pub bytes: u64,
    pub last_end: Option<EndReason>,
    /// Setting (what the drive shows from the next session start) and, for a
    /// live session, the scope fixed at its start.
    pub scope: Scope,
    /// The function the running gadget presents, else the setting
    /// (`rules::shown_transport`).
    pub transport: Transport,
    /// `Some(pct)` while a drive session's AE-2/GCM tags are being prepared
    /// (the PC sees BECOMING READY); bytes done over bytes to do.
    pub preparing: Option<u8>,
}

/// Preparation progress in percent: tag bytes fed over the ciphertext bytes
/// of files still in `prep`. Certificate resolution failures tear down the
/// session; only the existing AE-2 path may skip a vanished file here.
fn prepare_percent(manifest: &[ExportEntry], live: &Live) -> Option<u8> {
    let Phase::Preparing { .. } = live.phase else {
        return None;
    };
    let (mut done, mut total) = (0u64, 0u64);
    for &h in &live.prep {
        #[cfg(feature = "cert-bundle")]
        if live.mode == ExportMode::Cert {
            let Some(o) = live.cert_objs.iter().find(|o| o.handle == h) else {
                continue;
            };
            let size = o.plain_len();
            total = total.saturating_add(size);
            done = done.saturating_add(if o.tag.is_some() { size } else { o.mac_pos });
            continue;
        }
        let Some(e) = entry_in(manifest, live, h) else {
            continue;
        };
        total = total.saturating_add(e.size);
        if let Some(o) = live.objs.iter().find(|o| o.handle == h) {
            done = done.saturating_add(if o.tag.is_some() { e.size } else { o.mac_pos });
        }
    }
    Some(crate::kernel::usb_share_ui::percent(done, total))
}

pub fn status() -> Status {
    with(|s| {
        check_expiry(s);
        let (user, mode, files, bytes) = match &s.session {
            Some(l) => (
                Some(l.user.clone()),
                l.mode,
                l.tally.files(),
                l.tally.bytes(),
            ),
            None => (None, s.settings.mode, 0, 0),
        };
        let preparing = s
            .session
            .as_ref()
            .and_then(|l| prepare_percent(&s.manifest, l));
        let scope = s.session.as_ref().map_or(s.settings.scope, |l| l.scope);
        Status {
            scope,
            // The running gadget's function when one runs (what the PC
            // sees), else the setting (final-review fix 5).
            transport: rules::shown_transport(gadget_function(), s.settings.transport),
            preparing,
            user,
            mode,
            enabled: s.settings.enabled,
            files,
            bytes,
            last_end: s.last_end,
        }
    })
}

/// Re-sync handles with the manifest; per-object state (salt, keys, MAC)
/// of a dropped handle goes with it.
fn refresh_handles(live: &mut Live, manifest: &[ExportEntry]) {
    let dropped = live.handles.refresh(manifest);
    live.objs.retain(|o| !dropped.contains(&o.handle));
    #[cfg(feature = "cert-bundle")]
    live.cert_objs.retain(|o| !dropped.contains(&o.handle));
}

/// The manifest entry behind `handle`, only while the file on disk still
/// has the size recorded at export (Review Focus 2: unexported or replaced
/// = invalid handle, never stale or mixed bytes).
fn entry_for(s: &Svc, handle: u32) -> Option<ExportEntry> {
    entry_in(&s.manifest, s.session.as_ref()?, handle)
}

/// `entry_for` over split borrows (the mass-storage paths hold `live`
/// mutably while they resolve handles).
fn entry_in(manifest: &[ExportEntry], live: &Live, handle: u32) -> Option<ExportEntry> {
    // The exact export this handle was issued for (I-1: a re-export of the
    // same name is a different object and never resolves here).
    let e = &manifest[live.handles.lookup(handle, manifest)?];
    // A rule set after the export stops the serving too.
    if !export_open(&e.name) {
        return None;
    }
    match fs::stat_path(&export_path(&e.name)) {
        Ok((fs::NodeType::File, n)) if n == e.size => Some(e.clone()),
        _ => None,
    }
}

fn object_size(live: &Live, handle: u32, entry: &ExportEntry) -> Option<u64> {
    match live.mode {
        ExportMode::Plain => Some(entry.size),
        ExportMode::Encrypted => zip_aes::layout(&entry.name, entry.size).map(|l| l.total_len()),
        #[cfg(feature = "cert-bundle")]
        ExportMode::Cert => live
            .cert_objs
            .iter()
            .find(|obj| obj.handle == handle)
            .map(|obj| obj.layout.total_len),
        #[cfg(not(feature = "cert-bundle"))]
        ExportMode::Cert => None,
    }
}

fn object_tag_ready(live: &Live, handle: u32) -> bool {
    match live.mode {
        ExportMode::Plain => true,
        ExportMode::Encrypted => live
            .objs
            .iter()
            .any(|obj| obj.handle == handle && obj.tag.is_some()),
        #[cfg(feature = "cert-bundle")]
        ExportMode::Cert => live
            .cert_objs
            .iter()
            .any(|obj| obj.handle == handle && obj.tag.is_some()),
        #[cfg(not(feature = "cert-bundle"))]
        ExportMode::Cert => false,
    }
}

// ── mass storage (2026-11-21, USB read-only drive plan Task 6) ─────────────

/// The presented medium changed (session start / end, re-presentation).
fn present_changed(s: &mut Svc) {
    s.msc_epoch = s.msc_epoch.wrapping_add(1);
    if s.msc_last_ready {
        s.msc_hold = true;
    }
}

/// Start the idle / total timers (first ready medium).
fn start_timers(live: &mut Live) {
    if !live.timers {
        let now = now_s();
        live.started_s = now;
        live.last_s = now;
        live.timers = true;
    }
}

/// Date shown for a file whose own time is unknown: the session start,
/// else the exFAT epoch (0 clamps to 1980-01-01 in `exfat_view`).
fn fallback_unix(live: &Live) -> u64 {
    live.started_unix.unwrap_or(0)
}

/// (Re)build what the drive shows. Any certificate preparation or volume
/// construction failure tears down the whole session before returning Err.
fn represent(s: &mut Svc) -> Result<(), ExportError> {
    if s.session.is_none() {
        return Ok(());
    }
    match represent_in(s) {
        Ok(()) => Ok(()),
        Err((object, error)) => Err(fail_session(s, object, error)),
    }
}

fn represent_in(s: &mut Svc) -> Result<(), (String, ExportError)> {
    present_changed(s);
    let manifest = s.manifest.clone();
    let Some(live) = s.session.as_mut() else {
        return Ok(());
    };
    refresh_handles(live, &manifest);
    #[cfg(feature = "cert-bundle")]
    if live.mode == ExportMode::Cert {
        // Every recording and INDEX gets its key/IV and all recipient wraps
        // here, never on its first read. MTP may seal GHASH during that read.
        prepare_cert_objects(live, &manifest)?;
    }
    if !live.msc {
        return Ok(());
    }
    live.volume = None;
    if matches!(live.mode, ExportMode::Encrypted | ExportMode::Cert)
        && live.scope == Scope::Released
    {
        let mut need = Vec::new();
        #[cfg(feature = "cert-bundle")]
        if live.mode == ExportMode::Cert {
            for (handle, _) in ordered_cert_entries(&manifest, live)? {
                if !object_tag_ready(live, handle) {
                    need.push(handle);
                }
            }
            if !object_tag_ready(live, CERT_INDEX_HANDLE) {
                need.push(CERT_INDEX_HANDLE);
            }
        } else {
            need = live
                .handles
                .handles()
                .into_iter()
                .filter(|&h| {
                    entry_in(&manifest, live, h).is_some_and(|e| object_size(live, h, &e).is_some())
                        && !object_tag_ready(live, h)
                })
                .collect();
        }
        #[cfg(not(feature = "cert-bundle"))]
        {
            need = live
                .handles
                .handles()
                .into_iter()
                .filter(|&h| {
                    entry_in(&manifest, live, h).is_some_and(|e| object_size(live, h, &e).is_some())
                        && !object_tag_ready(live, h)
                })
                .collect();
        }
        if !need.is_empty() {
            live.prep = need;
            // Final-review fix: a re-presentation while still preparing
            // keeps the cap's original start (`rules::prepare_started`).
            let current = match live.phase {
                Phase::Preparing { started_s, .. } => Some(started_s),
                Phase::Ready => None,
            };
            live.phase = Phase::Preparing {
                next: 0,
                started_s: rules::prepare_started(current, now_s()),
            };
            return Ok(());
        }
    }
    build_volume(&manifest, live)
}

/// Build and present a complete volume, or return the object/reason that must
/// tear down the session. No phase or timer advances on failure.
fn build_volume(manifest: &[ExportEntry], live: &mut Live) -> Result<(), (String, ExportError)> {
    let entries = match live.scope {
        Scope::Released => released_view(manifest, live)?,
        Scope::Home => home_view(live),
    };
    let (_, _, used, total) = fs::capacity_summary();
    let mut rnd = [0u8; 4];
    crate::kernel::rng::getrandom(&mut rnd);
    let p = exfat_view::Params {
        volume_bytes: total as u64,
        free_bytes: total.saturating_sub(used) as u64,
        serial: u32::from_le_bytes(rnd),
    };
    let volume = Volume::build(&entries, &p).map_err(|error| {
        (
            format!("exFAT volume ({error:?})"),
            if live.mode == ExportMode::Cert {
                ExportError::CertPreparation
            } else {
                ExportError::Store
            },
        )
    })?;
    live.serial = p.serial;
    live.prep.clear();
    // Final-review fix (2026-11-21): preparation time is not idle time.  A
    // session whose timers already ran (mid-session re-preparation) restarts
    // its idle timer when the drive is ready again, however the preparation
    // ended (last tag sealed, or a re-presentation that needs none); a first
    // preparation starts both timers in `start_timers` below.
    if live.timers && matches!(live.phase, Phase::Preparing { .. }) {
        live.last_s = now_s();
    }
    live.phase = Phase::Ready;
    live.volume = Some(volume);
    start_timers(live);
    #[cfg(feature = "cert-bundle")]
    if live.mode == ExportMode::Cert {
        announce_auto_ready(live);
    }
    Ok(())
}

/// `released`: the manifest files the session may serve. Certificate mode
/// exposes only neutral names and the encrypted index; the other modes retain
/// their existing names. Encrypted forms show only files whose tag is ready.
fn released_view(
    manifest: &[ExportEntry],
    live: &Live,
) -> Result<Vec<exfat_view::Entry>, (String, ExportError)> {
    let mut out = Vec::new();
    #[cfg(feature = "cert-bundle")]
    if live.mode == ExportMode::Cert {
        let entries = ordered_cert_entries(manifest, live)?;
        let readiness: Vec<bool> = entries
            .iter()
            .map(|(handle, _)| object_tag_ready(live, *handle))
            .collect();
        let index_ready = object_tag_ready(live, CERT_INDEX_HANDLE);
        if !cert_rules::cert_volume_complete(&readiness, index_ready) {
            let handle = entries
                .iter()
                .position(|(handle, _)| !object_tag_ready(live, *handle))
                .map_or(CERT_INDEX_HANDLE, |index| entries[index].0);
            return Err((
                cert_object_label(manifest, live, handle),
                ExportError::CertPreparation,
            ));
        }
        let index_mtime = entries
            .iter()
            .map(|(_, entry)| entry.exported_unix)
            .max()
            .unwrap_or_else(|| fallback_unix(live));
        for (index, (handle, entry)) in entries.iter().enumerate() {
            let size = object_size(live, *handle, entry).ok_or_else(|| {
                (
                    cert_object_label(manifest, live, *handle),
                    ExportError::CertPreparation,
                )
            })?;
            out.push(exfat_view::Entry {
                path: cert_rules::neutral_name(index),
                size,
                mtime_unix: if entry.exported_unix != 0 {
                    entry.exported_unix
                } else {
                    fallback_unix(live)
                },
                id: *handle,
            });
        }
        let index = live
            .cert_objs
            .iter()
            .find(|obj| obj.handle == CERT_INDEX_HANDLE && obj.tag.is_some())
            .ok_or((String::from(CERT_INDEX_NAME), ExportError::CertPreparation))?;
        out.push(exfat_view::Entry {
            path: String::from(CERT_INDEX_NAME),
            size: index.layout.total_len,
            mtime_unix: index_mtime,
            id: CERT_INDEX_HANDLE,
        });
        return Ok(out);
    }
    for h in live.handles.handles() {
        let Some(e) = entry_in(manifest, live, h) else {
            continue;
        };
        let Some(size) = object_size(live, h, &e) else {
            continue;
        };
        let path = match live.mode {
            ExportMode::Plain => e.name.clone(),
            ExportMode::Encrypted => {
                if !object_tag_ready(live, h) {
                    continue;
                }
                format!("{}.zip", e.name)
            }
            ExportMode::Cert => continue,
        };
        let mtime_unix = if e.exported_unix != 0 {
            e.exported_unix
        } else {
            fallback_unix(live)
        };
        out.push(exfat_view::Entry {
            path,
            size,
            mtime_unix,
            id: h,
        });
    }
    Ok(out)
}

/// `home`: a snapshot of names and sizes under `rules::HOME_ROOTS`, each
/// path checked with `rules::home_path_allowed` (exactly the string later
/// read) and `fs_acl::read_allowed`.  Content is read live.
fn home_view(live: &mut Live) -> Vec<exfat_view::Entry> {
    let fallback = fallback_unix(live);
    let mut list = vec![fs::DirListEntry::empty(); HOME_LIST_MAX];
    let mut stack: Vec<String> = rules::HOME_ROOTS
        .iter()
        .rev()
        .map(|r| String::from(*r))
        .collect();
    let mut out = Vec::new();
    live.home.clear();
    while let Some(dir) = stack.pop() {
        if !rules::home_path_allowed(&dir) || !crate::kernel::fs_acl::read_allowed(&dir) {
            continue;
        }
        let Ok(Some(ino)) = fs::resolve_path(&dir) else {
            continue;
        };
        let Ok(n) = fs::list_dir(ino, &mut list) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for d in &list[..n] {
            let Ok(name) = core::str::from_utf8(&d.name[..usize::from(d.name_len)]) else {
                continue;
            };
            let path = format!("{dir}/{name}");
            if !rules::home_path_allowed(&path) || !crate::kernel::fs_acl::read_allowed(&path) {
                continue;
            }
            match d.node_type {
                fs::NodeType::Directory => subdirs.push(path),
                fs::NodeType::File => {
                    // The date saved with the file (2026-12-22); a file with
                    // none gets the session's start, not an invented age.
                    let mtime_unix = match d.mtime_unix {
                        0 => fallback,
                        t => u64::from(t),
                    };
                    let id = home_id(live, &path);
                    out.push(exfat_view::Entry {
                        path: String::from(&path[1..]),
                        size: d.size,
                        mtime_unix,
                        id,
                    });
                    live.home.push((id, path, d.size));
                }
            }
        }
        // Depth-first, in listing order.
        stack.extend(subdirs.into_iter().rev());
    }
    out
}

/// The session-stable id of `home` path `path` (finding 1).
fn home_id(live: &mut Live, path: &str) -> u32 {
    if let Some(id) = live.home_ids.get(path) {
        return *id;
    }
    let id = live.home_next;
    live.home_next = live.home_next.saturating_add(1);
    live.home_ids.insert(String::from(path), id);
    id
}

/// Compute up to `budget` bytes of AE-2 or GCM tags. Every certificate
/// recording/INDEX failure is session-fatal; no later object can complete a
/// partial volume after one has failed.
fn prepare_slice(s: &mut Svc, budget: u64) {
    if let Err((object, error)) = prepare_slice_in(s, budget) {
        fail_session(s, object, error);
    }
}

fn prepare_slice_in(s: &mut Svc, budget: u64) -> Result<(), (String, ExportError)> {
    let Svc {
        manifest, session, ..
    } = s;
    let Some(live) = session.as_mut() else {
        return Ok(());
    };
    let Phase::Preparing { next, started_s } = live.phase else {
        return Ok(());
    };
    let mut next = next;
    let mut left = budget;
    let mut buf = vec![0u8; PREPARE_CHUNK];
    while let Some(&h) = live.prep.get(next) {
        if left == 0 {
            break;
        }
        #[cfg(feature = "cert-bundle")]
        if live.mode == ExportMode::Cert {
            let object = cert_object_label(manifest, live, h);
            let index = live
                .cert_objs
                .iter()
                .position(|obj| obj.handle == h)
                .ok_or((object.clone(), ExportError::CertPreparation))?;
            let obj = &mut live.cert_objs[index];
            if obj.tag.is_none() {
                while obj.mac_pos < obj.plain_len() && left > 0 {
                    let count = (PREPARE_CHUNK as u64)
                        .min(obj.plain_len() - obj.mac_pos)
                        .min(left) as usize;
                    obj.read_plain(obj.mac_pos, &mut buf[..count])
                        .map_err(|error| (object.clone(), error))?;
                    crate::kernel::cms_env::apply_keystream(
                        &obj.content_key,
                        &obj.iv,
                        obj.mac_pos,
                        &mut buf[..count],
                    );
                    let mac = obj
                        .mac
                        .as_mut()
                        .ok_or((object.clone(), ExportError::CertPreparation))?;
                    mac.update(&buf[..count]);
                    obj.mac_pos += count as u64;
                    left -= count as u64;
                    progress();
                }
                if obj.mac_pos < obj.plain_len() {
                    break;
                }
                let mac = obj
                    .mac
                    .take()
                    .ok_or((object.clone(), ExportError::CertPreparation))?;
                obj.tag = Some(mac.finish());
            }
            next += 1;
            continue;
        }
        #[cfg(not(feature = "cert-bundle"))]
        if live.mode == ExportMode::Cert {
            return Err((String::from(CERT_INDEX_NAME), ExportError::NoTrustBundle));
        }

        let Some(e) = entry_in(manifest, live, h) else {
            next += 1;
            continue;
        };
        let path = export_path(&e.name);

        // A new object derives its AE-2 keys (PBKDF2-HMAC-SHA1, 1000
        // rounds) here; charge that to the slice like file bytes so a share
        // of many small files cannot stretch one tick (2026-11-22).
        let fresh = !live.objs.iter().any(|o| o.handle == h);
        let i = obj_index(live, h);
        if fresh {
            left = left.saturating_sub(KEY_DERIVE_COST);
        }
        let o = &mut live.objs[i];
        if o.tag.is_none() {
            let mut failed = false;
            while o.mac_pos < e.size && left > 0 {
                let m = (PREPARE_CHUNK as u64).min(e.size - o.mac_pos).min(left) as usize;
                if read_exact_at(&path, o.mac_pos, &mut buf[..m]).is_err() {
                    failed = true;
                    break;
                }
                zip_aes::ctr_apply(&o.keys, o.mac_pos, &mut buf[..m]);
                if let Some(mac) = o.mac.as_mut() {
                    mac.update(&buf[..m]);
                }
                o.mac_pos += m as u64;
                left -= m as u64;
                progress();
            }
            if failed {
                next += 1;
                continue;
            }
            if o.mac_pos < e.size {
                break;
            }
            match o.mac.take() {
                Some(mac) => o.tag = Some(mac.finish()),
                None => {
                    next += 1;
                    continue;
                }
            }
        }
        next += 1;
    }
    if next < live.prep.len() {
        live.phase = Phase::Preparing { next, started_s };
        return Ok(());
    }
    build_volume(manifest, live)?;
    crate::kernel::console_log::status_note("usb: drive ready");
    Ok(())
}

/// The medium the mass-storage target presents now.  Called by
/// `usb_msc_transport` once per CBW (not activity: TEST UNIT READY polling
/// keeps no session alive); a pending re-presentation answers `Absent` to
/// exactly that one command.  No expiry check here: the host polls this
/// about once a second from USB pump context, and the main-loop `tick`
/// ends an expired session within a second (READs check it themselves).
pub fn msc_medium() -> Medium {
    with(|s| {
        if s.msc_hold {
            s.msc_hold = false;
            s.msc_last_ready = false;
            s.msc_seen = None;
            return Medium::Absent;
        }
        let m = match s.session.as_ref() {
            Some(l) if l.msc => match (&l.phase, &l.volume) {
                (Phase::Preparing { .. }, _) => Medium::Preparing,
                (Phase::Ready, Some(v)) => Medium::Ready {
                    sectors: v.sectors(),
                    serial: l.serial,
                },
                (Phase::Ready, None) => Medium::Absent,
            },
            _ => Medium::Absent,
        };
        s.msc_last_ready = matches!(m, Medium::Ready { .. });
        s.msc_seen = s.msc_last_ready.then_some(s.msc_epoch);
        m
    })
}

/// One READ chunk: `count` sectors from `lba` into `out` (`count * 512`
/// bytes).  For every file whose clusters the range touches and that was not
/// read yet this session, its `object_read` row is written first; then the
/// sectors are produced (metadata generated, file data from EFS2 or the
/// AES-CTR stream).  `NoSession` once the medium the host saw is gone (the
/// session ended, or it was re-presented since the host's last command).
/// A READ is activity for the idle timer.
pub fn msc_read(lba: u64, count: u32, out: &mut [u8]) -> Result<(), ExportError> {
    with(|s| {
        check_expiry(s);
        let current = !s.msc_hold && s.msc_seen == Some(s.msc_epoch);
        let Svc {
            manifest, session, ..
        } = s;
        let live = session.as_mut().ok_or(ExportError::NoSession)?;
        if !current || !matches!(live.phase, Phase::Ready) {
            return Err(ExportError::NoSession);
        }
        let vol = live.volume.take().ok_or(ExportError::NoSession)?;
        let r = msc_read_in(manifest, live, &vol, lba, count, out);
        #[cfg(feature = "cert-bundle")]
        if live.mode == ExportMode::Cert {
            if let Err(error) = &r {
                let error = *error;
                live.volume = Some(vol);
                return Err(fail_session(
                    s,
                    String::from("certificate volume read"),
                    error,
                ));
            }
        }
        live.volume = Some(vol);
        r
    })
}

fn msc_read_in(
    manifest: &[ExportEntry],
    live: &mut Live,
    vol: &Volume,
    lba: u64,
    count: u32,
    out: &mut [u8],
) -> Result<(), ExportError> {
    if out.len() != count as usize * exfat_view::SECTOR {
        return Err(ExportError::Store);
    }
    live.last_s = now_s();
    // Audit before the first byte (spec "Audit and session").
    for id in vol.files_in(lba, count) {
        if !live.tally.first_read(id) {
            continue;
        }
        #[cfg(feature = "cert-bundle")]
        let is_cert_index = live.mode == ExportMode::Cert && id == CERT_INDEX_HANDLE;
        #[cfg(not(feature = "cert-bundle"))]
        let is_cert_index = false;
        let row = if id >= HOME_ID_BASE {
            live.home.iter().find(|h| h.0 == id).map(|(_, path, size)| {
                (
                    format!("{path} size:{size}/via:msc/read-by:host/plain/scope:home"),
                    // The number this session gave the file.
                    format!("home:{}", id - HOME_ID_BASE),
                    rules::file_event_detail(path, Some(*size), "via:msc/read-by:host/plain"),
                )
            })
        } else if is_cert_index {
            Some((
                format!("{CERT_INDEX_NAME} index/via:msc/read-by:host/cert"),
                String::from(CERT_INDEX_NAME),
                String::from("index/via:msc/read-by:host/cert"),
            ))
        } else {
            entry_in(manifest, live, id).map(|e| {
                let sha = hex(&e.sha256);
                let rest = format!("via:msc/read-by:host/{}", live.mode.label());
                (
                    format!("{sha} {}/{rest}", e.name),
                    sha,
                    rules::file_event_detail(&e.name, Some(e.size), &rest),
                )
            })
        };
        // A file that no longer resolves gets no row and serves no byte
        // (its fill below fails).
        if let Some((chain, target, detail)) = row {
            file_event(
                (live.user_id, &live.user),
                "object_read",
                AuditResult::Success,
                &chain,
                &target,
                &detail,
            );
        }
    }
    let mut served = 0u64;
    let ok = vol.read(lba, out, &mut |id: u32, off: u64, buf: &mut [u8]| {
        let ok = msc_fill(manifest, live, id, off, buf);
        if ok {
            served += buf.len() as u64;
        }
        ok
    });
    live.tally.add_bytes(served);
    if ok {
        Ok(())
    } else {
        Err(ExportError::NotExported)
    }
}

/// File bytes `off..off + buf.len()` of drive file `id` as the PC sees it.
fn msc_fill(manifest: &[ExportEntry], live: &mut Live, id: u32, off: u64, buf: &mut [u8]) -> bool {
    if id >= HOME_ID_BASE {
        let Some((_, path, size)) = live.home.iter().find(|h| h.0 == id) else {
            return false;
        };
        // Re-checked on the exact string read (spec "What appears").
        if !rules::home_path_allowed(path) || !crate::kernel::fs_acl::read_allowed(path) {
            return false;
        }
        return read_home(path, *size, off, buf);
    }
    #[cfg(feature = "cert-bundle")]
    if live.mode == ExportMode::Cert && id == CERT_INDEX_HANDLE {
        return cert_set_open(manifest)
            && matches!(read_cert(live, id, off, buf), Ok(n) if n == buf.len());
    }
    let Some(e) = entry_in(manifest, live, id) else {
        return false;
    };
    let path = export_path(&e.name);
    match live.mode {
        ExportMode::Plain => read_exact_at(&path, off, buf).is_ok(),
        ExportMode::Encrypted => {
            matches!(read_encrypted(live, id, &e, &path, off, buf), Ok(n) if n == buf.len())
        }
        #[cfg(feature = "cert-bundle")]
        ExportMode::Cert => matches!(read_cert(live, id, off, buf), Ok(n) if n == buf.len()),
        #[cfg(not(feature = "cert-bundle"))]
        ExportMode::Cert => false,
    }
}

/// A `home` file is read live: past its current end (it shrank since the
/// snapshot) the snapshot length reads zeros.
fn read_home(path: &str, size: u64, off: u64, buf: &mut [u8]) -> bool {
    let n = buf.len().min(size.saturating_sub(off) as usize);
    let mut got = 0usize;
    while got < n {
        match fs::read_file_chunk_path(path, off as usize + got, &mut buf[got..n]) {
            Ok(0) => break,
            Ok(m) => got += m,
            Err(_) => return false,
        }
    }
    buf[got..].fill(0);
    true
}

/// The host ejected the medium (START STOP UNIT, LoEj): the user is done
/// with the drive, so the session ends and its keys go.
pub fn msc_eject() {
    with(|s| {
        end(s, EndReason::Ejected);
    });
}

/// `usb share refresh`: re-present the live drive (medium absent once, a
/// rebuilt volume with a new serial; `Preparing` first for new encrypted
/// files).
pub fn refresh() -> Result<(), ExportError> {
    with(|s| {
        check_expiry(s);
        if s.session.is_none() {
            return Err(ExportError::NoSession);
        }
        represent(s)
    })
}

/// What the PC sees (`mtp_proto::ExportStore`).
pub struct View;

impl ExportStore for View {
    /// A PC operation: expiry first, then it counts as activity.
    fn visible(&mut self) -> bool {
        with(|s| {
            check_expiry(s);
            match s.session.as_mut() {
                Some(l) => {
                    l.last_s = now_s();
                    true
                }
                None => false,
            }
        })
    }

    fn handles(&mut self) -> Vec<u32> {
        with(|s| {
            let manifest = s.manifest.clone();
            let Some(live) = s.session.as_mut() else {
                return Vec::new();
            };
            refresh_handles(live, &manifest);
            #[cfg(feature = "cert-bundle")]
            if live.mode == ExportMode::Cert {
                let entries = match ordered_cert_entries(&manifest, live) {
                    Ok(entries) => entries,
                    Err((object, error)) => {
                        fail_session(s, object, error);
                        return Vec::new();
                    }
                };
                let mut out = Vec::with_capacity(entries.len() + 1);
                for (handle, entry) in entries {
                    if object_size(live, handle, &entry).is_none() {
                        let object = cert_object_label(&manifest, live, handle);
                        fail_session(s, object, ExportError::CertPreparation);
                        return Vec::new();
                    }
                    out.push(handle);
                }
                if !live
                    .cert_objs
                    .iter()
                    .any(|obj| obj.handle == CERT_INDEX_HANDLE)
                {
                    fail_session(
                        s,
                        String::from(CERT_INDEX_NAME),
                        ExportError::CertPreparation,
                    );
                    return Vec::new();
                }
                out.push(CERT_INDEX_HANDLE);
                return out;
            }
            let handles = live.handles.handles();
            // Encrypted views hide files whose layout is unavailable. CMS
            // handles appear once their prepare-time recipient wraps exist.
            handles
                .into_iter()
                .filter(|&handle| {
                    entry_in(&manifest, live, handle)
                        .is_some_and(|entry| object_size(live, handle, &entry).is_some())
                })
                .collect()
        })
    }

    fn meta(&mut self, handle: u32) -> Option<ObjectMeta> {
        with(|s| {
            let live = s.session.as_ref()?;
            #[cfg(feature = "cert-bundle")]
            if live.mode == ExportMode::Cert {
                if handle == CERT_INDEX_HANDLE {
                    let Some(index) = live
                        .cert_objs
                        .iter()
                        .find(|obj| obj.handle == CERT_INDEX_HANDLE)
                    else {
                        fail_session(
                            s,
                            String::from(CERT_INDEX_NAME),
                            ExportError::CertPreparation,
                        );
                        return None;
                    };
                    return Some(ObjectMeta {
                        name: String::from(CERT_INDEX_NAME),
                        size: index.layout.total_len,
                        modified_unix: live.started_unix.unwrap_or(0),
                    });
                }
                let entries = match ordered_cert_entries(&s.manifest, live) {
                    Ok(entries) => entries,
                    Err((object, error)) => {
                        fail_session(s, object, error);
                        return None;
                    }
                };
                let (index, (_, entry)) = entries
                    .iter()
                    .enumerate()
                    .find(|(_, (candidate, _))| *candidate == handle)?;
                let size = match object_size(live, handle, entry) {
                    Some(size) => size,
                    None => {
                        let object = cert_object_label(&s.manifest, live, handle);
                        fail_session(s, object, ExportError::CertPreparation);
                        return None;
                    }
                };
                return Some(ObjectMeta {
                    name: cert_rules::neutral_name(index),
                    size,
                    modified_unix: entry.exported_unix,
                });
            }
            let entry = entry_for(s, handle)?;
            let size = object_size(live, handle, &entry)?;
            let name = match live.mode {
                ExportMode::Plain => entry.name.clone(),
                ExportMode::Encrypted => format!("{}.zip", entry.name),
                ExportMode::Cert => return None,
            };
            Some(ObjectMeta {
                name,
                size,
                modified_unix: entry.exported_unix,
            })
        })
    }
}

/// Before the first byte of a transfer: the `object_read` row, once per
/// object per session.  Returns the session generation the row belongs to.
fn begin_transfer(handle: u32, offset: u64, len: u64) -> Result<u64, ExportError> {
    let (gen, row) = with(|s| {
        let gen = s.gen;
        #[cfg(feature = "cert-bundle")]
        if s.session
            .as_ref()
            .is_some_and(|live| live.mode == ExportMode::Cert && handle == CERT_INDEX_HANDLE)
        {
            let live = s.session.as_mut().ok_or(ExportError::NoSession)?;
            let total = match live
                .cert_objs
                .iter()
                .find(|obj| obj.handle == CERT_INDEX_HANDLE)
                .map(|obj| obj.layout.total_len)
            {
                Some(total) => total,
                None => {
                    return Err(fail_session(
                        s,
                        String::from(CERT_INDEX_NAME),
                        ExportError::CertPreparation,
                    ));
                }
            };
            if !live.tally.first_read(handle) {
                return Ok::<_, ExportError>((gen, None));
            }
            let partial = offset != 0 || len < total;
            let detail = format!(
                "index/off:{offset}/len:{len}/partial:{}/cert",
                u8::from(partial)
            );
            return Ok((
                gen,
                Some((
                    live.user_id,
                    live.user.clone(),
                    format!("{CERT_INDEX_NAME} {detail}"),
                    String::from(CERT_INDEX_NAME),
                    detail,
                )),
            ));
        }
        #[cfg(feature = "cert-bundle")]
        let cert_known_recording = s.session.as_ref().is_some_and(|live| {
            live.mode == ExportMode::Cert && live.handles.lookup(handle, &s.manifest).is_some()
        });
        let resolved = entry_for(s, handle);
        #[cfg(feature = "cert-bundle")]
        if resolved.is_none() && cert_known_recording {
            let object = {
                let live = s.session.as_ref().ok_or(ExportError::NoSession)?;
                cert_object_label(&s.manifest, live, handle)
            };
            return Err(fail_session(s, object, ExportError::NotExported));
        }
        // An arbitrary host handle is not a certificate preparation failure:
        // retain the ordinary invalid-handle result and keep the session live.
        let e = resolved.ok_or(ExportError::NotExported)?;
        let live = s.session.as_mut().ok_or(ExportError::NoSession)?;
        let total = object_size(live, handle, &e);
        #[cfg(feature = "cert-bundle")]
        if total.is_none() && cert_known_recording {
            let object = cert_object_label(&s.manifest, live, handle);
            return Err(fail_session(s, object, ExportError::CertPreparation));
        }
        let total = total.ok_or(ExportError::TooLarge)?;
        let mode = live.mode;
        if !live.tally.first_read(handle) {
            return Ok::<_, ExportError>((gen, None));
        }
        let partial = offset != 0 || len < total;
        // The file is /export/<name>; the sha256 is of its plaintext.
        let sha = hex(&e.sha256);
        let rest = format!(
            "off:{offset}/len:{len}/partial:{}/{}",
            u8::from(partial),
            mode.label()
        );
        Ok((
            gen,
            Some((
                live.user_id,
                live.user.clone(),
                format!("{sha} {}/{rest}", e.name),
                sha,
                rules::file_event_detail(&e.name, None, &rest),
            )),
        ))
    })?;
    if let Some((id, user, chain, sha, detail)) = row {
        file_event(
            (id, &user),
            "object_read",
            AuditResult::Success,
            &chain,
            &sha,
            &detail,
        );
    }
    Ok(gen)
}

fn read_exact_at(path: &str, off: u64, buf: &mut [u8]) -> Result<(), ExportError> {
    let mut got = 0usize;
    while got < buf.len() {
        let n = fs::read_file_chunk_path(path, off as usize + got, &mut buf[got..])
            .map_err(|_| ExportError::NotExported)?;
        if n == 0 {
            return Err(ExportError::NotExported);
        }
        got += n;
    }
    Ok(())
}

/// Bytes `offset..offset+out.len()` of object `handle` as the PC sees it.
/// Returns the count copied (0 at the end).  Call `stream_object`, which
/// audits first; this is the chunk primitive.
/// `gen` = the session generation the transfer was audited under; any
/// other live session (or none) is `NoSession`, checked under the same lock
/// as the read.
fn read_object(handle: u32, gen: u64, offset: u64, out: &mut [u8]) -> Result<usize, ExportError> {
    with(|s| {
        if s.gen != gen {
            return Err(ExportError::NoSession);
        }
        #[cfg(feature = "cert-bundle")]
        if s.session
            .as_ref()
            .is_some_and(|live| live.mode == ExportMode::Cert)
        {
            let object = {
                let live = s.session.as_ref().ok_or(ExportError::NoSession)?;
                cert_object_label(&s.manifest, live, handle)
            };
            if !cert_set_open(&s.manifest) {
                return Err(fail_session(s, object, ExportError::Closed));
            }
            let live = s.session.as_mut().ok_or(ExportError::NoSession)?;
            live.last_s = now_s();
            match read_cert(live, handle, offset, out) {
                Ok(n) => {
                    live.tally.add_bytes(n as u64);
                    return Ok(n);
                }
                Err(error) => return Err(fail_session(s, object, error)),
            }
        }
        let e = entry_for(s, handle).ok_or(ExportError::NotExported)?;
        let live = s.session.as_mut().ok_or(ExportError::NoSession)?;
        live.last_s = now_s();
        let path = export_path(&e.name);
        let n = match live.mode {
            ExportMode::Plain => {
                if offset >= e.size {
                    return Ok(0);
                }
                let n = out.len().min((e.size - offset) as usize);
                read_exact_at(&path, offset, &mut out[..n])?;
                n
            }
            ExportMode::Encrypted => read_encrypted(live, handle, &e, &path, offset, out)?,
            #[cfg(feature = "cert-bundle")]
            ExportMode::Cert => return Err(ExportError::CertPreparation),
            #[cfg(not(feature = "cert-bundle"))]
            ExportMode::Cert => return Err(ExportError::NoTrustBundle),
        };
        live.tally.add_bytes(n as u64);
        Ok(n)
    })
}

#[cfg(feature = "cert-bundle")]
struct KernelRng;

#[cfg(feature = "cert-bundle")]
impl rand_core_10::TryRng for KernelRng {
    type Error = core::convert::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        let mut bytes = [0u8; 4];
        crate::kernel::rng::getrandom(&mut bytes);
        let value = u32::from_le_bytes(bytes);
        bytes.zeroize();
        Ok(value)
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        let mut bytes = [0u8; 8];
        crate::kernel::rng::getrandom(&mut bytes);
        let value = u64::from_le_bytes(bytes);
        bytes.zeroize();
        Ok(value)
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), Self::Error> {
        crate::kernel::rng::getrandom(dest);
        Ok(())
    }
}

#[cfg(feature = "cert-bundle")]
impl rand_core_10::TryCryptoRng for KernelRng {}

#[cfg(feature = "cert-bundle")]
fn new_cert_obj(
    handle: u32,
    plain_len: u64,
    source: CertSource,
    usable: &[UsableRecipient],
) -> Result<CertObj, ExportError> {
    use crate::kernel::x509_cert_info::Spki;

    if plain_len > crate::kernel::cms_env::MAX_CONTENT_LEN {
        return Err(ExportError::CertTooLarge);
    }
    let mut content_key = Zeroizing::new([0u8; 32]);
    let mut iv = Zeroizing::new([0u8; 12]);
    crate::kernel::rng::getrandom(&mut (*content_key)[..]);
    crate::kernel::rng::getrandom(&mut (*iv)[..]);

    let mut rng = KernelRng;
    let mut recipients = WrappedRecipients(Vec::with_capacity(usable.len()));
    for recipient in usable {
        let wrapped = match &recipient.info.spki {
            Spki::Rsa { .. } => {
                crate::kernel::cms_recipients::rsa_wrap(&recipient.info, &content_key, &mut rng)
            }
            Spki::P256 { .. } => {
                crate::kernel::cms_recipients::p256_wrap(&recipient.info, &content_key, &mut rng)
            }
        }
        .ok_or(ExportError::CertPreparation)?;
        recipients.0.push(wrapped);
    }
    let layout = crate::kernel::cms_env::layout(plain_len, &recipients.0)
        .ok_or(ExportError::CertPreparation)?;
    let header = Zeroizing::new(crate::kernel::cms_env::header(
        plain_len,
        &recipients.0,
        &iv,
    ));
    if header.is_empty() || header.len() as u64 != layout.header_len {
        return Err(ExportError::CertPreparation);
    }
    let mac = Some(crate::kernel::cms_env::TagState::new(&content_key, &iv));
    Ok(CertObj {
        handle,
        source,
        content_key,
        iv,
        layout,
        header,
        recipients,
        mac,
        mac_pos: 0,
        tag: None,
    })
}

#[cfg(feature = "cert-bundle")]
fn cert_obj_index(live: &mut Live, handle: u32, entry: &ExportEntry) -> Result<usize, ExportError> {
    if let Some(index) = live.cert_objs.iter().position(|obj| obj.handle == handle) {
        return Ok(index);
    }
    let source = CertSource::Recording(export_path(&entry.name));
    let obj = new_cert_obj(handle, entry.size, source, &live.cert_recipients)?;
    live.cert_objs.push(obj);
    Ok(live.cert_objs.len() - 1)
}

/// Every export in current manifest order. A stat/resolution failure is fatal:
/// silently dropping an entry would make INDEX and the visible set incomplete.
#[cfg(feature = "cert-bundle")]
fn ordered_cert_entries(
    manifest: &[ExportEntry],
    live: &Live,
) -> Result<Vec<(u32, ExportEntry)>, (String, ExportError)> {
    let mut handles = live.handles.handles();
    handles.sort_by_key(|handle| live.handles.lookup(*handle, manifest).unwrap_or(usize::MAX));
    let mut out = Vec::with_capacity(handles.len());
    for handle in handles {
        let position = live.handles.lookup(handle, manifest).ok_or_else(|| {
            (
                format!("certificate handle {handle}"),
                ExportError::NotExported,
            )
        })?;
        let entry = entry_in(manifest, live, handle).ok_or_else(|| {
            let why = if cert_set_open(manifest) {
                ExportError::NotExported
            } else {
                ExportError::Closed
            };
            (cert_rules::neutral_name(position), why)
        })?;
        out.push((handle, entry));
    }
    Ok(out)
}

#[cfg(feature = "cert-bundle")]
fn prepare_cert_index(live: &mut Live, entries: &[(u32, ExportEntry)]) -> Result<(), ExportError> {
    let mut users = crate::kernel::user_store::list();
    let rows = Zeroizing::new(
        entries
            .iter()
            .enumerate()
            .map(|(index, (_, entry))| cert_rules::IndexEntry {
                file: cert_rules::neutral_name(index),
                recording: entry.name.clone(),
                size: entry.size,
                sha256: hex(&entry.sha256),
                released_by: users
                    .iter()
                    .find(|user| user.3 == entry.by)
                    .map_or_else(|| format!("{}", entry.by), |user| user.0.clone()),
                released_at: entry.exported_unix,
            })
            .collect::<Vec<_>>(),
    );
    for (name, _, _, _) in &mut users {
        name.zeroize();
    }
    let plain = Zeroizing::new(cert_rules::index_csv(&rows).into_bytes());
    let rebuild = live
        .cert_objs
        .iter()
        .find(|obj| obj.handle == CERT_INDEX_HANDLE)
        .is_none_or(|obj| match &obj.source {
            CertSource::Recording(_) => true,
            CertSource::Index(current) => current.as_slice() != plain.as_slice(),
        });
    if rebuild {
        // A fresh call draws a new content key + IV and performs every
        // recipient wrap again. No recording key or wrapped DER is reused.
        let object = new_cert_obj(
            CERT_INDEX_HANDLE,
            plain.len() as u64,
            CertSource::Index(plain),
            &live.cert_recipients,
        )?;
        live.cert_objs.retain(|obj| obj.handle != CERT_INDEX_HANDLE);
        live.cert_objs.push(object);
    }
    Ok(())
}

/// Prepare every recording and the encrypted index at session start and
/// re-present. Read paths never create key material or recipient wraps.
#[cfg(feature = "cert-bundle")]
fn prepare_cert_objects(
    live: &mut Live,
    manifest: &[ExportEntry],
) -> Result<(), (String, ExportError)> {
    let entries = ordered_cert_entries(manifest, live)?;
    for (handle, entry) in &entries {
        cert_obj_index(live, *handle, entry)
            .map_err(|error| (cert_object_label(manifest, live, *handle), error))?;
        progress();
    }
    prepare_cert_index(live, &entries).map_err(|error| (String::from(CERT_INDEX_NAME), error))
}

#[cfg(feature = "cert-bundle")]
fn cert_tag(obj: &mut CertObj) -> Result<[u8; 16], ExportError> {
    if let Some(tag) = obj.tag {
        return Ok(tag);
    }
    let mut buf = vec![0u8; STREAM_CHUNK];
    while obj.mac_pos < obj.plain_len() {
        let count = STREAM_CHUNK.min((obj.plain_len() - obj.mac_pos) as usize);
        obj.read_plain(obj.mac_pos, &mut buf[..count])?;
        crate::kernel::cms_env::apply_keystream(
            &obj.content_key,
            &obj.iv,
            obj.mac_pos,
            &mut buf[..count],
        );
        let Some(mac) = obj.mac.as_mut() else {
            return Err(ExportError::Store);
        };
        mac.update(&buf[..count]);
        obj.mac_pos += count as u64;
        progress();
    }
    let tag = obj.mac.take().ok_or(ExportError::Store)?.finish();
    obj.tag = Some(tag);
    Ok(tag)
}

#[cfg(feature = "cert-bundle")]
fn read_cert(
    live: &mut Live,
    handle: u32,
    offset: u64,
    out: &mut [u8],
) -> Result<usize, ExportError> {
    let index = live
        .cert_objs
        .iter()
        .position(|obj| obj.handle == handle)
        .ok_or(ExportError::CertPreparation)?;
    let obj = &mut live.cert_objs[index];
    let layout = obj.layout;
    if offset >= layout.total_len {
        return Ok(0);
    }
    let count = out.len().min((layout.total_len - offset) as usize);
    let mut done = 0usize;
    while done < count {
        let pos = offset + done as u64;
        if pos < layout.content_start {
            let from = pos as usize;
            let n = (count - done).min(obj.header.len() - from);
            out[done..done + n].copy_from_slice(&obj.header[from..from + n]);
            done += n;
        } else if pos < layout.tag_start {
            let plain_offset = pos - layout.content_start;
            let n = (count - done).min((layout.tag_start - pos) as usize);
            let chunk = &mut out[done..done + n];
            obj.read_plain(plain_offset, chunk)?;
            crate::kernel::cms_env::apply_keystream(&obj.content_key, &obj.iv, plain_offset, chunk);
            if obj.mac_pos == plain_offset {
                if let Some(mac) = obj.mac.as_mut() {
                    mac.update(chunk);
                    obj.mac_pos += n as u64;
                }
            }
            done += n;
        } else {
            let tag = cert_tag(obj)?;
            let mut trailer = [0u8; 18];
            trailer[..2].copy_from_slice(&[0x04, 0x10]);
            trailer[2..].copy_from_slice(&tag);
            let from = (pos - layout.tag_start) as usize;
            let n = (count - done).min(trailer.len() - from);
            out[done..done + n].copy_from_slice(&trailer[from..from + n]);
            done += n;
        }
    }
    Ok(count)
}

fn obj_index(live: &mut Live, handle: u32) -> usize {
    if let Some(i) = live.objs.iter().position(|o| o.handle == handle) {
        return i;
    }
    let mut salt = [0u8; 16];
    crate::kernel::rng::getrandom(&mut salt);
    let keys = zip_aes::derive_keys(live.passphrase.as_bytes(), &salt);
    let mac = Some(zip_aes::TagState::new(&keys));
    live.objs.push(Obj {
        handle,
        salt,
        keys,
        mac,
        mac_pos: 0,
        tag: None,
    });
    live.objs.len() - 1
}

fn read_encrypted(
    live: &mut Live,
    handle: u32,
    e: &ExportEntry,
    path: &str,
    offset: u64,
    out: &mut [u8],
) -> Result<usize, ExportError> {
    let l = zip_aes::layout(&e.name, e.size).ok_or(ExportError::TooLarge)?;
    let total = l.total_len();
    if offset >= total {
        return Ok(0);
    }
    let n = out.len().min((total - offset) as usize);
    let dos = zip_aes::dos_datetime(e.exported_unix);
    let i = obj_index(live, handle);
    let o = &mut live.objs[i];
    let mut done = 0usize;
    while done < n {
        let pos = offset + done as u64;
        if pos < l.data_start() {
            let head = zip_aes::local_header(&e.name, e.size, dos, &o.salt, o.keys.verifier);
            let from = pos as usize;
            let m = (n - done).min(head.len() - from);
            out[done..done + m].copy_from_slice(&head[from..from + m]);
            done += m;
        } else if pos < l.tag_start() {
            let p = pos - l.data_start();
            let m = (n - done).min((l.tag_start() - pos) as usize);
            let chunk = &mut out[done..done + m];
            read_exact_at(path, p, chunk)?;
            zip_aes::ctr_apply(&o.keys, p, chunk);
            if o.mac_pos == p {
                if let Some(mac) = o.mac.as_mut() {
                    mac.update(chunk);
                    o.mac_pos += m as u64;
                }
            }
            done += m;
        } else {
            let tag = match o.tag {
                Some(t) => t,
                None => {
                    // Catch up the HMAC over whatever ciphertext a
                    // non-sequential reader skipped, then seal it.
                    let mut buf = vec![0u8; STREAM_CHUNK];
                    while o.mac_pos < e.size {
                        let m = STREAM_CHUNK.min((e.size - o.mac_pos) as usize);
                        read_exact_at(path, o.mac_pos, &mut buf[..m])?;
                        zip_aes::ctr_apply(&o.keys, o.mac_pos, &mut buf[..m]);
                        if let Some(mac) = o.mac.as_mut() {
                            mac.update(&buf[..m]);
                        }
                        o.mac_pos += m as u64;
                        progress();
                    }
                    let t = o.mac.take().ok_or(ExportError::Store)?.finish();
                    o.tag = Some(t);
                    t
                }
            };
            let tail = zip_aes::trailer(&e.name, e.size, dos, &tag);
            let from = (pos - l.tag_start()) as usize;
            let m = (n - done).min(tail.len() - from);
            out[done..done + m].copy_from_slice(&tail[from..from + m]);
            done += m;
        }
    }
    Ok(n)
}

/// A resumable read of one `DataPhase::Object` (plan 3 Task 4 ruling): the
/// gadget serves one chunk per poll, so a multi-GB copy never blocks the
/// cooperative main loop.  Holds no lock between calls.
pub struct ObjectCursor {
    handle: u32,
    /// Session generation that wrote this transfer's audit row.
    gen: u64,
    offset: u64,
    len: u64,
    done: u64,
}

impl ObjectCursor {
    /// Bytes still to serve (0 = complete).
    #[must_use]
    pub fn remaining(&self) -> u64 {
        self.len - self.done
    }
}

/// Task 5 QEMU fault hook: remove one prepared CMS object without refreshing
/// the handle table. The following direct open/stream must take the same
/// known-handle teardown as a board read, never a host-facing invalid-handle
/// fallback. Compiled only for fault-injection test images.
#[cfg(all(feature = "fault-injection", feature = "cert-bundle"))]
pub fn fault_drop_cert_object(handle: u32) -> usize {
    with(|s| {
        let Some(live) = s.session.as_mut() else {
            return 0;
        };
        let before = live.cert_objs.len();
        live.cert_objs.retain(|object| object.handle != handle);
        before - live.cert_objs.len()
    })
}

/// Start serving `len` bytes of object `handle` from `offset`.  Writes the
/// `object_read` audit row (once per object per session) BEFORE any byte
/// can be read — plan 2's "audit before first byte" rule; an error here
/// means nothing was served.
pub fn open_object(handle: u32, offset: u64, len: u64) -> Result<ObjectCursor, ExportError> {
    let gen = begin_transfer(handle, offset, len)?;
    Ok(ObjectCursor {
        handle,
        gen,
        offset,
        len,
        done: 0,
    })
}

/// The next bytes of `c` into `buf` (at most `c.remaining()`).  Takes the
/// service lock for this one chunk and releases it before returning.
/// `Ok(0)` = complete (or the object ended early).  `NoSession` once the
/// session that opened the cursor has ended, even if another has started
/// (the transport then stalls the endpoints).
pub fn read_next(c: &mut ObjectCursor, buf: &mut [u8]) -> Result<usize, ExportError> {
    let want = buf
        .len()
        .min(usize::try_from(c.remaining()).unwrap_or(usize::MAX));
    if want == 0 {
        return Ok(0);
    }
    let n = read_object(c.handle, c.gen, c.offset + c.done, &mut buf[..want])?;
    c.done += n as u64;
    Ok(n)
}

/// Serve a `DataPhase::Object`: audit row first, then `len` bytes from
/// `offset` in chunks to `sink` (false = the transport gave up, e.g. the
/// cable was pulled).  A blocking convenience over `open_object` /
/// `read_next`; the gadget transport uses the cursor directly.
pub fn stream_object(
    handle: u32,
    offset: u64,
    len: u64,
    sink: &mut dyn FnMut(&[u8]) -> bool,
) -> Result<u64, ExportError> {
    let mut c = open_object(handle, offset, len)?;
    let mut buf = vec![0u8; STREAM_CHUNK];
    let mut done = 0u64;
    loop {
        let n = read_next(&mut c, &mut buf)?;
        if n == 0 || !sink(&buf[..n]) {
            break;
        }
        done += n as u64;
        progress();
    }
    Ok(done)
}

fn command(code: u16, tid: u32, params: &[u32]) -> Vec<u8> {
    let mut v = Vec::with_capacity(12 + 4 * params.len());
    v.extend_from_slice(&((12 + 4 * params.len()) as u32).to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&code.to_le_bytes());
    v.extend_from_slice(&tid.to_le_bytes());
    for p in params {
        v.extend_from_slice(&p.to_le_bytes());
    }
    v
}

/// Max packet size the loopback plays (High-Speed bulk) and its IN buffer
/// (a multiple of it, as `usb_mtp_transport::next_in` requires).
const LOOP_MPS: usize = 512;
const LOOP_IN_CHUNK: usize = 16 * 1024;

/// One transaction as a PC sees it through the packet layer.
struct Xfer {
    /// Response code (0 = no response container arrived).
    rc: u16,
    /// Data container payload: at most `cap` bytes kept, all hashed, length.
    data: Option<(Vec<u8>, [u8; 32], u64)>,
    /// Framing held (MTP 1.1 Appendix D): no short chunk mid-transfer,
    /// length fields match the bytes, code/tid echoed, a response came.
    framed: bool,
}

/// One IN transfer: its first 12 bytes, the payload after them (kept up
/// to `cap`, hashed), the total length.  None = the transport ran dry or
/// stalled mid-transfer.
fn in_transfer(buf: &mut [u8], cap: usize) -> Option<([u8; 12], Vec<u8>, [u8; 32], u64, bool)> {
    let mut head = [0u8; 12];
    let mut kept = Vec::new();
    let mut h = Sha256::new();
    let mut total = 0u64;
    let mut aligned = true;
    loop {
        let (n, end) = crate::kernel::usb_mtp_transport::next_in(buf)?;
        if !end && n % LOOP_MPS != 0 {
            aligned = false;
        }
        let mut chunk = &buf[..n];
        if total < 12 {
            let m = chunk.len().min(12 - total as usize);
            head[total as usize..total as usize + m].copy_from_slice(&chunk[..m]);
            chunk = &chunk[m..];
            total += m as u64;
        }
        h.update(chunk);
        let keep = chunk.len().min(cap - kept.len());
        kept.extend_from_slice(&chunk[..keep]);
        total += chunk.len() as u64;
        if end {
            return Some((head, kept, h.finalize().into(), total, aligned));
        }
    }
}

fn transact(code: u16, tid: u32, params: &[u32], cap: usize, buf: &mut [u8]) -> Xfer {
    use crate::kernel::usb_mtp_transport as tp;
    let cmd = command(code, tid, params);
    for pkt in cmd.chunks(LOOP_MPS) {
        tp::on_bulk_out(pkt, LOOP_MPS);
    }
    if crate::kernel::mtp_bulk::needs_zlp(cmd.len() as u64, LOOP_MPS) {
        tp::on_bulk_out(&[], LOOP_MPS);
    }
    let mut x = Xfer {
        rc: 0,
        data: None,
        framed: true,
    };
    // A data container (at most one), then the response.
    for _ in 0..2 {
        let Some((head, kept, sha, total, aligned)) = in_transfer(buf, cap) else {
            x.framed = false;
            return x;
        };
        let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
        let kind = u16::from_le_bytes([head[4], head[5]]);
        let c = u16::from_le_bytes([head[6], head[7]]);
        let t = u32::from_le_bytes([head[8], head[9], head[10], head[11]]);
        let len_ok = u64::from(len) == total || (len == u32::MAX && total > u64::from(u32::MAX));
        x.framed &= aligned && len_ok && t == tid;
        match kind {
            2 => {
                x.framed &= c == code && x.data.is_none();
                x.data = Some((kept, sha, total.saturating_sub(12)));
            }
            3 => {
                x.rc = c;
                return x;
            }
            _ => {
                x.framed = false;
                return x;
            }
        }
    }
    x.framed = false;
    x
}

fn mtp_string(b: &[u8], o: usize) -> String {
    let Some(&count) = b.get(o) else {
        return String::new();
    };
    let units: Vec<u16> = (0..usize::from(count).saturating_sub(1))
        .filter_map(|i| {
            let at = o + 1 + 2 * i;
            b.get(at..at + 2).map(|x| u16::from_le_bytes([x[0], x[1]]))
        })
        .collect();
    String::from_utf16_lossy(&units)
}

/// Full-Speed bulk MPS: `selftest hold` reads in 64-byte chunks so even a
/// small test object spans several `next_in` calls.
const HOLD_CHUNK: usize = 64;

/// `usb share selftest hold` (review fix 2026-11-16, cursor bound to its
/// session): open a session, start `GetObject(1)` through the packet layer
/// and take ONE chunk, leaving the transfer pending in the transport — a PC
/// mid-copy.  `selftest resume` continues it after the operator ended the
/// session and signed in someone else.
pub fn loopback_hold(uart: &mut Uart) {
    use crate::kernel::usb_mtp_transport as tp;
    tp::reset();
    let mut buf = vec![0u8; LOOP_IN_CHUNK];
    let open = transact(mtp_proto::OP_OPEN_SESSION, 1, &[1], 0, &mut buf);
    let cmd = command(mtp_proto::OP_GET_OBJECT, 2, &[1]);
    tp::on_bulk_out(&cmd, LOOP_MPS);
    let mut chunk = [0u8; HOLD_CHUNK];
    match tp::next_in(&mut chunk) {
        Some((n, false)) if open.rc == mtp_proto::RC_OK => {
            uart.write_line(&format!("mtp-selftest: hold h=1 first chunk {n} bytes"));
        }
        _ => uart.write_line("mtp-selftest: hold FAILED"),
    }
}

/// `usb share selftest resume`: drain the held transfer.  The session that
/// opened it is gone, so the cursor must refuse (`NoSession`): the
/// transport stalls, no further byte is produced, and the new session's
/// tally stays 0 (no byte left without that session's `object_read` row).
pub fn loopback_resume(uart: &mut Uart) {
    use crate::kernel::usb_mtp_transport as tp;
    let mut chunk = [0u8; HOLD_CHUNK];
    let mut got = 0usize;
    for _ in 0..64 {
        match tp::next_in(&mut chunk) {
            Some((n, _)) => got += n,
            None => break,
        }
    }
    let stalled = tp::stall_requested();
    let tally = status().bytes;
    uart.write_line(&if stalled && got == 0 && tally == 0 {
        String::from("mtp-selftest: cursor bound ok")
    } else {
        format!("mtp-selftest: cursor bound FAILED got={got} stall={stalled} tally={tally}")
    });
    tp::reset();
}

/// `usb share selftest`: play the PC through the same packet layer and
/// responder the DWC3 gadget drives (plan 3 Task 4: every command goes in
/// as 512-byte bulk-OUT packets via `usb_mtp_transport::on_bulk_out`, every
/// reply is reassembled from `next_in`, queued events are drained from
/// `next_event`).  Starts and ends with a transport reset, like a plug.
/// Prints only what a PC would see; plain-mode bytes never reach the
/// console (they would land in /var/log/console.log), only the ciphertext
/// of small encrypted objects is dumped, for the QEMU scenario to decrypt
/// with pyzipper.
pub fn loopback(uart: &mut Uart) {
    use crate::kernel::usb_mtp_transport as tp;
    use mtp_proto::*;
    tp::reset();
    while let Some(ev) = tp::next_event() {
        let ok = ev.len() == 16
            && ev[4..6] == 4u16.to_le_bytes()
            && ev[8..12] == [0; 4]
            && ev[12..16] == STORAGE_ID.to_le_bytes();
        let name = match u16::from_le_bytes([ev[6], ev[7]]) {
            EV_STORE_ADDED if ok => "StoreAdded",
            EV_STORE_REMOVED if ok => "StoreRemoved",
            _ => "MALFORMED",
        };
        uart.write_line(&format!("mtp-selftest: event {name}"));
    }
    let mut buf = vec![0u8; LOOP_IN_CHUNK];
    let mut tid = 0u32;
    let mut framed = true;
    let mut call = |code: u16, params: &[u32], cap: usize| {
        tid += 1;
        let x = transact(code, tid, params, cap, &mut buf);
        framed &= x.framed;
        x
    };
    let bytes_u32 = |x: &Xfer, at: usize| {
        x.data
            .as_ref()
            .and_then(|(b, _, _)| b.get(at..at + 4))
            .map_or(0, |c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
    };
    let _ = call(OP_OPEN_SESSION, &[1], 0);
    let di = call(OP_GET_DEVICE_INFO, &[], 0);
    uart.write_line(if di.rc == RC_OK && di.data.is_some() {
        "mtp-selftest: device-info ok"
    } else {
        "mtp-selftest: device-info FAILED"
    });
    let ids = call(OP_GET_STORAGE_IDS, &[], 64);
    let storages = bytes_u32(&ids, 0);
    uart.write_line(&format!("mtp-selftest: storages={storages}"));
    #[cfg(not(feature = "soc-rk3588"))]
    let encrypted = mode() == ExportMode::Encrypted;
    if storages > 0 {
        let hs = call(OP_GET_OBJECT_HANDLES, &[STORAGE_ID, 0, 0], 4 * 1024);
        let handles: Vec<u32> = match &hs.data {
            Some((b, _, _)) if b.len() >= 4 => b[4..]
                .chunks_exact(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect(),
            _ => Vec::new(),
        };
        let mut partial_ok = true;
        for h in &handles {
            let info = call(OP_GET_OBJECT_INFO, &[*h], 4 * 1024);
            let name = match &info.data {
                Some((b, _, _)) => mtp_string(b, 52),
                None => String::new(),
            };
            let g = call(OP_GET_OBJECT, &[*h], 4096);
            let (Some((whole, sha, size)), RC_OK) = (g.data, g.rc) else {
                uart.write_line(&format!("mtp-selftest: object h={h} read FAILED"));
                partial_ok = false;
                continue;
            };
            // HIPAA gating (Task 8, 2026-11-21, controller ruling): the console
            // is teed to the persisted /var/log/console.log, and the object
            // name is operator-chosen (an MRN or a patient name), the sha256
            // is a content hash and the encrypted-mode hex dump is AE-2
            // ciphertext with its salt and password verifier (an offline
            // guess oracle).  These lines are compiled ONLY for QEMU builds,
            // where `make test-usb-mtp` checks them; a board image prints the
            // object count and the ok/FAIL lines.
            #[cfg(not(feature = "soc-rk3588"))]
            {
                uart.write_line(&format!(
                    "mtp-selftest: object h={h} name={name} size={size} sha256={}",
                    hex(&sha)
                ));
                if encrypted && size <= 4096 {
                    uart.write_line(&format!("mtp-selftest: hex h={h} {}", hex(&whole)));
                }
            }
            #[cfg(feature = "soc-rk3588")]
            let _ = (&name, &whole);
            // Partial reads in 97-byte steps must reassemble the whole.
            if size <= 1 << 20 {
                let mut hp = Sha256::new();
                let mut off = 0u64;
                while off < size {
                    let p = call(OP_GET_PARTIAL_OBJECT, &[*h, off as u32, 97], 97);
                    let Some((part, _, n)) = p.data else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    hp.update(&part);
                    off += n;
                }
                let got: [u8; 32] = hp.finalize().into();
                if off != size || got != sha {
                    partial_ok = false;
                }
            }
        }
        uart.write_line(&format!("mtp-selftest: handles={}", handles.len()));
        if !handles.is_empty() {
            uart.write_line(if partial_ok {
                "mtp-selftest: partial ok"
            } else {
                "mtp-selftest: partial MISMATCH"
            });
        }
    }
    let refused = WRITE_OPS
        .iter()
        .filter(|&&op| call(op, &[1, 0, 0], 0).rc == RC_OPERATION_NOT_SUPPORTED)
        .count();
    uart.write_line(&format!(
        "mtp-selftest: write-refused {refused}/{}",
        WRITE_OPS.len()
    ));
    let _ = call(OP_CLOSE_SESSION, &[], 0);
    drop(call);
    tp::reset();
    uart.write_line(if framed {
        "mtp-selftest: packet layer ok"
    } else {
        "mtp-selftest: packet layer FAILED"
    });
    uart.write_line("mtp-selftest: done");
}

// ── mass-storage loopback (2026-11-21, plan Task 6 / Task 7) ───────────────

/// IN buffer of the mass-storage loopback: 8 sectors, so a READ spans
/// several `next_in` calls (the gadget's is 64 KiB).
const MSC_LOOP_IN: usize = 4096;

/// What a Bulk-Only host saw for one command.
struct MscX {
    /// Data phase bytes (at most `cap` kept).
    data: Vec<u8>,
    /// The CSW (`None` = none arrived: framing failure).
    status: Option<u8>,
    residue: u32,
    /// Framing held: CSW signature and tag echoed, residue = expected -
    /// sent, no chunk after a stall without a ClearFeature.
    framed: bool,
}

/// Play one Bulk-Only command through `usb_msc_transport` exactly as the
/// gadget would carry it: the CBW as one bulk-OUT packet, IN chunks until
/// the end of the data transfer, ClearFeature(HALT) on whatever stalled
/// (BOT §5.3.3 / §6.7), then the CSW; a phase error runs reset recovery
/// (§5.3.4: Bulk-Only reset + both ClearFeatures).
fn msc_cmd(tag: u32, cb: &[u8], data_len: u32, dir_in: bool, cap: usize, buf: &mut [u8]) -> MscX {
    msc_send_cbw(tag, cb, data_len, dir_in);
    let mut x = MscX {
        data: Vec::new(),
        status: None,
        residue: 0,
        framed: true,
    };
    let sent = if dir_in && data_len > 0 {
        msc_data_in(cap, buf, &mut x)
    } else {
        0
    };
    msc_csw(tag, data_len, sent, buf, &mut x);
    x
}

/// The CBW of one command, as one bulk-OUT packet.
fn msc_send_cbw(tag: u32, cb: &[u8], data_len: u32, dir_in: bool) {
    use crate::kernel::msc_scsi as scsi;
    use crate::kernel::usb_msc_transport as tp;
    let mut cbw = [0u8; scsi::CBW_LEN];
    cbw[0..4].copy_from_slice(b"USBC");
    cbw[4..8].copy_from_slice(&tag.to_le_bytes());
    cbw[8..12].copy_from_slice(&data_len.to_le_bytes());
    cbw[12] = if dir_in { 0x80 } else { 0 };
    cbw[14] = cb.len() as u8;
    cbw[15..15 + cb.len()].copy_from_slice(cb);
    tp::on_bulk_out(&cbw, LOOP_MPS);
}

/// The data-in phase: IN chunks until the end of the transfer or a stall
/// (`None` from `next_in`); keeps at most `cap` bytes, returns bytes sent.
fn msc_data_in(cap: usize, buf: &mut [u8], x: &mut MscX) -> u64 {
    use crate::kernel::usb_msc_transport as tp;
    let mut sent = 0u64;
    loop {
        let Some((n, end)) = tp::next_in(buf) else {
            break;
        };
        let keep = n.min(cap.saturating_sub(x.data.len()));
        x.data.extend_from_slice(&buf[..keep]);
        sent += n as u64;
        if end {
            break;
        }
        progress();
    }
    sent
}

/// The CSW of a command whose data phase moved `sent` bytes.
fn msc_csw(tag: u32, data_len: u32, sent: u64, buf: &mut [u8], x: &mut MscX) {
    use crate::kernel::msc_scsi as scsi;
    use crate::kernel::usb_msc_transport as tp;
    // The CSW read.  A halted endpoint is cleared first, as the host's BOT
    // driver does (§5.3.3: a STALL on the data or CSW stage, then
    // ClearFeature(HALT) and the CSW read again); the transport asks for
    // the bulk-in halt after a short data phase at the next `next_in`, so
    // a first read may come back empty with the halt newly requested.
    let mut csw = [0u8; scsi::CSW_LEN];
    let mut got = 0usize;
    for _ in 0..3 {
        let (so, si) = tp::stalls();
        if so {
            tp::clear_stall_ep(false);
        }
        if si {
            tp::clear_stall_ep(true);
        }
        match tp::next_in(buf) {
            Some((n, end)) => {
                let m = n.min(scsi::CSW_LEN - got);
                csw[got..got + m].copy_from_slice(&buf[..m]);
                got += n;
                if end || got >= scsi::CSW_LEN {
                    break;
                }
            }
            None if tp::stall_requested() => {}
            None => break,
        }
    }
    if got != scsi::CSW_LEN || &csw[0..4] != b"USBS" || csw[4..8] != tag.to_le_bytes() {
        x.framed = false;
        return;
    }
    x.residue = u32::from_le_bytes([csw[8], csw[9], csw[10], csw[11]]);
    x.status = Some(csw[12]);
    if x.status != Some(scsi::CSW_PHASE_ERROR)
        && Some(u64::from(x.residue)) != u64::from(data_len).checked_sub(sent)
    {
        x.framed = false;
    }
    if x.status == Some(scsi::CSW_PHASE_ERROR) {
        tp::mass_storage_reset();
        tp::clear_stall_ep(false);
        tp::clear_stall_ep(true);
    }
}

fn msc_sense_label(key: u8, asc: u8, ascq: u8) -> String {
    use crate::kernel::msc_scsi::Sense;
    let s = Sense { key, asc, ascq };
    String::from(match s {
        Sense::MEDIUM_ABSENT => "medium-absent",
        Sense::BECOMING_READY => "becoming-ready",
        Sense::MEDIUM_CHANGED => "medium-changed",
        Sense::WRITE_PROTECTED => "write-protected",
        Sense::NO_SENSE => "no-sense",
        _ => return format!("sense-{key:02x}/{asc:02x}/{ascq:02x}"),
    })
}

/// One command as the loopback host issues it: (CDB, dCBWDataTransferLength,
/// direction in, bytes of the data phase to keep).
type MscCmd<'a> = dyn FnMut(&[u8], u32, bool, usize) -> MscX + 'a;

/// REQUEST SENSE, as a label.
fn msc_sense(cmd: &mut MscCmd) -> String {
    use crate::kernel::msc_scsi::CSW_PASS;
    let r = cmd(&[0x03, 0, 0, 0, 18, 0], 18, true, 18);
    match r.data.get(2..14) {
        Some(d) if r.status == Some(CSW_PASS) => msc_sense_label(d[0] & 0x0F, d[10], d[11]),
        _ => String::from("request-sense-failed"),
    }
}

/// TEST UNIT READY until ready (printing every state change); a medium
/// absent twice in a row is really absent (a re-presentation shows it
/// absent for one command only).  Drives the AE-2 preparation itself
/// between BECOMING READY polls, as the main loop's `tick` would.
fn msc_wait_ready(uart: &mut Uart, cmd: &mut MscCmd) -> bool {
    use crate::kernel::msc_scsi::{CSW_FAIL, CSW_PASS};
    let mut last = String::new();
    let mut absent = 0;
    for _ in 0..4096 {
        let t = cmd(&[0x00; 6], 0, false, 0);
        let state = match t.status {
            Some(CSW_PASS) => String::from("ready"),
            Some(CSW_FAIL) => msc_sense(cmd),
            _ => String::from("bot-failed"),
        };
        if state != last {
            uart.write_line(&format!("msc-selftest: tur {state}"));
        }
        match state.as_str() {
            "ready" => return true,
            "medium-absent" => {
                absent += 1;
                if absent >= 2 {
                    return false;
                }
            }
            "becoming-ready" => {
                absent = 0;
                with(|s| prepare_slice(s, PREPARE_SLICE));
            }
            "medium-changed" => absent = 0,
            _ => return false,
        }
        last = state;
    }
    false
}

/// READ(10) of `count` sectors from `lba` (128 per command, as a host's
/// max transfer would split it); `None` unless every command passed whole.
fn msc_read10(cmd: &mut MscCmd, lba: u64, count: u64) -> Option<Vec<u8>> {
    use crate::kernel::msc_scsi::CSW_PASS;
    let mut out = Vec::new();
    let mut done = 0u64;
    while done < count {
        let n = (count - done).min(128) as u32;
        let l = u32::try_from(lba + done).ok()?;
        let cb = [
            0x28,
            0,
            (l >> 24) as u8,
            (l >> 16) as u8,
            (l >> 8) as u8,
            l as u8,
            0,
            (n >> 8) as u8,
            n as u8,
            0,
        ];
        let want = n as usize * 512;
        let r = cmd(&cb, n * 512, true, want);
        if r.status != Some(CSW_PASS) || r.residue != 0 || r.data.len() != want {
            return None;
        }
        out.extend_from_slice(&r.data);
        done += u64::from(n);
    }
    Some(out)
}

/// What a PC's exFAT driver needs from the boot sector (exFAT spec §3.1).
struct ExGeo {
    fat_lba: u64,
    heap_lba: u64,
    spc_shift: u32,
    clusters: u32,
}

/// One file or directory entry set (exFAT spec §7.4 / §7.6 / §7.7).
struct ExEnt {
    name: String,
    dir: bool,
    first: u32,
    len: u64,
    nofat: bool,
}

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// The bytes of a cluster run: contiguous (`NoFatChain`, `len` bytes) or
/// FAT-chained (whole clusters, capped), as a PC's driver follows it.
fn msc_chain(cmd: &mut MscCmd, g: &ExGeo, first: u32, len: u64, nofat: bool) -> Option<Vec<u8>> {
    // The loopback reads only directories and small test files; a length
    // from a corrupt entry must not size one huge READ (2026-11-22).
    const MSC_CHAIN_MAX: u64 = 16 << 20;
    if len > MSC_CHAIN_MAX {
        return None;
    }
    if len == 0 && nofat {
        return Some(Vec::new());
    }
    let spc = 1u64 << g.spc_shift;
    let in_heap = |c: u32, n: u64| c >= 2 && u64::from(c - 2) + n <= u64::from(g.clusters);
    let lba = |c: u32| g.heap_lba + (u64::from(c - 2) << g.spc_shift);
    if nofat {
        let n = len.div_ceil(spc * 512);
        if !in_heap(first, n) {
            return None;
        }
        let mut v = msc_read10(cmd, lba(first), n * spc)?;
        v.truncate(len as usize);
        return Some(v);
    }
    let mut v = Vec::new();
    let mut c = first;
    for _ in 0..256 {
        if !in_heap(c, 1) {
            return None;
        }
        v.extend_from_slice(&msc_read10(cmd, lba(c), spc)?);
        let at = u64::from(c) * 4;
        let fat = msc_read10(cmd, g.fat_lba + at / 512, 1)?;
        c = le32(&fat, (at % 512) as usize);
        if c == 0xFFFF_FFFF {
            if len > 0 {
                v.truncate(len as usize);
            }
            return Some(v);
        }
    }
    None
}

/// The file / directory entry sets of a directory's bytes; `None` on a
/// malformed set (the generic entries — bitmap, up-case, label — skipped).
fn msc_parse_dir(raw: &[u8]) -> Option<Vec<ExEnt>> {
    let mut v = Vec::new();
    let mut i = 0;
    while i + 32 <= raw.len() && raw[i] != 0 {
        if raw[i] != 0x85 {
            i += 32;
            continue;
        }
        let n = usize::from(raw[i + 1]);
        let set = raw.get(i..i + 32 * (n + 1)).filter(|_| n >= 2)?;
        let st = &set[32..64];
        if st[0] != 0xC0 {
            return None;
        }
        let mut units = Vec::new();
        for k in 0..n - 1 {
            let e = &set[64 + 32 * k..96 + 32 * k];
            if e[0] != 0xC1 {
                return None;
            }
            units.extend((0..15).map(|j| u16::from_le_bytes([e[2 + 2 * j], e[3 + 2 * j]])));
        }
        units.truncate(usize::from(st[3]));
        v.push(ExEnt {
            name: String::from_utf16(&units).ok()?,
            dir: u16::from_le_bytes([set[4], set[5]]) & 0x10 != 0,
            first: le32(st, 20),
            len: u64::from_le_bytes(st[24..32].try_into().ok()?),
            nofat: st[1] & 0x02 != 0,
        });
        i += 32 * (n + 1);
    }
    Some(v)
}

/// Read the volume as a PC mounts it (Task 7): the boot region, the root
/// directory (FAT chain followed), then every directory below it, reading
/// NoFatChain runs contiguously.  Returns false on anything a driver would
/// reject; prints `walk files=<n> folders=<n> bytes=<n> depth=<n>`.
///
/// HIPAA gating (fix round 1, 2026-11-21): the console is teed to the
/// persisted /var/log/console.log, and recording names are operator-chosen
/// (an MRN or a patient name; under `home` also /var/medical and /sandbox
/// paths), while a small AE-2 zip carries the salt and password verifier (an
/// offline guess oracle).  So every name- or byte-bearing line —
/// `boot-sector <i> <hex>`, `root-hex`, `folder <path>`, `entry <path>`,
/// `hex <path>` — is compiled ONLY for QEMU builds
/// (`not(feature = "soc-rk3588")`, where `make test-usb-msc` checks the
/// names and decrypts the ciphertext).  A board image prints counts and the
/// check lines only, and never reads file data here.
fn msc_walk(uart: &mut Uart, cmd: &mut MscCmd, encrypted: bool) -> bool {
    #[cfg(feature = "soc-rk3588")]
    let _ = encrypted;
    let Some(boot) = msc_read10(cmd, 0, 24) else {
        return false;
    };
    #[cfg(not(feature = "soc-rk3588"))]
    for (i, sec) in boot.chunks_exact(512).enumerate() {
        uart.write_line(&format!("msc-selftest: boot-sector {i} {}", hex(sec)));
    }
    if &boot[3..11] != b"EXFAT   " || boot[108] != 9 || boot[109] > 25 {
        return false;
    }
    let g = ExGeo {
        fat_lba: u64::from(le32(&boot, 80)),
        heap_lba: u64::from(le32(&boot, 88)),
        spc_shift: u32::from(boot[109]),
        clusters: le32(&boot, 92),
    };
    uart.write_line(&format!("msc-selftest: serial {:08x}", le32(&boot, 100)));
    let Some(root) = msc_chain(cmd, &g, le32(&boot, 96), 0, false) else {
        return false;
    };
    #[cfg(not(feature = "soc-rk3588"))]
    uart.write_line(&format!("msc-selftest: root-hex {}", hex(&root)));
    let Some(top) = msc_parse_dir(&root) else {
        return false;
    };
    let mut stack: Vec<(String, usize, ExEnt)> = top
        .into_iter()
        .rev()
        .map(|e| (String::new(), 1, e))
        .collect();
    let (mut files, mut folders, mut bytes, mut depth) = (0u32, 0u32, 0u64, 0usize);
    while let Some((parent, level, e)) = stack.pop() {
        if files + folders >= 512 {
            return false;
        }
        depth = depth.max(level);
        let path = if parent.is_empty() {
            e.name.clone()
        } else {
            format!("{parent}/{}", e.name)
        };
        if e.dir {
            folders += 1;
            #[cfg(not(feature = "soc-rk3588"))]
            uart.write_line(&format!("msc-selftest: folder {path}"));
            if level >= 8 {
                return false;
            }
            let Some(raw) = msc_chain(cmd, &g, e.first, e.len, e.nofat) else {
                return false;
            };
            let Some(kids) = msc_parse_dir(&raw) else {
                return false;
            };
            stack.extend(kids.into_iter().rev().map(|k| (path.clone(), level + 1, k)));
            continue;
        }
        files += 1;
        bytes += e.len;
        #[cfg(not(feature = "soc-rk3588"))]
        {
            uart.write_line(&format!("msc-selftest: entry {path} size={}", e.len));
            if encrypted && e.len <= 4096 {
                let Some(data) = msc_chain(cmd, &g, e.first, e.len, e.nofat) else {
                    return false;
                };
                uart.write_line(&format!("msc-selftest: hex {path} {}", hex(&data)));
            }
        }
    }
    uart.write_line(&format!(
        "msc-selftest: walk files={files} folders={folders} bytes={bytes} depth={depth}"
    ));
    true
}

/// `usb share selftest msc`: play a Bulk-Only host through
/// `usb_msc_transport` (the calls the DWC3 gadget makes, starting with a
/// transport reset like a plug) and print what it saw.  TEST UNIT READY
/// until the medium is ready (`msc_wait_ready`), then INQUIRY, READ
/// CAPACITY, MODE SENSE, a refused WRITE(10) and the volume read the way a
/// PC mounts it (`msc_walk`); `read_all` then READs every sector of the
/// volume (each file's `object_read` row is the evidence).  Prints no
/// plain file byte.
///
/// Run with no session, it also attaches as the host of the next session
/// (`loop_hold`): `tick` then leaves that session's preparation to this
/// loopback, so BECOMING READY is observed deterministically.
pub fn loopback_msc(uart: &mut Uart, read_all: bool) {
    use crate::kernel::msc_scsi::{CSW_FAIL, CSW_PASS};
    use crate::kernel::usb_msc_transport as tp;
    // Fix round 2: attach only when no gadget runs (the CLI also refuses
    // this selftest then); a real PC must never wait on the loopback.
    with(|s| s.loop_hold = s.session.is_none() && !gadget_running());
    tp::reset();
    let mut buf = vec![0u8; MSC_LOOP_IN];
    let mut tag = 0x4E58_0000u32;
    let mut framed = true;
    let mut cmd = |cb: &[u8], data_len: u32, dir_in: bool, cap: usize| {
        tag = tag.wrapping_add(1);
        let x = msc_cmd(tag, cb, data_len, dir_in, cap, &mut buf);
        framed &= x.framed;
        x
    };
    if msc_wait_ready(uart, &mut cmd) {
        let inq = cmd(&[0x12, 0, 0, 0, 36, 0], 36, true, 36);
        let vendor = inq
            .data
            .get(8..16)
            .and_then(|v| core::str::from_utf8(v).ok())
            .unwrap_or("")
            .trim_end();
        uart.write_line(&format!("msc-selftest: inquiry vendor={vendor}"));
        let cap = cmd(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], 8, true, 8);
        match cap.data.get(0..8) {
            Some(d) if cap.status == Some(CSW_PASS) => {
                let last_lba = u32::from_be_bytes([d[0], d[1], d[2], d[3]]);
                let block = u32::from_be_bytes([d[4], d[5], d[6], d[7]]);
                uart.write_line(&format!(
                    "msc-selftest: capacity sectors={} block={block}",
                    u64::from(last_lba) + 1
                ));
            }
            _ => uart.write_line("msc-selftest: capacity FAILED"),
        }
        // Allocation 192 > the 24-byte reply (header + caching page,
        // 2026-11-22): the short data phase ends in a bulk-in stall and
        // residue 168 (BOT §6.7 case 5).
        let ms = cmd(&[0x1A, 0, 0x3F, 0, 192, 0], 192, true, 192);
        match ms.data.get(2) {
            Some(&b) if ms.status == Some(CSW_PASS) && ms.residue == 168 => {
                uart.write_line(&format!("msc-selftest: mode-sense wp={}", b >> 7));
            }
            _ => uart.write_line("msc-selftest: mode-sense FAILED"),
        }
        // WRITE(10) of one sector: refused before any data is taken (the
        // bulk-out stall), DATA PROTECT.
        let w = cmd(&[0x2A, 0, 0, 0, 0, 0, 0, 0, 1, 0], 512, false, 0);
        let s = if w.status == Some(CSW_FAIL) && w.residue == 512 {
            msc_sense(&mut cmd)
        } else {
            String::from("not-refused")
        };
        uart.write_line(&format!("msc-selftest: write10 {s}"));
        let encrypted = matches!(status().mode, ExportMode::Encrypted | ExportMode::Cert);
        let walked = msc_walk(uart, &mut cmd, encrypted);
        uart.write_line(if walked {
            "msc-selftest: tree ok"
        } else {
            "msc-selftest: tree FAILED"
        });
        if read_all {
            let total = cap.data.get(0..4).map_or(0, |d| {
                u64::from(u32::from_be_bytes([d[0], d[1], d[2], d[3]])) + 1
            });
            let mut lba = 0u64;
            let mut ok = total > 0;
            while ok && lba < total {
                let n = (total - lba).min(128) as u32;
                let l = lba as u32;
                let cb = [
                    0x28,
                    0,
                    (l >> 24) as u8,
                    (l >> 16) as u8,
                    (l >> 8) as u8,
                    l as u8,
                    0,
                    (n >> 8) as u8,
                    n as u8,
                    0,
                ];
                let r = cmd(&cb, n * 512, true, 0);
                ok = r.status == Some(CSW_PASS) && r.residue == 0;
                lba += u64::from(n);
            }
            uart.write_line(&format!(
                "msc-selftest: read-all sectors={lba} {}",
                if ok { "ok" } else { "FAILED" }
            ));
        }
    }
    drop(cmd);
    tp::reset();
    uart.write_line(if framed {
        "msc-selftest: bot ok"
    } else {
        "msc-selftest: bot FAILED"
    });
    uart.write_line("msc-selftest: done");
}

/// Task 5 fault-injection loopback: issue START STOP UNIT with LoEj=1,
/// Start=0 through the real Bulk-Only/SCSI path, then prove that the next
/// TEST UNIT READY sequence settles on medium-absent.
#[cfg(feature = "fault-injection")]
pub fn loopback_msc_eject(uart: &mut Uart) {
    use crate::kernel::msc_scsi::CSW_PASS;
    use crate::kernel::usb_msc_transport as tp;

    tp::reset();
    let mut buf = vec![0u8; MSC_LOOP_IN];
    let mut tag = 0x4E58_E000u32;
    let mut framed = true;
    let mut cmd = |cb: &[u8], data_len: u32, dir_in: bool, cap: usize| {
        tag = tag.wrapping_add(1);
        let result = msc_cmd(tag, cb, data_len, dir_in, cap, &mut buf);
        framed &= result.framed;
        result
    };
    if msc_wait_ready(uart, &mut cmd) {
        let reply = cmd(&[0x1B, 0, 0, 0, 2, 0], 0, false, 0);
        let ok = reply.framed && reply.status == Some(CSW_PASS) && status().user.is_none();
        uart.write_line(if ok {
            "msc-selftest: eject ok"
        } else {
            "msc-selftest: eject FAILED"
        });
    }
    let _ = msc_wait_ready(uart, &mut cmd);
    drop(cmd);
    tp::reset();
    uart.write_line(if framed {
        "msc-selftest: bot ok"
    } else {
        "msc-selftest: bot FAILED"
    });
}

/// Tag and shape of the READ `selftest msc hold` leaves pending: 64
/// sectors from LBA 0, so it spans eight 4 KiB `next_in` chunks.
const MSC_HOLD_TAG: u32 = 0x4E58_F00D;
const MSC_HOLD_SECTORS: u32 = 64;

/// `usb share selftest msc hold` (Review Focus 4, Task 7): a PC in the
/// middle of a multi-sector READ.  Waits for the medium, sends the READ(10)
/// CBW and takes ONE data chunk, leaving the rest pending in the transport
/// (the session's end — `usb share stop`, unplug, idle — happens between
/// two chunks, exactly as on the wire).  `selftest msc resume` drains it.
/// Never attaches as the next session's host (`loop_hold`).
pub fn loopback_msc_hold(uart: &mut Uart) {
    use crate::kernel::usb_msc_transport as tp;
    tp::reset();
    let mut buf = vec![0u8; MSC_LOOP_IN];
    let mut tag = 0x4E58_0000u32;
    let mut cmd = |cb: &[u8], data_len: u32, dir_in: bool, cap: usize| {
        tag = tag.wrapping_add(1);
        msc_cmd(tag, cb, data_len, dir_in, cap, &mut buf)
    };
    let ready = msc_wait_ready(uart, &mut cmd);
    drop(cmd);
    if !ready {
        uart.write_line("msc-selftest: hold FAILED (no medium)");
        return;
    }
    let n = MSC_HOLD_SECTORS;
    msc_send_cbw(
        MSC_HOLD_TAG,
        &[0x28, 0, 0, 0, 0, 0, 0, (n >> 8) as u8, n as u8, 0],
        n * 512,
        true,
    );
    match tp::next_in(&mut buf) {
        Some((k, false)) => uart.write_line(&format!("msc-selftest: hold first chunk {k} bytes")),
        _ => uart.write_line("msc-selftest: hold FAILED"),
    }
}

/// `usb share selftest msc resume`: continue the held READ as the host
/// would.  After the session ended, nothing more may be served: no data,
/// the bulk-in stall, CSW status failed with the residue of what was never
/// sent, REQUEST SENSE = MEDIUM NOT PRESENT, and TEST UNIT READY absent.
pub fn loopback_msc_resume(uart: &mut Uart) {
    use crate::kernel::msc_scsi::{CSW_FAIL, CSW_PASS};
    use crate::kernel::usb_msc_transport as tp;
    let mut buf = vec![0u8; MSC_LOOP_IN];
    let mut x = MscX {
        data: Vec::new(),
        status: None,
        residue: 0,
        framed: true,
    };
    let len = MSC_HOLD_SECTORS * 512;
    let got = msc_data_in(0, &mut buf, &mut x);
    msc_csw(
        MSC_HOLD_TAG,
        len,
        MSC_LOOP_IN as u64 + got,
        &mut buf,
        &mut x,
    );
    let mut framed = x.framed;
    let mut tag = 0x4E58_1000u32;
    let mut cmd = |cb: &[u8], data_len: u32, dir_in: bool, cap: usize| {
        tag = tag.wrapping_add(1);
        let r = msc_cmd(tag, cb, data_len, dir_in, cap, &mut buf);
        framed &= r.framed;
        r
    };
    let sense = msc_sense(&mut cmd);
    let csw = x.status.map_or(String::from("none"), |c| format!("{c}"));
    uart.write_line(&format!(
        "msc-selftest: resume got={got} csw={csw} residue={} sense={sense}",
        x.residue
    ));
    let t = cmd(&[0x00; 6], 0, false, 0);
    let state = match t.status {
        Some(CSW_PASS) => String::from("ready"),
        Some(CSW_FAIL) => msc_sense(&mut cmd),
        _ => String::from("bot-failed"),
    };
    uart.write_line(&format!("msc-selftest: tur {state}"));
    drop(cmd);
    tp::reset();
    uart.write_line(if framed {
        "msc-selftest: bot ok"
    } else {
        "msc-selftest: bot FAILED"
    });
    uart.write_line("msc-selftest: done");
}
