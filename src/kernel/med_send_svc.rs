//! Sending released measurements to a hospital's EHR (2026-12-23): saved
//! settings, keys, the open release, unconfirmed sends, connections, audit.
//!
//! The rules are in the pure leaves `med_send`, `med_send_flow`,
//! `med_send_hl7`, `med_send_fhir` and `med_send_gate`; the connection is `med_link`, the
//! console verb `med_send_cli`, which has already checked who is typing.
//!
//! * OFF until an Admin switches it on.  Own settings, own keys: permission
//!   to read (`medical remote`) never becomes permission to send.
//! * Nothing is sent without a [`Release`], and only [`Flow`] makes one: from
//!   a clinician's typed `yes`, or from the proof that an Admin approved an
//!   app for sending without one (2026-12-24).  Nothing is ever sent again by
//!   itself.
//! * A failed exchange is "not sent" only when the connection promises that
//!   nothing arrived; everything else is "not known" and is kept.
//! * Unconfirmed sends and an open release live in RAM only.
//! * An audit row names the server (a hash) before each connection, a second
//!   one holds the outcome and a count.  Never a patient, a value, a time or
//!   a message ID.  `Subject`, `Flow`, `Release` and `Pending` are never
//!   printed whole.

use super::audit::{audit_log, AuditAction, AuditResult};
use super::med_app::Right;
use super::med_app_svc::{count, gate as app_gate, Alone, Counted, Pass};
use super::med_ask::{Came, Doubt, Facts, Stayed, JUSTIFIED};
use super::med_link::{self, Keys, Link, Running};
use super::med_remote::{self, LinkFail, Trust};
use super::med_send::{self as rules, Bad, Codes, Conf, Dest, DeviceId, Entry, Mode};
use super::med_send_flow::{
    self as flow, App, Checked, Claim, Flow, NoPatient, Offer, Outbox, Outcome, Pending, Release,
    Step, To,
};
use super::med_send_gate::{self as gate, Have, Now, SendFail, Stored};
use super::release_panel_ui as panel;
use super::{fs, hl7_msg, med_send_fhir as fhir, med_send_hl7, wallclock};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use spin::Mutex;
use zeroize::Zeroize;

const CONF_PATH: &str = "/etc/agentic/medical/send.conf";
/// Kernel-only (`fs_write_policy::KERNEL_ONLY_PATHS`).
const KEY_PATH: &str = "/etc/agentic/medical/send_key.bin";
const NOT_SAVED: &str = "could not save (it holds until reboot)";

/// Where an unconfirmed send went, next to its [`Pending`].
#[derive(Clone)]
struct Target {
    n: u32,
    /// A retry goes to the same system or nowhere: the Admin may have entered
    /// another one, or another certificate, under this name since.
    entry: Entry,
    readings: usize,
    at_unix: u64,
}

/// A sign-in at a FHIR server, from the patient search to the release.
struct Session {
    /// The patient's id means something on this server only.
    entry: Entry,
    token: String,
    until_ms: u64,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

struct State {
    conf: Conf,
    keys: Option<Keys>,
    outbox: Outbox,
    targets: Vec<Target>,
    flow: Option<Flow>,
    /// The destination as it was when `flow` began.
    pinned: Option<Entry>,
    session: Option<Session>,
    /// Uptime until which `utc-offset` stays as it is.
    offset_locked_ms: u64,
    /// What became of the two files at boot.
    settings: Stored,
    key_file: Stored,
    /// The keys in use are not in the file: a restart loses them.
    keys_unsaved: bool,
}

impl State {
    /// Before every use of the settings and the keys.
    fn files(&self) -> Result<(), SendFail> {
        gate::files(self.settings, self.key_file, self.conf.on)
    }
}

static STATE: Mutex<State> = Mutex::new(State {
    conf: Conf {
        on: false,
        offset_min: None,
        entries: Vec::new(),
        labels: Vec::new(),
    },
    keys: None,
    outbox: Outbox::new(),
    targets: Vec::new(),
    flow: None,
    pinned: None,
    session: None,
    offset_locked_ms: 0,
    settings: Stored::Good,
    key_file: Stored::Good,
    keys_unsaved: false,
});

/// What a [`SendFail`] is called on the console.
#[must_use]
pub fn message(f: SendFail) -> String {
    match f {
        SendFail::Link(LinkFail::Busy) => f.as_str().into(),
        SendFail::Link(LinkFail::Cert(why)) => gate::cert_refused(why),
        SendFail::Lacks(what) => alloc::format!("the server cannot be used for sending: {what}"),
        SendFail::Link(l) => super::med_remote_svc::Fail::from(l).message(),
        f => f.as_str().into(),
    }
}

fn now() -> Option<Now> {
    Some(Now {
        unix: wallclock::now_unix_secs()?,
        ms: wallclock::monotonic_ms(),
    })
}

fn codes() -> Result<Codes, SendFail> {
    rules::codes_parse(rules::CODES_JSON).map_err(SendFail::Entry)
}

/// The clinical reviewer signed the code table of this build.
#[must_use]
pub fn reviewed() -> bool {
    codes().is_ok_and(|c| c.reviewed)
}

fn row(user: u32, what: &'static str, result: AuditResult, n: usize) {
    let n = u32::try_from(n).unwrap_or(u32::MAX);
    audit_log(user, AuditAction::MedStream, what, result, n);
    keep_rows();
}

/// What became of an app's send.  In front of or besides the rows of the
/// exchange, which name the clinician when one released it (2026-12-24).
fn app_row(app: App, what: &'static str, result: AuditResult) {
    audit_log(app.user, AuditAction::MedStream, what, result, app.hash);
    keep_rows();
}

/// Writes the waiting audit rows out.  An exchange adds rows of its own, and
/// a queue that overflows loses one for good (QEMU run, 2026-12-23).  Every
/// caller runs in the console dispatcher, also below a running app, where
/// file writes are legal.
fn keep_rows() {
    super::audit::flush_pending(super::audit::PENDING_CAP);
    super::logging::flush_if_pressured();
}

/// Before the first packet to `e`.
fn row_start(user: u32, e: &Entry) {
    let hash = super::crypto::crc32(e.name.as_bytes());
    audit_log(
        user,
        AuditAction::MedStream,
        "send/start",
        AuditResult::Success,
        hash,
    );
    // On the medium before the first packet leaves.
    keep_rows();
}

/// MSH-10 holds 20 characters.
fn control_id() -> String {
    alloc::format!("NX{}", med_remote::hex(&super::crypto::random_bytes(8)))
}

// ── Settings ────────────────────────────────────────────────────────────────

#[must_use]
pub fn conf() -> Conf {
    STATE.lock().conf.clone()
}

#[must_use]
pub fn has_keys() -> bool {
    STATE.lock().keys.is_some()
}

/// Whether the saved settings and the keys could be read.
#[must_use]
pub fn stored() -> (Stored, Stored) {
    let s = STATE.lock();
    (s.settings, s.key_file)
}

/// The keys in use are not in the file.
#[must_use]
pub fn keys_unsaved() -> bool {
    STATE.lock().keys_unsaved
}

/// Boot: settings and keys.  A file that does not read is OFF, with a note,
/// and is not written over: it holds what an Admin entered.
pub fn boot_restore() -> Option<&'static str> {
    let conf = med_link::read_stored(CONF_PATH, rules::CONF_MAX).and_then(|raw| {
        raw.map(|b| {
            let text = core::str::from_utf8(&b).map_err(|_| ())?;
            rules::conf_parse(text).map_err(|_| ())
        })
        .transpose()
    });
    let (settings, conf) = med_link::at_boot(CONF_PATH, conf);
    let (key_file, keys) = med_link::at_boot(KEY_PATH, med_link::stored_keys(KEY_PATH));
    let mut s = STATE.lock();
    s.settings = settings;
    s.key_file = key_file;
    s.keys = keys;
    if let Some(c) = conf {
        s.conf = c;
    }
    match (settings, key_file) {
        (Stored::Good, Stored::Good) => None,
        (Stored::Good, _) => Some("medical send: saved keys unreadable; nothing can be sent"),
        (Stored::Unmounted, _) => {
            Some("medical send: the file system did not mount; nothing can be sent")
        }
        _ => Some("medical send: saved settings unreadable; switched off"),
    }
}

/// `medical send reset`: the only way past settings that do not read.
pub fn reset() -> Result<(), &'static str> {
    match stored().0 {
        Stored::Good => return Err("the saved settings can be read; nothing was reset"),
        Stored::Unmounted => return Err(SendFail::Unmounted.as_str()),
        Stored::Unreadable => {}
    }
    match fs::delete_path(CONF_PATH) {
        Ok(()) | Err(fs::FsError::NotFound) => {}
        Err(_) => return Err("the settings file could not be removed; nothing changed"),
    }
    STATE.lock().settings = Stored::Good;
    Ok(())
}

/// Change the settings: checked first, because a file that breaks a rule
/// would not read back, and unreadable means off.
fn change(f: impl FnOnce(&mut Conf) -> Result<(), &'static str>) -> Result<(), &'static str> {
    let text = {
        let mut s = STATE.lock();
        gate::may_change(s.settings).map_err(SendFail::as_str)?;
        let mut c = s.conf.clone();
        f(&mut c)?;
        c.check().map_err(Bad::as_str)?;
        let text = rules::conf_render(&c);
        if text.len() > rules::CONF_MAX {
            return Err(Bad::TooMany.as_str());
        }
        s.conf = c;
        text
    };
    med_link::make_dirs();
    super::fs::upsert_file_path(CONF_PATH, text.as_bytes())
        .map(|_| ())
        .map_err(|_| NOT_SAVED)
}

pub fn set_on(on: bool) -> Result<(), &'static str> {
    change(|c| {
        c.on = on;
        Ok(())
    })
}

/// A production entry is refused here already, not only when it is used:
/// nobody should find out at the bedside.
pub fn add(e: Entry) -> Result<(), &'static str> {
    let reviewed = reviewed();
    change(|c| {
        if e.dest.mode() == Some(Mode::Production) {
            rules::may_send(&e, c, reviewed).map_err(Bad::as_str)?;
        }
        c.entries.push(e);
        Ok(())
    })
}

pub fn remove(name: &str) -> Result<(), &'static str> {
    change(|c| {
        let before = c.entries.len();
        c.entries.retain(|e| e.name != name);
        if c.entries.len() == before {
            return Err(SendFail::NoEntry.as_str());
        }
        Ok(())
    })
}

pub fn set_offset(min: i16) -> Result<(), &'static str> {
    // The outbox knows a sent value by its time, which was read with the old
    // offset; with a new one an uploaded copy would be offered again.
    if wallclock::monotonic_ms() < STATE.lock().offset_locked_ms {
        return Err(
            "refused - results were sent in the last 35 minutes; with another offset the same readings could be sent twice",
        );
    }
    // After that time only the open sends still have to be recognised.
    if STATE.lock().outbox.stamps_open() {
        return Err(
            "refused - a send is not confirmed; check the EHR, then medical send retry or discard (medical send status)",
        );
    }
    change(|c| {
        c.offset_min = Some(min);
        Ok(())
    })
}

/// A device that has records or a label.
pub struct Seen {
    pub id: DeviceId,
    pub label: Option<String>,
    /// Seconds since its last report, `None` = no records.
    pub age_s: Option<u64>,
}

#[must_use]
pub fn devices() -> Vec<Seen> {
    let mut all: Vec<Seen> = conf()
        .labels
        .into_iter()
        .map(|(id, l)| Seen {
            id,
            label: Some(l),
            age_s: None,
        })
        .collect();
    super::ieee11073d::with_measurements(|store, ms| {
        for a in store.agents() {
            let id = DeviceId {
                peer: a.peer,
                sys_id: a.sys_id,
            };
            let age_s = Some(ms.saturating_sub(a.last_ms) / 1000);
            match all.iter_mut().find(|s| s.id == id) {
                Some(s) => s.age_s = age_s,
                None => all.push(Seen {
                    id,
                    label: None,
                    age_s,
                }),
            }
        }
    });
    all
}

/// The one device `short` stands for.
fn device(short: &str) -> Result<DeviceId, &'static str> {
    gate::may_change(stored().0).map_err(SendFail::as_str)?;
    let mut all = devices().into_iter().filter(|s| s.id.short() == short);
    match (all.next(), all.next()) {
        (Some(s), None) => Ok(s.id),
        _ => Err("no such device (medical send list)"),
    }
}

pub fn set_label(short: &str, label: &str) -> Result<(), &'static str> {
    let id = device(short)?;
    change(|c| {
        c.labels.retain(|(d, _)| *d != id);
        c.labels.push((id, label.into()));
        Ok(())
    })
}

pub fn remove_label(short: &str) -> Result<(), &'static str> {
    let id = device(short)?;
    change(|c| {
        let before = c.labels.len();
        c.labels.retain(|(d, _)| *d != id);
        if c.labels.len() == before {
            return Err("that device has no label");
        }
        Ok(())
    })
}

/// The device's public keys; made on the first call, or again with `renew`,
/// which is also the way past keys that do not read.
pub fn public_keys(renew: bool) -> Result<super::med_remote_svc::PublicKeys, SendFail> {
    let (have, unsaved) = {
        let s = STATE.lock();
        gate::may_make_keys(s.key_file, renew)?;
        (s.keys.clone(), s.keys_unsaved)
    };
    let (keys, fresh) = match have {
        Some(k) if !renew => (k, false),
        _ => (med_link::make_keys().map_err(SendFail::Link)?, true),
    };
    let jwks = keys.jwks().map_err(SendFail::Link)?;
    let cert = keys.cert_der().to_vec();
    // Keys that did not reach the file are written again at every `key`.
    let written = fresh || unsaved;
    let saved = !written || med_link::save_keys(KEY_PATH, &keys);
    let mut s = STATE.lock();
    s.keys_unsaved = !saved;
    if fresh {
        s.keys = Some(keys);
        s.key_file = Stored::Good;
        // Signed in with the old key.
        s.session = None;
    }
    Ok(super::med_remote_svc::PublicKeys {
        jwks,
        cert,
        fresh,
        written,
        saved,
    })
}

// ── A release ───────────────────────────────────────────────────────────────

/// One MLLP message to `e`.  The guard is held for this exchange only.
fn exchange(
    e: &Entry,
    keys: Keys,
    host: &str,
    port: u16,
    message: &[u8],
    user: u32,
) -> (Result<Vec<u8>, LinkFail>, bool) {
    let _running = match Running::start() {
        Ok(r) => r,
        Err(f) => return (Err(f), false),
    };
    row_start(user, e);
    let mut link = Link::new(keys, e.trust);
    let got = link.mllp(host, port, message);
    // Directly after the call that carried the message (`may_have_arrived`).
    let arrived = link.may_have_arrived();
    (got, arrived)
}

fn failed(f: LinkFail) -> AuditResult {
    match f {
        LinkFail::Cert(_) => AuditResult::Denied,
        _ => AuditResult::Failure,
    }
}

/// The patients the hospital's patient index has for `id`.  An answer that is
/// cut short, refused, another query's or not the whole list ends here.
fn look_up(e: &Entry, keys: Keys, id: &str, user: u32) -> Result<Vec<hl7_msg::Patient>, SendFail> {
    let Dest::Pdq {
        host,
        port,
        app,
        facility,
    } = &e.dest
    else {
        return Err(SendFail::NoLookup);
    };
    let params = [("id", id)];
    let control = control_id();
    let dtm = wallclock::hl7_dtm_now().ok_or(SendFail::NoClock)?;
    let dtm = core::str::from_utf8(&dtm).map_err(|_| SendFail::NoClock)?;
    let query = med_remote::pdq_query(app, facility, &params, &control, dtm)
        .map_err(|r| SendFail::Message(r.as_str()))?;
    let (got, _) = exchange(e, keys, host, *port, query.as_bytes(), user);
    let found = match got {
        // Nothing went out, so no row says that something did.
        Err(LinkFail::Busy) => return Err(SendFail::Link(LinkFail::Busy)),
        Err(f) => {
            row(user, "send/lookup", failed(f), 0);
            return Err(match f {
                LinkFail::Answer => SendFail::Patient(NoPatient::Unreadable),
                f => SendFail::Link(f),
            });
        }
        Ok(answer) => hl7_msg::parse_rsp_k22(&answer, control.as_bytes(), &params),
    };
    let Ok(found) = found else {
        row(user, "send/lookup", AuditResult::Failure, 0);
        return Err(SendFail::Patient(NoPatient::Unreadable));
    };
    row(
        user,
        "send/lookup",
        AuditResult::Success,
        found.patients.len(),
    );
    if found.more {
        return Err(SendFail::MorePatients);
    }
    Ok(found.patients)
}

// ── FHIR ────────────────────────────────────────────────────────────────────

fn sign_in(link: &mut Link, e: &Entry) -> Result<Session, LinkFail> {
    let Dest::Fhir {
        base,
        client,
        scope,
        token: at,
        ..
    } = &e.dest
    else {
        return Err(LinkFail::Internal);
    };
    // The token's time counts from before the request.
    let asked_ms = wallclock::monotonic_ms();
    let (token, secs) = link.sign_in(base, client, scope, at.as_ref())?;
    Ok(Session {
        entry: e.clone(),
        token,
        until_ms: asked_ms.saturating_add(secs.saturating_mul(1000)),
    })
}

/// One request to the FHIR server `s` is signed in at.
fn fhir_request(
    link: &mut Link,
    s: &Session,
    path: &str,
    body: Option<&[u8]>,
) -> Result<String, LinkFail> {
    let Dest::Fhir { base, .. } = &s.entry.dest else {
        return Err(LinkFail::Internal);
    };
    let mut bearer = alloc::format!("Bearer {}", s.token);
    let auth = ("Authorization", bearer.as_str());
    let accept = ("Accept", "application/fhir+json");
    let got = match body {
        None => {
            // An unknown parameter must be an error, never a wider answer.
            let headers = [auth, accept, ("Prefer", "handling=strict")];
            link.http(base, path, b"GET", &headers, &[])
        }
        Some(b) => {
            let kind = ("Content-Type", "application/fhir+json");
            // The statuses are enough; the results need not come back.
            let headers = [auth, accept, kind, ("Prefer", "return=minimal")];
            link.http(base, path, b"POST", &headers, b)
        }
    };
    bearer.zeroize();
    got
}

/// Can the server `s` is signed in at take a transaction?  Asked before every
/// first question and every retry: a server without conditional create would
/// file a repeated send twice (2026-12-23).
fn fhir_capable(link: &mut Link, s: &Session) -> Result<(), SendFail> {
    let Dest::Fhir { base, .. } = &s.entry.dest else {
        return Err(SendFail::NoEntry);
    };
    let path = super::med_remote::under(base, "metadata");
    match fhir_request(link, s, &path, None) {
        Ok(body) => fhir::capable(&body).map_err(SendFail::Lacks),
        Err(LinkFail::Answer) => Err(SendFail::Lacks(fhir::NO_STATEMENT)),
        Err(f) => Err(SendFail::Link(f)),
    }
}

/// The audit result of a step that ended in `f`.
fn fail_row(f: SendFail) -> AuditResult {
    match f {
        SendFail::Link(f) => failed(f),
        _ => AuditResult::Failure,
    }
}

/// The patient `id` as the destination itself knows them, and the sign-in the
/// release may go on with.
fn fhir_patient(
    e: &Entry,
    keys: Keys,
    id: &str,
    user: u32,
    claim: Option<&Claim<'_>>,
) -> Result<(flow::Subject, Session), SendFail> {
    let Dest::Fhir {
        base,
        idsystem,
        authority,
        ..
    } = &e.dest
    else {
        return Err(SendFail::Entry(Bad::NotADestination));
    };
    let running = Running::start().map_err(SendFail::Link)?;
    row_start(user, e);
    let mut link = Link::new(keys, e.trust);
    let path = fhir::patient_path(base, idsystem, id);
    let got = sign_in(&mut link, e).map_err(SendFail::Link).and_then(|s| {
        fhir_capable(&mut link, &s)?;
        match fhir_request(&mut link, &s, &path, None) {
            Ok(body) => Ok((body, s)),
            Err(LinkFail::Answer) => Err(SendFail::Patient(NoPatient::Unreadable)),
            Err(f) => Err(SendFail::Link(f)),
        }
    });
    drop(running);
    let (body, session) = got.inspect_err(|f| row(user, "send/lookup", fail_row(*f), 0))?;
    let list = match authority {
        Some(_) => super::mllpd::with_records(gate::listed),
        None => Some(Vec::new()),
    };
    let Some(list) = list else {
        // The server was asked about this patient all the same.
        row(user, "send/lookup", AuditResult::Failure, 0);
        return Err(SendFail::TryAgain);
    };
    let found = fhir::subject(&body, idsystem, id, authority.as_deref(), &list);
    let result = match &found {
        Err(NoPatient::Unreadable) => AuditResult::Failure,
        _ => AuditResult::Success,
    };
    row(user, "send/lookup", result, usize::from(found.is_ok()));
    let found = found.map_err(|e| {
        SendFail::Patient(claim.map_or(e, |c| fhir::for_claim(e, c, &body, idsystem, id)))
    });
    Ok((found?, session))
}

/// The transaction of a release and what finds it in the EHR.
fn fhir_body(r: &Release, e: &Entry) -> Result<(Vec<u8>, String), SendFail> {
    // `Patient/7` is another person on another server.
    if !STATE.lock().session.as_ref().is_some_and(|s| s.entry == *e) {
        return Err(SendFail::Changed);
    }
    let ids = fhir::uuids(&super::crypto::random_bytes(16 * r.readings.len().max(1)));
    // No device identity: only the Admin's label leaves this device.
    let body = fhir::bundle(r, &ids, "").map_err(SendFail::Message)?;
    Ok((body, fhir::reference(&ids)))
}

/// Post `body`; on the open sign-in when it is one for `e` and still lasts.
fn fhir_deliver(
    e: &Entry,
    keys: Keys,
    body: &[u8],
    readings: usize,
    user: u32,
) -> (Outcome, String) {
    let open = STATE.lock().session.take();
    let Dest::Fhir { base, .. } = &e.dest else {
        return (Outcome::NotSent, message(SendFail::NoEntry));
    };
    let _running = match Running::start() {
        Ok(r) => r,
        Err(f) => return (Outcome::NotSent, message(SendFail::Link(f))),
    };
    row_start(user, e);
    let mut link = Link::new(keys, e.trust);
    let now_ms = wallclock::monotonic_ms();
    let open = open.filter(|s| s.entry == *e && fhir::token_lasts(s.until_ms, now_ms));
    // A retry comes without a session, so its server is asked again.
    let signed_in = match open {
        Some(s) => Ok(s),
        None => sign_in(&mut link, e)
            .map_err(SendFail::Link)
            .and_then(|s| fhir_capable(&mut link, &s).map(|()| s)),
    };
    let session = match signed_in {
        Ok(s) => s,
        // The results were not part of any request yet, whatever
        // `may_have_arrived` says about the sign-in.
        Err(f) => {
            row(user, "send/deliver", fail_row(f), readings);
            return (Outcome::NotSent, message(f));
        }
    };
    let path = fhir::transaction_path(base);
    let got = fhir_request(&mut link, &session, &path, Some(body));
    // Directly after the call that carried the results.
    let arrived = link.may_have_arrived();
    let outcome = fhir::outcome(got.as_deref().map_err(|f| *f), arrived, readings);
    let result = match &outcome {
        Outcome::Accepted => AuditResult::Success,
        Outcome::Refused(_) => AuditResult::Denied,
        _ => AuditResult::Failure,
    };
    row(user, "send/deliver", result, readings);
    let why = got.err().map(|f| message(SendFail::Link(f)));
    (outcome, why.unwrap_or_default())
}

/// Sign in and read what the server can do; no patient, no result.
fn fhir_test(e: &Entry, keys: Keys, user: u32) -> Result<&'static str, SendFail> {
    let running = Running::start().map_err(SendFail::Link)?;
    row_start(user, e);
    let mut link = Link::new(keys, e.trust);
    let fit = sign_in(&mut link, e)
        .map_err(SendFail::Link)
        .and_then(|s| fhir_capable(&mut link, &s));
    drop(running);
    // Asked for is not granted.
    let fit = fit.and_then(|()| match link.granted() {
        Some(g) if !fhir::may_create(g) => Err(SendFail::Lacks(fhir::NO_CREATE_SCOPE)),
        g => Ok(g.is_some()),
    });
    let result = fit.map_or_else(fail_row, |_| AuditResult::Success);
    row(user, "send/test", result, 0);
    fit.map(|named| {
        if named {
            "connected; the server accepts the sign-in and takes results, none was sent"
        } else {
            "connected; the server accepts the sign-in and says it can take results, but not whether this device may send them; none was sent"
        }
    })
}

/// Everything that can be checked before a server is asked: the destination
/// and its patient server.
fn ready(
    s: &mut State,
    dest: &str,
    codes: &Codes,
    t: Option<Now>,
) -> Result<(Entry, Option<Entry>), SendFail> {
    s.files()?;
    if let Some(t) = t {
        gate::expire(&mut s.outbox, t);
    }
    let have = Have {
        clock: t.is_some(),
        keys: s.keys.is_some(),
        room: s.outbox.has_room(),
        reviewed: codes.reviewed,
    };
    let entry = gate::ready(&s.conf, dest, have)?.clone();
    let lookup = gate::lookup(&s.conf, &entry)?.cloned();
    Ok((entry, lookup))
}

/// The patient `id` as the hospital knows them, and at a FHIR server the
/// sign-in the release goes on with.  With a `claim`, what is wrong with a
/// record is told only when the claim fits that record.
fn find_patient(
    entry: &Entry,
    lookup: Option<&Entry>,
    keys: Keys,
    id: &str,
    user: u32,
    claim: Option<&Claim<'_>>,
) -> Result<(flow::Subject, Option<Session>), SendFail> {
    let Dest::Hl7 { authority, .. } = &entry.dest else {
        let (subject, session) = fhir_patient(entry, keys, id, user, claim)?;
        return Ok((subject, Some(session)));
    };
    // Before any packet, or a busy list would waste the lookup.
    super::mllpd::with_records(|_| ()).ok_or(SendFail::TryAgain)?;
    let found = match lookup {
        Some(pdq) => Some(look_up(pdq, keys, id, user).map_err(|f| match f {
            // Who the others are is not known, so nothing can be compared.
            SendFail::MorePatients if claim.is_some() => SendFail::Patient(NoPatient::OtherPerson),
            f => f,
        })?),
        None => None,
    };
    // Once more: a death may have been reported during the lookup.
    let list = super::mllpd::with_records(gate::listed).ok_or(SendFail::TryAgain)?;
    let subject = flow::subject(id, authority, &list, found.as_deref()).map_err(|e| {
        let heard = |c| e.for_claim(c, &flow::persons(id, authority, &list, found.as_deref()));
        SendFail::Patient(claim.map_or(e, heard))
    });
    Ok((subject?, None))
}

/// What the labelled devices offer at `t`, for one state of the settings.
/// `to` = whom the set is for, `None` while nobody was named.
fn offers_at(
    s: &mut State,
    codes: &Codes,
    records: &[Recorded],
    t: Now,
    to: Option<&To>,
) -> Vec<Offer> {
    s.outbox.forget_below(gate::oldest(records));
    gate::offers(records, &s.conf, codes, t.unix, &s.outbox, to)
}

/// The entry of `dest` as it is now, for [`To`]; empty when it is gone, which
/// is no server at all.
fn server_text(s: &State, dest: &str) -> String {
    gate::approved_text(&s.conf, dest).unwrap_or_default()
}

type Recorded = (DeviceId, Vec<rules::Raw>);

fn records_at(t: Now) -> Vec<Recorded> {
    super::ieee11073d::with_measurements(|store, ms| gate::records(store, t.unix, ms))
}

/// Find the patient and ask the first question.
pub fn start(dest: &str, patient: &str, user: u32) -> Result<Step, SendFail> {
    let codes = codes()?;
    let first = now();
    let (entry, lookup, keys) = {
        let mut s = STATE.lock();
        (s.flow, s.pinned, s.session) = (None, None, None);
        let (entry, lookup) = ready(&mut s, dest, &codes, first)?;
        (entry, lookup, s.keys.clone().ok_or(SendFail::NoKey)?)
    };
    let t = first.ok_or(SendFail::NoClock)?;
    let mode = entry.dest.mode();
    let mode = mode.ok_or(SendFail::Entry(Bad::NotADestination))?;
    // Copied before any packet: the listener runs while this device waits for
    // the hospital, and may drop a device or a reading meanwhile.
    let records = records_at(t);
    let (subject, session) = find_patient(&entry, lookup.as_ref(), keys, patient, user, None)?;
    let t = now().ok_or(SendFail::NoClock)?;
    let mut s = STATE.lock();
    let to = To::new(server_text(&s, &entry.name), &subject);
    let offers = offers_at(&mut s, &codes, &records, t, Some(&to));
    let (open, step) = Flow::start(
        &entry.name,
        mode,
        user,
        subject,
        offers,
        s.conf.offset_min,
        t.unix,
        t.ms,
    );
    s.session = session.filter(|_| open.is_some());
    s.pinned = open.is_some().then_some(entry);
    s.flow = open;
    Ok(step)
}

// ── A release for an app or the agent (2026-12-24) ──────────────────────────

fn may_send(right: Right) -> Result<(), SendFail> {
    match right {
        Right::Send | Right::Unattended => Ok(()),
        Right::Ask | Right::Search => Err(SendFail::NotAllowed),
    }
}

/// What could be sent to the server of `pass` now.  Asks no server and
/// leaves an open release alone.
pub fn offered(pass: &Pass) -> Result<Vec<Offer>, SendFail> {
    may_send(pass.right())?;
    let codes = codes()?;
    let first = now();
    ready(&mut STATE.lock(), pass.server(), &codes, first)?;
    let t = first.ok_or(SendFail::NoClock)?;
    let records = records_at(t);
    Ok(offers_at(&mut STATE.lock(), &codes, &records, t, None))
}

/// Look the patient up and hold the three things the app said against the
/// hospital's record.  One counted call is one try, whatever comes of it:
/// that is why `call` is used up.  [`named`] goes on.
pub fn prepare(call: Counted, claim: &Claim<'_>) -> Result<Flow, SendFail> {
    let app = App {
        user: call.caller().user(),
        hash: call.hash(),
    };
    prepare_for(&call, app, claim)
        // One word for every reason: a row must not say what did not fit.
        .inspect_err(|f| {
            let result = if f.is_fault() {
                AuditResult::Failure
            } else {
                AuditResult::Denied
            };
            app_row(app, "send/app-refused", result);
        })
}

fn prepare_for(call: &Counted, app: App, claim: &Claim<'_>) -> Result<Flow, SendFail> {
    may_send(call.right())?;
    if !claim.whole() {
        return Err(SendFail::Patient(NoPatient::OtherPerson));
    }
    let codes = codes()?;
    let first = now();
    let (entry, lookup, keys) = {
        let mut s = STATE.lock();
        (s.flow, s.pinned, s.session) = (None, None, None);
        let (entry, lookup) = ready(&mut s, call.server(), &codes, first)?;
        (entry, lookup, s.keys.clone().ok_or(SendFail::NoKey)?)
    };
    let mode = entry.dest.mode();
    let mode = mode.ok_or(SendFail::Entry(Bad::NotADestination))?;
    let (subject, session) = find_patient(
        &entry,
        lookup.as_ref(),
        keys,
        claim.id,
        app.user,
        Some(claim),
    )?;
    flow::claim_fits(claim, &subject).map_err(SendFail::Patient)?;
    let open = Flow::prepared(&entry.name, mode, app, subject, wallclock::monotonic_ms());
    let mut s = STATE.lock();
    s.session = session;
    s.pinned = Some(entry);
    Ok(open)
}

/// Which readings of one device.
#[derive(Clone, Copy)]
pub enum Pick<'a> {
    /// By the record numbers [`offered`] gave.
    Numbers(&'a [u64]),
    /// All that can be sent now: the agent chooses none.
    All,
}

/// Choose the readings of `device` out of what the store holds now, not out
/// of what [`offered`] once said.  The number: readings of the device that
/// could go and were not chosen.  `stayed` gets the values that do not go
/// along ([`gate::stayed`]), also when there is nothing to choose.
fn named(
    open: Flow,
    device: &str,
    pick: Pick<'_>,
    stayed: &mut (Stayed, usize),
) -> Result<(Flow, usize), SendFail> {
    let codes = codes()?;
    let t = now().ok_or(SendFail::NoClock)?;
    let app = open.app();
    let records = records_at(t);
    let (offers, offset_min) = {
        let mut s = STATE.lock();
        let to = open.to(server_text(&s, open.dest()));
        let offers = offers_at(&mut s, &codes, &records, t, Some(&to));
        (offers, s.conf.offset_min)
    };
    let of = || offers.iter().filter(|o| o.device.short() == device);
    let own = || of().flat_map(|o| &o.readings);
    *stayed = of()
        .next()
        .map_or_else(Default::default, |o| gate::stayed(&o.left));
    let all: Vec<u64>;
    let numbers = match pick {
        Pick::Numbers(n) => n,
        Pick::All => {
            all = own().filter_map(|r| r.numbers.first().copied()).collect();
            &all
        }
    };
    let dropped = own()
        .filter(|r| !r.numbers.iter().any(|n| numbers.contains(n)))
        .count();
    let got = open.named(offers, offset_min, (t.unix, t.ms), device, numbers);
    got.map_err(|flow::NotOffered| {
        if let Some(app) = app {
            app_row(app, "send/app-not-offered", AuditResult::Denied);
        }
        SendFail::NotOffered
    })
    .map(|f| (f, dropped))
}

/// What an app hears of one call ([`app_send`]).
pub enum AppSent {
    /// With what stayed behind when nobody looked at the agent's set.
    Done(Sent, Stayed),
    /// The gate said no; nothing was sent.
    NotAllowed(String),
    /// A reading cannot be sent; nothing was sent.  With what stayed behind
    /// (`med_ask::nothing_to_send`), for the agent without a person only.
    NotOffered(Stayed, usize),
}

/// What the agent's reasons rest on (`med_ask::justify`): the set as it would
/// go out now.  `dropped`: readings that could go and were not chosen.
fn facts(open: &Flow, came: Came, dropped: usize) -> Facts {
    let labels = conf().labels;
    let same = labels
        .iter()
        .filter(|(_, l)| l.eq_ignore_ascii_case(open.label()));
    // Both from one list, the one the set itself was made of.
    let (stayed, other) = gate::stayed(open.left());
    Facts {
        came,
        devices_with_label: same.count(),
        unstamped: usize::from(!open.all_stamped()),
        stayed,
        left_out: dropped + other,
    }
}

/// One send of an app or of the agent, from the gate to the outcome.
/// `head` = the panel's first lines: who asks.  `came` is about the agent
/// only.
pub fn app_send(
    right: Right,
    server: &str,
    claim: &Claim<'_>,
    device: &str,
    pick: Pick<'_>,
    mut head: Vec<String>,
    came: Came,
) -> AppSent {
    let no = |n| AppSent::NotAllowed(super::med_app_svc::explain(n, right, server));
    let call = match app_gate(right, server).and_then(count) {
        Ok(c) => c,
        Err(n) => return no(n),
    };
    let (standing, alone, agent) = (call.standing(), call.alone(), call.is_agent());
    let user = call.caller().user();
    let mut left = <(Stayed, usize)>::default();
    let picked = prepare(call, claim).and_then(|f| named(f, device, pick, &mut left));
    // A person sees on the panel what does not go along.
    if !matches!(alone, Alone::Agent(_)) {
        left = Default::default();
    }
    let (mut stayed, other) = left;
    let count_rows = |s: Stayed| {
        for (what, n) in s.rows() {
            row(user, what, AuditResult::Success, n);
        }
    };
    let (open, dropped) = match picked {
        Ok(f) => f,
        Err(f) => {
            drop_session();
            return match f {
                SendFail::NotOffered => {
                    count_rows(stayed);
                    AppSent::NotOffered(stayed, other)
                }
                f => AppSent::Done(not_sent(server, message(f)), Stayed::default()),
            };
        }
    };
    let app = open.app();
    // An app's approval is enough; the agent says first why no person is
    // needed, from what the device knows now.  A doubt asks a person.
    let decided = |word| {
        if let Some(app) = app {
            app_row(app, word, AuditResult::Success);
        }
    };
    let proof = match alone {
        Alone::No => None,
        Alone::App(proof) => Some(proof),
        Alone::Agent(a) => match a.justify(&facts(&open, came, dropped)) {
            Ok((proof, why)) => {
                decided(JUSTIFIED);
                count_rows(stayed);
                med_link::tell("The agent sends these results; nobody checks them:");
                for l in open.lines(wallclock::monotonic_ms()) {
                    med_link::tell(&l);
                }
                med_link::tell("Why no yes is needed:");
                why.iter().for_each(|l| med_link::tell(l));
                Some(proof)
            }
            Err(doubt) => {
                decided(doubt.row());
                head.push(alloc::format!(
                    "A person has to confirm it: {}.",
                    Doubt::as_str(doubt)
                ));
                stayed = Stayed::default();
                None
            }
        },
    };
    let asked = proof.is_none();
    let released = match proof {
        Some(proof) => open
            .unattended(&proof, wallclock::monotonic_ms())
            .map_err(flow::NotReleased::as_str),
        None => panel::ask(open, head),
    };
    let r = match released {
        Ok(r) => r,
        Err(why) => {
            drop_session();
            if let Some(app) = app {
                app_row(app, "send/app-cancelled", AuditResult::Denied);
            }
            return AppSent::Done(not_sent(server, why.into()), stayed);
        }
    };
    if let Err(n) = standing.holds() {
        drop_session();
        if asked {
            let why = "Nothing was sent: the approval was taken back or changed meanwhile.";
            med_link::tell(why);
            panel::outcome(why);
        }
        return no(n);
    }
    let sent = release(r);
    if asked {
        // The panel ended with "confirmed", which is no outcome.
        panel::outcome(&super::med_send_cli::told(&sent, false));
        // The agent's caller says it itself.
        if !agent {
            super::med_send_cli::tell(&sent, false, &mut crate::drivers::uart::Uart::new());
        }
    }
    AppSent::Done(sent, stayed)
}

/// The sign-in at the server and the entry belong to one release.
fn drop_session() {
    let mut s = STATE.lock();
    (s.pinned, s.session) = (None, None);
}

fn not_sent(server: &str, why: String) -> Sent {
    Sent {
        outcome: Outcome::NotSent,
        reference: String::new(),
        why,
        dest: server.into(),
        mode: conf().mode_of(server),
        n: 0,
    }
}

/// The row of an app that looked at what could be sent.
pub fn offered_row(pass: &Pass) {
    audit_log(
        pass.user(),
        AuditAction::MedStream,
        "send/app-offered",
        AuditResult::Success,
        pass.hash(),
    );
    keep_rows();
}

/// The line typed after a question, as typed.  [`Step::Send`] goes to
/// [`release`].
#[must_use]
pub fn answer(line: &str) -> Step {
    let mut s = STATE.lock();
    let Some(open) = s.flow.take() else {
        // Dropped by `drop_expired`.
        let why = gate::Question::Results.expired();
        return Step::Ended(why.unwrap_or_default().into());
    };
    let (open, step) = open.answer(line, wallclock::monotonic_ms());
    s.flow = open;
    step
}

/// Idle: a question nobody answered must not keep a patient's data in memory.
pub fn drop_expired() {
    let mut s = STATE.lock();
    let now_ms = wallclock::monotonic_ms();
    s.flow.take_if(|f| f.expired(now_ms));
    // Also after an answer that ended the release.
    if s.flow.is_none() {
        s.session = None;
    }
}

/// What became of one try.
pub struct Sent {
    pub outcome: Outcome,
    /// Our MSH-10 or the first Observation's identifier; empty when there was
    /// no message.
    pub reference: String,
    /// Why it was not sent.
    pub why: String,
    pub dest: String,
    pub mode: Mode,
    pub n: u32,
}

/// Send `body` to the destination and read what the receiver says.
fn deliver(
    e: &Entry,
    keys: Keys,
    body: &[u8],
    control: &str,
    readings: usize,
    user: u32,
) -> (Outcome, String) {
    let Dest::Hl7 { host, port, .. } = &e.dest else {
        return fhir_deliver(e, keys, body, readings, user);
    };
    let (got, arrived) = exchange(e, keys, host, *port, body, user);
    let outcome = gate::hl7_outcome(got.as_deref().ok(), arrived, control);
    let result = match (&outcome, &got) {
        (Outcome::Accepted, _) => AuditResult::Success,
        (Outcome::Refused(_), _) => AuditResult::Denied,
        // No connection was made: no row that a packet left.
        (_, Err(LinkFail::Busy)) => {
            return (outcome, message(SendFail::Link(LinkFail::Busy)));
        }
        _ => AuditResult::Failure,
    };
    row(user, "send/deliver", result, readings);
    let why = got.err().map(|f| message(SendFail::Link(f)));
    (outcome, why.unwrap_or_default())
}

/// The entry and the keys for a try that needs no room in the outbox: the
/// release has it already, a retry takes none.
fn destination(name: &str) -> Result<(Entry, Keys), SendFail> {
    let s = STATE.lock();
    s.files()?;
    let have = Have {
        clock: wallclock::now_unix_secs().is_some(),
        keys: s.keys.is_some(),
        room: true,
        reviewed: reviewed(),
    };
    let e = gate::ready(&s.conf, name, have)?.clone();
    Ok((e, s.keys.clone().ok_or(SendFail::NoKey)?))
}

/// Send what was released.
#[must_use]
pub fn release(r: Release) -> Sent {
    let (app, checked) = (r.app, r.checked);
    let sent = send(r);
    if let Some(app) = app {
        let what = match checked {
            Checked::Clinician(_) => "send/app-confirmed",
            Checked::Nobody => "send/app-unattended",
        };
        let result = match &sent.outcome {
            Outcome::Accepted => AuditResult::Success,
            Outcome::Refused(_) => AuditResult::Denied,
            _ => AuditResult::Failure,
        };
        app_row(app, what, result);
    }
    sent
}

fn send(r: Release) -> Sent {
    let mut sent = Sent {
        outcome: Outcome::NotSent,
        reference: String::new(),
        why: String::new(),
        dest: r.dest.clone(),
        mode: r.mode,
        n: 0,
    };
    let made = destination(&r.dest).and_then(|(e, keys)| {
        gate::pinned(STATE.lock().pinned.take().as_ref(), &e, r.mode)?;
        let (body, reference) = if let Dest::Hl7 { app, facility, .. } = &e.dest {
            let control = control_id();
            let t = now().ok_or(SendFail::NoClock)?;
            let body = med_send_hl7::oru_r01(&r, app, facility, &control, t.unix)
                .map_err(SendFail::Message)?;
            (body, control)
        } else {
            fhir_body(&r, &e)?
        };
        // Last, because from here on `settle` gives the readings back.
        let mut s = STATE.lock();
        if !s.outbox.begin(&r) {
            return Err(SendFail::Taken);
        }
        let to = To::new(server_text(&s, &r.dest), &r.subject);
        Ok((e, keys, body, reference, to))
    });
    let (e, keys, body, control, to) = match made {
        Ok(m) => m,
        Err(f) => {
            sent.why = message(f);
            return sent;
        }
    };
    let user = match (r.checked, r.app) {
        (Checked::Clinician(u), _) => u,
        (Checked::Nobody, app) => app.map_or(u32::MAX, |a| a.user),
    };
    (sent.outcome, sent.why) = deliver(&e, keys, &body, &control, r.readings.len(), user);
    // The clock was set a moment ago and cannot be unset.
    let t = now().unwrap_or(Now {
        unix: 0,
        ms: wallclock::monotonic_ms(),
    });
    let mut s = STATE.lock();
    sent.n = s.outbox.next_n();
    if sent.outcome == Outcome::Unknown {
        s.targets.push(Target {
            n: sent.n,
            entry: e,
            readings: r.readings.len(),
            at_unix: t.unix,
        });
    }
    let stamped = r.readings.iter().any(|x| x.stamped);
    if let Some(ms) = gate::offset_locked_until(r.mode, &sent.outcome, stamped, t) {
        s.offset_locked_ms = s.offset_locked_ms.max(ms);
    }
    let pending = Pending {
        n: sent.n,
        dest: r.dest.clone(),
        mode: r.mode,
        reference: control.clone(),
        body,
        numbers: flow::numbers(&r),
        values: flow::sent_values(&r),
        to: Arc::new(to),
        checked: r.checked,
    };
    gate::settle(&mut s.outbox, pending, &sent.outcome, t);
    drop(s);
    sent.reference = control;
    sent
}

/// The same bytes to the same destination once more.
pub fn retry(n: u32, user: u32) -> Result<Sent, SendFail> {
    let (p, target) = {
        let s = STATE.lock();
        s.files()?;
        if !s.conf.on {
            return Err(SendFail::Off);
        }
        let p = s.outbox.get(n).cloned().ok_or(SendFail::NoPending)?;
        let target = s.targets.iter().find(|t| t.n == n).cloned();
        (p, target.ok_or(SendFail::NoPending)?)
    };
    let (e, keys) = destination(&p.dest).map_err(|f| match f {
        SendFail::NoEntry => SendFail::Moved,
        f => f,
    })?;
    gate::unmoved(&target.entry, &e)?;
    // A retry signs in anew.
    STATE.lock().session = None;
    let (outcome, why) = deliver(&e, keys, &p.body, &p.reference, target.readings, user);
    let mut s = STATE.lock();
    s.outbox.retried(n, &outcome);
    if outcome == Outcome::Accepted {
        s.targets.retain(|t| t.n != n);
    }
    drop(s);
    Ok(Sent {
        outcome,
        reference: p.reference,
        why,
        dest: p.dest,
        mode: p.mode,
        n,
    })
}

/// The clinician checked the EHR: forget send `n`.  Its readings stay used.
pub fn discard(n: u32, user: u32) -> bool {
    let mut s = STATE.lock();
    let done = s.outbox.discard(n);
    let readings = s
        .targets
        .iter()
        .find(|t| t.n == n)
        .map_or(0, |t| t.readings);
    s.targets.retain(|t| t.n != n);
    drop(s);
    if done {
        row(user, "send/discard", AuditResult::Success, readings);
    }
    done
}

/// Reach the server with both certificates and send no message.
pub fn test(name: &str, user: u32) -> Result<&'static str, SendFail> {
    let clock = wallclock::now_unix_secs().is_some();
    let (e, keys) = {
        let s = STATE.lock();
        s.files()?;
        let e = gate::testable(&s.conf, name, clock, s.keys.is_some())?.clone();
        (e, s.keys.clone().ok_or(SendFail::NoKey)?)
    };
    let (Dest::Hl7 { host, port, .. } | Dest::Pdq { host, port, .. }) = &e.dest else {
        return fhir_test(&e, keys, user);
    };
    let running = Running::start().map_err(SendFail::Link)?;
    row_start(user, &e);
    let got = Link::new(keys, e.trust).handshake(host, *port);
    drop(running);
    row(
        user,
        "send/test",
        got.map_or_else(failed, |()| AuditResult::Success),
        0,
    );
    got.map_err(SendFail::Link)?;
    Ok("connected; both certificates were accepted, no message was sent")
}

// ── Unconfirmed sends ───────────────────────────────────────────────────────

#[must_use]
pub fn unconfirmed() -> usize {
    STATE.lock().outbox.unconfirmed()
}

/// One unconfirmed send, without patient data.
pub struct Open {
    pub n: u32,
    pub dest: String,
    pub mode: Mode,
    pub readings: usize,
    pub at_unix: u64,
    pub reference: String,
    pub checked: Checked,
}

#[must_use]
pub fn open_sends() -> Vec<Open> {
    let s = STATE.lock();
    s.targets
        .iter()
        .filter_map(|t| {
            let p = s.outbox.get(t.n)?;
            Some(Open {
                n: t.n,
                dest: p.dest.clone(),
                mode: p.mode,
                readings: t.readings,
                at_unix: t.at_unix,
                reference: p.reference.clone(),
                checked: p.checked,
            })
        })
        .collect()
}

/// `ca=`/`leaf=` and the first bytes of the fingerprint.
#[must_use]
pub fn trust_line(t: Trust) -> String {
    let (how, f) = match t {
        Trust::Ca(f) => ("ca", f),
        Trust::Leaf(f) => ("leaf", f),
    };
    alloc::format!("{how}={}..", med_remote::hex(&f[..8]))
}
