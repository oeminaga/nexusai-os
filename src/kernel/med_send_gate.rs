//! `medical send` (2026-12-23): who may do what, in which order a send is
//! checked, what the stores hold for it, and how its outcome is told.
//!
//! Pure leaf between `med_send` / `med_send_flow` (the rules) and
//! `med_send_svc` / `med_send_cli` (network, files, console), so that the
//! host tests reach the decisions: no clock, lock, file, network or console.

use super::hl7_store;
use super::ieee11073_obs as obs;
use super::med_ask::Stayed;
pub use super::med_remote::Stored;
use super::med_remote::{self, LinkFail, Unread};
use super::med_send::{
    self as rules, Bad, Before, Codes, Conf, Dest, DeviceId, Entry, Left, Mode, Raw,
};
use super::med_send_flow::{
    Checked, Listed, NoPatient, Offer, Outbox, Outcome, Pending, To, ANSWER_MS,
};
use super::med_send_hl7;
use crate::kernel::time_civil;
use alloc::string::String;
use alloc::vec::Vec;

// ── Who may do what ─────────────────────────────────────────────────────────

/// The role a command needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// What goes into a patient's record is a clinician's decision; an Admin
    /// who is not one cannot make it.
    Clinician,
    Admin,
    Either,
}

impl Need {
    #[must_use]
    pub fn met(self, admin: bool, clinician: bool) -> bool {
        match self {
            Self::Clinician => clinician,
            Self::Admin => admin,
            Self::Either => admin || clinician,
        }
    }
}

/// `None` = not a command that needs a sign-in (or not a command).
#[must_use]
pub fn need(verb: &str) -> Option<Need> {
    match verb {
        "results" | "retry" | "discard" => Some(Need::Clinician),
        "on" | "off" | "add" | "remove" | "key" | "utc-offset" | "device" | "reset" => {
            Some(Need::Admin)
        }
        "test" => Some(Need::Either),
        _ => None,
    }
}

// ── The order of the checks ─────────────────────────────────────────────────

/// Why nothing was asked or sent.  Holds no patient data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendFail {
    /// [`Stored`]: the device does not know what an Admin entered.
    SettingsUnreadable,
    KeysUnreadable,
    Unmounted,
    Off,
    NoClock,
    NoEntry,
    Entry(Bad),
    /// Too many sends whose outcome nobody knows.
    Full,
    NoKey,
    /// `lookup=` names no patient query server.
    NoLookup,
    /// The FHIR server lacks this; a send there could not be made safely.
    Lacks(&'static str),
    MissingScope(&'static str),
    /// The admission list is locked for a moment.  Never "not on the list".
    TryAgain,
    /// The patient server holds more than it sent.
    MorePatients,
    Patient(NoPatient),
    NoPending,
    /// The destination is not the one the first copy went to.
    Moved,
    /// The entry is a test one now and was not when the clinician said yes,
    /// or the other way round.
    ModeChanged,
    /// Anything else of the entry changed since the patient was looked up.
    Changed,
    /// An app named a reading that is not offered now (2026-12-24).
    NotOffered,
    /// Another release sent a reading of this one since, or is sending it.
    Taken,
    /// The call was let through for something else than sending.
    NotAllowed,
    /// The message could not be made.
    Message(&'static str),
    Link(LinkFail),
}

impl SendFail {
    /// Something did not work, and the call itself was in order: `Failure` in
    /// an audit row, not `Denied` (2026-12-24).
    #[must_use]
    pub fn is_fault(self) -> bool {
        matches!(self, Self::Link(_) | Self::TryAgain | Self::Full)
    }

    /// `Link` has its texts in `med_remote_svc`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SettingsUnreadable => {
                "the saved settings could not be read; restart the device, or start over without them: medical send reset --by ..."
            }
            Self::KeysUnreadable => {
                "the saved keys could not be read; restart the device, or make new ones for the hospital to register: medical send key renew --by ..."
            }
            Self::Unmounted => {
                "the file system did not mount, so the saved settings and keys are not known; restart the device (fs check says more)"
            }
            Self::Off => "switched off (medical send on --by ...)",
            Self::NoClock => "device clock not set (time sync)",
            Self::NoEntry => "no such entry (medical send list)",
            Self::Entry(b) => b.as_str(),
            Self::Full => {
                "too many unconfirmed or recent sends; check them first (medical send status)"
            }
            Self::NoKey => "no key yet (medical send key --by ...)",
            Self::NoLookup => "the pdq entry named in lookup= does not exist",
            Self::MissingScope(s) | Self::Lacks(s) => s,
            Self::TryAgain => "the admission list is busy, try again",
            Self::MorePatients => "the patient server has more patients for this ID than it sent",
            Self::Patient(p) => p.as_str(),
            Self::NoPending => "no unconfirmed send with that number (medical send status)",
            Self::Moved => {
                "the destination was changed or removed since the first try; check the EHR, then medical send discard <n>"
            }
            Self::ModeChanged => {
                "the entry was changed between test and production after the question; start again"
            }
            Self::Changed => "the destination was changed after the patient was looked up",
            Self::NotOffered => {
                "a reading is not offered: older than 15 minutes, already sent, of another device, or named twice"
            }
            Self::Taken => "a reading was sent, or is being sent, by another release; start again",
            Self::NotAllowed => "this call may not send results",
            Self::Message(m) => m,
            Self::Link(LinkFail::Busy) => {
                "another exchange with a hospital's server is running, try again"
            }
            Self::Link(_) => "no connection to the server",
        }
    }
}

impl From<Unread> for SendFail {
    fn from(u: Unread) -> Self {
        match u {
            Unread::Settings => Self::SettingsUnreadable,
            Unread::Keys => Self::KeysUnreadable,
            Unread::Unmounted => Self::Unmounted,
        }
    }
}

/// The first check of every send, retry and test.
pub fn files(settings: Stored, keys: Stored, on: bool) -> Result<(), SendFail> {
    Ok(med_remote::files(settings, keys, on)?)
}

/// Before any change of the settings.
pub fn may_change(settings: Stored) -> Result<(), SendFail> {
    Ok(med_remote::may_change(settings)?)
}

/// Before `key`.  `renew` is the Admin's word to replace what is there.
pub fn may_make_keys(keys: Stored, renew: bool) -> Result<(), SendFail> {
    Ok(med_remote::may_make_keys(keys, renew)?)
}

/// A refused server certificate.  Without "nothing was sent": after a retry
/// the first copy may have arrived.
#[must_use]
pub fn cert_refused(why: &str) -> String {
    alloc::format!("the server's certificate was refused ({why})")
}

/// What the device has, for [`ready`].
#[derive(Clone, Copy, Debug)]
pub struct Have {
    pub clock: bool,
    pub keys: bool,
    /// [`Outbox::has_room`]; a retry needs none.
    pub room: bool,
    /// The code table is signed by the clinical reviewer.
    pub reviewed: bool,
}

fn find<'a>(c: &'a Conf, name: &str) -> Result<&'a Entry, SendFail> {
    let found = c.entries.iter().find(|e| e.name == name);
    found.ok_or(SendFail::NoEntry)
}

/// The destination `name`, when everything that needs no network is right.
/// The switch comes first: a device that is off says nothing about its
/// entries, its keys or its unconfirmed sends.
pub fn ready<'a>(c: &'a Conf, name: &str, have: Have) -> Result<&'a Entry, SendFail> {
    if !c.on {
        return Err(SendFail::Off);
    }
    if !have.clock {
        return Err(SendFail::NoClock);
    }
    let e = find(c, name)?;
    rules::may_send(e, c, have.reviewed).map_err(SendFail::Entry)?;
    if !have.room {
        return Err(SendFail::Full);
    }
    if !have.keys {
        return Err(SendFail::NoKey);
    }
    Ok(e)
}

/// The release goes to the entry the patient was looked up for, or nowhere:
/// an Admin may have entered another system or another certificate since.
pub fn pinned(at_start: Option<&Entry>, e: &Entry, mode: Mode) -> Result<(), SendFail> {
    // The clinician said yes to a test or to the real thing.
    if e.dest.mode() != Some(mode) {
        return Err(SendFail::ModeChanged);
    }
    if at_start != Some(e) {
        return Err(SendFail::Changed);
    }
    Ok(())
}

/// The same for a retry and the entry of its first try.
pub fn unmoved(first: &Entry, e: &Entry) -> Result<(), SendFail> {
    if first != e {
        return Err(SendFail::Moved);
    }
    Ok(())
}

/// The patient query server `e` names.  `lookup=` was the Admin's word, so a
/// name that leads nowhere is an error, also in test mode: the admission list
/// must not silently stand in for it.
pub fn lookup<'a>(c: &'a Conf, e: &Entry) -> Result<Option<&'a Entry>, SendFail> {
    let Dest::Hl7 {
        lookup: Some(name), ..
    } = &e.dest
    else {
        return Ok(None);
    };
    c.entries
        .iter()
        .find(|x| x.name == *name && matches!(x.dest, Dest::Pdq { .. }))
        .map(Some)
        .ok_or(SendFail::NoLookup)
}

/// What an approval of an app (`med_app`) is bound to: the entry with its
/// `mode`, and the patient server it names, because that one decides whose
/// results they are.  `None`: no such entry, one that receives no results, or
/// one whose patient server is gone (2026-12-24).
#[must_use]
pub fn approved_text(c: &Conf, name: &str) -> Option<String> {
    let e = find(c, name).ok()?;
    e.dest.mode()?;
    let mut out = rules::render_entry(e);
    if let Some(l) = lookup(c, e).ok()? {
        out.push('\n');
        out.push_str(&rules::render_entry(l));
    }
    Some(out)
}

/// `medical send test`: may this entry be tried at all.
pub fn testable<'a>(
    c: &'a Conf,
    name: &str,
    clock: bool,
    keys: bool,
) -> Result<&'a Entry, SendFail> {
    if !c.on {
        return Err(SendFail::Off);
    }
    if !clock {
        return Err(SendFail::NoClock);
    }
    let e = find(c, name)?;
    if let Dest::Fhir { scope, .. } = &e.dest {
        // The entry may hold one kind only; a send needs both.
        if !scope.contains("system/Patient.") {
            return Err(SendFail::MissingScope(
                "scope= has no system/Patient scope: the patient could not be looked up",
            ));
        }
        if !scope.contains("system/Observation.") {
            return Err(SendFail::MissingScope(
                "scope= has no system/Observation scope: results could not be created",
            ));
        }
    }
    if !keys {
        return Err(SendFail::NoKey);
    }
    Ok(e)
}

// ── What the stores hold ────────────────────────────────────────────────────

/// Copies of the kept 11073 records per device, in order of arrival.
/// `now_unix` and `now_ms` are the same moment: the time of receipt is the
/// uptime counted back from it, so a clock set later does not shift it.
#[must_use]
pub fn records(store: &obs::Store, now_unix: u64, now_ms: u64) -> Vec<(DeviceId, Vec<Raw>)> {
    let raw = |r: &obs::Rec| {
        let mut value = String::new();
        let _ = obs::fmt_value(r.obs.value, &mut value);
        Raw {
            number: r.number,
            report: r.report,
            handle: r.obs.handle,
            person: r.obs.person,
            code: r.obs.code,
            unit: r.obs.unit,
            value,
            finite: matches!(r.obs.value, obs::Value::Num { .. }),
            time: r.obs.time,
            bad_stamp: r.obs.bad_stamp,
            rx_unix: now_unix.saturating_sub(now_ms.saturating_sub(r.rx_ms) / 1000),
        }
    };
    store
        .agents()
        .map(|a| {
            let id = DeviceId {
                peer: a.peer,
                sys_id: a.sys_id,
            };
            let mut all: Vec<Raw> = a.recent().map(raw).collect();
            all.reverse();
            (id, all)
        })
        .collect()
}

/// The smallest record number any device still has, labelled or not
/// (`Outbox::forget_below`).
#[must_use]
pub fn oldest(records: &[(DeviceId, Vec<Raw>)]) -> u64 {
    let all = records.iter().flat_map(|(_, r)| r);
    all.map(|r| r.number).min().unwrap_or(u64::MAX)
}

/// The whole admission list: present and discharged stays.
#[must_use]
pub fn listed(store: &hl7_store::Store) -> Vec<Listed> {
    let one = |b: &hl7_store::Bed, discharged| Listed {
        patient: b.patient.clone(),
        visit: b.visit.visit_number.as_str().unwrap_or("").into(),
        discharged,
    };
    let present = store.census().iter().map(|b| one(b, false));
    present
        .chain(store.discharged().map(|b| one(b, true)))
        .collect()
}

/// A stamped value of `r` went to a production EHR, or may have.  Only when
/// all of them surely did, for this patient at this server, is `r` already
/// sent.
fn sent_before(o: &Outbox, of: &Offer, r: &rules::Reading, to: Option<&To>) -> Option<Left> {
    if !r.stamped {
        return None;
    }
    let of = |p: &rules::Part| o.before_reading(&of.device, p.mdc, &p.value, r.at_unix, to);
    let parts: Vec<Option<Before>> = r.parts.iter().map(of).collect();
    if parts.iter().all(Option::is_none) {
        return None;
    }
    let sure = parts.iter().all(|b| *b == Some(Before::Accepted));
    Some(if sure { Left::Used } else { Left::Unsure })
}

/// What was left out of a set, apart by whether it can matter to anybody
/// (owner, 2026-12-24): a reading that is in the EHR and one that is too old
/// to be sent are settled.  The number: everything else, which a person has
/// to look at.
#[must_use]
pub fn stayed(left: &[(Left, usize)]) -> (Stayed, usize) {
    let (mut settled, mut open) = (Stayed::default(), 0);
    for (why, n) in left {
        match why {
            Left::Used => settled.sent += n,
            Left::Old => settled.old += n,
            // By name: a new reason has to be put on one side on purpose.
            Left::Clock
            | Left::BadStamp
            | Left::NoOffset
            | Left::NotANumber
            | Left::Person
            | Left::NoCode
            | Left::HalfPressure
            | Left::Unsure
            | Left::Repeat => open += n,
        }
    }
    (settled, open)
}

/// What the labelled devices have to offer.  Besides the record numbers
/// (`offered`), a stamped value that was sent before is left out by its
/// content: a device that uploads it again gives it a new number.  `to` =
/// whom the set is for; without it nothing is called already sent.
#[must_use]
pub fn offers(
    records: &[(DeviceId, Vec<Raw>)],
    c: &Conf,
    codes: &Codes,
    now_unix: u64,
    outbox: &Outbox,
    to: Option<&To>,
) -> Vec<Offer> {
    let mut out = Vec::new();
    for (device, label) in &c.labels {
        let Some((_, raw)) = records.iter().find(|(d, _)| d == device) else {
            continue;
        };
        // The content first: the record that was sent may be gone from the
        // store, and a copy that is too old to be offered is not looked at
        // again below.
        let open = |r: &Raw| {
            let of = |(mdc, at)| outbox.before_reading(device, mdc, &r.value, at, to);
            rules::known_by(r, c.offset_min).and_then(of) == Some(Before::Unsure)
        };
        let open: Vec<u64> = raw.iter().filter(|r| open(r)).map(|r| r.number).collect();
        let used = |n| match outbox.before(n, to) {
            _ if open.contains(&n) => Some(Before::Unsure),
            known => known,
        };
        let (readings, left) = rules::offered(raw, codes, c.offset_min, now_unix, &used);
        let mut offer = Offer {
            device: *device,
            label: label.clone(),
            readings: Vec::new(),
            left,
        };
        for r in readings {
            match sent_before(outbox, &offer, &r, to) {
                Some(why) => rules::add(&mut offer.left, why, r.numbers.len()),
                None => offer.readings.push(r),
            }
        }
        out.push(offer);
    }
    out
}

// ── Outcomes ────────────────────────────────────────────────────────────────

/// The clock and the uptime of one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    pub unix: u64,
    pub ms: u64,
}

/// What became of an `ORU^R01`.  `answer` is the content of one whole MLLP
/// frame, `None` for everything else; `arrived` is `Link::may_have_arrived`.
#[must_use]
pub fn hl7_outcome(answer: Option<&[u8]>, arrived: bool, control: &str) -> Outcome {
    match answer {
        Some(a) => med_send_hl7::read_ack(a, control),
        None if arrived => Outcome::Unknown,
        None => Outcome::NotSent,
    }
}

/// Forget what no longer needs remembering.  Before `Outbox::has_room`.
/// Uptime, not Unix time: both are `u64`, so only this one place chooses.
pub fn expire(o: &mut Outbox, now: Now) {
    o.expire(now.ms);
}

/// Enter the outcome of a first try.
pub fn settle(o: &mut Outbox, p: Pending, outcome: &Outcome, now: Now) {
    o.first(p, outcome, now.ms);
}

/// How long `utc-offset` stays locked after a production send: as long as the
/// outbox knows the stamped values, whose stamps were read with it.  With
/// another offset an uploaded copy would look like a new measurement.  30
/// minutes there, and a stamp may be 5 minutes ahead.
const OFFSET_LOCK_MS: u64 = 35 * 60 * 1000;

/// Until when (uptime) this send locks the offset.
#[must_use]
pub fn offset_locked_until(mode: Mode, outcome: &Outcome, stamped: bool, now: Now) -> Option<u64> {
    let filed = matches!(outcome, Outcome::Accepted | Outcome::Unknown);
    (mode == Mode::Production && filed && stamped).then(|| now.ms.saturating_add(OFFSET_LOCK_MS))
}

// ── What is shown ───────────────────────────────────────────────────────────

/// `10:45`, or `10:45Z` while no `utc-offset` is set.
#[must_use]
pub fn clock(unix: u64, offset_min: Option<i16>) -> String {
    let shift = i64::from(offset_min.unwrap_or(0)) * 60;
    let t = time_civil::civil_from_unix(unix.saturating_add_signed(shift));
    let z = if offset_min.is_some() { "" } else { "Z" };
    alloc::format!("{:02}:{:02}{z}", t.hour, t.minute)
}

/// One unconfirmed send in `medical send status`.
#[must_use]
pub fn open_line(
    n: u32,
    dest: &str,
    mode: Mode,
    readings: usize,
    at: &str,
    checked: Checked,
) -> String {
    let note = match checked {
        Checked::Clinician(_) => "",
        Checked::Nobody => ", not checked by a person",
    };
    alloc::format!(
        "  {n}  {dest} ({}), {readings} reading(s), {at}{note}",
        mode.as_str()
    )
}

/// One try, as the clinician is told about it.
#[derive(Clone, Copy, Debug)]
pub struct Told<'a> {
    pub dest: &'a str,
    pub outcome: &'a Outcome,
    /// Why it was not sent.
    pub why: &'a str,
    /// Our MSH-10.
    pub reference: &'a str,
    pub at: &'a str,
    pub mode: Mode,
    /// Number of the unconfirmed send.
    pub n: u32,
    pub retry: bool,
}

/// After a retry only acceptance is news: the first copy may be filed
/// whatever happened to the second.
#[must_use]
pub fn told(t: Told<'_>) -> String {
    let (dest, reference, n) = (t.dest, t.reference, t.n);
    let unknown = |and: &str| {
        alloc::format!(
            "NOT CONFIRMED - it may have arrived at {dest}{and}. Reference {reference}. Check the EHR, then medical send retry {n} or medical send discard {n}"
        )
    };
    let line = match (t.outcome, t.retry) {
        (Outcome::Accepted, _) => {
            alloc::format!("ACCEPTED by {dest} at {}. Reference {reference}", t.at)
        }
        (Outcome::Unknown, _) => unknown(""),
        (Outcome::Refused(code), true) => {
            unknown(&alloc::format!("; the retry was refused ({code})"))
        }
        (Outcome::NotSent, true) => unknown(&alloc::format!("; the retry was not sent: {}", t.why)),
        (Outcome::Refused(code), false) => {
            alloc::format!("NOT DELIVERED - refused by {dest} ({code})")
        }
        (Outcome::NotSent, false) => alloc::format!("NOT DELIVERED - {}", t.why),
    };
    match t.mode {
        Mode::Test => alloc::format!("TEST: {line}"),
        Mode::Production => line,
    }
}

/// After `discard`.  A test uses no reading up.
#[must_use]
pub const fn discarded(mode: Mode) -> &'static str {
    match mode {
        Mode::Test => "TEST: discarded",
        Mode::Production => "discarded; its readings are not offered again",
    }
}

/// A question that waits for a typed line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Question {
    /// Which device, which readings, `yes`.
    Results,
    Discard,
    /// `medical app allow ... send-unattended` (2026-12-24).
    Approval,
    /// Another command's sign-in question.
    SignIn,
    Other,
}

impl Question {
    /// Said once when nobody answered.  A sign-in question has no end of its
    /// own: a late answer still counts.
    #[must_use]
    pub fn expired(self) -> Option<&'static str> {
        match self {
            Self::Results => Some("No answer within 2 minutes; nothing was sent."),
            Self::Discard => Some("No answer within 2 minutes; nothing was discarded."),
            Self::Approval => Some("No answer within 2 minutes; nothing was approved."),
            Self::SignIn => Some(
                "No answer within 2 minutes; nothing was changed. The sign-in question is still open.",
            ),
            Self::Other => None,
        }
    }
}

/// What the idle console remembers between two looks.
#[derive(Debug)]
pub struct Idle {
    /// Number and uptime of the last reminder.
    last: (usize, u64),
    /// Since when a question without an end of its own is waiting.
    seen_ms: Option<u64>,
    told: bool,
}

/// What to say now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Say {
    pub expired: Option<&'static str>,
    pub remind: bool,
}

impl Idle {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last: (0, 0),
            seen_ms: None,
            told: false,
        }
    }

    /// `n` sends are unconfirmed.  `question`: the one the console holds, and
    /// the uptime until which it can be answered when it has one.  A question
    /// nobody answered in time is still held, so that a late line is not run
    /// as a command, but it no longer keeps the reminder back.
    pub fn tick(
        &mut self,
        n: usize,
        now_ms: u64,
        typing: bool,
        question: Option<(Question, Option<u64>)>,
    ) -> Say {
        let mut expired = None;
        let mut open = false;
        if let Some((what, until)) = question {
            if typing {
                self.seen_ms = None;
            }
            let seen = *self.seen_ms.get_or_insert(now_ms);
            open = now_ms <= until.unwrap_or(seen.saturating_add(ANSWER_MS));
            if open {
                self.told = false;
            } else if !typing && !self.told {
                self.told = true;
                expired = what.expired();
            }
        } else {
            self.seen_ms = None;
            self.told = false;
        }
        let remind = remind(self.last, n, now_ms, !typing && !open);
        if remind || n == 0 {
            self.last = (n, now_ms);
        }
        Say { expired, remind }
    }
}

/// How often the idle console repeats that sends are unconfirmed.
const REMIND_MS: u64 = 60 * 60 * 1000;

/// Whether to say now that `n` sends are unconfirmed; `last` is the number
/// and the uptime of the last time.  `free`: nobody is typing and no question
/// is open; otherwise it waits, and is not lost.
#[must_use]
fn remind(last: (usize, u64), n: usize, now_ms: u64, free: bool) -> bool {
    free && n > 0 && (n != last.0 || now_ms.saturating_sub(last.1) >= REMIND_MS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hl7_msg;
    use crate::med_send::{codes_parse, parse_entry, CODES_JSON};
    use crate::med_send_flow::{sent_values, Flow, Release, Step, Subject};

    const NOON: u64 = 1_798_027_200; // 2026-12-23T12:00:00Z
    const NOW: Now = Now {
        unix: NOON,
        ms: 9_000_000,
    };
    const ALL: Have = Have {
        clock: true,
        keys: true,
        room: true,
        reviewed: true,
    };

    fn entry(line: &str) -> Entry {
        let line = line.replace("PIN", &format!("ca={}", "ab".repeat(32)));
        parse_entry(&line.split(' ').collect::<Vec<_>>()).expect("entry")
    }

    fn conf() -> Conf {
        Conf {
            on: true,
            offset_min: Some(60),
            entries: vec![
                entry("hl7 ehr h:1 PIN authority=HOSP lookup=mpi mode=production"),
                entry("hl7 try h:2 PIN authority=HOSP"),
                entry("hl7 lost h:3 PIN authority=HOSP lookup=gone"),
                entry("pdq mpi h:4 PIN"),
                entry("fhir web https://h/fhir PIN client=c idsystem=urn:x"),
            ],
            labels: vec![(dev(1), "Cart".into())],
        }
    }

    fn dev(n: u8) -> DeviceId {
        DeviceId {
            peer: [n; 32],
            sys_id: [n; 8],
        }
    }

    #[test]
    fn roles() {
        for v in ["results", "retry", "discard"] {
            assert_eq!(need(v), Some(Need::Clinician), "{v}");
        }
        for v in [
            "on",
            "off",
            "add",
            "remove",
            "key",
            "utc-offset",
            "device",
            "reset",
        ] {
            assert_eq!(need(v), Some(Need::Admin), "{v}");
        }
        assert_eq!(need("test"), Some(Need::Either));
        for v in ["", "status", "list", "Results", "help"] {
            assert_eq!(need(v), None, "{v}");
        }
        let (admin, clinician, other) = ((true, false), (false, true), (false, false));
        for (n, a, c) in [
            (Need::Clinician, false, true),
            (Need::Admin, true, false),
            (Need::Either, true, true),
        ] {
            assert_eq!(n.met(admin.0, admin.1), a);
            assert_eq!(n.met(clinician.0, clinician.1), c);
            assert!(!n.met(other.0, other.1));
        }
    }

    /// Everything is wrong at once; each step mends the reason just given.
    #[test]
    fn checks_come_in_order() {
        let mut c = conf();
        c.on = false;
        let mut have = Have {
            clock: false,
            keys: false,
            room: false,
            reviewed: false,
        };
        let why = |c: &Conf, name: &str, have| ready(c, name, have).map(|_| ()).unwrap_err();
        assert_eq!(why(&c, "none", have), SendFail::Off);
        c.on = true;
        assert_eq!(why(&c, "none", have), SendFail::NoClock);
        have.clock = true;
        assert_eq!(why(&c, "none", have), SendFail::NoEntry);
        assert_eq!(
            why(&c, "ehr", have),
            SendFail::Entry(Bad::NeedsReview),
            "before room and keys"
        );
        have.reviewed = true;
        assert_eq!(why(&c, "ehr", have), SendFail::Full);
        have.room = true;
        assert_eq!(why(&c, "ehr", have), SendFail::NoKey);
        have.keys = true;
        assert_eq!(ready(&c, "ehr", have).map(|e| e.name.as_str()), Ok("ehr"));
        assert_eq!(why(&c, "mpi", ALL), SendFail::Entry(Bad::NotADestination));
        assert!(ready(&c, "web", ALL).is_ok());
        // A test destination needs no reviewed table.
        have.reviewed = false;
        assert!(ready(&c, "try", have).is_ok());
    }

    #[test]
    fn a_changed_entry_gets_nothing() {
        let first = entry("hl7 ehr h:1 PIN authority=HOSP mode=production");
        let to = |e: &Entry| pinned(Some(&first), e, Mode::Production);
        assert_eq!((to(&first), unmoved(&first, &first)), (Ok(()), Ok(())));
        let mut pin = first.clone();
        pin.trust = super::super::med_remote::Trust::Ca([1; 32]);
        for e in [
            pin,
            entry("hl7 ehr h:2 PIN authority=HOSP mode=production"),
            entry("hl7 ehr h:1 PIN authority=ELSE mode=production"),
        ] {
            assert_eq!(to(&e), Err(SendFail::Changed), "{e:?}");
            assert_eq!(unmoved(&first, &e), Err(SendFail::Moved), "{e:?}");
        }
        let test = entry("hl7 ehr h:1 PIN authority=HOSP");
        assert_eq!(to(&test), Err(SendFail::ModeChanged));
        let nothing = pinned(None, &first, Mode::Production);
        assert_eq!(nothing, Err(SendFail::Changed));
    }

    #[test]
    fn a_lookup_that_leads_nowhere_is_an_error() {
        let c = conf();
        let of = |n: &str| lookup(&c, ready(&c, n, ALL).unwrap());
        assert_eq!(of("ehr").unwrap().map(|e| e.name.as_str()), Some("mpi"));
        assert_eq!(of("try"), Ok(None));
        assert_eq!(of("lost"), Err(SendFail::NoLookup));
    }

    #[test]
    fn test_names_the_missing_scope() {
        let mut c = conf();
        assert!(testable(&c, "mpi", true, true).is_ok());
        assert!(testable(&c, "ehr", true, true).is_ok());
        assert_eq!(testable(&c, "ehr", true, false), Err(SendFail::NoKey));
        assert_eq!(testable(&c, "ehr", false, true), Err(SendFail::NoClock));
        assert_eq!(testable(&c, "x", true, true), Err(SendFail::NoEntry));
        assert!(testable(&c, "web", true, true).is_ok());
        for (scope, missing) in [
            ("system/Patient.rs", "Observation"),
            ("system/Observation.c", "Patient"),
        ] {
            c.entries[4] = entry(&format!(
                "fhir web https://h/fhir PIN client=c idsystem=urn:x scope={scope}"
            ));
            let Err(SendFail::MissingScope(text)) = testable(&c, "web", true, true) else {
                panic!("{scope}");
            };
            assert!(text.contains(missing), "{text}");
        }
        c.on = false;
        assert_eq!(testable(&c, "ehr", true, true), Err(SendFail::Off));
    }

    fn o(code: u16, unit: u16, tenths: i32) -> obs::Obs {
        obs::Obs {
            person: obs::NO_PERSON,
            handle: 1,
            code,
            unit,
            value: obs::Value::Num {
                mantissa: tenths,
                exp: -1,
            },
            time: None,
            bad_stamp: false,
        }
    }

    /// 13:00 where the devices are (`conf`).
    fn at_one() -> Option<obs::AbsTime> {
        Some(obs::AbsTime {
            year: 2026,
            month: 12,
            day: 23,
            hour: 13,
            minute: 0,
            second: 0,
            hundredths: 0,
        })
    }

    fn store_of(list: &[(u8, &[obs::Obs], u64)]) -> obs::Store {
        let mut s = obs::Store::new();
        for (d, all, ms) in list {
            let ident = obs::AgentIdent {
                sys_id: [*d; 8],
                dev_config_id: 400,
            };
            s.record(&[*d; 32], ident, all, *ms);
        }
        s
    }

    #[test]
    fn records_keep_digits_order_and_time_of_receipt() {
        let mut nan = o(18458, 2720, 0);
        nan.value = obs::Value::NaN;
        let mut bad = o(19384, 544, 970);
        (bad.bad_stamp, bad.time) = (true, at_one());
        let s = store_of(&[
            (1, &[o(19384, 544, 970), nan], NOW.ms - 61_500),
            (2, &[bad], NOW.ms),
        ]);
        let got = records(&s, NOW.unix, NOW.ms);
        assert_eq!(got.len(), 2);
        let (d, r) = &got[0];
        assert_eq!((*d, r.len()), (dev(1), 2));
        assert_eq!((r[0].value.as_str(), r[0].finite), ("97.0", true));
        assert_eq!((r[0].code, r[0].unit), (19384, 544));
        assert_eq!(r[0].rx_unix, NOW.unix - 61);
        assert!(r[0].number < r[1].number && r[0].report == r[1].report);
        assert!(!r[1].finite);
        let b = &got[1].1[0];
        assert!(b.bad_stamp && b.time.is_some(), "both are kept");
        assert_eq!(oldest(&got), r[0].number, "over all devices");
        assert_eq!(oldest(&[]), u64::MAX);
    }

    fn offers_of(s: &obs::Store, out: &Outbox) -> Vec<Offer> {
        let codes = codes_parse(CODES_JSON).unwrap();
        offers(
            &records(s, NOW.unix, NOW.ms),
            &conf(),
            &codes,
            NOW.unix,
            out,
            Some(&here()),
        )
    }

    fn whose(id: &str) -> Subject {
        Subject {
            id: id.into(),
            authority: "HOSP".into(),
            ..Subject::default()
        }
    }

    fn here() -> To {
        To::new("ehr".into(), &whose("1"))
    }

    /// One release of everything `offers` holds, made the only way there is.
    fn release(offers: Vec<Offer>, mode: Mode) -> Release {
        let all: Vec<String> = (1..=offers[0].readings.len())
            .map(|i| i.to_string())
            .collect();
        let (f, _) = Flow::start(
            "ehr",
            mode,
            7,
            whose("1"),
            offers,
            Some(60),
            NOW.unix,
            NOW.ms,
        );
        let mut f = f.expect("open");
        for line in ["1", &all.join(" ")] {
            f = f.answer(line, NOW.ms).0.expect("open");
        }
        match f.answer("yes", NOW.ms).1 {
            Step::Send(r) => r,
            _ => panic!("not released"),
        }
    }

    fn pending(r: &Release, out: &Outbox) -> Pending {
        Pending {
            n: out.next_n(),
            dest: r.dest.clone(),
            mode: r.mode,
            reference: "NX1".into(),
            body: b"x".to_vec(),
            numbers: r.readings.iter().flat_map(|x| x.numbers.clone()).collect(),
            values: sent_values(r),
            to: alloc::sync::Arc::new(To::new("ehr".into(), &r.subject)),
            checked: r.checked,
        }
    }

    #[test]
    fn a_busy_device_is_no_refusal() {
        for f in [
            SendFail::Link(LinkFail::Busy),
            SendFail::Link(LinkFail::Answer),
            SendFail::TryAgain,
            SendFail::Full,
        ] {
            assert!(f.is_fault(), "{f:?}");
        }
        for f in [
            SendFail::Patient(NoPatient::OtherPerson),
            SendFail::Off,
            SendFail::NotAllowed,
            SendFail::NotOffered,
        ] {
            assert!(!f.is_fault(), "{f:?}");
        }
    }

    /// Before a retry the clinician sees which set nobody looked at; the line
    /// of a confirmed set is as it was.
    #[test]
    fn an_unattended_open_send_says_so() {
        let line = |c| open_line(3, "ehr", Mode::Test, 2, "10:45", c);
        let was = "  3  ehr (test), 2 reading(s), 10:45";
        assert_eq!(line(Checked::Clinician(7)), was);
        assert_eq!(
            line(Checked::Nobody),
            format!("{was}, not checked by a person")
        );
    }

    #[test]
    fn only_labelled_devices_offer() {
        let s = store_of(&[
            (1, &[o(19384, 544, 970)], NOW.ms),
            (2, &[o(19384, 544, 960)], NOW.ms),
        ]);
        let got = offers_of(&s, &Outbox::new());
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].device, got[0].label.as_str()), (dev(1), "Cart"));
        assert_eq!(got[0].readings[0].parts[0].value, "97.0");
        assert!(!got[0].readings[0].stamped);
    }

    /// The device uploads what was sent once more, and its old record is gone.
    #[test]
    fn a_sent_value_is_known_by_its_content() {
        let bp = |code, v| obs::Obs {
            time: at_one(),
            ..o(code, 3872, v)
        };
        let all = [bp(18949, 1200), bp(18950, 800)];
        let first = offers_of(&store_of(&[(1, &all, NOW.ms)]), &Outbox::new());
        assert!(first[0].readings[0].stamped);
        for (mode, outcome, gone) in [
            (Mode::Production, Outcome::Accepted, true),
            (Mode::Production, Outcome::Unknown, true),
            (Mode::Production, Outcome::Refused("AE".into()), false),
            (Mode::Production, Outcome::NotSent, false),
            (Mode::Test, Outcome::Accepted, false),
        ] {
            let mut out = Outbox::new();
            let r = release(first.clone(), mode);
            let p = pending(&r, &out);
            settle(&mut out, p, &outcome, NOW);
            // New numbers: the store has counted on.
            let mut s = store_of(&[(2, &[o(19384, 544, 960)][..], NOW.ms); 5]);
            let ident = obs::AgentIdent {
                sys_id: [1; 8],
                dev_config_id: 700,
            };
            s.record(&[1; 32], ident, &all, NOW.ms);
            let got = offers_of(&s, &out);
            assert_eq!(got[0].readings.is_empty(), gone, "{mode:?}");
            // Both parts are counted, and only an accepted one is "sent".
            let why = match outcome {
                Outcome::Unknown => Left::Unsure,
                _ => Left::Used,
            };
            assert_eq!(got[0].left.contains(&(why, 2)), gone, "{outcome:?}");
            // The lock on the offset covers all of that time.
            let until = offset_locked_until(mode, &outcome, true, NOW);
            assert_eq!(until.is_some(), gone);
            if let Some(ms) = until {
                let late = Now {
                    unix: NOW.unix + (ms - NOW.ms) / 1000,
                    ms,
                };
                let again = &first[0].readings[0];
                // Uptime decides: a clock set anew forgets nothing.
                let before = Now {
                    unix: u64::MAX,
                    ms: ms - 1,
                };
                expire(&mut out, before);
                assert!(
                    sent_before(&out, &first[0], again, None).is_some(),
                    "still known"
                );
                // An open send is remembered longer; a settled one is not.
                expire(&mut out, late);
                let open = outcome == Outcome::Unknown;
                let known = sent_before(&out, &first[0], again, None);
                assert_eq!(known, open.then_some(Left::Unsure));
                out.discard(1);
                expire(&mut out, late);
                assert!(
                    sent_before(&out, &first[0], again, None).is_none(),
                    "expired"
                );
            }
        }
        // Without a stamp there is no content to know again.
        let until = offset_locked_until(Mode::Production, &Outcome::Accepted, false, NOW);
        assert_eq!(until, None);
    }

    /// The whole way of the agent's question, from the store to the count.
    #[test]
    fn a_set_for_somebody_else_leaves_a_doubt() {
        let codes = codes_parse(CODES_JSON).unwrap();
        let spo2 = obs::Obs {
            time: at_one(),
            ..o(19384, 544, 970)
        };
        let s = store_of(&[(1, &[spo2], NOW.ms)]);
        let first = offers_of(&s, &Outbox::new());
        let mut out = Outbox::new();
        let p = pending(&release(first, Mode::Production), &out);
        settle(&mut out, p, &Outcome::Accepted, NOW);
        let left = |to: Option<&To>| {
            let all = records(&s, NOW.unix, NOW.ms);
            let got = offers(&all, &conf(), &codes, NOW.unix, &out, to);
            assert!(got[0].readings.is_empty(), "never offered twice");
            stayed(&got[0].left)
        };
        assert_eq!(left(Some(&here())), (Stayed { sent: 1, old: 0 }, 0));
        let other = To::new("ehr".into(), &whose("2"));
        assert_eq!(left(Some(&other)), (Stayed::default(), 1), "patient");
        let other = To::new("ehr two".into(), &whose("1"));
        assert_eq!(left(Some(&other)), (Stayed::default(), 1), "server");
        assert_eq!(left(None), (Stayed::default(), 1));
    }

    /// The device's store dropped the record of a send without an answer, and
    /// the copy that came later is too old by now, even past the 35 minutes.
    #[test]
    fn an_old_copy_of_an_open_send_stays_a_doubt() {
        let codes = codes_parse(CODES_JSON).unwrap();
        let spo2 = obs::Obs {
            time: at_one(),
            ..o(19384, 544, 970)
        };
        let first = offers_of(&store_of(&[(1, &[spo2], NOW.ms)]), &Outbox::new());
        let r = release(first, Mode::Production);
        // Other numbers than those that were sent.
        let mut s = store_of(&[(2, &[o(19384, 544, 960)][..], NOW.ms); 5]);
        let ident = obs::AgentIdent {
            sys_id: [1; 8],
            dev_config_id: 700,
        };
        s.record(&[1; 32], ident, &[spo2], NOW.ms + 10 * 60_000);
        for (outcome, want) in [
            (Outcome::Unknown, (Stayed::default(), 1)),
            (Outcome::Accepted, (Stayed { sent: 0, old: 1 }, 0)),
        ] {
            let mut out = Outbox::new();
            let p = pending(&r, &out);
            settle(&mut out, p, &outcome, NOW);
            for min in [26, 60] {
                let t = Now {
                    unix: NOW.unix + min * 60,
                    ms: NOW.ms + min * 60_000,
                };
                expire(&mut out, t);
                let all = records(&s, t.unix, t.ms);
                out.forget_below(oldest(&all));
                let got = offers(&all, &conf(), &codes, t.unix, &out, Some(&here()));
                assert_eq!(stayed(&got[0].left), want, "{outcome:?} {min}");
            }
        }
    }

    /// Of the reasons only two are settled; each other one asks a person.
    #[test]
    fn only_sent_and_old_readings_are_settled() {
        for why in Left::ALL {
            let want = match why {
                Left::Used => (Stayed { sent: 3, old: 0 }, 0),
                Left::Old => (Stayed { sent: 0, old: 3 }, 0),
                _ => (Stayed::default(), 3),
            };
            assert_eq!(stayed(&[(why, 3)]), want, "{why:?}");
        }
        let all = Left::ALL.map(|l| (l, 2));
        assert_eq!(stayed(&all), (Stayed { sent: 2, old: 2 }, 18));
        assert_eq!(stayed(&[]), (Stayed::default(), 0));
    }

    #[test]
    fn the_admission_list_is_whole() {
        let mut s = hl7_store::Store::new();
        let adt = |event: &str, id: &str, visit: &str| {
            format!(
                "MSH|^~\\&|A|H|N|D|20261223110000||ADT^{event}|{id}{event}|P|2.5.1\r\
                 EVN|{event}|20261223110000\rPID|1||{id}^^^HOSP^MR||SMITH^ANNA||19800101|F\r\
                 PV1|1|I|ICU^1^{id}||||||||||||||||{visit}\r"
            )
        };
        for m in [
            adt("A01", "1", "V1"),
            adt("A01", "2", "V2"),
            adt("A03", "2", "V2"),
        ] {
            let t = hl7_msg::parse(m.as_bytes()).unwrap().unwrap();
            s.apply(t, 5);
        }
        let got = listed(&s);
        let short: Vec<_> = got
            .iter()
            .map(|l| (l.patient.key().id.show(), l.visit.as_str(), l.discharged))
            .map(|(a, b, c)| (a.to_string(), b, c))
            .collect();
        assert_eq!(short, [("1".into(), "V1", false), ("2".into(), "V2", true)]);
        assert!(listed(&hl7_store::Store::new()).is_empty());
    }

    #[test]
    fn outcomes() {
        let ack = b"MSH|^~\\&|E|H|N|D|1||ACK|9|P|2.5.1\rMSA|AA|NX1\r";
        assert_eq!(hl7_outcome(Some(ack), true, "NX1"), Outcome::Accepted);
        assert_eq!(hl7_outcome(Some(ack), true, "NX2"), Outcome::Unknown);
        // No whole answer: only a promise that nothing went out says so.
        assert_eq!(hl7_outcome(None, true, "NX1"), Outcome::Unknown);
        assert_eq!(hl7_outcome(None, false, "NX1"), Outcome::NotSent);
    }

    #[test]
    fn what_is_told() {
        let t = |outcome: &Outcome, retry| {
            told(Told {
                dest: "ehr",
                outcome,
                why: "no network",
                reference: "NX1",
                at: "10:45",
                mode: Mode::Production,
                n: 3,
                retry,
            })
        };
        let refused = Outcome::Refused("AE".into());
        assert_eq!(
            t(&Outcome::Accepted, false),
            "ACCEPTED by ehr at 10:45. Reference NX1"
        );
        assert_eq!(t(&Outcome::Accepted, true), t(&Outcome::Accepted, false));
        assert_eq!(t(&refused, false), "NOT DELIVERED - refused by ehr (AE)");
        assert_eq!(t(&Outcome::NotSent, false), "NOT DELIVERED - no network");
        // Nothing but acceptance makes a retried send anything but unknown.
        for (o, retry) in [
            (&Outcome::Unknown, false),
            (&Outcome::Unknown, true),
            (&refused, true),
            (&Outcome::NotSent, true),
        ] {
            let s = t(o, retry);
            assert!(s.starts_with("NOT CONFIRMED - it may have arrived"), "{s}");
            assert!(s.contains("NX1") && s.contains("discard 3"), "{s}");
        }
        assert!(t(&refused, true).contains("the retry was refused (AE)"));
        assert!(t(&Outcome::NotSent, true).contains("the retry was not sent: no network"));
        let test = told(Told {
            dest: "ehr",
            outcome: &Outcome::Accepted,
            why: "",
            reference: "NX1",
            at: "10:45",
            mode: Mode::Test,
            n: 0,
            retry: false,
        });
        assert_eq!(test, "TEST: ACCEPTED by ehr at 10:45. Reference NX1");
        assert_eq!(discarded(Mode::Test), "TEST: discarded");
        assert!(discarded(Mode::Production).contains("not offered again"));
        assert_eq!(clock(NOON + 60, Some(-30)), "11:31");
        assert_eq!(clock(NOON + 60, None), "12:01Z");
    }

    #[test]
    fn unconfirmed_sends_are_recalled() {
        let hour = 3_600_000;
        let remind = |last, n, now| super::remind(last, n, now, true);
        assert!(!super::remind((0, 0), 1, 10 * hour, false), "it waits");
        assert!(!remind((0, 0), 0, 10 * hour));
        assert!(remind((0, 0), 1, 5));
        assert!(!remind((1, 5), 1, hour));
        assert!(remind((1, 5), 1, hour + 5));
        assert!(remind((1, 5), 2, 6) && remind((2, 5), 1, 6));
        assert!(!remind((1, 5), 0, 6), "nothing left to say");
    }

    /// The console holds a question until somebody types, for days if need be.
    #[test]
    fn an_expired_question_does_not_silence_the_reminder() {
        let quiet = Say {
            expired: None,
            remind: false,
        };
        let end = 5_000 + ANSWER_MS;
        for q in [Question::Results, Question::Discard] {
            let held = Some((q, Some(end)));
            let mut i = Idle::new();
            assert_eq!(i.tick(1, 5_000, false, held), quiet, "open");
            assert_eq!(i.tick(1, end, false, held), quiet, "still open");
            assert_eq!(i.tick(1, end + 1, true, held), quiet, "typing");
            let got = i.tick(1, end + 2, false, held);
            assert_eq!((got.expired, got.remind), (q.expired(), true), "{q:?}");
            assert!(got.expired.is_some());
            assert_eq!(i.tick(1, end + 3, false, held), quiet, "said once");
            assert!(i.tick(1, end + 2 + REMIND_MS, false, held).remind);
            // The next question is told again.
            let next = end + 2 * REMIND_MS;
            let held = Some((q, Some(next + ANSWER_MS)));
            assert_eq!(i.tick(1, next, false, held), quiet);
            let got = i.tick(1, next + ANSWER_MS + 1, false, held);
            assert_eq!(got.expired, q.expired());
        }
        // Without an end of its own the wait is counted from the first look,
        // and anew while somebody types.
        for q in [Question::SignIn, Question::Other] {
            let held = Some((q, None));
            let mut i = Idle::new();
            assert_eq!(i.tick(1, 10, false, held), quiet);
            assert_eq!(i.tick(1, 1_000, true, held), quiet);
            assert_eq!(i.tick(1, 1_000 + ANSWER_MS, false, held), quiet);
            let got = i.tick(1, 1_001 + ANSWER_MS, false, held);
            assert_eq!((got.expired, got.remind), (q.expired(), true));
        }
        assert!(Idle::new().tick(1, 5, false, None).remind);
        assert_eq!(Idle::new().tick(0, 5, false, None), quiet);
    }

    #[test]
    fn a_file_that_does_not_read_is_not_a_new_device() {
        use med_remote::stored;
        use Stored::{Good, Unmounted, Unreadable};
        assert_eq!(stored(true, true, Ok(Some(1))), (Good, Some(1)));
        assert_eq!(stored::<u8>(true, true, Ok(None)), (Good, None));
        assert_eq!(stored::<u8>(true, true, Err(())), (Unreadable, None));
        assert!(rules::conf_parse(med_remote::LOST).is_err());
        // The volume may have lost it.
        assert_eq!(stored::<u8>(true, false, Ok(None)), (Unreadable, None));
        assert_eq!(stored(true, false, Ok(Some(1))), (Good, Some(1)));
        for f in [Ok(None), Ok(Some(1)), Err(())] {
            assert_eq!(stored(false, true, f), (Unmounted, None));
        }

        let settings = Err(SendFail::SettingsUnreadable);
        let keys = Err(SendFail::KeysUnreadable);
        let none = Err(SendFail::Unmounted);
        assert_eq!(files(Good, Good, true), Ok(()));
        assert_eq!(files(Unreadable, Unreadable, false), settings);
        assert_eq!(files(Good, Unreadable, true), keys);
        assert_eq!(files(Good, Unreadable, false), Ok(()), "off says more");
        assert_eq!(files(Unmounted, Unmounted, false), none);

        assert_eq!(may_change(Good), Ok(()));
        assert_eq!(may_change(Unreadable), settings);
        assert_eq!(may_change(Unmounted), none);

        assert_eq!(may_make_keys(Good, false), Ok(()));
        assert_eq!(may_make_keys(Unreadable, false), keys);
        assert_eq!(may_make_keys(Unreadable, true), Ok(()));
        assert_eq!(may_make_keys(Unmounted, true), none);
    }

    #[test]
    fn every_refusal_has_its_own_text() {
        use SendFail::*;
        let all = [
            SettingsUnreadable,
            KeysUnreadable,
            Unmounted,
            Off,
            NoClock,
            NoEntry,
            Full,
            NoKey,
            NoLookup,
            TryAgain,
            MorePatients,
            NoPending,
            Moved,
            ModeChanged,
            Changed,
        ];
        for (i, a) in all.iter().enumerate() {
            assert!(all[i + 1..].iter().all(|b| a.as_str() != b.as_str()));
        }
        assert!(!ModeChanged.as_str().contains("discard"), "no first try");
        assert_eq!(
            cert_refused("x"),
            "the server's certificate was refused (x)"
        );
        assert!(!TryAgain.as_str().contains("not on"));
        assert_eq!(
            Patient(NoPatient::Unreadable).as_str(),
            NoPatient::Unreadable.as_str()
        );
    }
}
