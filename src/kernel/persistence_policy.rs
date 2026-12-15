//! What the device may do, and must say, while persistence is OFF (pure
//! leaf, 2026-11-27; efs2-degraded-review I-2 / I-4).
//!
//! Owner decision 2 (2026-11-26) made a failed mount of an existing EFS2
//! volume boot DEGRADED on the in-RAM store instead of formatting it.  The
//! review found that state visible only on the UART: a touchscreen-operated
//! device kept acknowledging recordings, saves and audit rows it would lose
//! at power-off, and ran with the first-boot posture (admin bootstrap open,
//! default autonomy).  This leaf decides, from the persistence state alone:
//!
//! - the ONE short system indicator every GUI chrome shows (wm taskbar,
//!   gui.py window title bars, every NXUI window at the place
//!   `ui_layout::chrome` reserves — the monitoring footer, the title row or a
//!   status band; corrected 2026-11-27, it was not drawn collision-free on
//!   every NXUI document before) and the one-time
//!   non-modal notice at the start of a GUI session — never a full-screen
//!   modal over a monitor;
//! - for each operation that promises persistence, REFUSE or WARN.  The rule:
//!   REFUSE where a user would otherwise believe clinical data was kept —
//!   recordings, captures, exports, application saves under `/rec/`, `/var/`
//!   and `/videos/` (patient files, form records, logs); WARN (allowed, the
//!   indicator is up) for scratch places (`/sandbox/`, `/tmp/`, the generated
//!   script, the app store) where nothing clinical is promised;
//! - fail closed: what a VIRGIN device offers (the first-user/admin
//!   bootstrap) stays closed, autonomy is forced to the most restrictive
//!   mode, state-mutating agent tools and USB export / sharing are refused.
//!
//! No I/O, no names: the texts are fixed strings (they reach the persisted
//! console tee and the screen; file names can be PHI).

/// Where the files live this boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistState {
    /// A device volume is mounted: writes persist.
    Persistent,
    /// An existing volume did not mount (or the boot medium failed): the
    /// files live in RAM and are lost at power-off; the volume is untouched.
    Degraded,
    /// The operator formatted the unmounted volume (`format fs CONFIRM`):
    /// writes persist again, but services still hold the RAM session's
    /// state — a reboot is REQUIRED for a consistent system.
    RebootRequired,
    /// No persistent medium by design (QEMU without a disk, the RAM store a
    /// build selects): nothing was promised.
    Volatile,
}

/// An operation that promises (or relies on) persistence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersistOp<'a> {
    /// `rec` create / append, the recording and capture paths.
    Recording,
    /// `rec export`, USB drive / MTP sharing, export staging.
    Export,
    /// An operator / application write to `path` (console, SFTP, Python,
    /// NXUI, Wasm — everything `fs_acl::write_allowed` gates).
    Write(&'a str),
    /// The first-user / admin bootstrap a virgin device offers.
    FirstUserBootstrap,
    /// A state-mutating agent tool execution.
    AgentMutation,
    /// An object a remote sender hands over and is told was KEPT (a DICOM
    /// C-STORE: the modality deletes its copy after a success status).
    /// Degraded final review I-2 (2026-11-27).
    InboundStore,
    /// An OTA delivery (writes the slot image, the A/B state and its replay
    /// floor).  Refused while degraded AND, after the operator's format,
    /// until the reboot: the in-memory OTA state is the degraded session's
    /// (degraded final review item 5, 2026-11-27).
    OtaDelivery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Allowed; the indicator says the result will not survive power-off.
    Warn(&'static str),
    Refuse(&'static str),
}

const NOT_SAVED: &str =
    "refused - storage is OFF (the volume did not mount): this would be lost at power-off";
const NOT_KEPT: &str = "storage is OFF: this is kept in memory only and lost at power-off";
const CLOSED: &str =
    "refused - storage is OFF: first-boot setup stays closed on a device whose volume did not mount";
const REBOOT: &str = "refused - reboot REQUIRED after the volume format";
const SESSION_ONLY: &str = "NOT SAVED - in effect until power-off (storage is OFF)";

/// The refusal text of a clinical write while degraded — what the console
/// prints and the Python `OSError` message carries (degraded final review
/// m-3, 2026-11-27: one text on every surface).
pub const fn refusal_text() -> &'static str {
    NOT_SAVED
}

/// Paths where a saved file means kept data to the user (clinical files,
/// recordings, form records, logs, uploads).
pub fn clinical_path(path: &str) -> bool {
    ["/rec", "/var", "/videos"].iter().any(|p| {
        path.strip_prefix(p)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// REFUSE vs WARN for `op` in `state` (module doc).
pub fn decide(op: PersistOp<'_>, state: PersistState) -> Decision {
    match state {
        PersistState::Persistent | PersistState::Volatile => Decision::Allow,
        PersistState::RebootRequired => match op {
            // A virgin-looking volume must not open the bootstrap before
            // the services re-read it at the next boot; nor may OTA write
            // the degraded session's in-memory A/B state onto the new volume.
            PersistOp::FirstUserBootstrap | PersistOp::OtaDelivery => Decision::Refuse(REBOOT),
            _ => Decision::Allow,
        },
        PersistState::Degraded => match op {
            PersistOp::Recording
            | PersistOp::Export
            | PersistOp::AgentMutation
            | PersistOp::InboundStore
            | PersistOp::OtaDelivery => Decision::Refuse(NOT_SAVED),
            PersistOp::FirstUserBootstrap => Decision::Refuse(CLOSED),
            PersistOp::Write(path) if clinical_path(path) => Decision::Refuse(NOT_SAVED),
            PersistOp::Write(_) => Decision::Warn(NOT_KEPT),
        },
    }
}

/// True when `decide` refuses.
pub fn refused(op: PersistOp<'_>, state: PersistState) -> bool {
    matches!(decide(op, state), Decision::Refuse(_))
}

/// Autonomy must be the most restrictive mode (I-4): the operator's
/// persisted restriction is not readable while degraded.
pub const fn force_most_restrictive_autonomy(state: PersistState) -> bool {
    matches!(state, PersistState::Degraded)
}

/// The autonomy level that may be STORED when `requested` is asked for
/// (levels as `agent_control::AutonomyMode`: 0 Off, 1 Advisory, 2 Staged,
/// 3 Full).  Security review of the degraded fail-closed change
/// (2026-11-27): every writer of the mode goes through this, so no path —
/// console verb, config load, boot default, `set_enabled`, remote/agent —
/// can raise autonomy above Advisory while persistence is OFF.
pub const fn clamp_autonomy_level(requested: u8, state: PersistState) -> u8 {
    if force_most_restrictive_autonomy(state) && requested > 1 {
        1
    } else {
        requested
    }
}

/// The ONE short system indicator (<= 24 bytes so a taskbar chip and a
/// window title bar both fit it at scale 1).
pub fn indicator(state: PersistState) -> Option<&'static str> {
    match state {
        PersistState::Degraded => Some("STORAGE OFF - NOT SAVED"),
        PersistState::RebootRequired => Some("REBOOT REQUIRED"),
        PersistState::Persistent | PersistState::Volatile => None,
    }
}

/// The short form of `indicator` (<= 12 bytes), for chrome too narrow for
/// the full text (degraded final review I-1, 2026-11-27: at 640 px the
/// monitor footer cannot hold the DEMO/SIMULATED tag AND the full text).
pub fn indicator_short(state: PersistState) -> Option<&'static str> {
    match state {
        PersistState::Degraded => Some("NOT SAVED"),
        PersistState::RebootRequired => Some("REBOOT REQ"),
        PersistState::Persistent | PersistState::Volatile => None,
    }
}

/// How a clinical-setting change (alarm limit, units, ECG speed) is
/// reported (degraded final review I-4(a), 2026-11-27).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingSave {
    /// On the volume: "Saved".
    Saved,
    /// Applied for this session only; the text says so.
    SessionOnly(&'static str),
}

/// Decision I-4(a): while degraded a settings change is APPLIED for the
/// session and labelled `NOT SAVED - in effect until power-off`, never
/// refused.  Refusing would leave a clinician unable to tighten an alarm
/// limit for the patient in front of them during the session (itself a
/// hazard: the catalog default may be wider than the patient needs), while
/// the honest label removes the false belief that it survives a power cycle.
pub const fn setting_save(state: PersistState) -> SettingSave {
    match state {
        PersistState::Degraded => SettingSave::SessionOnly(SESSION_ONLY),
        PersistState::Persistent | PersistState::RebootRequired | PersistState::Volatile => {
            SettingSave::Saved
        }
    }
}

/// I-4(b): what the monitor footer says about its host-evaluated alarm
/// limits while degraded — the configured ones are on the unmounted volume,
/// so the screen runs on catalog DEFAULTS, or on limits changed this session
/// that are NOT SAVED.  `None` when the stored configuration is in use.
pub const fn alarm_limits_label(
    state: PersistState,
    session_changed: bool,
) -> Option<&'static str> {
    match state {
        PersistState::Degraded if session_changed => Some("ALARM LIMITS: NOT SAVED"),
        PersistState::Degraded => Some("ALARM LIMITS: DEFAULTS"),
        PersistState::Persistent | PersistState::RebootRequired | PersistState::Volatile => None,
    }
}

/// The one-time non-modal notice when a GUI session starts (<= 64 bytes:
/// a toast / NXUI label).
pub fn session_notice(state: PersistState) -> Option<&'static str> {
    match state {
        PersistState::Degraded => Some("Storage OFF: recordings and saves are refused"),
        PersistState::RebootRequired => Some("Volume formatted: reboot required"),
        PersistState::Persistent | PersistState::Volatile => None,
    }
}

/// Stable code for the Python / NXUI FFI (`_gui.persistence_state()`).
pub const fn code(state: PersistState) -> u8 {
    match state {
        PersistState::Persistent => 0,
        PersistState::Degraded => 1,
        PersistState::RebootRequired => 2,
        PersistState::Volatile => 3,
    }
}
