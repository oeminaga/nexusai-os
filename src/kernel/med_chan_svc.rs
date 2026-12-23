// MED_CHAN_SVC — glue for the Python message channels on the medical
// listeners (2026-12-06).  Policy lives in the pure leaf `med_chan.rs`; this
// module holds the operator switch, the attach state, the audit rows and the
// entry points the MicroPython FFI calls.
//
// ACCESS (SOC 2 CC6.1, HIPAA §164.312(a)(1), UCF AC-014) — `open` checks, in
// this order, and every refusal is one audited row:
//   1. the running script is not agent-origin (an agent never reads or sends
//      clinical messages, whatever the autonomy tier);
//   2. the script holds `Capability::MedStream` ("may use a channel at all");
//   3. the operator enabled THIS listener (`medstream enable <listener>` —
//      Admin sign-in on the local console; default all off; saved in
//      /etc/agentic/medical/medstream.conf);
//   4. the listener is running;
//   5. no other reader is attached (one reader per listener).
// The zero-trust client policy is untouched: a script only ever sees peers
// the listener's own mTLS gate already accepted.
//
// FHIR NOTICES (2026-12-23, `Kind::Fhir`, `fhir.open()`) — not a listener's
// messages but a list of the FHIR resources one HL7 message or 11073 report
// changed: event, type and id, never a value.  It has no switch of its own:
// an app could already read those records with the source listener's switch,
// so that switch decides (`mllp` or `ieee11073`).  The `fhir` switch is a
// different question (may REMOTE clients read) and is neither needed nor
// changed.  Receive-only.
//
// AUDIT (HIPAA §164.312(b)) — `AuditAction::MedStream` rows carry static
// resource names and counts only.  Never payload, never MSH fields.  Rows
// are written from the FFI / console call path, not from the pump: a drop
// burst is recorded on the next FFI call or on close.
//
// CONCURRENCY — the FFI runs on the same cooperative thread as the listener
// pump, never inside a pump call.  `offer` is the only entry reached from
// the pump: `try_lock` only, and a contended lock is "not taken".  No file
// I/O here except `set_enabled` / `boot_restore`, which run from the console
// and from boot.
//
// QEMU-verified (`make test-medstream`); board-unverified.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

use super::audit::{audit_log, AuditAction, AuditResult};
use super::med_chan::{self, ChanErr, ConnId, Msg, Offer, Ring, PEER_LEN};

pub const CONF_PATH: &str = "/etc/agentic/medical/medstream.conf";

// errno values as MicroPython's `OSError` numbers them (Linux).
pub const EPERM: i32 = 1;
pub const EBADF: i32 = 9;
pub const EAGAIN: i32 = 11;
pub const EBUSY: i32 = 16;
pub const ENODEV: i32 = 19;
pub const EINVAL: i32 = 22;
pub const EMSGSIZE: i32 = 90;
pub const ENOTCONN: i32 = 107;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Mllp = 0,
    Ieee11073 = 1,
    Dicom = 2,
    /// Change notices, see FHIR NOTICES above.
    Fhir = 3,
}

impl Kind {
    #[must_use]
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Mllp),
            1 => Some(Self::Ieee11073),
            2 => Some(Self::Dicom),
            3 => Some(Self::Fhir),
            _ => None,
        }
    }

    /// The listeners with a switch of their own.  `Fhir` is not one: the
    /// word `fhir` names the remote-read switch.
    #[must_use]
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "mllp" => Some(Self::Mllp),
            "ieee11073" => Some(Self::Ieee11073),
            "dicom" => Some(Self::Dicom),
            _ => None,
        }
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Mllp => "mllp",
            Self::Ieee11073 => "ieee11073",
            Self::Dicom => "dicom",
            Self::Fhir => "fhir",
        }
    }

    fn idx(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy)]
enum Ev {
    Open,
    Close,
    Refused,
    FirstIn,
    FirstOut,
    Drop,
}

/// Static resource names: `medstream/<listener>/<event>`.
fn resource(k: Kind, e: Ev) -> &'static str {
    match (k, e) {
        (Kind::Mllp, Ev::Open) => "medstream/mllp/open",
        (Kind::Mllp, Ev::Close) => "medstream/mllp/close",
        (Kind::Mllp, Ev::Refused) => "medstream/mllp/refused",
        (Kind::Mllp, Ev::FirstIn) => "medstream/mllp/deliver",
        (Kind::Mllp, Ev::FirstOut) => "medstream/mllp/send",
        (Kind::Mllp, Ev::Drop) => "medstream/mllp/drop",
        (Kind::Ieee11073, Ev::Open) => "medstream/ieee11073/open",
        (Kind::Ieee11073, Ev::Close) => "medstream/ieee11073/close",
        (Kind::Ieee11073, Ev::Refused) => "medstream/ieee11073/refused",
        (Kind::Ieee11073, Ev::FirstIn) => "medstream/ieee11073/deliver",
        (Kind::Ieee11073, Ev::FirstOut) => "medstream/ieee11073/send",
        (Kind::Ieee11073, Ev::Drop) => "medstream/ieee11073/drop",
        (Kind::Dicom, Ev::Open) => "medstream/dicom/open",
        (Kind::Dicom, Ev::Close) => "medstream/dicom/close",
        (Kind::Dicom, Ev::Refused) => "medstream/dicom/refused",
        (Kind::Dicom, Ev::FirstIn) => "medstream/dicom/deliver",
        (Kind::Dicom, Ev::FirstOut) => "medstream/dicom/send",
        (Kind::Dicom, Ev::Drop) => "medstream/dicom/drop",
        (Kind::Fhir, Ev::Open) => "medstream/fhir/open",
        (Kind::Fhir, Ev::Close) => "medstream/fhir/close",
        (Kind::Fhir, Ev::Refused) => "medstream/fhir/refused",
        (Kind::Fhir, Ev::FirstIn) => "medstream/fhir/deliver",
        (Kind::Fhir, Ev::FirstOut) => "medstream/fhir/send",
        (Kind::Fhir, Ev::Drop) => "medstream/fhir/drop",
    }
}

/// Refusal reasons, as the `data_hash` of a `refused` row.
const WHY_AGENT: u32 = 1;
const WHY_CAPABILITY: u32 = 2;
const WHY_DISABLED: u32 = 3;
const WHY_NOT_RUNNING: u32 = 4;
const WHY_BUSY: u32 = 5;

/// Connections already audited for a first delivery / first send.
const SEEN_MAX: usize = 16;

struct Chan {
    enabled: bool,
    attached: bool,
    /// Script identity that opened the channel (security review
    /// 2026-12-06): every later call must come from the same identity.
    owner: u32,
    ring: Ring,
    msgs_in: u32,
    msgs_out: u32,
    seen_in: Vec<u64>,
    seen_out: Vec<u64>,
}

impl Chan {
    const fn new() -> Self {
        Self {
            enabled: false,
            attached: false,
            owner: 0,
            ring: Ring::new(med_chan::RING_MAX_MSGS, med_chan::RING_MAX_BYTES),
            msgs_in: 0,
            msgs_out: 0,
            seen_in: Vec::new(),
            seen_out: Vec::new(),
        }
    }
}

static CHANS: Mutex<[Chan; 4]> = Mutex::new([Chan::new(), Chan::new(), Chan::new(), Chan::new()]);

/// The switch of `k`; notices follow the listeners they come from.
fn switched_on(c: &[Chan; 4], k: Kind) -> bool {
    match k {
        Kind::Fhir => c[Kind::Mllp.idx()].enabled || c[Kind::Ieee11073.idx()].enabled,
        _ => c[k.idx()].enabled,
    }
}

fn row(k: Kind, e: Ev, result: AuditResult, data: u32) {
    audit_log(0, AuditAction::MedStream, resource(k, e), result, data);
}

/// True once per connection (bounded memory; past the bound every further
/// connection counts as already seen — the close row still has the totals).
fn first(seen: &mut Vec<u64>, conn: ConnId) -> bool {
    let v = conn.to_u64();
    if seen.contains(&v) || seen.len() >= SEEN_MAX {
        return false;
    }
    seen.push(v);
    true
}

fn listener_running(k: Kind) -> bool {
    match k {
        #[cfg(feature = "mllp")]
        Kind::Mllp => super::mllpd::is_running(),
        #[cfg(feature = "ieee-11073")]
        Kind::Ieee11073 => super::ieee11073d::is_running(),
        #[cfg(feature = "dicom")]
        Kind::Dicom => super::dicom_scp::is_running(),
        #[cfg(all(feature = "fhir-r4", feature = "mllp"))]
        Kind::Fhir => listener_running(Kind::Mllp) || listener_running(Kind::Ieee11073),
        #[allow(unreachable_patterns)]
        _ => false,
    }
}

fn set_reader(k: Kind, on: bool) {
    #[cfg(feature = "mllp")]
    if k == Kind::Mllp {
        super::mllpd::chan_set_reader(on);
    }
    let _ = (k, on);
}

fn agent_origin() -> bool {
    super::python::script_origin_is_agent()
}

// ── Operator switch ─────────────────────────────────────────────────────────

#[must_use]
pub fn enabled(k: Kind) -> bool {
    switched_on(&CHANS.lock(), k)
}

#[must_use]
pub fn reader_attached(k: Kind) -> bool {
    CHANS.lock()[k.idx()].attached
}

/// Remote reads of kept patient data over FHIR (2026-12-12): the fourth
/// saved switch, OFF until an Admin turns it on at the local console.  The
/// certificate scope says WHICH client may read; this says whether the
/// device hands kept records to any remote client at all (owner decision
/// 2026-12-12, UCF AC-015).  An atomic, not a `CHANS` slot: the HTTPS
/// handler reads it on every request and must never wait on a script's
/// channel lock.
static FHIR_READ: AtomicBool = AtomicBool::new(false);

/// DICOM C-GET: may stored images be sent to a remote client (2026-12-23)?
/// Apart from `FHIR_READ` and off by default, so an update never widens what
/// a site had allowed.
static DICOM_GET: AtomicBool = AtomicBool::new(false);

/// The DICOM worklist leaves out an order whose exam a modality reported
/// completed (2026-12-23, `hl7_store::Store::exam_done`).  Off by default:
/// with it on, a wrong report can hide an open order.
static HIDE_DONE_EXAMS: AtomicBool = AtomicBool::new(false);

#[must_use]
pub fn hide_done_exams() -> bool {
    HIDE_DONE_EXAMS.load(Ordering::Relaxed)
}

/// Console only (`medstream enable|disable hide-done-exams`, a person's
/// Admin sign-in; never the agent).
pub fn set_hide_done_exams(on: bool) -> Result<(), &'static str> {
    HIDE_DONE_EXAMS.store(on, Ordering::Relaxed);
    save_switches()
}

/// The vendor's signed permission for the agent to change the saved
/// switches (with an Admin sign-in).  A file the device cannot make and an
/// operator cannot forge: its detached NXSC signature must verify against
/// the device's `ConfigVerify` key and is bound to this path.  Read once at
/// boot; missing, unsigned, wrongly signed or any other body = no
/// permission.  There is no console verb that sets it.
pub const AGENT_CONF_PATH: &str = "/etc/agentic/medical/medstream_agent.conf";
static AGENT_MAY_SWITCH: AtomicBool = AtomicBool::new(false);

/// The vendor's half: the signed permission file verified at boot.
#[must_use]
pub fn agent_vendor_signed() -> bool {
    AGENT_MAY_SWITCH.load(Ordering::Relaxed)
}

/// The site's half (2026-12-13): an Admin allowed the agent on THIS device
/// (`medstream agent allow`), saved with the other switches.  Off by
/// default and off in every file written before it existed.
static AGENT_SITE_ALLOWS: AtomicBool = AtomicBool::new(false);

#[must_use]
pub fn agent_site_allows() -> bool {
    AGENT_SITE_ALLOWS.load(Ordering::Relaxed)
}

/// Console only (`medstream agent allow|deny`, a person's Admin sign-in).
pub fn set_agent_site_allows(on: bool) -> Result<(), &'static str> {
    AGENT_SITE_ALLOWS.store(on, Ordering::Relaxed);
    save_switches()
}

/// Both halves.
#[must_use]
pub fn agent_may_switch() -> bool {
    agent_vendor_signed() && agent_site_allows()
}

fn load_agent_permission() {
    use super::signed_conf_format::SignedConfError;
    let loaded = super::signed_conf::load_verified_with_cap(
        AGENT_CONF_PATH,
        super::security::KeyRole::ConfigVerify,
        64,
    );
    let (allowed, result) = match &loaded {
        Ok(body) => (
            core::str::from_utf8(body).is_ok_and(med_chan::agent_conf_parse),
            AuditResult::Success,
        ),
        // No file: the ordinary device.  Nothing to record.
        Err(SignedConfError::Missing) => {
            AGENT_MAY_SWITCH.store(false, Ordering::Relaxed);
            return;
        }
        // A file that does not verify is someone trying: record it.
        Err(_) => (false, AuditResult::Denied),
    };
    AGENT_MAY_SWITCH.store(allowed, Ordering::Relaxed);
    audit_log(
        0,
        AuditAction::ConfigChange,
        "medstream/agent-permission",
        result,
        u32::from(allowed),
    );
}

#[must_use]
pub fn fhir_read_enabled() -> bool {
    FHIR_READ.load(Ordering::Relaxed)
}

#[must_use]
pub fn dicom_get_enabled() -> bool {
    DICOM_GET.load(Ordering::Relaxed)
}

/// Console only (`medstream enable|disable dicom-get`, after the Admin
/// sign-in).
pub fn set_dicom_get_enabled(on: bool) -> Result<(), &'static str> {
    DICOM_GET.store(on, Ordering::Relaxed);
    save_switches()
}

/// Access tokens from the hospital's SMART server (2026-12-23), and whether
/// clients the settings file does not name are refused.  Kept here, not in
/// `smart_rs_svc`, so a build without that feature still writes the two
/// lines back as it read them.
static SMART_ON: AtomicBool = AtomicBool::new(false);
static SMART_ONLY: AtomicBool = AtomicBool::new(false);

/// (SMART on, only named clients).
#[must_use]
pub fn smart_switches() -> (bool, bool) {
    (
        SMART_ON.load(Ordering::Relaxed),
        SMART_ONLY.load(Ordering::Relaxed),
    )
}

/// Console only (`medstream enable|disable smart|smart-only`, a person's
/// Admin sign-in; never the agent, whatever the vendor signed: switching
/// `smart-only` off widens who may read).
pub fn set_smart_switch(only: bool, on: bool) -> Result<(), &'static str> {
    if only { &SMART_ONLY } else { &SMART_ON }.store(on, Ordering::Relaxed);
    save_switches()
}

fn save_switches() -> Result<(), &'static str> {
    let text = {
        let c = CHANS.lock();
        med_chan::conf_render(med_chan::Switches {
            mllp: c[0].enabled,
            ieee11073: c[1].enabled,
            dicom: c[2].enabled,
            fhir: FHIR_READ.load(Ordering::Relaxed),
            dicom_get: DICOM_GET.load(Ordering::Relaxed),
            agent: AGENT_SITE_ALLOWS.load(Ordering::Relaxed),
            smart: SMART_ON.load(Ordering::Relaxed),
            smart_only: SMART_ONLY.load(Ordering::Relaxed),
            hide_done_exams: HIDE_DONE_EXAMS.load(Ordering::Relaxed),
        })
    };
    let _ = super::fs::create_dir_path("/etc");
    let _ = super::fs::create_dir_path("/etc/agentic");
    let _ = super::fs::create_dir_path("/etc/agentic/medical");
    super::fs::upsert_file_path(CONF_PATH, text.as_bytes())
        .map(|_| ())
        .map_err(|_| "could not save the switch (it holds until reboot)")
}

/// Console only (`medstream enable|disable`, after the Admin sign-in).
/// Writes the saved switch; turning a listener off closes its reader.
pub fn set_enabled(k: Kind, on: bool) -> Result<(), &'static str> {
    if !on {
        close(k);
    }
    let notices_left = {
        let mut c = CHANS.lock();
        c[k.idx()].enabled = on;
        if !on && k != Kind::Dicom {
            // What is queued may be about this listener's records.
            c[Kind::Fhir.idx()].ring.discard();
        }
        switched_on(&c, Kind::Fhir)
    };
    if !notices_left {
        close(Kind::Fhir);
    }
    save_switches()
}

/// Console only (`medstream enable|disable fhir`, after the Admin sign-in).
pub fn set_fhir_read_enabled(on: bool) -> Result<(), &'static str> {
    FHIR_READ.store(on, Ordering::Relaxed);
    save_switches()
}

/// Boot: the saved switch.  Missing, unreadable or cut short = all off.
pub fn boot_restore() {
    // The longest file `conf_render` writes is 115 bytes.
    let mut buf = [0u8; 160];
    let saved = super::fs::read_file_path(CONF_PATH, &mut buf)
        .ok()
        .and_then(|n| core::str::from_utf8(&buf[..n]).ok().map(String::from))
        .and_then(|t| med_chan::conf_parse(&t));
    load_agent_permission();
    let s = saved.unwrap_or_default();
    FHIR_READ.store(s.fhir, Ordering::Relaxed);
    DICOM_GET.store(s.dicom_get, Ordering::Relaxed);
    AGENT_SITE_ALLOWS.store(s.agent, Ordering::Relaxed);
    SMART_ON.store(s.smart, Ordering::Relaxed);
    SMART_ONLY.store(s.smart_only, Ordering::Relaxed);
    HIDE_DONE_EXAMS.store(s.hide_done_exams, Ordering::Relaxed);
    #[cfg(all(feature = "smart-on-fhir", feature = "mllp"))]
    super::smart_rs_svc::boot_restore();
    let mut c = CHANS.lock();
    c[0].enabled = s.mllp;
    c[1].enabled = s.ieee11073;
    c[2].enabled = s.dicom;
}

/// One line per listener for `medstream status`.
#[must_use]
pub fn status_lines() -> Vec<String> {
    let mut out = Vec::new();
    for k in [Kind::Mllp, Kind::Ieee11073, Kind::Dicom] {
        let (en, at, dropped, queued) = {
            let c = CHANS.lock();
            let ch = &c[k.idx()];
            (ch.enabled, ch.attached, ch.ring.dropped(), ch.ring.len())
        };
        let pending = queued as u32 + pending_in_listener(k);
        out.push(alloc::format!(
            "{:<10} {} listener={} reader={} pending={} dropped={}",
            k.name(),
            if en { "on " } else { "off" },
            if listener_running(k) {
                "running"
            } else {
                "stopped"
            },
            if at { "attached" } else { "none" },
            pending,
            dropped
        ));
    }
    {
        let c = CHANS.lock();
        let ch = &c[Kind::Fhir.idx()];
        out.push(alloc::format!(
            "fhir-apps  reader={} pending={} dropped={} (change notices for an app; follow the mllp and ieee11073 switches)",
            if ch.attached { "attached" } else { "none" },
            ch.ring.len(),
            ch.ring.dropped()
        ));
    }
    // Not a script channel: no reader, nothing queued.
    out.push(alloc::format!(
        "{:<10} {} remote reads of kept patient data (FHIR 8443, scope FHIR_PATIENT_READ)",
        "fhir",
        if fhir_read_enabled() { "on " } else { "off" }
    ));
    #[cfg(all(feature = "smart-on-fhir", feature = "mllp"))]
    out.extend(super::smart_rs_svc::status_lines());
    out.push(alloc::format!(
        "{:<10} {} stored objects sent to remote clients (DICOM C-GET 11112, scopes DICOM_QUERY + FHIR_PATIENT_READ)",
        "dicom-get",
        if dicom_get_enabled() { "on " } else { "off" }
    ));
    out.push(alloc::format!(
        "hide-done-exams {} the DICOM worklist leaves out orders whose exam was reported completed",
        if hide_done_exams() { "on " } else { "off" }
    ));
    out.push(alloc::format!(
        "switches   changed by: an Admin at the local console{}",
        match (agent_vendor_signed(), agent_site_allows()) {
            (true, true) =>
                ", or asked for by the agent - the console then asks the operator for the Admin sign-in",
            (true, false) =>
                " (agent: vendor permission present, not allowed on this device - medstream agent allow)",
            (false, true) =>
                " (agent: allowed on this device, but no vendor-signed permission)",
            (false, false) => "",
        }
    ));
    out
}

fn pending_in_listener(k: Kind) -> u32 {
    #[cfg(feature = "mllp")]
    if k == Kind::Mllp {
        return super::mllpd::chan_pending();
    }
    let _ = k;
    0
}

// ── Kept records for a script (2026-12-12) ──────────────────────────────────

/// May the running script read the records the listener kept (the HL7
/// census / orders / results, the 11073 measurements)?  These are patient
/// data other peers sent, so the rule is the one for taking the messages
/// themselves, minus the attach: never an agent-origin script, the
/// `MedStream` capability, and the operator's `medstream enable` switch for
/// that listener.  A refusal is audited; nothing is returned on it.
pub fn kept_read_allowed(k: Kind) -> Result<(), i32> {
    if agent_origin() {
        row(k, Ev::Refused, AuditResult::Denied, WHY_AGENT);
        return Err(EPERM);
    }
    if !super::sandbox::check_or_audit(super::sandbox::Capability::MedStream, kept_resource(k)) {
        row(k, Ev::Refused, AuditResult::Denied, WHY_CAPABILITY);
        return Err(EPERM);
    }
    if !enabled(k) {
        row(k, Ev::Refused, AuditResult::Denied, WHY_DISABLED);
        return Err(EPERM);
    }
    Ok(())
}

fn kept_resource(k: Kind) -> &'static str {
    match k {
        Kind::Mllp => "medstream/mllp/kept-read",
        Kind::Ieee11073 => "medstream/ieee11073/kept-read",
        Kind::Dicom => "medstream/dicom/kept-read",
        Kind::Fhir => "medstream/fhir/kept-read",
    }
}

/// One row per read: which listener's records and how many rows went to the
/// script.  Never a value.
pub fn kept_read_audit(k: Kind, rows: usize) {
    audit_log(
        0,
        AuditAction::MedStream,
        kept_resource(k),
        AuditResult::Success,
        u32::try_from(rows).unwrap_or(u32::MAX),
    );
}

/// A script's file call on `path`.  Outside the DICOM store: nothing to
/// decide here.  Inside it the files are patient objects other peers sent,
/// so the call takes the gate of the kept HL7 and 11073 records
/// (`kept_read_allowed`): never an agent-origin script, the `MedStream`
/// capability and the operator's `medstream enable dicom`.  `rows` = how
/// many objects the call hands out (`None` = a name check only, no row on
/// success).  A refusal is always audited.  Security review 2026-12-12.
#[must_use]
pub fn script_store_access(path: &str, rows: Option<usize>) -> bool {
    if !super::med_chan::is_dicom_store_path(path) {
        return true;
    }
    if kept_read_allowed(Kind::Dicom).is_err() {
        return false;
    }
    if let Some(n) = rows {
        kept_read_audit(Kind::Dicom, n);
    }
    true
}

// ── Script entry points (FFI) ───────────────────────────────────────────────

pub fn open(k: Kind) -> Result<(), i32> {
    if agent_origin() {
        row(k, Ev::Refused, AuditResult::Denied, WHY_AGENT);
        return Err(EPERM);
    }
    if !super::sandbox::check_or_audit(super::sandbox::Capability::MedStream, resource(k, Ev::Open))
    {
        row(k, Ev::Refused, AuditResult::Denied, WHY_CAPABILITY);
        return Err(EPERM);
    }
    if !enabled(k) {
        row(k, Ev::Refused, AuditResult::Denied, WHY_DISABLED);
        return Err(EPERM);
    }
    if !listener_running(k) {
        row(k, Ev::Refused, AuditResult::Denied, WHY_NOT_RUNNING);
        return Err(ENODEV);
    }
    {
        let mut c = CHANS.lock();
        let ch = &mut c[k.idx()];
        if ch.attached {
            drop(c);
            row(k, Ev::Refused, AuditResult::Denied, WHY_BUSY);
            return Err(EBUSY);
        }
        ch.attached = true;
        ch.owner = super::sandbox::current_script();
        ch.ring.clear();
        ch.ring.reset_counters();
        ch.msgs_in = 0;
        ch.msgs_out = 0;
        ch.seen_in.clear();
        ch.seen_out.clear();
    }
    set_reader(k, true);
    row(k, Ev::Open, AuditResult::Success, 0);
    Ok(())
}

/// Idempotent.  Held MLLP messages are answered "Receiver busy", queued
/// 11073 / DICOM copies are zeroed, and one summary row is written:
/// `data_hash` = messages in (low 16 bits) | messages out << 16.
pub fn close(k: Kind) {
    let summary = {
        let mut c = CHANS.lock();
        let ch = &mut c[k.idx()];
        if !ch.attached {
            return;
        }
        ch.attached = false;
        let burst = ch.ring.take_drop_burst();
        ch.ring.clear();
        ch.seen_in.clear();
        ch.seen_out.clear();
        (
            (ch.msgs_in.min(0xFFFF)) | (ch.msgs_out.min(0xFFFF) << 16),
            burst,
        )
    };
    set_reader(k, false);
    if summary.1 > 0 {
        row(k, Ev::Drop, AuditResult::Failure, summary.1);
    }
    row(k, Ev::Close, AuditResult::Success, summary.0);
}

/// Every channel a finished script left open (`python run` end, including
/// an exception or Ctrl-C).
pub fn close_all_for_script_exit() {
    for k in [Kind::Mllp, Kind::Ieee11073, Kind::Dicom, Kind::Fhir] {
        close(k);
    }
}

/// Gate of every call after `open` (security review 2026-12-06): being
/// attached is not enough.  The caller must still be a non-agent script
/// holding the capability, the operator switch must still be on, and the
/// call must come from the script identity that opened the channel — so a
/// channel one execution left open (REPL) is never usable by a script that
/// could not have opened it itself.  Refusals here are not audited per call
/// (a polling loop would flood the chain); the refused `open` is.
fn attached_or(k: Kind) -> Result<(), i32> {
    if agent_origin() {
        return Err(EPERM);
    }
    if !super::sandbox::check(super::sandbox::Capability::MedStream) {
        return Err(EPERM);
    }
    let (attached, enabled, owner) = {
        let c = CHANS.lock();
        let ch = &c[k.idx()];
        (ch.attached, switched_on(&c, k), ch.owner)
    };
    if !attached {
        return Err(EBADF);
    }
    if !enabled || owner != super::sandbox::current_script() {
        return Err(EPERM);
    }
    Ok(())
}

/// Record a pending drop burst (one row, not one per message).
fn flush_drop_burst(k: Kind) {
    let burst = CHANS.lock()[k.idx()].ring.take_drop_burst();
    if burst > 0 {
        row(k, Ev::Drop, AuditResult::Failure, burst);
    }
}

/// Length of the message `recv` would return, `None` when nothing waits.
pub fn peek_len(k: Kind) -> Result<Option<usize>, i32> {
    attached_or(k)?;
    Ok(match k {
        #[cfg(feature = "mllp")]
        Kind::Mllp => super::mllpd::chan_peek_len(),
        _ => CHANS.lock()[k.idx()].ring.front_len(),
    })
}

/// `recv` only when the message fits `cap` bytes — the caller sized its
/// buffer from `peek_len`; a message that does not fit is NOT taken (so its
/// MLLP ACK stays held) and the caller retries.
pub fn recv_fitting(k: Kind, cap: usize) -> Result<Option<Msg>, i32> {
    match peek_len(k)? {
        None => Ok(None),
        Some(n) if n > cap => Err(EAGAIN),
        Some(_) => recv(k),
    }
}

pub fn recv(k: Kind) -> Result<Option<Msg>, i32> {
    attached_or(k)?;
    flush_drop_burst(k);
    let msg = match k {
        #[cfg(feature = "mllp")]
        Kind::Mllp => super::mllpd::chan_recv(),
        _ => CHANS.lock()[k.idx()].ring.pop(),
    };
    let Some(msg) = msg else {
        return Ok(None);
    };
    let is_first = {
        let mut c = CHANS.lock();
        let ch = &mut c[k.idx()];
        ch.msgs_in = ch.msgs_in.saturating_add(1);
        first(&mut ch.seen_in, msg.conn)
    };
    if is_first {
        row(
            k,
            Ev::FirstIn,
            AuditResult::Success,
            u32::from(msg.conn.slot),
        );
    }
    Ok(Some(msg))
}

fn errno_of(e: ChanErr) -> i32 {
    match e {
        ChanErr::NoConn | ChanErr::NotReady => ENOTCONN,
        ChanErr::Again => EAGAIN,
        ChanErr::TooLarge => EMSGSIZE,
        ChanErr::Refused => EPERM,
        ChanErr::Invalid => EINVAL,
    }
}

pub fn send(k: Kind, conn: u64, data: &[u8]) -> Result<(), i32> {
    attached_or(k)?;
    flush_drop_burst(k);
    let Some(conn) = ConnId::from_u64(conn) else {
        return Err(EINVAL);
    };
    let r: Result<(), ChanErr> = match k {
        #[cfg(feature = "mllp")]
        Kind::Mllp => super::mllpd::chan_send(conn, data),
        #[cfg(feature = "ieee-11073")]
        Kind::Ieee11073 => super::ieee11073d::chan_send(conn, data),
        // DICOM is receive-only: an SCP has nothing of its own to send.
        // FHIR notices have no peer to answer.
        _ => {
            let _ = data;
            Err(ChanErr::Refused)
        }
    };
    match r {
        Ok(()) => {
            let is_first = {
                let mut c = CHANS.lock();
                let ch = &mut c[k.idx()];
                ch.msgs_out = ch.msgs_out.saturating_add(1);
                first(&mut ch.seen_out, conn)
            };
            if is_first {
                row(k, Ev::FirstOut, AuditResult::Success, u32::from(conn.slot));
            }
            Ok(())
        }
        Err(e) => Err(errno_of(e)),
    }
}

pub fn peers(k: Kind, out: &mut Vec<(ConnId, [u8; PEER_LEN])>) -> Result<(), i32> {
    attached_or(k)?;
    match k {
        #[cfg(feature = "mllp")]
        Kind::Mllp => super::mllpd::chan_peers(out),
        #[cfg(feature = "ieee-11073")]
        Kind::Ieee11073 => super::ieee11073d::chan_peers(out),
        _ => {
            let _ = out;
        }
    }
    Ok(())
}

/// `(dropped, pending)` for `ch.status()`.
pub fn status(k: Kind) -> Result<(u32, u32), i32> {
    attached_or(k)?;
    let (dropped, queued) = {
        let c = CHANS.lock();
        (c[k.idx()].ring.dropped(), c[k.idx()].ring.len() as u32)
    };
    Ok((dropped, queued + pending_in_listener(k)))
}

// ── Listener hook (pump path) ───────────────────────────────────────────────

/// 11073 / DICOM: offer a copy of a message the kernel has already handled.
/// With no reader attached (or a contended lock) nothing is kept and no
/// drop is counted — `Full` then only means "not taken".
pub fn offer(k: Kind, mut m: Msg) -> Offer {
    let Some(mut c) = CHANS.try_lock() else {
        med_chan::zeroize(&mut m.data);
        return Offer::Full;
    };
    let ch = &mut c[k.idx()];
    if !ch.attached {
        med_chan::zeroize(&mut m.data);
        return Offer::Full;
    }
    ch.ring.offer(m)
}

/// Cheap pre-check so a listener does not copy a message nobody reads.
#[must_use]
pub fn wants(k: Kind) -> bool {
    CHANS.try_lock().is_some_and(|c| c[k.idx()].attached)
}

/// Does an app want notices about the records of `source`?
#[must_use]
pub fn wants_notices(source: Kind) -> bool {
    CHANS
        .try_lock()
        .is_some_and(|c| c[Kind::Fhir.idx()].attached && c[source.idx()].enabled)
}
