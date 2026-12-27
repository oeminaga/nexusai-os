//! Which app may do what at which hospital server (2026-12-24, app medical
//! access).
//!
//! A signature says who wrote an app; it does not say that this hospital
//! wants it to reach its patients' records.  So an Admin approves every app
//! for one right and one server, and each call is checked against that list.
//! An approval is for one version of the code (its signed digest) and for the
//! server entry as it was then: an update of the app, another address,
//! another certificate, or test turned into production needs a new one.
//!
//! The device's agent is one more name in the list, `agent`.  It has no code
//! digest; no app can have that name's approvals.
//!
//! Pure: no clock, file, lock or console (`med_app_svc`, `med_app_cli`).
//! Spec sections 5, 7a and 8 of
//! `docs/superpowers/specs/2026-12-24-app-medical-access-design.md`.

use super::app_code;
use super::app_ids::Running;
use super::med_remote::{hex, Unread};
use super::sandbox::capability::{Capability, ScriptId, NO_SCRIPT};
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

/// The agent's name in the list and in `medical app allow`.
pub const AGENT: &str = "agent";
/// The agent has no code of its own to bind an approval to.
pub const AGENT_DIGEST: [u8; 32] = [0; 32];
/// The agent's place in the audit rows, through `app_ids::audit_user`: no script
/// has this id.
pub const AGENT_ID: ScriptId = NO_SCRIPT;
/// "There is no such server entry": fits no approval.
pub const NO_ENTRY: [u8; 32] = [0; 32];
/// "The saved servers could not be read": fits no approval either, but
/// approving again would not help.
pub const UNREAD_ENTRY: [u8; 32] = [0xff; 32];

pub const MAX_APPROVALS: usize = 32;
/// 32 lines of the longest form (about 200 bytes), and the frame.
pub const FILE_MAX: usize = 8 * 1024;
const HEADER: &str = "nxapps 1";
/// As the entry names of `medical remote` and `medical send`.
const SERVER_MAX: usize = 24;

/// Questions and send tries of one app in one hour.  A failed patient check
/// counts too, so that an app cannot guess ids.
const ASKS_PER_HOUR: usize = 60;
const SENDS_PER_HOUR: usize = 30;
/// Raw look-ups; every page is one.
const SEARCHES_PER_HOUR: usize = 60;
const HOUR_MS: u64 = 60 * 60 * 1000;
/// Different patients whose raw records one app may read in one hour, when the
/// Admin names no number (2026-12-27).  Without it an app could try one id after
/// the other.
pub const PATIENTS: u8 = 20;
/// The most an Admin can allow: a patient takes a look-up at least.
pub const PATIENTS_MAX: u8 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Right {
    /// Free-text questions about patients (`medical remote` servers).
    Ask,
    /// Prepare results; a clinician releases them (`medical send` entries).
    Send,
    /// Send without a clinician.  Does not include [`Right::Send`].
    Unattended,
    /// Raw records of a `medical remote` server, `fhir.remote_*` and
    /// `hl7.remote_patients` (owner decision, 2026-12-24).  Not part of
    /// [`Right::Ask`], nor the other way round: nothing checks what the app
    /// makes of the records.  Never the agent's.
    Search,
}

impl Right {
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Send => "send",
            Self::Unattended => "send-unattended",
            Self::Search => "search",
        }
    }

    #[must_use]
    pub fn from_word(w: &str) -> Option<Self> {
        [Self::Ask, Self::Send, Self::Unattended, Self::Search]
            .into_iter()
            .find(|r| r.word() == w)
    }

    /// What the app's signed manifest must name, and its word there.
    #[must_use]
    pub fn capability(self) -> (Capability, &'static str) {
        match self {
            Self::Ask => (Capability::RecordsAsk, "records-ask"),
            Self::Send => (Capability::ResultsSend, "results-send"),
            Self::Unattended => (Capability::ResultsUnattended, "results-unattended"),
            Self::Search => (Capability::RecordsSearch, "records-search"),
        }
    }

    /// Reads at a `medical remote` server; the others send to a `medical send`
    /// entry.
    #[must_use]
    pub fn reads(self) -> bool {
        matches!(self, Self::Ask | Self::Search)
    }
}

// ── The saved list ──────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    pub app: String,
    /// The signed code; [`AGENT_DIGEST`] for the agent.
    pub digest: [u8; 32],
    pub right: Right,
    pub server: String,
    /// SHA-256 of the server's whole entry, `mode` included.
    pub entry: [u8; 32],
    /// [`Right::Search`]: different patients in one hour, set by the Admin; 0 for
    /// every other right.
    pub patients: u8,
}

/// `patients=<n>` as an Admin types it and as the file has it.
#[must_use]
pub fn patients_word(w: &str) -> Option<u8> {
    let n = number(w.strip_prefix("patients=")?)?;
    u8::try_from(n)
        .ok()
        .filter(|n| (1..=PATIENTS_MAX).contains(n))
}

impl Approval {
    fn is(&self, app: &str, right: Right, server: &str) -> bool {
        self.app == app && self.right == right && self.server == server
    }

    fn valid(&self) -> bool {
        app_code::valid_name(&self.app)
            && server_ok(&self.server)
            && (self.app == AGENT) == (self.digest == AGENT_DIGEST)
            && !(self.app == AGENT && self.right == Right::Search)
            && self.entry != NO_ENTRY
            && self.entry != UNREAD_ENTRY
            && if self.right == Right::Search {
                (1..=PATIENTS_MAX).contains(&self.patients)
            } else {
                self.patients == 0
            }
    }
}

/// The list is full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Full;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Approvals(Vec<Approval>);

/// The server's name for a hash or a message, `other` when the text is none:
/// with the arguments swapped it is the question (2026-12-24).
#[must_use]
pub fn server_name<'a>(s: &'a str, other: &'a str) -> &'a str {
    if server_ok(s) {
        s
    } else {
        other
    }
}

/// A script may ask for any text as a server: only a name is shown or saved.
fn server_ok(s: &str) -> bool {
    (1..=SERVER_MAX).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn digest_of(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (o, pair) in out.iter_mut().zip(b.chunks_exact(2)) {
        for &c in pair {
            let v = match c {
                b'0'..=b'9' => c - b'0',
                b'a'..=b'f' => c - b'a' + 10,
                _ => return None,
            };
            *o = *o << 4 | v;
        }
    }
    Some(out)
}

impl Approvals {
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    #[must_use]
    pub fn all(&self) -> &[Approval] {
        &self.0
    }

    /// A file cut short, or one line that does not read, is no list at all: a
    /// part of it would be a list no Admin made.
    pub fn parse(text: &str) -> Result<Self, Unread> {
        let bad = Unread::Settings;
        let mut lines = text.lines();
        if lines.next() != Some(HEADER) || !text.ends_with('\n') {
            return Err(bad);
        }
        let mut out: Vec<Approval> = Vec::new();
        while let Some(l) = lines.next() {
            if l == "end" {
                return if lines.next().is_none() {
                    Ok(Self(out))
                } else {
                    Err(bad)
                };
            }
            let words: Vec<&str> = l.split(' ').collect();
            let ["allow", app, right, server, digest, entry, more @ ..] = words.as_slice() else {
                return Err(bad);
            };
            let right = Right::from_word(right).ok_or(bad)?;
            let patients = match more {
                [] if right == Right::Search => PATIENTS,
                [] => 0,
                [w] => patients_word(w).ok_or(bad)?,
                _ => return Err(bad),
            };
            let a = Approval {
                app: String::from(*app),
                digest: digest_of(digest).ok_or(bad)?,
                right,
                server: String::from(*server),
                entry: digest_of(entry).ok_or(bad)?,
                patients,
            };
            if !a.valid()
                || out.len() >= MAX_APPROVALS
                || out.iter().any(|o| {
                    o.is(&a.app, a.right, &a.server) || (o.app == a.app && o.digest != a.digest)
                })
            {
                return Err(bad);
            }
            out.push(a);
        }
        Err(bad)
    }

    /// What [`Approvals::parse`] reads back.
    #[must_use]
    pub fn text(&self) -> String {
        let mut o = alloc::format!("{HEADER}\n");
        for a in &self.0 {
            let _ = write!(
                o,
                "allow {} {} {} {} {}",
                a.app,
                a.right.word(),
                a.server,
                hex(&a.digest),
                hex(&a.entry)
            );
            // Only another number than the usual one: a kernel from before
            // 2026-12-27 (the other slot) reads no list that has this word.
            if a.right == Right::Search && a.patients != PATIENTS {
                let _ = write!(o, " patients={}", a.patients);
            }
            o.push('\n');
        }
        o.push_str("end\n");
        o
    }

    /// Approve.  Every approval of another version of the app goes, whatever
    /// its right: an old signed version put back must find none.  On `Full`
    /// nothing changed.
    pub fn allow(&mut self, a: Approval) -> Result<(), Full> {
        let goes = |o: &Approval| {
            o.app == a.app && (o.digest != a.digest || o.is(&a.app, a.right, &a.server))
        };
        if self.0.iter().filter(|o| !goes(o)).count() >= MAX_APPROVALS {
            return Err(Full);
        }
        self.0.retain(|o| !goes(o));
        self.0.push(a);
        Ok(())
    }

    /// Take back; `None` = any right, any server.  How many went.
    pub fn remove(&mut self, app: &str, right: Option<Right>, server: Option<&str>) -> usize {
        let before = self.0.len();
        self.0.retain(|o| {
            o.app != app
                || right.is_some_and(|r| r != o.right)
                || server.is_some_and(|s| s != o.server)
        });
        before - self.0.len()
    }

    /// The agent may send to some server, with or without a person.
    #[must_use]
    pub fn agent_may_send(&self) -> bool {
        self.0.iter().any(|a| a.app == AGENT && !a.right.reads())
    }

    /// Different patients per hour of an approval for raw records; 0 = none.
    #[must_use]
    pub fn patients(&self, app: &str, server: &str) -> u8 {
        self.0
            .iter()
            .find(|a| a.is(app, Right::Search, server))
            .map_or(0, |a| a.patients)
    }

    /// Is there an approval that fits all of this, now?
    pub fn covers(
        &self,
        app: &str,
        digest: &[u8; 32],
        right: Right,
        server: &str,
        entry: &[u8; 32],
    ) -> Result<(), No> {
        let a = self
            .0
            .iter()
            .find(|a| a.is(app, right, server))
            .ok_or(No::NotApproved)?;
        if a.digest != *digest {
            return Err(No::Changed);
        }
        if *entry == UNREAD_ENTRY {
            return Err(No::ServerUnread);
        }
        if a.entry != *entry || *entry == NO_ENTRY {
            return Err(No::ServerChanged);
        }
        Ok(())
    }
}

/// The list in force, and whether the saved file still holds more than it.
#[derive(Clone, Debug, Default)]
pub struct Ledger {
    list: Approvals,
    behind: bool,
}

impl Ledger {
    /// The list as it was read from, or is on, the medium.
    #[must_use]
    pub const fn new(list: Approvals) -> Self {
        Self {
            list,
            behind: false,
        }
    }

    #[must_use]
    pub fn list(&self) -> &Approvals {
        &self.list
    }

    /// A removal is not saved yet: a restart brings the approval back.
    #[must_use]
    pub fn behind(&self) -> bool {
        self.behind
    }

    /// The list with one more approval; this one stays as it is until that
    /// one is saved.
    pub fn with(&self, a: Approval) -> Result<Self, Full> {
        let mut next = self.clone();
        next.list.allow(a)?;
        Ok(next)
    }

    /// Take back, in force at once.  `None` = there is nothing to write; with
    /// `Some`, also `Some(0)`, the caller writes the list and says how it went
    /// in [`Ledger::saved`].
    pub fn remove(
        &mut self,
        app: &str,
        right: Option<Right>,
        server: Option<&str>,
    ) -> Option<usize> {
        let n = self.list.remove(app, right, server);
        self.behind |= n > 0;
        self.behind.then_some(n)
    }

    pub fn saved(&mut self, ok: bool) {
        self.behind &= !ok;
    }
}

// ── The check of one call ───────────────────────────────────────────────────

/// Why a call is refused.  Holds no name and no patient data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum No {
    /// Another part of the system reads the console output.
    Captured,
    /// The agent started the app and has no approval of its own to send
    /// without a clinician.
    Unattended,
    /// The agent, or whatever it started, wants raw records.
    NotForAgent,
    /// Neither a signed app nor the agent.
    NoIdentity,
    /// Not in the app's manifest.
    NoRight,
    NotApproved,
    /// Approved for another version of the app.
    Changed,
    /// The server entry is gone or no longer the approved one.
    ServerChanged,
    /// The saved servers could not be read: nobody knows whether the entry
    /// was changed.
    ServerUnread,
    /// The approvals could not be read, so there are none.
    Unreadable,
    /// `medical remote` or `medical send` is switched off.
    Off,
    TooOften,
    /// The Admin's number of different patients in one hour is reached.
    TooManyPatients,
    /// The table of the hour's counts is full of other apps.
    TooMany,
    /// The count did not reach its file, so a restart would forget the call.
    Uncounted,
}

impl No {
    /// Audit resources of a refusal and of the count of equal ones after it
    /// (`refusals`): the reason and nothing else.
    #[must_use]
    pub fn rows(self) -> (&'static str, &'static str) {
        match self {
            Self::Captured => ("app/refused-captured", "app/refused-captured-again"),
            Self::Unattended => (
                "app/refused-agent-unattended",
                "app/refused-agent-unattended-again",
            ),
            Self::NotForAgent => ("app/refused-agent", "app/refused-agent-again"),
            Self::NoIdentity => ("app/refused-identity", "app/refused-identity-again"),
            Self::NoRight => ("app/refused-right", "app/refused-right-again"),
            Self::NotApproved => ("app/refused-approval", "app/refused-approval-again"),
            Self::Changed => ("app/refused-app-changed", "app/refused-app-changed-again"),
            Self::ServerChanged => (
                "app/refused-server-changed",
                "app/refused-server-changed-again",
            ),
            Self::ServerUnread => (
                "app/refused-server-unreadable",
                "app/refused-server-unreadable-again",
            ),
            Self::Unreadable => ("app/refused-unreadable", "app/refused-unreadable-again"),
            Self::Off => ("app/refused-off", "app/refused-off-again"),
            Self::TooOften => ("app/refused-too-often", "app/refused-too-often-again"),
            Self::TooManyPatients => ("app/refused-patients", "app/refused-patients-again"),
            Self::TooMany => ("app/refused-too-many", "app/refused-too-many-again"),
            Self::Uncounted => ("app/refused-uncounted", "app/refused-uncounted-again"),
        }
    }

    /// The reason and the next step.  `app` is the name the call ran under.
    #[must_use]
    pub fn message(self, app: &str, right: Right, server: &str) -> String {
        let app = if app_code::valid_name(app) {
            app
        } else {
            "<app>"
        };
        let server = server_name(server, "<name>");
        let allow =
            |who: &str| alloc::format!("medical app allow {who} {} server={server}", right.word());
        match self {
            Self::Captured => "refused while console output is captured".into(),
            Self::Unattended => alloc::format!(
                "the agent started this app and may not send unattended itself ({})",
                allow(AGENT)
            ),
            Self::NotForAgent => {
                "not for the agent or an app it started: a person starts a signed app with the right search, approved by an Admin".into()
            }
            // Scripts could do this without an app until 2026-12-24: say all of
            // what they need now.
            Self::NoIdentity if right == Right::Search => {
                "only a signed app with the right search, approved by an Admin, may do this (app run <name>, with its manifest)".into()
            }
            Self::NoIdentity => {
                "only a signed app may do this (app run <name>, with its manifest)".into()
            }
            Self::NoRight => alloc::format!(
                "the app's manifest has no right {} (sign it again with that right)",
                right.capability().1
            ),
            Self::NotApproved => alloc::format!("not approved ({})", allow(app)),
            Self::Changed => {
                alloc::format!("approved for another version of the app ({})", allow(app))
            }
            Self::ServerChanged => alloc::format!(
                "the server entry is gone or was changed after the approval ({})",
                allow(app)
            ),
            Self::ServerUnread => {
                let what = if right.reads() { "remote" } else { "send" };
                alloc::format!(
                    "the saved settings of medical {what} could not be read, so no server is known (medical {what} status)"
                )
            }
            Self::Unreadable => {
                "the approvals could not be read, so no app is approved (medical app list)".into()
            }
            Self::Off => alloc::format!(
                "switched off (medical {} on)",
                if right.reads() { "remote" } else { "send" }
            ),
            Self::TooOften => alloc::format!(
                "too often: at most {} per hour",
                Kind::of(right).per_hour()
            ),
            Self::TooManyPatients => alloc::format!(
                "too many different patients within one hour; an Admin sets the number ({} patients=<n>)",
                allow(app)
            ),
            Self::TooMany => alloc::format!(
                "too many different apps: {MAX_COUNTED} called within the last hour (try again later)"
            ),
            Self::Uncounted => {
                "the device could not save the count of this call, so the call was not made (fs check says more)".into()
            }
        }
    }
}

/// Who calls.
#[derive(Clone, Copy)]
pub enum Subject<'a> {
    /// The app that runs under its own identity.
    App(&'a Running),
    /// The agent, outside any app or script.
    Agent,
    None,
}

/// One call.
pub struct Asked<'a> {
    /// Console output goes to another part of the system.
    pub captured: bool,
    /// The agent is behind the call, also through an app it started.
    pub agent_origin: bool,
    pub subject: Subject<'a>,
    pub right: Right,
    pub server: &'a str,
    /// SHA-256 of the server's entry now, [`NO_ENTRY`] or [`UNREAD_ENTRY`].
    pub entry: [u8; 32],
    /// The function's own switch.
    pub on: bool,
}

/// May this call go on?  The order is that of spec section 5: a caller
/// without an identity learns nothing about approvals or switches.
pub fn check(a: &Asked<'_>, list: Result<&Approvals, Unread>) -> Result<(), No> {
    if a.captured {
        return Err(No::Captured);
    }
    // Before the identity: an app does not lend the agent this right.
    if a.right == Right::Search && (a.agent_origin || matches!(a.subject, Subject::Agent)) {
        return Err(No::NotForAgent);
    }
    let (app, digest) = match a.subject {
        Subject::None => return Err(No::NoIdentity),
        Subject::Agent => (AGENT, &AGENT_DIGEST),
        // An app folder may be called `agent`: the name is not the agent.
        Subject::App(r) if r.name == AGENT => return Err(No::NoIdentity),
        Subject::App(r) if !r.caps.contains(a.right.capability().0) => return Err(No::NoRight),
        Subject::App(r) => (r.name.as_str(), &r.digest),
    };
    let list = list.map_err(|_| No::Unreadable)?;
    list.covers(app, digest, a.right, a.server, &a.entry)?;
    // Nobody looks at an unattended send, so the agent needs its own approval
    // for it and does not borrow the app's.
    if a.agent_origin && a.right == Right::Unattended {
        list.covers(AGENT, &AGENT_DIGEST, a.right, a.server, &a.entry)
            .map_err(|_| No::Unattended)?;
    }
    if !a.on {
        return Err(No::Off);
    }
    Ok(())
}

// ── How often ───────────────────────────────────────────────────────────────

/// Apps with a count at one time: twice what can be approved at once.  The
/// agent has a place besides.
pub const MAX_COUNTED: usize = 2 * MAX_APPROVALS;

/// What is counted apart.  A new kind needs a line in each function here and
/// nothing in the file's format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Ask,
    /// Both ways of sending.
    Send,
    /// Raw look-ups; every page is one.
    Search,
    /// Different patients of the raw look-ups ([`Rate::patient`]).
    Patients,
}

impl Kind {
    const ALL: [Self; 4] = [Self::Ask, Self::Send, Self::Search, Self::Patients];

    fn of(right: Right) -> Self {
        match right {
            Right::Ask => Self::Ask,
            Right::Send | Right::Unattended => Self::Send,
            Right::Search => Self::Search,
        }
    }

    /// In the saved file: never change one.
    fn word(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Send => "send",
            Self::Search => "search",
            Self::Patients => "patients",
        }
    }

    fn per_hour(self) -> usize {
        match self {
            Self::Ask => ASKS_PER_HOUR,
            Self::Send => SENDS_PER_HOUR,
            Self::Search => SEARCHES_PER_HOUR,
            Self::Patients => PATIENTS_MAX as usize,
        }
    }
}

/// Calls of the last hour of one app, by the name its approval is given to
/// ([`AGENT`] for the agent: no app has that name, see [`check`]).  Each is
/// the time when it no longer counts, on the monotonic clock of this start of
/// the device; a call before the start has no time of its own on that clock.
#[derive(Clone, Debug)]
struct Calls {
    app: String,
    ends: [Vec<u64>; Kind::ALL.len()],
}

impl Calls {
    fn of(app: &str) -> Self {
        Self {
            app: app.into(),
            ends: Default::default(),
        }
    }
}

#[derive(Clone, Debug)]
struct Known {
    app: String,
    /// A hash of server and patient id.
    who: [u8; 32],
    end: u64,
}

const LIMITS_HEADER: &str = "nxlimits 1";
/// A full table, 60 + 30 + 60 calls and 60 patients for each name, is below this.
pub const LIMITS_MAX: usize = 96 * 1024;
/// Longer switched off than this is taken for a wrong clock; the time off then
/// does not count.
const OFF_MAX_MS: u64 = 31 * 24 * HOUR_MS;
/// Without a clock a restart keeps only the age that was saved.
const SAVE_EVERY_MS: u64 = 10 * 60 * 1000;

/// The counts belong to the NAME (2026-12-24): a new signature, version, script
/// id or approval brings no new allowance, and an app that takes over a released
/// id inherits nothing.
///
/// They outlast a restart ([`Rate::file`], [`Rate::parse`]; owner,
/// 2026-12-24).  While the device runs, only the monotonic clock counts.  The
/// file holds ages and the wall clock of its writing, and only the time the
/// device was off is taken from the wall clock.  Without one that fits, a call
/// is as old as the file says: a lower bound, and never a guess.
#[derive(Clone, Debug, Default)]
pub struct Rate {
    calls: Vec<Calls>,
    /// Who the counted patients are.  Only here, never in the file: after a
    /// restart a patient counts once more.
    known: Vec<Known>,
    /// Until then every limit counts as used up: the saved counts are lost.
    used_up_until: u64,
    /// Wall and monotonic clock at one moment, as the file has them.  `None` =
    /// the file does not go with this start's wall clock.
    stamp: Option<(u64, u64)>,
    /// When the ages in the file were right (monotonic).
    saved_ms: u64,
    /// The file holds a count, or is damaged: it has to be replaced once
    /// nothing counts any more.
    in_file: bool,
}

impl Rate {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            calls: Vec::new(),
            known: Vec::new(),
            used_up_until: 0,
            stamp: None,
            saved_ms: 0,
            in_file: false,
        }
    }

    /// The saved counts are damaged: nobody has an allowance for an hour.
    #[must_use]
    pub fn used_up(now_ms: u64) -> Self {
        Self {
            used_up_until: now_ms.saturating_add(HOUR_MS),
            saved_ms: now_ms,
            in_file: true,
            ..Self::new()
        }
    }

    fn drop_old(&mut self, now_ms: u64) {
        self.calls.retain_mut(|c| {
            for ends in &mut c.ends {
                // Should the clock go back, a call stays in the hour.
                ends.retain(|end| now_ms < *end);
            }
            c.ends.iter().any(|e| !e.is_empty())
        });
        self.known.retain(|k| now_ms < k.end);
    }

    /// The place of `app`, a new one if there is room.
    fn place(&mut self, app: &str) -> Result<&mut Calls, No> {
        let at = match self.calls.iter().position(|c| c.app == app) {
            Some(i) => i,
            None => {
                let apps = self.calls.iter().filter(|c| c.app != AGENT).count();
                if app != AGENT && apps >= MAX_COUNTED {
                    return Err(No::TooMany);
                }
                self.calls.push(Calls::of(app));
                self.calls.len() - 1
            }
        };
        Ok(&mut self.calls[at])
    }

    /// Count one call, or refuse it.  Both ways of sending share one limit.
    /// A refused call does not count.  A live count is never dropped to make
    /// room: a new app waits instead.
    pub fn take(&mut self, app: &str, right: Right, now_ms: u64) -> Result<(), No> {
        if now_ms < self.used_up_until {
            return Err(No::TooOften);
        }
        self.drop_old(now_ms);
        let kind = Kind::of(right);
        let ends = &mut self.place(app)?.ends[kind as usize];
        if ends.len() >= kind.per_hour() {
            return Err(No::TooOften);
        }
        ends.push(now_ms.saturating_add(HOUR_MS));
        Ok(())
    }

    /// Raw records of patient `who` go to `app`.  A patient counts until an hour
    /// after the last time; a new one beyond `most` is refused.  Counted over all
    /// servers, `most` being the number of the approval in use.
    pub fn patient(&mut self, app: &str, who: [u8; 32], most: u8, now_ms: u64) -> Result<(), No> {
        if now_ms < self.used_up_until {
            return Err(No::TooOften);
        }
        self.drop_old(now_ms);
        let end = now_ms.saturating_add(HOUR_MS);
        let at = self.known.iter().position(|k| k.app == app && k.who == who);
        let before = at.map(|i| self.known[i].end);
        let ends = &mut self.place(app)?.ends[Kind::Patients as usize];
        match before.and_then(|b| ends.iter().position(|e| *e == b)) {
            Some(i) => ends[i] = end,
            None if ends.len() >= usize::from(most.min(PATIENTS_MAX)) => {
                return Err(No::TooManyPatients)
            }
            None => ends.push(end),
        }
        match at {
            Some(i) => self.known[i].end = end,
            None => self.known.push(Known {
                app: app.into(),
                who,
                end,
            }),
        }
        Ok(())
    }

    /// The file to save now; the caller keeps `self` only once it is saved.
    /// Holds names, kinds and ages in seconds, nothing of a call itself.
    pub fn file(&mut self, now_ms: u64, wall_ms: Option<u64>) -> String {
        self.drop_old(now_ms);
        self.stamp = wall_ms.map(|w| (w, now_ms));
        self.saved_ms = now_ms;
        self.in_file = self.live(now_ms);
        // Rounded down: never older than it is.
        let age = |end: u64| HOUR_MS.saturating_sub(end.saturating_sub(now_ms)) / 1000;
        let mut o = alloc::format!("{LIMITS_HEADER}\n");
        let _ = match wall_ms {
            Some(w) => writeln!(o, "at {w}"),
            None => writeln!(o, "at -"),
        };
        if now_ms < self.used_up_until {
            let _ = writeln!(o, "used-up {}", age(self.used_up_until));
        }
        for c in &self.calls {
            for kind in Kind::ALL {
                let ends = &c.ends[kind as usize];
                if ends.is_empty() {
                    continue;
                }
                let _ = write!(o, "calls {} {}", c.app, kind.word());
                for end in ends {
                    let _ = write!(o, " {}", age(*end));
                }
                o.push('\n');
            }
        }
        o.push_str("end\n");
        o
    }

    /// The counts after a restart.  Without a wall clock that fits the file, a
    /// call keeps its saved age and the time since does not count.  A file cut
    /// short, or one line that does not read, is no file at all.
    pub fn parse(text: &str, now_ms: u64, wall_ms: Option<u64>) -> Result<Self, Unread> {
        let bad = Unread::Settings;
        let mut lines = text.lines();
        if lines.next() != Some(LIMITS_HEADER) || !text.ends_with('\n') {
            return Err(bad);
        }
        let saved = match lines.next().and_then(|l| l.strip_prefix("at ")) {
            Some("-") => None,
            Some(w) => Some(number(w).ok_or(bad)?),
            None => return Err(bad),
        };
        let off = saved
            .zip(wall_ms)
            .and_then(|(saved, wall)| wall.checked_sub(saved))
            .filter(|off| *off <= OFF_MAX_MS);
        let end = |age: &str| -> Result<u64, Unread> {
            let age = number(age)
                .map(|s| s.saturating_mul(1000))
                .filter(|a| *a <= HOUR_MS)
                .ok_or(bad)?;
            let age = age.saturating_add(off.unwrap_or(0));
            Ok(now_ms.saturating_add(HOUR_MS.saturating_sub(age)))
        };
        let mut out = Self::new();
        out.stamp = off.and(wall_ms).map(|w| (w, now_ms));
        out.saved_ms = now_ms;
        while let Some(l) = lines.next() {
            if l == "end" {
                if lines.next().is_some() {
                    return Err(bad);
                }
                out.drop_old(now_ms);
                return Ok(out);
            }
            out.in_file = true;
            let mut words = l.split(' ');
            match words.next() {
                Some("used-up") if out.used_up_until == 0 => {
                    out.used_up_until = end(words.next().ok_or(bad)?)?;
                    if words.next().is_some() {
                        return Err(bad);
                    }
                }
                Some("calls") => {
                    let app = words.next().filter(|a| app_code::valid_name(a));
                    let word = words.next();
                    let kind = Kind::ALL.into_iter().find(|k| Some(k.word()) == word);
                    let (app, kind) = app.zip(kind).ok_or(bad)?;
                    let ends = words.map(end).collect::<Result<Vec<u64>, _>>()?;
                    let place = &mut out.place(app).map_err(|_| bad)?.ends[kind as usize];
                    if ends.is_empty() || ends.len() > kind.per_hour() || !place.is_empty() {
                        return Err(bad);
                    }
                    *place = ends;
                }
                _ => return Err(bad),
            }
        }
        Err(bad)
    }

    fn live(&self, now_ms: u64) -> bool {
        let live = |end: &u64| now_ms < *end;
        live(&self.used_up_until) || self.calls.iter().flat_map(|c| &c.ends).flatten().any(live)
    }

    /// The wall clock was set: must the file be written again?  Otherwise a
    /// clock set forward and a restart would make every call old.  Any step
    /// forward counts, so small ones cannot add up over many restarts.
    #[must_use]
    pub fn clock_set(&self, now_ms: u64, wall_ms: u64) -> bool {
        self.live(now_ms)
            && self.stamp.is_none_or(|(wall, mono)| {
                wall_ms > wall.saturating_add(now_ms.saturating_sub(mono))
            })
    }

    /// Between calls: is it time to write the file?  Once when nothing in it
    /// counts any more, and every ten minutes while no wall clock fits it.
    #[must_use]
    pub fn due(&self, now_ms: u64, wall_ms: Option<u64>) -> bool {
        if !self.live(now_ms) {
            return self.in_file;
        }
        let fits = self
            .stamp
            .zip(wall_ms)
            .is_some_and(|((saved, _), wall)| wall >= saved);
        !fits && now_ms.saturating_sub(self.saved_ms) >= SAVE_EVERY_MS
    }
}

/// Digits only: `parse` alone also takes a sign.
fn number(s: &str) -> Option<u64> {
    if s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::super::med_remote::{parse_server, render_server};
    use super::super::med_send::{parse_entry, Conf, Entry};
    use super::super::med_send_gate::approved_text;
    use super::super::sandbox::capability::CapabilitySet;
    use super::*;
    use sha2::{Digest, Sha256};
    use std::{format, vec};

    const A: [u8; 32] = [0xA1; 32];
    const B: [u8; 32] = [0xB2; 32];
    const EHR: [u8; 32] = [0xE1; 32];
    #[test]
    fn a_question_is_no_server_name() {
        // `records.ask("ehr", "Potassium of ...")`: neither into a hash nor
        // into a message.
        assert_eq!(server_name("ehr", ""), "ehr");
        for s in ["Potassium of Miller, born 1980-01-01?", "patient=p1", ""] {
            assert_eq!(server_name(s, ""), "", "{s}");
        }
    }

    const EVERY: [Right; 4] = [Right::Ask, Right::Send, Right::Unattended, Right::Search];

    fn running(name: &str, digest: [u8; 32], rights: &[Right]) -> Running {
        Running {
            name: name.into(),
            script: 40,
            caps: CapabilitySet::from_iter(rights.iter().map(|r| r.capability().0)),
            digest,
        }
    }

    fn approval(app: &str, digest: [u8; 32], right: Right, server: &str) -> Approval {
        Approval {
            app: app.into(),
            digest,
            right,
            server: server.into(),
            entry: EHR,
            patients: if right == Right::Search { PATIENTS } else { 0 },
        }
    }

    fn list(all: &[(&str, [u8; 32], Right, &str)]) -> Approvals {
        let mut l = Approvals::new();
        for (app, digest, right, server) in all {
            l.allow(approval(app, *digest, *right, server)).unwrap();
        }
        l
    }

    fn asked<'a>(subject: Subject<'a>, right: Right, server: &'a str) -> Asked<'a> {
        Asked {
            captured: false,
            agent_origin: matches!(subject, Subject::Agent),
            subject,
            right,
            server,
            entry: EHR,
            on: true,
        }
    }

    #[test]
    fn checks_come_in_order() {
        let none = running("ward", A, &[]);
        let app = running("ward", A, &EVERY);
        // Everything is wrong at once; each step puts one thing right.
        let mut a = Asked {
            captured: true,
            agent_origin: true,
            subject: Subject::None,
            right: Right::Unattended,
            server: "ehr",
            entry: NO_ENTRY,
            on: false,
        };
        let unread = || Err(Unread::Settings);
        assert_eq!(check(&a, unread()), Err(No::Captured));
        a.captured = false;
        assert_eq!(check(&a, unread()), Err(No::NoIdentity));
        a.subject = Subject::App(&none);
        assert_eq!(check(&a, unread()), Err(No::NoRight));
        a.subject = Subject::App(&app);
        assert_eq!(check(&a, unread()), Err(No::Unreadable));
        assert_eq!(check(&a, Err(Unread::Unmounted)), Err(No::Unreadable));
        assert_eq!(check(&a, Ok(&Approvals::new())), Err(No::NotApproved));
        let mut l = list(&[("ward", B, Right::Unattended, "ehr")]);
        assert_eq!(check(&a, Ok(&l)), Err(No::Changed));
        l = list(&[("ward", A, Right::Unattended, "ehr")]);
        assert_eq!(check(&a, Ok(&l)), Err(No::ServerChanged));
        a.entry = UNREAD_ENTRY;
        assert_eq!(check(&a, Ok(&l)), Err(No::ServerUnread));
        a.entry = EHR;
        assert_eq!(check(&a, Ok(&l)), Err(No::Unattended));
        l.allow(approval(AGENT, AGENT_DIGEST, Right::Unattended, "ehr"))
            .unwrap();
        assert_eq!(check(&a, Ok(&l)), Err(No::Off));
        a.on = true;
        assert_eq!(check(&a, Ok(&l)), Ok(()));
    }

    #[test]
    fn agent_needs_its_own_approval() {
        let l = list(&[
            ("ward", A, Right::Ask, "ehr"),
            ("ward", A, Right::Send, "ehr"),
        ]);
        for r in [Right::Ask, Right::Send] {
            assert_eq!(
                check(&asked(Subject::Agent, r, "ehr"), Ok(&l)),
                Err(No::NotApproved)
            );
        }
        for r in [Right::Ask, Right::Send, Right::Unattended] {
            let l = list(&[(AGENT, AGENT_DIGEST, r, "ehr")]);
            assert_eq!(check(&asked(Subject::Agent, r, "ehr"), Ok(&l)), Ok(()));
            // An app in the folder `/sandbox/agent` is not the agent, not even
            // with a digest of zeros.
            for digest in [A, AGENT_DIGEST] {
                let fake = running(AGENT, digest, &EVERY);
                assert_eq!(
                    check(&asked(Subject::App(&fake), r, "ehr"), Ok(&l)),
                    Err(No::NoIdentity)
                );
            }
        }
    }

    /// Raw records are for an app a person started, whatever is approved.
    #[test]
    fn search_is_never_the_agents() {
        let app = running("ward", A, &EVERY);
        let l = list(&[
            ("ward", A, Right::Search, "ehr"),
            (AGENT, AGENT_DIGEST, Right::Search, "ehr"),
        ]);
        let run = |subject, agent_origin| {
            let mut a = asked(subject, Right::Search, "ehr");
            a.agent_origin = agent_origin;
            check(&a, Ok(&l))
        };
        assert_eq!(run(Subject::App(&app), false), Ok(()));
        for agent_origin in [false, true] {
            assert_eq!(run(Subject::Agent, agent_origin), Err(No::NotForAgent));
        }
        assert_eq!(run(Subject::App(&app), true), Err(No::NotForAgent));
        assert_eq!(run(Subject::None, true), Err(No::NotForAgent));
        assert_eq!(run(Subject::None, false), Err(No::NoIdentity));
        // Nor does a saved list hold it: no Admin can have made that line.
        let only = list(&[(AGENT, AGENT_DIGEST, Right::Search, "ehr")]);
        assert_eq!(Approvals::parse(&only.text()), Err(Unread::Settings));
        assert!(!only.agent_may_send());
    }

    #[test]
    fn unattended_through_an_app_needs_both() {
        let app = running("ward", A, &EVERY);
        let own = ("ward", A, Right::Unattended, "ehr");
        let run = |more: &[(&str, [u8; 32], Right, &str)], agent_origin| {
            let mut all = vec![own];
            all.extend_from_slice(more);
            let mut a = asked(Subject::App(&app), Right::Unattended, "ehr");
            a.agent_origin = agent_origin;
            check(&a, Ok(&list(&all)))
        };
        assert_eq!(run(&[], false), Ok(()), "a person started it");
        assert_eq!(run(&[], true), Err(No::Unattended));
        let only_send = (AGENT, AGENT_DIGEST, Right::Send, "ehr");
        let elsewhere = (AGENT, AGENT_DIGEST, Right::Unattended, "lab");
        assert_eq!(run(&[only_send], true), Err(No::Unattended));
        assert_eq!(run(&[elsewhere], true), Err(No::Unattended));
        let agent = (AGENT, AGENT_DIGEST, Right::Unattended, "ehr");
        assert_eq!(run(&[agent], true), Ok(()));
        // The agent's approval alone does not serve the app.
        let mut a = asked(Subject::App(&app), Right::Unattended, "ehr");
        a.agent_origin = true;
        assert_eq!(check(&a, Ok(&list(&[agent]))), Err(No::NotApproved));
        // The agent's approval was for the server entry as it was.
        let mut l = list(&[own]);
        let mut old = approval(AGENT, AGENT_DIGEST, Right::Unattended, "ehr");
        old.entry = [0xEE; 32];
        l.allow(old).unwrap();
        assert_eq!(check(&a, Ok(&l)), Err(No::Unattended));
        // With a clinician's yes, or for a question, the app's own is enough.
        for r in [Right::Ask, Right::Send] {
            let mut a = asked(Subject::App(&app), r, "ehr");
            a.agent_origin = true;
            assert_eq!(check(&a, Ok(&list(&[("ward", A, r, "ehr")]))), Ok(()));
        }
    }

    #[test]
    fn approval_is_for_this_code() {
        let l = list(&[("ward", A, Right::Send, "ehr")]);
        let run = |name, d| {
            let app = running(name, d, &EVERY);
            check(&asked(Subject::App(&app), Right::Send, "ehr"), Ok(&l))
        };
        assert_eq!(run("ward", A), Ok(()));
        assert_eq!(run("ward", B), Err(No::Changed));
        assert_eq!(run("ward2", A), Err(No::NotApproved));
    }

    #[test]
    fn a_new_version_replaces_the_old() {
        let mut l = list(&[
            ("ward", A, Right::Ask, "ehr"),
            ("ward", A, Right::Send, "ehr"),
            ("ward", A, Right::Send, "lab"),
            ("other", A, Right::Send, "ehr"),
            (AGENT, AGENT_DIGEST, Right::Send, "ehr"),
        ]);
        l.allow(approval("ward", B, Right::Send, "ehr")).unwrap();
        assert!(l.all().iter().all(|a| a.app != "ward" || a.digest == B));
        assert_eq!(l.all().len(), 3, "other apps and the agent keep theirs");
        let old = running("ward", A, &EVERY);
        for r in EVERY {
            for s in ["ehr", "lab"] {
                assert!(check(&asked(Subject::App(&old), r, s), Ok(&l)).is_err());
            }
        }
        // The same version once more: one approval, not two.
        l.allow(approval("ward", B, Right::Send, "ehr")).unwrap();
        assert_eq!(l.all().len(), 3);
    }

    #[test]
    fn approval_is_for_this_server_entry() {
        let sha = |t: &str| -> [u8; 32] { Sha256::digest(t.as_bytes()).into() };
        let fp = |c: &str| c.repeat(64);
        let app = running("ward", A, &EVERY);
        let same = |right, then: &str, now: &str| {
            let mut ok = approval("ward", A, right, "ehr");
            ok.entry = sha(then);
            let mut l = Approvals::new();
            l.allow(ok).unwrap();
            let mut a = asked(Subject::App(&app), right, "ehr");
            a.entry = sha(now);
            check(&a, Ok(&l))
        };
        let entry =
            |line: String| -> Entry { parse_entry(&line.split(' ').collect::<Vec<_>>()).unwrap() };
        // `medical send`: the entry and the patient server it names.
        let send = |addr: &str, pin: &str, mode: &str, pdq: &str| {
            let c = Conf {
                entries: vec![
                    entry(format!(
                        "hl7 ehr {addr} ca={} authority=HOSP lookup=mpi mode={mode}",
                        fp(pin)
                    )),
                    entry(format!("pdq mpi {pdq} ca={}", fp("c"))),
                ],
                ..Conf::default()
            };
            approved_text(&c, "ehr").unwrap()
        };
        let then = send("ehr.lan:2575", "a", "test", "mpi.lan:1");
        assert_eq!(same(Right::Send, &then, &then), Ok(()));
        for now in [
            send("evil.lan:2575", "a", "test", "mpi.lan:1"),
            send("ehr.lan:2575", "b", "test", "mpi.lan:1"),
            send("ehr.lan:2575", "a", "production", "mpi.lan:1"),
            send("ehr.lan:2575", "a", "test", "evil.lan:1"),
        ] {
            assert_eq!(
                same(Right::Send, &then, &now),
                Err(No::ServerChanged),
                "{now}"
            );
        }
        // `medical remote`.
        let ask = |addr: &str, pin: &str| {
            let line = format!("hl7 ehr {addr} ca={}", fp(pin));
            render_server(&parse_server(&line.split(' ').collect::<Vec<_>>()).unwrap())
        };
        let then = ask("ehr.lan:1", "a");
        assert_eq!(same(Right::Ask, &then, &then), Ok(()));
        for now in [ask("ehr.lan:2", "a"), ask("ehr.lan:1", "b")] {
            assert_eq!(same(Right::Ask, &then, &now), Err(No::ServerChanged));
        }
        // No entry, or one that cannot be read, fits nothing.
        let mut a = asked(Subject::App(&app), Right::Ask, "ehr");
        a.entry = NO_ENTRY;
        let mut l = Approvals::new();
        let mut odd = approval("ward", A, Right::Ask, "ehr");
        odd.entry = NO_ENTRY;
        l.allow(odd).unwrap();
        assert_eq!(check(&a, Ok(&l)), Err(No::ServerChanged));
    }

    #[test]
    fn only_an_entry_that_receives_results_can_be_approved() {
        let e = |l: &str| parse_entry(&l.split(' ').collect::<Vec<_>>()).unwrap();
        let fp = "a".repeat(64);
        let mut c = Conf {
            entries: vec![
                e(&format!("pdq mpi h:1 ca={fp}")),
                e(&format!("hl7 ehr h:1 ca={fp} authority=X lookup=mpi")),
            ],
            ..Conf::default()
        };
        assert!(approved_text(&c, "ehr").is_some());
        assert_eq!(approved_text(&c, "mpi"), None);
        assert_eq!(approved_text(&c, "nobody"), None);
        // Its patient server is gone: not the entry an Admin approved.
        c.entries.remove(0);
        assert_eq!(approved_text(&c, "ehr"), None);
    }

    #[test]
    fn one_right_is_not_the_other() {
        let app = running("ward", A, &EVERY);
        for has in EVERY {
            for wants in EVERY {
                let or = |no| if has == wants { Ok(()) } else { Err(no) };
                let l = list(&[("ward", A, has, "ehr")]);
                let a = asked(Subject::App(&app), wants, "ehr");
                assert_eq!(check(&a, Ok(&l)), or(No::NotApproved));
                // The same in the manifest.
                let one = running("ward", A, &[has]);
                let l = list(&[("ward", A, wants, "ehr")]);
                let a = asked(Subject::App(&one), wants, "ehr");
                assert_eq!(check(&a, Ok(&l)), or(No::NoRight));
            }
        }
    }

    #[test]
    fn one_server_is_not_the_other() {
        let app = running("ward", A, &EVERY);
        let l = list(&[("ward", A, Right::Ask, "ehr")]);
        for s in ["lab", "EHR", "ehr ", "eh", ""] {
            assert_eq!(
                check(&asked(Subject::App(&app), Right::Ask, s), Ok(&l)),
                Err(No::NotApproved),
                "{s:?}"
            );
        }
    }

    #[test]
    fn remove_takes_what_it_names() {
        let all = [
            ("ward", A, Right::Ask, "ehr"),
            ("ward", A, Right::Send, "ehr"),
            ("ward", A, Right::Send, "lab"),
            ("other", A, Right::Send, "ehr"),
        ];
        for (right, server, gone) in [
            (None, None, 3),
            (Some(Right::Send), None, 2),
            (None, Some("ehr"), 2),
            (Some(Right::Send), Some("ehr"), 1),
            (Some(Right::Unattended), None, 0),
        ] {
            let mut l = list(&all);
            assert_eq!(l.remove("ward", right, server), gone);
            assert_eq!(l.all().len(), 4 - gone);
        }
    }

    /// A removal whose save failed must be written by the next try, although
    /// there is nothing left to remove (review, 2026-12-24): else a restart
    /// brings the approval back.
    #[test]
    fn a_failed_save_is_tried_again() {
        let all = [("ward", A, Right::Unattended, "ehr")];
        let mut l = Ledger::new(list(&all));
        assert_eq!(l.remove("ward", None, None), Some(1));
        assert!(l.list().all().is_empty(), "gone at once, saved or not");
        l.saved(false);
        assert!(l.behind());
        // Still nothing to remove, but still something to write.
        assert_eq!(l.remove("ward", None, None), Some(0));
        l.saved(false);
        assert_eq!(l.remove("ward", None, None), Some(0));
        l.saved(true);
        assert!(!l.behind());
        assert_eq!(l.remove("ward", None, None), None);
        assert!(!l.behind(), "nothing removed, nothing to write");

        // An approval that was saved wrote the whole list, removal included;
        // one that was not leaves the removal to be written.
        let mut l = Ledger::new(list(&all));
        l.remove("ward", None, None);
        l.saved(false);
        let next = l.with(approval("other", A, Right::Ask, "ehr")).unwrap();
        assert!(next.list().all().iter().all(|a| a.app == "other"));
        assert!(l.behind() && l.list().all().is_empty());
        l = next;
        l.saved(true);
        assert!(!l.behind());
        assert_eq!(l.list().all().len(), 1);
    }

    /// The longest names there are: the file must hold them.
    fn full() -> Approvals {
        let mut l = Approvals::new();
        let server = "s".repeat(SERVER_MAX);
        for i in 0..MAX_APPROVALS {
            let app = format!("{i:0>24}");
            l.allow(approval(&app, A, Right::Unattended, &server))
                .unwrap();
        }
        l
    }

    #[test]
    fn file_round_trip() {
        let l = list(&[
            ("ward", A, Right::Ask, "ehr"),
            ("ward", A, Right::Unattended, "ehr-main_2"),
            ("ward", A, Right::Search, "ehr"),
            (AGENT, AGENT_DIGEST, Right::Send, "ehr"),
        ]);
        for l in [Approvals::new(), l, full()] {
            let text = l.text();
            assert!(text.len() <= FILE_MAX, "{}", text.len());
            assert_eq!(Approvals::parse(&text), Ok(l));
        }
    }

    /// The file of 2026-12-24 before the right `search`, byte by byte.
    #[test]
    fn a_file_from_before_search_still_loads() {
        let (d, e, z) = ("a1".repeat(32), "e1".repeat(32), "00".repeat(32));
        let text = format!(
            "nxapps 1\nallow ward ask ehr {d} {e}\nallow ward send lab {d} {e}\n\
             allow agent send-unattended lab {z} {e}\nend\n"
        );
        let l = Approvals::parse(&text).unwrap();
        assert_eq!((l.all().len(), l.text()), (3, text.clone()));
        let app = running("ward", A, &EVERY);
        let run = |r| check(&asked(Subject::App(&app), r, "ehr"), Ok(&l));
        assert_eq!(run(Right::Ask), Ok(()));
        assert_eq!(run(Right::Search), Err(No::NotApproved));
        // A right this kernel does not know: the whole list is unreadable.
        let newer = text.replace(" ask ", " browse ");
        assert_eq!(Approvals::parse(&newer), Err(Unread::Settings));
    }

    #[test]
    fn the_admin_sets_the_number_of_patients() {
        let one = |n| Approval {
            patients: n,
            ..approval("ward", A, Right::Search, "ehr")
        };
        let mut l = Approvals::new();
        l.allow(one(PATIENTS)).unwrap();
        // The usual number is not written: an older kernel reads the list.
        let usual = l.text();
        assert!(!usual.contains("patients="));
        assert_eq!(
            Approvals::parse(&usual).unwrap().patients("ward", "ehr"),
            20
        );
        // Given again with another number: that one counts, also after a restart.
        l.allow(one(5)).unwrap();
        assert_eq!((l.all().len(), l.patients("ward", "ehr")), (1, 5));
        let text = l.text();
        assert_eq!(Approvals::parse(&text), Ok(l.clone()));
        assert_eq!((l.patients("ward", "lab"), l.patients("x", "ehr")), (0, 0));
        for bad in ["0", "61", "256", "+5", "", "5 patients=5", "x"] {
            let t = text.replace("patients=5", &format!("patients={bad}"));
            assert_eq!(Approvals::parse(&t), Err(Unread::Settings), "{bad}");
        }
        // It belongs to raw records alone.
        let t = text.replace(" search ", " ask ");
        assert_eq!(Approvals::parse(&t), Err(Unread::Settings));
    }

    #[test]
    fn different_patients_are_counted() {
        let who = |i: u8| [i; 32];
        let mut r = Rate::new();
        for i in 0..5 {
            assert_eq!(r.patient("ward", who(i), 5, u64::from(i)), Ok(()));
        }
        assert_eq!(r.patient("ward", who(9), 5, 10), Err(No::TooManyPatients));
        // The same patient again is no new one, but counts from now on.
        for _ in 0..50 {
            assert_eq!(r.patient("ward", who(0), 5, 1000), Ok(()));
        }
        assert_eq!(r.patient("other", who(9), 5, 10), Ok(()));
        // A smaller number from the Admin holds at once.
        assert_eq!(r.patient("other", who(1), 1, 11), Err(No::TooManyPatients));
        // Patients 1 to 4 are an hour old, patient 0 is not.
        let now = HOUR_MS + 10;
        for i in 10..14 {
            assert_eq!(r.patient("ward", who(i), 5, now), Ok(()));
        }
        assert_eq!(r.patient("ward", who(14), 5, now), Err(No::TooManyPatients));

        // A restart keeps the count and forgets who it was.
        let text = r.file(now, Some(WALL));
        assert!(text.contains("calls ward patients"), "{text}");
        let mut r = Rate::parse(&text, 0, Some(WALL)).unwrap();
        assert_eq!(r.patient("ward", who(0), 5, 0), Err(No::TooManyPatients));
        assert_eq!(
            Rate::used_up(0).patient("ward", who(0), 5, 1),
            Err(No::TooOften)
        );
    }

    #[test]
    fn a_cut_file_is_unreadable() {
        let text = list(&[("ward", A, Right::Ask, "ehr"), ("x", B, Right::Send, "lab")]).text();
        for n in 0..text.len() {
            assert_eq!(Approvals::parse(&text[..n]), Err(Unread::Settings), "{n}");
        }
        let line = text.lines().nth(1).unwrap();
        for bad in [
            text.replace("nxapps 1", "nxapps 2"),
            text.clone() + "allow",
            text.clone() + "end\n",
            text.replace(" ask ", " read "),
            text.replace("ward", "../w"),
            text.replace("a1a1", "A1A1"),
            text.replace("lab", ""),
            // The same approval twice; two versions of one app.
            text.replace("end\n", &format!("{line}\nend\n")),
            text.replace("allow x", "allow ward"),
            // The agent has no digest and nobody else has none.
            text.replace("ward", AGENT),
            text.replace(&"a1".repeat(32), &"00".repeat(32)),
            text.replace(&"e1".repeat(32), &"00".repeat(32)),
        ] {
            assert_eq!(Approvals::parse(&bad), Err(Unread::Settings), "{bad}");
        }
        let one_more = full().text().replace(
            "end\n",
            &format!("allow y ask ehr {} {}\nend\n", hex(&A), hex(&EHR)),
        );
        assert_eq!(Approvals::parse(&one_more), Err(Unread::Settings));
    }

    #[test]
    fn a_33rd_is_refused() {
        let mut l = full();
        let before = l.clone();
        assert_eq!(
            l.allow(approval("one-more", A, Right::Ask, "ehr")),
            Err(Full)
        );
        assert_eq!(l, before);
        // A new version takes the place of the old one, also in a full list.
        let first = l.all()[0].clone();
        l.allow(Approval { digest: B, ..first }).unwrap();
        assert_eq!(l.all().len(), MAX_APPROVALS);
    }

    #[test]
    fn rate() {
        let mut r = Rate::new();
        for i in 0..30 {
            // Both ways of sending count together.
            let right = [Right::Send, Right::Unattended][i % 2];
            assert_eq!(r.take("ward", right, i as u64), Ok(()));
        }
        for right in [Right::Send, Right::Unattended] {
            assert_eq!(r.take("ward", right, 31), Err(No::TooOften));
        }
        for i in 0..60 {
            assert_eq!(r.take("ward", Right::Ask, i), Ok(()));
        }
        assert_eq!(r.take("ward", Right::Ask, 61), Err(No::TooOften));
        // Raw look-ups have a counter of their own.
        for i in 0..60 {
            assert_eq!(r.take("ward", Right::Search, i), Ok(()));
        }
        assert_eq!(r.take("ward", Right::Search, 61), Err(No::TooOften));
        // Others are not affected; the agent has a place of its own.
        assert_eq!(r.take("other", Right::Send, 31), Ok(()));
        assert_eq!(r.take(AGENT, Right::Send, 31), Ok(()));
        // An hour after the first one there is room for one, not for all.
        assert_eq!(r.take("ward", Right::Send, HOUR_MS - 1), Err(No::TooOften));
        assert_eq!(r.take("ward", Right::Send, HOUR_MS), Ok(()));
        assert_eq!(r.take("ward", Right::Send, HOUR_MS), Err(No::TooOften));
        assert_eq!(r.take("ward", Right::Ask, HOUR_MS), Ok(()));
        assert_eq!(r.take("ward", Right::Ask, HOUR_MS), Err(No::TooOften));
    }

    /// `n` sends of `app` at `now`; all must pass.
    fn sends(r: &mut Rate, app: &str, n: usize, now: u64) {
        for _ in 0..n {
            assert_eq!(r.take(app, Right::Send, now), Ok(()), "{app}");
        }
    }

    #[test]
    fn the_count_belongs_to_the_name_of_the_app() {
        // The same app under ids 40 and 41, then another one under 40.
        let app = |name: &str, script| Running {
            script,
            ..running(name, A, &EVERY)
        };
        let (old, signed_again) = (app("ward", 40), app("ward", 41));
        let other = app("other", 40);
        let mut r = Rate::new();
        sends(&mut r, &old.name, SENDS_PER_HOUR, 0);
        let again = r.take(&signed_again.name, Right::Send, 1);
        assert_eq!(again, Err(No::TooOften));
        // The released id brings nothing along.
        sends(&mut r, &other.name, SENDS_PER_HOUR, 1);
        // Neither does a name that begins alike.
        sends(&mut r, "ward2", 1, 1);
    }

    #[test]
    fn an_approval_given_again_brings_no_new_allowance() {
        let mut r = Rate::new();
        let mut l = list(&[("ward", A, Right::Send, "ehr")]);
        sends(&mut r, "ward", SENDS_PER_HOUR, 0);
        l.remove("ward", None, None);
        assert!(l.all().is_empty());
        // Another version of it, pushed and approved again.
        l.allow(approval("ward", B, Right::Send, "ehr")).unwrap();
        assert_eq!(r.take("ward", Right::Send, 5), Err(No::TooOften));
        // The approvals do not know the counts: nothing there can reset one.
        let svc = include_str!("med_app_svc.rs");
        for f in ["pub fn allow(", "pub fn remove(", "pub fn reset("] {
            let body = &svc[svc.find(f).unwrap()..];
            let body = &body[..body.find("\n}\n").unwrap()];
            assert!(!body.contains("LIMITS"), "{f}");
        }
    }

    #[test]
    fn a_full_table_refuses_a_new_app_and_drops_no_live_count() {
        let mut r = Rate::new();
        for i in 0..MAX_COUNTED {
            sends(&mut r, &format!("app{i}"), 1, i as u64);
        }
        let now = MAX_COUNTED as u64;
        assert_eq!(r.take("one-more", Right::Ask, now), Err(No::TooMany));
        // Those in it go on, and the agent always has its place.
        sends(&mut r, "app0", SENDS_PER_HOUR - 1, now);
        assert_eq!(r.take("app0", Right::Send, now), Err(No::TooOften));
        assert_eq!(r.take(AGENT, Right::Ask, now), Ok(()));
        assert_eq!(r.take("one-more", Right::Ask, now), Err(No::TooMany));
        // app1 made its only call at 1: its place is free an hour later.
        assert_eq!(r.take("one-more", Right::Ask, HOUR_MS), Err(No::TooMany));
        assert_eq!(r.take("one-more", Right::Ask, HOUR_MS + 1), Ok(()));
        assert_eq!(r.take("app1", Right::Ask, HOUR_MS + 1), Err(No::TooMany));
        assert!(r.calls.len() <= MAX_COUNTED + 1);
    }

    #[test]
    fn a_clock_that_goes_back_frees_nothing() {
        let mut r = Rate::new();
        sends(&mut r, "ward", SENDS_PER_HOUR, HOUR_MS);
        assert_eq!(r.take("ward", Right::Send, 0), Err(No::TooOften));
        assert_eq!(r.take("ward", Right::Send, 2 * HOUR_MS), Ok(()));
        // Its clock starts with the device and nobody can set it.
        let svc = include_str!("med_app_svc.rs");
        let count = &svc[svc.find("pub fn count(").unwrap()..];
        assert!(count[..400].contains("wallclock::monotonic_ms()"));
        assert!(count[..400].contains("pass.app"));
    }

    // ── Over a restart ──────────────────────────────────────────────────────

    const WALL: u64 = 1_800_000_000_000;
    const MIN_MS: u64 = 60 * 1000;

    /// `ward` has used up its sends at `now`; the file as saved then.
    fn full_file(now: u64, wall: Option<u64>) -> String {
        let mut r = Rate::new();
        sends(&mut r, "ward", SENDS_PER_HOUR, now);
        r.file(now, wall)
    }

    #[test]
    fn a_restart_brings_no_new_allowance() {
        let mut old = Rate::new();
        sends(&mut old, "ward", SENDS_PER_HOUR, 50 * MIN_MS);
        for _ in 0..ASKS_PER_HOUR {
            old.take(AGENT, Right::Ask, 60 * MIN_MS).unwrap();
        }
        let text = old.file(70 * MIN_MS, Some(WALL));
        // Five minutes off, then two of running: the sends are 27 minutes old.
        let mut r = Rate::parse(&text, 2 * MIN_MS, Some(WALL + 5 * MIN_MS)).unwrap();
        assert_eq!(
            r.take("ward", Right::Unattended, 2 * MIN_MS),
            Err(No::TooOften)
        );
        assert_eq!(r.take(AGENT, Right::Ask, 2 * MIN_MS), Err(No::TooOften));
        // Kinds and names stay apart.
        assert_eq!(r.take("ward", Right::Ask, 2 * MIN_MS), Ok(()));
        assert_eq!(r.take(AGENT, Right::Send, 2 * MIN_MS), Ok(()));
        assert_eq!(r.take("other", Right::Send, 2 * MIN_MS), Ok(()));
        // 25 minutes old at 2 minutes, so an hour old at 37.
        assert_eq!(
            r.take("ward", Right::Send, 37 * MIN_MS - 1),
            Err(No::TooOften)
        );
        assert_eq!(r.take("ward", Right::Send, 37 * MIN_MS), Ok(()));
        // A second restart does not start over either.
        let text = full_file(0, Some(WALL));
        let text = Rate::parse(&text, 0, Some(WALL + 20 * MIN_MS))
            .unwrap()
            .file(10 * MIN_MS, Some(WALL + 30 * MIN_MS));
        let mut r = Rate::parse(&text, 0, Some(WALL + 30 * MIN_MS)).unwrap();
        assert_eq!(
            r.take("ward", Right::Send, 30 * MIN_MS - 1),
            Err(No::TooOften)
        );
        assert_eq!(r.take("ward", Right::Send, 30 * MIN_MS), Ok(()));
        // Off for longer than the hour: the calls are over.
        let mut r = Rate::parse(&text, 0, Some(WALL + 2 * HOUR_MS)).unwrap();
        sends(&mut r, "ward", SENDS_PER_HOUR, 0);
    }

    #[test]
    fn without_a_clock_that_fits_a_call_keeps_its_saved_age() {
        let boot = 3 * MIN_MS;
        for (saved, wall) in [
            (Some(WALL), None),
            (None, Some(WALL)),
            (None, None),
            (Some(WALL), Some(WALL - 1)),
            (Some(WALL), Some(WALL + OFF_MAX_MS + 1)),
        ] {
            // Saved when they were 20 minutes old: 40 are left.
            let mut r = Rate::new();
            sends(&mut r, "ward", SENDS_PER_HOUR, 0);
            let text = r.file(20 * MIN_MS, saved);
            let mut r = Rate::parse(&text, boot, wall).unwrap();
            let free = boot + 40 * MIN_MS;
            assert_eq!(
                r.take("ward", Right::Send, free - 1),
                Err(No::TooOften),
                "{saved:?} {wall:?}"
            );
            assert_eq!(r.take("ward", Right::Send, free), Ok(()));
        }
        let text = full_file(0, Some(WALL));
        let mut r = Rate::parse(&text, 0, Some(WALL + OFF_MAX_MS)).unwrap();
        assert_eq!(r.take("ward", Right::Send, 0), Ok(()));
    }

    /// Looks every second for `run` ms, as the service does; how many writes.
    fn runs(r: &mut Rate, text: &mut String, run: u64, wall: Option<u64>) -> usize {
        let mut n = 0;
        for now in (0..=run).step_by(1000) {
            if r.due(now, wall.map(|w| w + now)) {
                *text = r.file(now, wall.map(|w| w + now));
                n += 1;
            }
        }
        n
    }

    #[test]
    fn without_a_clock_the_hour_ends_over_many_starts() {
        for damaged in [false, true] {
            let mut text = if damaged {
                Rate::used_up(0).file(0, None)
            } else {
                full_file(0, None)
            };
            // Starts of nine minutes measure nothing that is saved.
            for _ in 0..20 {
                let mut r = Rate::parse(&text, 0, None).unwrap();
                assert_eq!(runs(&mut r, &mut text, 9 * MIN_MS, None), 0);
            }
            // 25 minutes save 20, so the third start reaches the hour.
            for start in 0..3 {
                let mut r = Rate::parse(&text, 0, None).unwrap();
                let left = 60 - 20 * start;
                assert_eq!(
                    r.clone().take("ward", Right::Send, left * MIN_MS - 1),
                    Err(No::TooOften)
                );
                assert_eq!(r.clone().take("ward", Right::Send, left * MIN_MS), Ok(()));
                // The last one writes at 10 minutes and when all is over.
                assert_eq!(runs(&mut r, &mut text, 25 * MIN_MS, None), 2, "{start}");
            }
            assert_eq!(text, "nxlimits 1\nat -\nend\n");
            let mut r = Rate::parse(&text, 0, None).unwrap();
            assert_eq!(
                runs(&mut r, &mut text, 3 * HOUR_MS, None),
                0,
                "nothing changed"
            );
        }
    }

    #[test]
    fn with_a_clock_the_file_is_written_once_more_at_the_end() {
        let mut text = full_file(0, Some(WALL));
        let mut r = Rate::parse(&text, 0, Some(WALL)).unwrap();
        assert_eq!(runs(&mut r, &mut text, 3 * HOUR_MS, Some(WALL)), 1);
        assert!(!text.contains("calls"));
        // A clock set back does not fit the file; one write and it does.
        let mut r = Rate::parse(&full_file(0, Some(WALL)), 0, Some(WALL)).unwrap();
        assert_eq!(
            runs(&mut r, &mut text, 30 * MIN_MS, Some(WALL - HOUR_MS)),
            1
        );
        // An expired file is replaced after the restart.
        let mut r = Rate::parse(&full_file(0, Some(WALL)), 0, Some(WALL + 2 * HOUR_MS)).unwrap();
        assert!(r.due(0, Some(WALL)));
        let _ = r.file(0, Some(WALL));
        assert!(!r.due(0, Some(WALL)));
        assert!(!Rate::new().due(HOUR_MS, None));
    }

    #[test]
    fn a_clock_set_forward_frees_nothing() {
        let mut r = Rate::new();
        // Nothing counts, so nothing is written.
        assert!(!r.clock_set(0, WALL));
        sends(&mut r, "ward", SENDS_PER_HOUR, 0);
        let _ = r.file(0, Some(WALL));
        // It only runs, or is set back.
        let now = 10 * MIN_MS;
        for wall in [WALL + now, WALL] {
            assert!(!r.clock_set(now, wall));
        }
        // Two hours forward, saved again, restarted: ten minutes old, not 130.
        let ahead = WALL + now + 2 * HOUR_MS;
        assert!(r.clock_set(now, ahead));
        let text = r.file(now, Some(ahead));
        assert!(!r.clock_set(now, ahead));
        let mut r = Rate::parse(&text, 0, Some(ahead)).unwrap();
        assert_eq!(
            r.take("ward", Right::Send, 50 * MIN_MS - 1),
            Err(No::TooOften)
        );
        assert_eq!(r.take("ward", Right::Send, 50 * MIN_MS), Ok(()));
        // Started without a clock, which is then set: the file has to follow.
        let r = Rate::parse(&text, 0, None).unwrap();
        assert!(r.clock_set(MIN_MS, ahead + 2 * HOUR_MS));
        assert!(
            !r.clock_set(HOUR_MS, ahead + 2 * HOUR_MS),
            "nothing counts any more"
        );
    }

    #[test]
    fn small_steps_over_many_restarts_free_nothing() {
        let (mut wall, mut text) = (WALL, full_file(0, Some(WALL)));
        for _ in 0..200 {
            // A start of one second, in which the clock goes 59 s forward.
            let mut r = Rate::parse(&text, 0, Some(wall)).unwrap();
            wall += 1000 + 59_000;
            assert!(r.clock_set(1000, wall));
            text = r.file(1000, Some(wall));
        }
        // 200 seconds really ran.
        let mut r = Rate::parse(&text, 0, Some(wall)).unwrap();
        assert_eq!(
            r.take("ward", Right::Send, HOUR_MS - 200_001),
            Err(No::TooOften)
        );
        assert_eq!(r.take("ward", Right::Send, HOUR_MS - 200_000), Ok(()));
    }

    #[test]
    fn a_look_up_uses_up_no_question_and_no_send() {
        const KINDS: [(Right, usize); 3] =
            [(Right::Ask, 60), (Right::Send, 30), (Right::Search, 60)];
        for (used, max) in KINDS {
            let mut r = Rate::new();
            for _ in 0..max {
                r.take("ward", used, 0).unwrap();
            }
            // Before and after a restart: this kind is used up, the others are whole.
            let text = r.file(MIN_MS, Some(WALL));
            let after = Rate::parse(&text, 0, Some(WALL)).unwrap();
            for mut r in [r, after] {
                assert_eq!(r.take("ward", used, MIN_MS), Err(No::TooOften));
                for (other, max) in KINDS.into_iter().filter(|(k, _)| *k != used) {
                    for _ in 0..max {
                        assert_eq!(r.take("ward", other, MIN_MS), Ok(()), "{used:?} {other:?}");
                    }
                    assert_eq!(r.take("ward", other, MIN_MS), Err(No::TooOften));
                }
            }
        }
    }

    #[test]
    fn a_file_with_all_three_kinds_survives_a_restart() {
        let mut r = Rate::new();
        for (right, now) in [
            (Right::Ask, 0),
            (Right::Unattended, 1000),
            (Right::Search, 2000),
        ] {
            r.take("ward", right, now).unwrap();
        }
        r.take(AGENT, Right::Ask, 3000).unwrap();
        let text = r.file(3000, Some(WALL));
        assert_eq!(
            text,
            format!("nxlimits 1\nat {WALL}\ncalls ward ask 3\ncalls ward send 2\ncalls ward search 1\ncalls agent ask 0\nend\n")
        );
        let mut again = Rate::parse(&text, 0, Some(WALL)).unwrap();
        assert_eq!(again.file(0, Some(WALL)), text);
    }

    #[test]
    fn the_61st_look_up_is_refused() {
        let mut r = Rate::new();
        for i in 0..60 {
            assert_eq!(r.take("ward", Right::Search, i), Ok(()));
        }
        let no = r.take("ward", Right::Search, 60).unwrap_err();
        assert_eq!(
            no.message("ward", Right::Search, "ehr"),
            "too often: at most 60 per hour"
        );
        assert_eq!(
            no.rows(),
            ("app/refused-too-often", "app/refused-too-often-again")
        );
        assert_eq!(r.take("ward", Right::Search, HOUR_MS), Ok(()));
        // Both look-ups pass the one gate and are counted once, before they go out.
        let py = include_str!("med_py.rs");
        for f in ["fn remote_fhir(", "fn remote_hl7("] {
            let body = &py[py.find(f).unwrap()..];
            let body = &body[..body.find("\n}\n").unwrap()];
            let at = |w: &str| {
                assert_eq!(body.matches(w).count(), 1, "{f} {w}");
                body.find(w).unwrap()
            };
            assert!(
                at("may_search(server)") < at("med_app_svc::count(pass)"),
                "{f}"
            );
            assert!(at("med_app_svc::count(pass)") < at("raw_read(&call"), "{f}");
        }
    }

    #[test]
    fn a_damaged_file_uses_up_every_limit_for_an_hour() {
        let good = full_file(0, Some(WALL));
        let parse = |t: &str| Rate::parse(t, 0, Some(WALL));
        assert!(parse(&good).is_ok());
        // Cut short anywhere.
        for n in 0..good.len() {
            assert!(parse(&good[..n]).is_err(), "{n}");
        }
        let with = |line: &str| format!("nxlimits 1\nat {WALL}\n{line}\nend\n");
        assert!(parse(&with("calls ward ask 0 3600")).is_ok());
        for line in [
            "",
            "calls ward ask",
            "calls ward ask 3601",
            "calls ward ask +5",
            "calls ward ask 1  2",
            "calls ward other 1",
            "calls Ward? ask 1",
            "calls ward ask 1\ncalls ward ask 2",
            "calls ward search 1\ncalls ward search 2",
            "used-up",
            "used-up 1 2",
            "end",
            "more",
        ] {
            assert!(parse(&with(line)).is_err(), "{line:?}");
        }
        let over = format!("calls ward send{}", " 1".repeat(SENDS_PER_HOUR + 1));
        assert!(parse(&with(&over)).is_err());
        assert!(parse(&good.replace("nxlimits 1", "nxlimits 2")).is_err());
        assert!(parse(super::super::med_remote::LOST).is_err());

        let mut r = Rate::used_up(MIN_MS);
        for (app, right) in [
            ("ward", Right::Ask),
            ("new", Right::Send),
            (AGENT, Right::Ask),
            ("ward", Right::Search),
        ] {
            assert_eq!(r.take(app, right, MIN_MS + HOUR_MS - 1), Err(No::TooOften));
        }
        // The new file says so too: a restart does not end the hour.
        assert!(r.clock_set(MIN_MS, WALL), "the file is not written yet");
        let text = r.file(11 * MIN_MS, Some(WALL));
        let mut again = Rate::parse(&text, 0, Some(WALL)).unwrap();
        assert_eq!(
            again.take("ward", Right::Ask, 50 * MIN_MS - 1),
            Err(No::TooOften)
        );
        assert_eq!(again.take("ward", Right::Ask, 50 * MIN_MS), Ok(()));
        assert_eq!(r.take("ward", Right::Ask, MIN_MS + HOUR_MS), Ok(()));
        assert!(!r.file(MIN_MS + HOUR_MS, None).contains("used-up"));
    }

    #[test]
    fn the_file_of_the_counts() {
        let mut r = Rate::new();
        r.take("ward", Right::Unattended, 0).unwrap();
        r.take("ward", Right::Ask, 1500).unwrap();
        r.take(AGENT, Right::Ask, 9000).unwrap();
        let text = r.file(10_000, Some(WALL));
        assert_eq!(
            text,
            format!("nxlimits 1\nat {WALL}\ncalls ward ask 8\ncalls ward send 10\ncalls agent ask 1\nend\n")
        );
        assert_eq!(r.file(HOUR_MS * 2, None), "nxlimits 1\nat -\nend\n");
        // The longest there can be fits.
        let mut r = Rate::new();
        let name = |i: usize| format!("{:a>w$}", format!("-{i}"), w = 24);
        for i in 0..=MAX_COUNTED {
            let app = if i == MAX_COUNTED {
                AGENT.into()
            } else {
                name(i)
            };
            for kind in Kind::ALL {
                r.place(&app).unwrap().ends[kind as usize] = vec![HOUR_MS; kind.per_hour()];
            }
        }
        let text = r.file(HOUR_MS - 1, Some(u64::MAX));
        assert_eq!(
            Rate::parse(&text, 0, None).unwrap().calls.len(),
            MAX_COUNTED + 1
        );
        assert!(text.len() < LIMITS_MAX, "{}", text.len());
    }

    #[test]
    fn a_call_is_saved_before_it_goes_out() {
        // The locks and the file system are not mounted here.
        let svc = include_str!("med_app_svc.rs");
        let part = |f: &str| {
            let body = &svc[svc.find(f).expect(f)..];
            &body[..body.find("\n}\n").unwrap()]
        };
        assert_eq!(svc.matches("Ok(Counted(").count(), 1);
        assert!(part("pub fn count(").contains("counted_and_saved(now, |r| r.take(&pass.app"));
        assert!(part("pub fn patient(").contains("counted_and_saved(now, |r| r.patient(&pass.app"));
        let save = part("fn counted_and_saved(");
        let at = |w: &str| save.find(w).expect(w);
        assert!(
            at("unmounted") < at("take(&mut next)") && at("take(&mut next)") < at("save_limits(")
        );
        assert!(at("save_limits(") < at("LIMITS.lock().rate = saved"));
        assert!(save.contains("ok_or(No::Uncounted)"));
        // One place writes the file, and only on the core that owns it.
        assert_eq!(svc.matches("upsert_file_path(LIMITS_PATH").count(), 1);
        let write = part("fn save_limits(");
        assert!(write.find("on_core0()").unwrap() < write.find("upsert_file_path(").unwrap());
        // The RTC is written in one place, and never before the ages are safe.
        let time = include_str!("time_service.rs");
        let rtc = &time[time.find("fn set_rtc(").unwrap()..];
        let rtc = &rtc[..rtc.find("\n}\n").unwrap()];
        assert_eq!(time.matches("rtc_backend::write(").count(), 1);
        assert!(
            rtc.find("if !ages_are_safe()").unwrap() < rtc.find("rtc_backend::write(").unwrap()
        );
        // Both setters and the retry go through it.
        assert_eq!(time.matches("set_rtc(").count(), 4);
        assert_eq!(
            time.matches("wallclock::install").count(),
            3,
            "NTP, operator, boot"
        );
    }

    #[test]
    fn agent_may_send_needs_an_approval_to_send() {
        let may = |all: &[(&str, [u8; 32], Right, &str)]| list(all).agent_may_send();
        assert!(!may(&[]));
        assert!(!may(&[(AGENT, AGENT_DIGEST, Right::Ask, "ehr")]));
        assert!(!may(&[("ward", [7; 32], Right::Send, "ehr")]));
        assert!(may(&[(AGENT, AGENT_DIGEST, Right::Send, "ehr")]));
        assert!(may(&[(AGENT, AGENT_DIGEST, Right::Unattended, "ehr")]));
    }

    #[test]
    fn a_refusal_names_the_next_step() {
        assert_eq!(
            No::NotApproved.message("ward", Right::Send, "ehr-main"),
            "not approved (medical app allow ward send server=ehr-main)"
        );
        let has = |no: No, right, part: &str| {
            let m = no.message("ward", right, "ehr");
            assert!(m.contains(part), "{m}");
        };
        has(
            No::Unattended,
            Right::Unattended,
            "medical app allow agent send-unattended server=ehr",
        );
        has(No::Off, Right::Ask, "medical remote on");
        has(No::Off, Right::Unattended, "medical send on");
        has(No::ServerUnread, Right::Send, "medical send status");
        has(No::ServerUnread, Right::Ask, "medical remote status");
        has(No::NoRight, Right::Unattended, "results-unattended");
        has(No::Off, Right::Search, "medical remote on");
        has(No::NoRight, Right::Search, "records-search");
        has(
            No::NotApproved,
            Right::Search,
            "allow ward search server=ehr",
        );
        has(No::TooOften, Right::Search, "at most 60 per hour");
        for no in [No::NoIdentity, No::NotForAgent] {
            for part in ["signed app", "right search", "approved by an Admin"] {
                has(no, Right::Search, part);
            }
        }
        // A script names the server: no text of its own gets on the console.
        let m = No::NotApproved.message("ward", Right::Send, "x\r\nmedical send: sent");
        assert_eq!(
            m,
            "not approved (medical app allow ward send server=<name>)"
        );
    }
}
