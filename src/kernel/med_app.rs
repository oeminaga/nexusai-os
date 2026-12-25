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
/// The agent's place in [`Rate`] and, through `app_ids::audit_user`, in the
/// audit rows: no script has this id.
pub const AGENT_ID: ScriptId = NO_SCRIPT;
/// "There is no such server entry, or it cannot be read": fits no approval.
pub const NO_ENTRY: [u8; 32] = [0; 32];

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
const HOUR_MS: u64 = 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Right {
    /// Free-text questions about patients (`medical remote` servers).
    Ask,
    /// Prepare results; a clinician releases them (`medical send` entries).
    Send,
    /// Send without a clinician.  Does not include [`Right::Send`].
    Unattended,
}

impl Right {
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Send => "send",
            Self::Unattended => "send-unattended",
        }
    }

    #[must_use]
    pub fn from_word(w: &str) -> Option<Self> {
        [Self::Ask, Self::Send, Self::Unattended]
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
        }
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
}

impl Approval {
    fn is(&self, app: &str, right: Right, server: &str) -> bool {
        self.app == app && self.right == right && self.server == server
    }

    fn valid(&self) -> bool {
        app_code::valid_name(&self.app)
            && server_ok(&self.server)
            && (self.app == AGENT) == (self.digest == AGENT_DIGEST)
            && self.entry != NO_ENTRY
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
            let ["allow", app, right, server, digest, entry] = words.as_slice() else {
                return Err(bad);
            };
            let a = Approval {
                app: String::from(*app),
                digest: digest_of(digest).ok_or(bad)?,
                right: Right::from_word(right).ok_or(bad)?,
                server: String::from(*server),
                entry: digest_of(entry).ok_or(bad)?,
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
            let _ = writeln!(
                o,
                "allow {} {} {} {} {}",
                a.app,
                a.right.word(),
                a.server,
                hex(&a.digest),
                hex(&a.entry)
            );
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
        self.0
            .iter()
            .any(|a| a.app == AGENT && a.right != Right::Ask)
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
    /// Neither a signed app nor the agent.
    NoIdentity,
    /// Not in the app's manifest.
    NoRight,
    NotApproved,
    /// Approved for another version of the app.
    Changed,
    /// The server entry is gone or no longer the approved one.
    ServerChanged,
    /// The approvals could not be read, so there are none.
    Unreadable,
    /// `medical remote` or `medical send` is switched off.
    Off,
    TooOften,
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
            Self::NoIdentity => ("app/refused-identity", "app/refused-identity-again"),
            Self::NoRight => ("app/refused-right", "app/refused-right-again"),
            Self::NotApproved => ("app/refused-approval", "app/refused-approval-again"),
            Self::Changed => ("app/refused-app-changed", "app/refused-app-changed-again"),
            Self::ServerChanged => (
                "app/refused-server-changed",
                "app/refused-server-changed-again",
            ),
            Self::Unreadable => ("app/refused-unreadable", "app/refused-unreadable-again"),
            Self::Off => ("app/refused-off", "app/refused-off-again"),
            Self::TooOften => ("app/refused-too-often", "app/refused-too-often-again"),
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
            Self::Unreadable => {
                "the approvals could not be read, so no app is approved (medical app list)".into()
            }
            Self::Off => alloc::format!(
                "switched off (medical {} on)",
                if right == Right::Ask {
                    "remote"
                } else {
                    "send"
                }
            ),
            Self::TooOften => alloc::format!(
                "too often: at most {} per hour",
                if right == Right::Ask {
                    ASKS_PER_HOUR
                } else {
                    SENDS_PER_HOUR
                }
            ),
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
    /// SHA-256 of the server's entry now, or [`NO_ENTRY`].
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

/// Calls of the last hour of one script id: `true` = questions.
type Calls = (ScriptId, bool, Vec<u64>);

/// Kept across runs of an app: a restart must not give it a new allowance.
#[derive(Debug, Default)]
pub struct Rate(Vec<Calls>);

impl Rate {
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    /// Count one call, or refuse it.  Both ways of sending share one limit.
    /// A refused call does not count.
    pub fn take(&mut self, app: ScriptId, right: Right, now_ms: u64) -> Result<(), No> {
        let asks = right == Right::Ask;
        let max = if asks { ASKS_PER_HOUR } else { SENDS_PER_HOUR };
        let Some((_, _, times)) = self.0.iter_mut().find(|(i, k, _)| *i == app && *k == asks)
        else {
            self.0.push((app, asks, alloc::vec![now_ms]));
            return Ok(());
        };
        times.retain(|t| now_ms.saturating_sub(*t) < HOUR_MS);
        if times.len() >= max {
            return Err(No::TooOften);
        }
        times.push(now_ms);
        Ok(())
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

    const EVERY: [Right; 3] = [Right::Ask, Right::Send, Right::Unattended];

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
        for r in EVERY {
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
            (AGENT, AGENT_DIGEST, Right::Send, "ehr"),
        ]);
        for l in [Approvals::new(), l, full()] {
            let text = l.text();
            assert!(text.len() <= FILE_MAX, "{}", text.len());
            assert_eq!(Approvals::parse(&text), Ok(l));
        }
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
            assert_eq!(r.take(40, right, i as u64), Ok(()));
        }
        for right in [Right::Send, Right::Unattended] {
            assert_eq!(r.take(40, right, 31), Err(No::TooOften));
        }
        for i in 0..60 {
            assert_eq!(r.take(40, Right::Ask, i), Ok(()));
        }
        assert_eq!(r.take(40, Right::Ask, 61), Err(No::TooOften));
        // Others are not affected; the agent has a place of its own.
        assert_eq!(r.take(41, Right::Send, 31), Ok(()));
        assert_eq!(r.take(AGENT_ID, Right::Send, 31), Ok(()));
        // An hour after the first one there is room for one, not for all.
        assert_eq!(r.take(40, Right::Send, HOUR_MS - 1), Err(No::TooOften));
        assert_eq!(r.take(40, Right::Send, HOUR_MS), Ok(()));
        assert_eq!(r.take(40, Right::Send, HOUR_MS), Err(No::TooOften));
        assert_eq!(r.take(40, Right::Ask, HOUR_MS), Ok(()));
        assert_eq!(r.take(40, Right::Ask, HOUR_MS), Err(No::TooOften));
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
        has(No::NoRight, Right::Unattended, "results-unattended");
        // A script names the server: no text of its own gets on the console.
        let m = No::NotApproved.message("ward", Right::Send, "x\r\nmedical send: sent");
        assert_eq!(
            m,
            "not approved (medical app allow ward send server=<name>)"
        );
    }
}
