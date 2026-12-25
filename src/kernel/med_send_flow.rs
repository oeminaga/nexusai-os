//! Releasing measurements to a hospital's EHR (2026-12-23): who the patient
//! is, the questions a clinician answers, and what became of each send.
//!
//! Pure leaf: no clock, store, lock, network or console; the caller passes
//! everything in and prints the lines (patient data: `write_echo` only).
//! A mistake here files a value under the wrong patient or sends it twice, so
//! whatever is not certain ends the flow.

use super::hl7_msg::{Patient, PatientId, Txt};
use super::ieee11073_obs::RECS_PER_AGENT;
use super::med_app_svc::Unattended;
use super::med_send::{Before, DeviceId, Left, Mode, Reading, MAX_AGE_S};
use crate::kernel::time_civil;
use alloc::format;
use alloc::string::{String, ToString as _};
use alloc::sync::Arc;
use alloc::vec::Vec;

// ── The patient ─────────────────────────────────────────────────────────────

/// A patient as a hospital system reported them, never as somebody typed them.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Subject {
    pub id: String,
    pub authority: String,
    pub authority_oid: String,
    pub id_type: String,
    pub family: String,
    pub given: String,
    /// YYYYMMDD
    pub birth: String,
    /// The HL7 code (`F`, `M`, …), empty when not stated.
    pub sex: String,
    pub visit: Option<String>,
    pub fhir_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoPatient {
    NotFound,
    Several,
    /// Only a FHIR server says this; HL7 has no such field.
    Inactive,
    Deceased,
    Discharged,
    NoBirth,
    /// Neither a family nor a given name: nobody could check who it is.
    NoName,
    OtherAuthority,
    Disagree,
    /// An app named an id, a family name and a birth date that are not one
    /// patient's (2026-12-24).  Which of them is wrong is never said: an app
    /// could try until it fits.
    OtherPerson,
    /// The server answered, but not in a way that can be read.  Not the same
    /// as "no such patient".
    Unreadable,
}

impl NoPatient {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "no patient with this ID was found",
            Self::Several => "more than one patient has this ID",
            Self::Inactive => "the patient record is not active",
            Self::Deceased => "the patient is recorded as deceased",
            Self::Discharged => "the patient is discharged",
            Self::NoBirth => "the patient record has no full birth date",
            Self::NoName => {
                "the patient record has no name; ask the hospital to correct the record, then try again"
            }
            Self::OtherAuthority => "this ID belongs to another issuer",
            Self::Disagree => "two records of this patient differ in birth date or sex",
            Self::OtherPerson => {
                "no patient has this ID, family name and birth date together in the hospital's record"
            }
            Self::Unreadable => "the patient data received could not be read",
        }
    }

    /// What an app hears that named an ID, a family name and a birth date
    /// (2026-12-24).  `records` are the family names and birth dates of the
    /// records with that ID.  "Deceased" or "discharged" is a fact about a
    /// person: it is said only to a caller who had all three right.  A number
    /// nobody has, or a record without a name, would say which part is wrong.
    #[must_use]
    pub fn for_claim(self, c: &Claim<'_>, records: &[(String, String)]) -> Self {
        let known = !records.is_empty() && records.iter().all(|(f, b)| c.is_person(f, b));
        match self {
            Self::Several
            | Self::Inactive
            | Self::Deceased
            | Self::Discharged
            | Self::Disagree
            | Self::Unreadable
                if known =>
            {
                self
            }
            _ => Self::OtherPerson,
        }
    }
}

/// One stay on the admission list.
#[derive(Clone, PartialEq, Eq)]
pub struct Listed {
    pub patient: Patient,
    /// PV1-19, empty when not known.
    pub visit: String,
    pub discharged: bool,
}

/// A field's text.  `""` is HL7 for "deleted", so it says nothing.  Bytes that
/// are not UTF-8 are left out: guessed letters must not become somebody's name.
fn said<const N: usize>(t: &Txt<N>) -> &str {
    t.as_str().filter(|s| *s != "\"\"").unwrap_or("")
}

fn ids(p: &Patient) -> impl Iterator<Item = &PatientId> {
    p.ids.iter().take(usize::from(p.id_count))
}

/// The identifier `id` issued by `authority`, which is a name or an OID.
fn issued<'a>(p: &'a Patient, id: &str, authority: &str) -> Option<&'a PatientId> {
    // Two empty texts are equal, but they name nobody.
    if id.is_empty() || authority.is_empty() {
        return None;
    }
    ids(p).find(|i| {
        i.id.as_bytes() == id.as_bytes()
            && [i.authority.as_bytes(), i.authority_oid.as_bytes()].contains(&authority.as_bytes())
    })
}

/// Whether a record is one of the chosen patient, by its identifiers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Same {
    Yes,
    /// The number is there, but nobody can tell whose it is.
    Unclear,
    No,
}

/// `names` are all names of one issuer; empty ones say nothing, nor does one
/// that was deleted or cannot be read.  One system sends the name, another the
/// OID, and those cannot be compared: only two different names, or two
/// different OIDs, are two issuers.  Two OIDs under one name are a riddle.
fn same_id(p: &Patient, id: &str, names: &[&str]) -> Same {
    let oid = |n: &str| n.contains('.') && n.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let known = || names.iter().copied().filter(|n| !n.is_empty());
    let mut out = Same::No;
    for i in ids(p).filter(|i| !id.is_empty() && i.id.as_bytes() == id.as_bytes()) {
        let own = [said(&i.authority), said(&i.authority_oid)];
        let own = || own.into_iter().filter(|n| !n.is_empty());
        // Of one kind (name or OID): does any pair exist, is any pair equal?
        let pairs = |kind: bool| {
            let mine = || own().filter(move |n| oid(n) == kind);
            let theirs = || known().filter(move |n| oid(n) == kind);
            let equal = mine().any(|o| theirs().any(|n| n == o));
            (mine().next().is_some() && theirs().next().is_some(), equal)
        };
        match (pairs(true), pairs(false)) {
            ((_, true), _) | ((false, _), (_, true)) => return Same::Yes,
            ((true, false), (_, true)) | ((false, _), (false, _)) => out = Same::Unclear,
            _ => {}
        }
    }
    out
}

/// The leading digits of PID-7, at most a whole day.
fn birth_digits(p: &Patient) -> &str {
    let s = said(&p.birth);
    let n = s.bytes().take(8).take_while(u8::is_ascii_digit).count();
    s.get(..n).unwrap_or("")
}

/// PID-7 is empty or starts with a year, a month or a day.  `1980-05-05` is
/// none of them, and its first four digits would hide the rest.
fn birth_readable(p: &Patient) -> bool {
    let rest = said(&p.birth).get(birth_digits(p).len()..).unwrap_or("");
    let offset = rest.strip_prefix(['+', '-']);
    let offset = offset.is_some_and(|o| o.len() == 4 && o.bytes().all(|b| b.is_ascii_digit()));
    !p.birth_unread
        && p.birth.as_str().is_some()
        && match birth_digits(p).len() {
            0 => rest.is_empty(),
            4 | 6 => rest.is_empty() || offset,
            n => n == 8,
        }
}

/// The HL7 code, empty when it says nothing.  `U` is HL7 for "unknown".
fn known_sex(s: &str) -> &str {
    if s == "U" {
        ""
    } else {
        s
    }
}

fn sex_readable(p: &Patient) -> bool {
    !p.sex_unread && p.sex.as_str().is_some()
}

/// A whole day that exists.  `days_from_civil` would refuse years before 1970.
fn whole_day(s: &str) -> bool {
    let num = |r: core::ops::Range<usize>| s.get(r).and_then(|t| t.parse::<u32>().ok());
    let (Some(y), Some(m), Some(d)) = (num(0..4), num(4..6), num(6..8)) else {
        return false;
    };
    let Ok(m) = u8::try_from(m) else {
        return false;
    };
    s.len() == 8
        && s.bytes().all(|b| b.is_ascii_digit())
        && (1..=12).contains(&m)
        && (1..=u32::from(time_civil::days_in_month(y, m))).contains(&d)
}

/// Alive only when the record says nothing else: a death note that was sent
/// and cannot be read must not count as "not sent" (review, 2026-12-23).
fn alive(p: &Patient) -> Result<(), NoPatient> {
    let flag = said(&p.dead).trim();
    let no = ["", "N", "NO"].iter().any(|n| flag.eq_ignore_ascii_case(n));
    if !said(&p.died).is_empty() || !no {
        return Err(NoPatient::Deceased);
    }
    if p.death_unread || p.died.as_str().is_none() || p.dead.as_str().is_none() {
        return Err(NoPatient::Unreadable);
    }
    Ok(())
}

/// What can be read of `p` contradicts the patient born `birth` with `sex`.
/// What one side does not state is not a contradiction; names are left to the
/// clinician, they change and are spelled in many ways.
fn differs(birth: &str, sex: &str, p: &Patient) -> bool {
    let (sex, other) = (known_sex(sex), known_sex(said(&p.sex)));
    (birth_readable(p) && !birth.starts_with(birth_digits(p)))
        || (sex_readable(p) && !sex.is_empty() && !other.is_empty() && sex != other)
}

/// `p`, a record of the patient or perhaps of them, fits what is known.
fn fits(birth: &str, sex: &str, p: &Patient) -> Result<(), NoPatient> {
    alive(p)?;
    if differs(birth, sex, p) {
        return Err(NoPatient::Disagree);
    }
    if !birth_readable(p) || !sex_readable(p) {
        return Err(NoPatient::Unreadable);
    }
    Ok(())
}

/// No record on the admission list speaks against `s`, whose issuer has
/// `names`.
fn list_fits(s: &Subject, names: &[&str], list: &[Listed]) -> Result<(), NoPatient> {
    for l in list {
        let p = &l.patient;
        match same_id(p, &s.id, names) {
            Same::Yes | Same::Unclear => fits(&s.birth, &s.sex, p)?,
            // The number may be among the identifiers that were not kept.
            // Most such records are somebody else's, so only a death stops
            // the release: on the same birth date whatever the sex says, else
            // when nothing readable contradicts the patient.  A death note
            // may come without a birth date (review, 2026-12-23).
            Same::No if p.ids_dropped > 0 => {
                let same_day = !s.birth.is_empty() && birth_digits(p) == s.birth;
                if same_day || !differs(&s.birth, &s.sex, p) {
                    alive(p)?;
                }
            }
            Same::No => {}
        }
    }
    Ok(())
}

/// The clinician confirms a person: a record without any name shows none.
pub fn named(family: &str, given: &str) -> Result<(), NoPatient> {
    let none = |s: &str| matches!(s.trim(), "" | "\"\"");
    if none(family) && none(given) {
        return Err(NoPatient::NoName);
    }
    Ok(())
}

/// The patient `id` of `authority`, as `looked_up` (the patient server's
/// answer) or, without a lookup, the admission list knows them.
///
/// `list` has to be the whole list.  A list that could not be read, or a
/// server that holds more patients than it sent, is the caller's to refuse.
pub fn subject(
    id: &str,
    authority: &str,
    list: &[Listed],
    looked_up: Option<&[Patient]>,
) -> Result<Subject, NoPatient> {
    let issued_here = |p: &&Patient| issued(p, id, authority).is_some();
    let known: Vec<&Patient> = match looked_up {
        Some(found) => found.iter().collect(),
        None => list.iter().map(|l| &l.patient).collect(),
    };
    let hidden = |p: &&Patient| p.ids_dropped > 0 && !issued_here(p);
    let own: Vec<&Patient> = known.iter().copied().filter(issued_here).collect();
    // On the admission list alone such a record is no hint: see `list_fits`.
    if looked_up.is_some() && known.iter().any(hidden) {
        return Err(NoPatient::Unreadable);
    }
    if own.is_empty() {
        let elsewhere = |p: &&Patient| ids(p).any(|i| i.id.as_bytes() == id.as_bytes());
        return Err(if !id.is_empty() && known.iter().any(elsewhere) {
            NoPatient::OtherAuthority
        } else {
            NoPatient::NotFound
        });
    }
    own.iter().try_for_each(|p| alive(p))?;
    let one = if looked_up.is_some() {
        own
    } else {
        // Without a lookup only a present stay names the patient.
        let stays = list.iter().filter(|l| !l.discharged).map(|l| &l.patient);
        let now: Vec<&Patient> = stays.filter(issued_here).collect();
        if now.is_empty() {
            return Err(NoPatient::Discharged);
        }
        now
    };
    let [p] = one.as_slice() else {
        return Err(NoPatient::Several);
    };
    let own = issued(p, id, authority).ok_or(NoPatient::NotFound)?;
    if !birth_readable(p) || !sex_readable(p) {
        return Err(NoPatient::Unreadable);
    }
    // The clinician must not confirm half a name.
    if p.family.as_str().is_none() || p.given.as_str().is_none() {
        return Err(NoPatient::Unreadable);
    }
    let birth = birth_digits(p);
    if !whole_day(birth) {
        return Err(NoPatient::NoBirth);
    }
    named(said(&p.family), said(&p.given))?;
    let mut s = Subject {
        id: id.into(),
        authority: said(&own.authority).into(),
        authority_oid: said(&own.authority_oid).into(),
        id_type: said(&own.id_type).into(),
        family: said(&p.family).into(),
        given: said(&p.given).into(),
        birth: birth.into(),
        sex: said(&p.sex).into(),
        visit: None,
        fhir_id: None,
    };
    // One system names the issuer, another gives its OID.  The chosen record
    // may know both, so everything is looked at again by all its names.
    let names = [authority, said(&own.authority), said(&own.authority_oid)];
    for other in looked_up.unwrap_or(&[]) {
        if !core::ptr::eq(other, *p) {
            match same_id(other, id, &names) {
                Same::Yes => return Err(NoPatient::Several),
                Same::Unclear => fits(&s.birth, &s.sex, other)?,
                Same::No => {}
            }
        }
    }
    list_fits(&s, &names, list)?;
    let present = list.iter().filter(|l| !l.discharged);
    let stays: Vec<(&Listed, Same)> = present
        .map(|l| (l, same_id(&l.patient, id, &names)))
        .filter(|(_, same)| *same != Same::No)
        .collect();
    let sure = stays.iter().filter(|(_, same)| *same == Same::Yes).count();
    if looked_up.is_none() && sure > 1 {
        return Err(NoPatient::Several);
    }
    // Two present stays, or one that may be somebody else's: nobody can say
    // which one the values belong to.
    if let [(l, Same::Yes)] = stays.as_slice() {
        s.visit = (!matches!(l.visit.as_str(), "" | "\"\"")).then(|| l.visit.clone());
    }
    Ok(s)
}

/// The admission list does not contradict a patient found elsewhere (FHIR).
/// A patient who is not on it is no contradiction.
pub fn agree(s: &Subject, list: &[Listed], authority: &str) -> Result<(), NoPatient> {
    list_fits(s, &[authority, &s.authority, &s.authority_oid], list)
}

/// Whom an app means (2026-12-24).  A wrong number alone must not reach
/// another patient, so there are three things to get wrong at once.
#[derive(Clone, Copy)]
pub struct Claim<'a> {
    pub id: &'a str,
    pub family: &'a str,
    /// YYYY-MM-DD
    pub birth: &'a str,
}

impl Claim<'_> {
    /// Before a server is asked: a missing part, or a birth date in another
    /// form, fits nobody.
    #[must_use]
    pub fn whole(&self) -> bool {
        let digits: String = self.birth.chars().filter(|c| *c != '-').collect();
        !self.id.is_empty()
            && self.id.len() <= 128
            && !self.id.chars().any(char::is_control)
            && !matches!(self.family.trim(), "" | "\"\"")
            && whole_day(&digits)
            && self.birth == day(&digits)
    }

    /// A record with this family name and birth date (YYYYMMDD).  Letters are
    /// compared without case, everything else as it is: `Muller` may be
    /// another person than `Müller`.
    #[must_use]
    pub fn is_person(&self, family: &str, birth: &str) -> bool {
        let small = |t: &str| t.trim().to_lowercase();
        let family = small(family);
        // Two blanks, or two delete marks, are equal and nobody's name.
        !matches!(family.as_str(), "" | "\"\"")
            && small(self.family) == family
            && whole_day(birth)
            && self.birth == day(birth)
    }
}

/// The hospital's record says all three.
pub fn claim_fits(c: &Claim<'_>, s: &Subject) -> Result<(), NoPatient> {
    if !s.id.is_empty() && c.id == s.id && c.is_person(&s.family, &s.birth) {
        Ok(())
    } else {
        Err(NoPatient::OtherPerson)
    }
}

/// The family names and birth dates of all records with `id` of `authority`,
/// for [`NoPatient::for_claim`]; what cannot be read is empty.
#[must_use]
pub fn persons(
    id: &str,
    authority: &str,
    list: &[Listed],
    looked_up: Option<&[Patient]>,
) -> Vec<(String, String)> {
    let known: Vec<&Patient> = match looked_up {
        Some(found) => found.iter().collect(),
        None => list.iter().map(|l| &l.patient).collect(),
    };
    known
        .into_iter()
        .filter(|p| issued(p, id, authority).is_some())
        .map(|p| (said(&p.family).into(), birth_digits(p).into()))
        .collect()
}

/// `Debug` that prints the named fields only: what is left out is patient
/// data, and `{:?}` ends in logs and panic texts.
macro_rules! debug_without_data {
    ($($t:ident { $($f:ident),* })*) => { $(
        impl core::fmt::Debug for $t {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.debug_struct(stringify!($t))
                    $(.field(stringify!($f), &self.$f))*
                    .finish_non_exhaustive()
            }
        }
    )* };
}

debug_without_data! {
    Subject {}
    Listed { discharged }
    Offer { left }
    Release { dest, mode, checked, app }
    Flow { dest, mode, user, app, stage }
    SentValue {}
    To {}
    Pending { n, dest, mode }
}

impl core::fmt::Debug for Step {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Ask(l) => write!(f, "Ask({} lines)", l.len()),
            Self::Send(r) => f.debug_tuple("Send").field(r).finish(),
            Self::Ended(t) => f.debug_tuple("Ended").field(t).finish(),
        }
    }
}

// ── The questions ───────────────────────────────────────────────────────────

/// Each answer has to come within this time.
pub const ANSWER_MS: u64 = 120_000;

/// What one labelled device has.
#[derive(Clone, PartialEq, Eq)]
pub struct Offer {
    pub device: DeviceId,
    pub label: String,
    pub readings: Vec<Reading>,
    /// What was left out and why (`med_send::offered`).
    pub left: Vec<(Left, usize)>,
}

/// Who looked at the patient and the values before they went out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checked {
    /// The user who typed `yes`.
    Clinician(u32),
    /// The message has to say so, and is never final.
    Nobody,
}

/// What a result says that nobody checked (HL7 NTE-3, FHIR `note`).
pub const NOT_CHECKED: &str = "Sent automatically by a monitoring device; not checked by a person.";

/// The app, or the agent, a send is made for (2026-12-24).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct App {
    /// `app_ids::audit_user`.
    pub user: u32,
    /// Covers its code, the right and the server; for the app's audit rows,
    /// because the number of an app can be used again.
    pub hash: u32,
}

/// What was released: exactly what was shown, or named by an app.
#[derive(Clone, PartialEq, Eq)]
pub struct Release {
    pub dest: String,
    pub mode: Mode,
    pub checked: Checked,
    /// `None`: a clinician at the console.
    pub app: Option<App>,
    pub subject: Subject,
    /// Tells the device apart in [`sent_values`]; never sent or shown.
    pub device_id: DeviceId,
    pub label: String,
    pub readings: Vec<Reading>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Step {
    /// Lines to print; the last question among them is open.
    Ask(Vec<String>),
    Send(Release),
    /// Nothing was sent.  Holds no patient data.
    Ended(String),
}

#[derive(Clone, Copy, Debug)]
enum Stage {
    Device,
    Readings,
    Confirm,
}

/// One release being asked for.  It owns copies of all it shows, so the
/// numbers keep their meaning when new readings arrive meanwhile.
#[derive(Clone)]
pub struct Flow {
    dest: String,
    mode: Mode,
    /// Who began it: the clinician, or the app itself.
    user: u32,
    app: Option<App>,
    subject: Subject,
    /// Devices with something to send.  After the first answer only the
    /// chosen one, after the second only the chosen readings.
    offers: Vec<Offer>,
    stage: Stage,
    offset_min: Option<i16>,
    start_unix: u64,
    start_ms: u64,
    deadline_ms: u64,
}

/// Text from other systems as it may go to a terminal.  Besides control
/// characters, those that reverse or hide text are replaced: they could make
/// one name look like another.  What is sent is not changed.
fn clean(s: &str) -> String {
    let bad = |c: char| {
        c.is_control()
            || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}' | '\u{200e}'
                | '\u{200f}' | '\u{feff}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{e0000}'..='\u{e007f}')
    };
    s.chars().map(|c| if bad(c) { '?' } else { c }).collect()
}

/// A part that is not there keeps its place, or a given name would be taken
/// for the family name.
fn full_name(s: &Subject) -> String {
    if s.family.is_empty() && s.given.is_empty() {
        return "(no name)".into();
    }
    let part = |t: &str| {
        if t.is_empty() {
            "(none)".into()
        } else {
            clean(t)
        }
    };
    format!("{}, {}", part(&s.family), part(&s.given))
}

/// `1980-01-01`.
fn day(birth: &str) -> String {
    match (birth.get(..4), birth.get(4..6), birth.get(6..)) {
        (Some(y), Some(m), Some(d)) => clean(&format!("{y}-{m}-{d}")),
        _ => clean(birth),
    }
}

/// The value with its unit, as every list shows it.
#[must_use]
pub fn value(r: &Reading) -> String {
    let one = |p: &super::med_send::Part| format!("{} {}", p.value, p.ucum);
    let all: Vec<String> = match r.parts.as_slice() {
        [p] => alloc::vec![one(p)],
        many => many
            .iter()
            .map(|p| format!("{} {}", p.name, one(p)))
            .collect(),
    };
    clean(&all.join(", "))
}

/// Without a stamp nobody knows when it was measured.
fn time_is(r: &Reading) -> &'static str {
    if r.stamped {
        "measured"
    } else {
        "received"
    }
}

#[must_use]
pub fn why(l: Left) -> &'static str {
    match l {
        Left::Old => "older than 15 minutes",
        Left::Clock => "device time does not fit",
        Left::BadStamp => "device time unreadable",
        Left::NoOffset => "no utc-offset set",
        Left::NotANumber => "not a number",
        Left::Person => "device names a person number",
        Left::NoCode => "no approved code",
        Left::HalfPressure => "incomplete blood pressure",
        Left::Used => "already sent",
        Left::Unsure => "already sent, or not confirmed",
        Left::Repeat => "repeated",
    }
}

/// `2 (older than 15 minutes), 1 (no approved code)`.
fn reasons(offers: &[Offer]) -> String {
    let all = Left::ALL.iter().filter_map(|l| {
        let same = offers.iter().flat_map(|o| &o.left).filter(|(k, _)| k == l);
        let n: usize = same.map(|(_, n)| *n).sum();
        (n > 0).then(|| format!("{n} ({})", why(*l)))
    });
    all.collect::<Vec<_>>().join(", ")
}

/// The 0-based place a typed number means.  Only the text that was printed
/// counts: `+1` and `01` are not it.
fn pick(word: &str, of: usize) -> Option<usize> {
    (0..of).find(|i| (i + 1).to_string() == word)
}

const CANCELLED: &str = "Cancelled";
const NO_SUCH: &str = "Not one of the numbers shown";

/// Distinct numbers, in the order of the list, or what is wrong with them.
fn pick_many(line: &str, of: usize) -> Result<Vec<usize>, &'static str> {
    let mut out = Vec::new();
    for w in line.split_whitespace() {
        let i = pick(w, of).ok_or(NO_SUCH)?;
        if out.contains(&i) {
            return Err("The same number twice");
        }
        out.push(i);
    }
    out.sort_unstable();
    if out.is_empty() {
        return Err(NO_SUCH);
    }
    Ok(out)
}

/// A reading an app named cannot be sent: not offered now, another device's,
/// or named twice.  Nothing was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotOffered;

/// Why a set was not released.  Nothing was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotReleased {
    /// The two minutes are over.
    Late,
    /// No reading was named yet.
    NotNamed,
    /// The proof belongs to another call, or the set to no app.
    OtherCall,
    /// The one who said yes is an app or the agent.
    NotAPerson,
}

impl NotReleased {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Late => "no answer within 2 minutes",
            Self::NotNamed => "no readings were named",
            Self::OtherCall => "this call may not release the set",
            Self::NotAPerson => "only a clinician may confirm the set",
        }
    }
}

fn over(why: &str) -> (Option<Flow>, Step) {
    (None, Step::Ended(format!("{why}; nothing was sent")))
}

impl Flow {
    /// `offers` holds labelled devices only.  The device is asked for even
    /// when there is one: its label ties the values to the patient.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        dest: &str,
        mode: Mode,
        user: u32,
        subject: Subject,
        offers: Vec<Offer>,
        offset_min: Option<i16>,
        now_unix: u64,
        now_ms: u64,
    ) -> (Option<Flow>, Step) {
        let (offers, none): (Vec<Offer>, Vec<Offer>) =
            offers.into_iter().partition(|o| !o.readings.is_empty());
        if offers.is_empty() {
            let mut all = reasons(&none);
            if all.is_empty() {
                all = "no readings from a labelled device".into();
            }
            return (None, Step::Ended(format!("Nothing to send: {all}")));
        }
        let flow = Self {
            dest: dest.into(),
            mode,
            user,
            app: None,
            subject,
            offers,
            stage: Stage::Device,
            offset_min,
            start_unix: now_unix,
            start_ms: now_ms,
            deadline_ms: now_ms.saturating_add(ANSWER_MS),
        };
        let lines = flow.ask_device(&none, now_ms);
        (Some(flow), Step::Ask(lines))
    }

    /// The time to answer is over: drop the flow, it holds patient data.
    #[must_use]
    pub fn expired(&self, now_ms: u64) -> bool {
        now_ms > self.deadline_ms
    }

    /// The next typed line.  Anything but the expected answer ends the flow.
    #[must_use]
    pub fn answer(mut self, line: &str, now_ms: u64) -> (Option<Flow>, Step) {
        if self.expired(now_ms) {
            return over("No answer within 2 minutes");
        }
        // A typed line would make the app the clinician who released it.
        if self.app.is_some() {
            return over(CANCELLED);
        }
        // A mistyped number is not a decision to stop, and is not told as one.
        if line.trim() == "cancel" {
            return over(CANCELLED);
        }
        self.deadline_ms = now_ms.saturating_add(ANSWER_MS);
        match self.stage {
            Stage::Device => {
                let Some(i) = pick(line.trim(), self.offers.len()) else {
                    return over(NO_SUCH);
                };
                self.offers = self.offers.into_iter().skip(i).take(1).collect();
                self.stage = Stage::Readings;
                let lines = self.ask_readings(now_ms);
                (Some(self), Step::Ask(lines))
            }
            Stage::Readings => {
                let Some(o) = self.offers.first_mut() else {
                    return over(CANCELLED);
                };
                let chosen = match pick_many(line, o.readings.len()) {
                    Ok(c) => c,
                    Err(why) => return over(why),
                };
                let mut i = 0..;
                o.readings
                    .retain(|_| i.next().is_some_and(|i| chosen.contains(&i)));
                self.stage = Stage::Confirm;
                let lines = self.ask_yes(now_ms);
                (Some(self), Step::Ask(lines))
            }
            Stage::Confirm => match (line, self.offers.pop()) {
                ("yes", Some(o)) => {
                    let release = Release {
                        dest: self.dest,
                        mode: self.mode,
                        checked: Checked::Clinician(self.user),
                        app: None,
                        subject: self.subject,
                        device_id: o.device,
                        label: o.label,
                        readings: o.readings,
                    };
                    (None, Step::Send(release))
                }
                _ => over(CANCELLED),
            },
        }
    }

    /// A send of `app` for a patient who was looked up (2026-12-24).  It holds
    /// no readings yet: [`Flow::named`] takes them from the store of that
    /// moment.
    #[must_use]
    pub fn prepared(dest: &str, mode: Mode, app: App, subject: Subject, now_ms: u64) -> Self {
        Self {
            dest: dest.into(),
            mode,
            user: app.user,
            app: Some(app),
            subject,
            offers: Vec::new(),
            stage: Stage::Device,
            offset_min: None,
            start_unix: 0,
            start_ms: now_ms,
            deadline_ms: now_ms.saturating_add(ANSWER_MS),
        }
    }

    /// Whom the audit rows of this set name besides the clinician.
    #[must_use]
    pub fn app(&self) -> Option<App> {
        self.app
    }

    #[must_use]
    pub fn dest(&self) -> &str {
        &self.dest
    }

    /// Whom the set is for, at the server with this entry.
    #[must_use]
    pub fn to(&self, server: String) -> To {
        To::new(server, &self.subject)
    }

    /// Every chosen reading has the measuring device's own time.  `false`
    /// while none is chosen.  For the agent's reasons (spec section 7a).
    #[must_use]
    pub fn all_stamped(&self) -> bool {
        self.chosen()
            .is_some_and(|o| o.readings.iter().all(|r| r.stamped))
    }

    /// The chosen device's label; empty while nothing is chosen.
    #[must_use]
    pub fn label(&self) -> &str {
        self.chosen().map_or("", |o| &o.label)
    }

    /// What the chosen device has besides and why it is not offered; empty
    /// while nothing is chosen.
    #[must_use]
    pub fn left(&self) -> &[(Left, usize)] {
        self.chosen().map_or(&[], |o| &o.left)
    }

    fn chosen(&self) -> Option<&Offer> {
        match self.stage {
            Stage::Confirm => self.offers.last(),
            _ => None,
        }
    }

    /// Choose the readings `numbers` of `device` ([`DeviceId::short`]) out of
    /// `offers`, which are made now, at (Unix time, uptime).  A reading is
    /// named by the first of its record numbers.  All of them or none: the
    /// rest of a set nobody asked for must not go out.
    pub fn named(
        mut self,
        offers: Vec<Offer>,
        offset_min: Option<i16>,
        (now_unix, now_ms): (u64, u64),
        device: &str,
        numbers: &[u64],
    ) -> Result<Flow, NotOffered> {
        let mut of = offers.into_iter().filter(|o| o.device.short() == device);
        let (Some(mut offer), None) = (of.next(), of.next()) else {
            return Err(NotOffered);
        };
        let first = |r: &Reading| r.numbers.first().copied();
        let twice = |(i, n): (usize, &u64)| numbers.iter().skip(i + 1).any(|m| m == n);
        if numbers.is_empty() || numbers.iter().enumerate().any(twice) {
            return Err(NotOffered);
        }
        offer
            .readings
            .retain(|r| first(r).is_some_and(|n| numbers.contains(&n)));
        if offer.readings.len() != numbers.len() {
            return Err(NotOffered);
        }
        self.offers = alloc::vec![offer];
        self.stage = Stage::Confirm;
        self.offset_min = offset_min;
        (self.start_unix, self.start_ms) = (now_unix, now_ms);
        self.asked(now_ms);
        Ok(self)
    }

    /// A question about this set is shown now: two minutes for its answer.
    /// A set that is late already stays late.
    pub fn asked(&mut self, now_ms: u64) {
        if !self.expired(now_ms) {
            self.deadline_ms = now_ms.saturating_add(ANSWER_MS);
        }
    }

    /// The patient, the device and every value with its time, as the console
    /// shows them before its last question ([`Flow::question`]).  Patient
    /// data.  Empty while nothing was named.
    #[must_use]
    pub fn lines(&self, now_ms: u64) -> Vec<String> {
        match self.stage {
            Stage::Confirm => self.summary(now_ms),
            _ => Vec::new(),
        }
    }

    /// Says when it is a test.
    #[must_use]
    pub fn question(&self) -> &'static str {
        match self.mode {
            Mode::Test => "This is a TEST. Type yes to send.",
            Mode::Production => "Type yes to send.",
        }
    }

    /// The clinician `user`, who has signed in, typed `yes` to what
    /// [`Flow::lines`] gave.
    pub fn confirmed(self, user: u32, now_ms: u64) -> Result<Release, NotReleased> {
        // An audit row's numbers from 0x8000_0000 on are apps and the agent
        // (2026-12-24): neither may stand there as the clinician.
        if user >= 0x8000_0000 || self.app.is_some_and(|a| a.user == user) {
            return Err(NotReleased::NotAPerson);
        }
        self.release(Checked::Clinician(user), now_ms)
    }

    /// Release the set without anybody's `yes`.  `pass` is the proof that an
    /// Admin approved exactly this app for exactly this server.
    pub fn unattended(self, pass: &Unattended, now_ms: u64) -> Result<Release, NotReleased> {
        let of = App {
            user: pass.user(),
            hash: pass.hash(),
        };
        if self.app != Some(of) || self.dest != pass.server() {
            return Err(NotReleased::OtherCall);
        }
        self.release(Checked::Nobody, now_ms)
    }

    fn release(mut self, checked: Checked, now_ms: u64) -> Result<Release, NotReleased> {
        if self.expired(now_ms) {
            return Err(NotReleased::Late);
        }
        if self.app.is_none() {
            return Err(NotReleased::OtherCall);
        }
        match (self.stage, self.offers.pop()) {
            (Stage::Confirm, Some(o)) => Ok(Release {
                dest: self.dest,
                mode: self.mode,
                checked,
                app: self.app,
                subject: self.subject,
                device_id: o.device,
                label: o.label,
                readings: o.readings,
            }),
            _ => Err(NotReleased::NotNamed),
        }
    }

    /// `10:42` in the Admin's `utc-offset`, `10:42Z` without one; with the
    /// date when that is not today.
    fn time(&self, unix: u64, now_ms: u64) -> String {
        let shift = i64::from(self.offset_min.unwrap_or(0)) * 60;
        let local = |t: u64| time_civil::civil_from_unix(t.saturating_add_signed(shift));
        let passed = now_ms.saturating_sub(self.start_ms) / 1000;
        let (t, now) = (local(unix), local(self.start_unix.saturating_add(passed)));
        let z = if self.offset_min.is_some() { "" } else { "Z" };
        let clock = format!("{:02}:{:02}{z}", t.hour, t.minute);
        if (t.year, t.month, t.day) == (now.year, now.month, now.day) {
            clock
        } else {
            format!("{:04}-{:02}-{:02} {clock}", t.year, t.month, t.day)
        }
    }

    fn ask_device(&self, none: &[Offer], now_ms: u64) -> Vec<String> {
        let s = &self.subject;
        let sex = if s.sex.is_empty() {
            "not stated".into()
        } else {
            clean(&s.sex)
        };
        let issuer = if s.authority.is_empty() {
            &s.authority_oid
        } else {
            &s.authority
        };
        let mut id = clean(&s.id);
        if !issuer.is_empty() {
            id = format!("{id} ({})", clean(issuer));
        }
        let mut out = alloc::vec![
            format!(
                "Patient: {}   born {}   sex {sex}   ID {id}",
                full_name(s),
                day(&s.birth)
            ),
            "Which device?".into(),
        ];
        for (i, o) in self.offers.iter().enumerate() {
            let n = o.readings.len();
            let last = o.readings.iter().map(|r| r.at_unix).max().unwrap_or(0);
            out.push(format!(
                "{:>4}  {:<18}  {n} reading{}, last {}",
                i + 1,
                clean(&o.label),
                if n == 1 { "" } else { "s" },
                self.time(last, now_ms)
            ));
        }
        for o in none {
            let all = reasons(core::slice::from_ref(o));
            if !all.is_empty() {
                out.push(format!("Nothing from {}: {all}", clean(&o.label)));
            }
        }
        out
    }

    fn ask_readings(&self, now_ms: u64) -> Vec<String> {
        let mut out = Vec::new();
        for o in &self.offers {
            let minutes = MAX_AGE_S / 60;
            out.push(format!("{}, last {minutes} minutes:", clean(&o.label)));
            for (i, r) in o.readings.iter().enumerate() {
                out.push(format!(
                    "{:>4}  {:<15}  {:<12}  {} {}",
                    i + 1,
                    clean(&r.name),
                    value(r),
                    time_is(r),
                    self.time(r.at_unix, now_ms)
                ));
            }
        }
        let left = reasons(&self.offers);
        if !left.is_empty() {
            out.push(format!("Not offered: {left}"));
        }
        out.push("Which readings? (numbers, or cancel)".into());
        out
    }

    fn ask_yes(&self, now_ms: u64) -> Vec<String> {
        let mut out = self.summary(now_ms);
        out.push(self.question().into());
        out
    }

    fn summary(&self, now_ms: u64) -> Vec<String> {
        let s = &self.subject;
        let mut out = alloc::vec![format!(
            "Send to {} for {}, born {}, ID {},",
            clean(&self.dest),
            full_name(s),
            day(&s.birth),
            clean(&s.id)
        )];
        for o in &self.offers {
            out.push(format!("from {}:", clean(&o.label)));
            for r in &o.readings {
                out.push(format!(
                    "  {} {}   {} {}",
                    clean(&r.name),
                    value(r),
                    time_is(r),
                    self.time(r.at_unix, now_ms)
                ));
            }
        }
        out
    }
}

// ── What became of it ───────────────────────────────────────────────────────

/// Unconfirmed sends kept; a further release is refused then.
pub const MAX_PENDING: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Accepted,
    /// The code the server gave, never its text.
    Refused(String),
    /// Failed before anything went out.
    NotSent,
    /// It may have arrived.
    Unknown,
}

/// Stamped values remembered at a time: 16 labels with a full store each.
pub const MAX_VALUES: usize = 512;
/// How long they are remembered, in uptime: a clock set anew must not make the
/// device forget what it sent.  A reading is offered for at most 15 minutes
/// after receipt; 30 are kept, and the 5 its stamp may lie ahead.
const VALUE_MS: u64 = (30 + 5) * 60 * 1000;

/// One value by its content.  The store keeps few records per device: a sent
/// one is pushed out, and a device that uploads it again gets a new number for
/// it, which would file it twice.  Only a value with the device's own stamp
/// can be recognised; without one, the same digits may be a new measurement.
#[derive(Clone, PartialEq, Eq)]
pub struct SentValue {
    device: DeviceId,
    mdc: u32,
    value: String,
    stamp: u64,
}

/// What [`Outbox`] has to remember of a release, each part of a blood pressure
/// for itself: a second upload may hold only some of them.
#[must_use]
pub fn sent_values(r: &Release) -> Vec<SentValue> {
    let stamped = r.readings.iter().filter(|x| x.stamped);
    stamped
        .flat_map(|x| {
            x.parts.iter().map(|p| SentValue {
                device: r.device_id,
                mdc: p.mdc,
                value: p.value.clone(),
                stamp: x.at_unix,
            })
        })
        .collect()
}

/// Where a set goes and whose it is.  A value that another server has, or
/// that was filed for somebody else, is not "already sent" (review,
/// 2026-12-24).  Patient data: only in RAM, never printed or logged.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct To {
    /// `med_send_gate::approved_text`: another address, certificate or patient
    /// server under the same name is another server.
    server: String,
    id: String,
    authority: String,
    authority_oid: String,
}

impl To {
    #[must_use]
    pub fn new(server: String, s: &Subject) -> Self {
        Self {
            server,
            id: s.id.clone(),
            authority: s.authority.clone(),
            authority_oid: s.authority_oid.clone(),
        }
    }

    /// Two empty texts are equal, but they name nobody.
    fn is(&self, other: &Self) -> bool {
        self == other && !self.server.is_empty() && !self.id.is_empty()
    }
}

/// Where a value went, and whether that server said it has it.
#[derive(Clone, Debug)]
struct Went {
    to: Arc<To>,
    accepted: bool,
}

impl Went {
    /// `to` = whom the open set is for, `None` while that is not known.
    fn before(&self, to: Option<&To>) -> Before {
        match to {
            _ if !self.accepted => Before::Unsure,
            Some(to) if self.to.is(to) => Before::Accepted,
            _ => Before::Elsewhere,
        }
    }
}

/// All that is known of one value: every doubt outweighs a certain answer.
fn worst(all: impl Iterator<Item = Before>) -> Option<Before> {
    all.reduce(|a, b| match (a, b) {
        (Before::Unsure, _) | (_, Before::Unsure) => Before::Unsure,
        (Before::Accepted, Before::Accepted) => Before::Accepted,
        _ => Before::Elsewhere,
    })
}

/// The record numbers in a release.
#[must_use]
pub fn numbers(r: &Release) -> Vec<u64> {
    r.readings.iter().flat_map(|x| x.numbers.clone()).collect()
}

/// A send whose outcome is not known, with the bytes a retry repeats.
#[derive(Clone, PartialEq, Eq)]
pub struct Pending {
    /// What the clinician types after `retry` ([`Outbox::next_n`]).
    pub n: u32,
    pub dest: String,
    pub mode: Mode,
    pub reference: String,
    pub body: Vec<u8>,
    /// Record numbers of the readings in it.
    pub numbers: Vec<u64>,
    /// [`sent_values`] of the release.
    pub values: Vec<SentValue>,
    pub to: Arc<To>,
    /// Before a retry the clinician is told when nobody looked at the values.
    pub checked: Checked,
}

#[derive(Debug)]
pub struct Outbox {
    pending: Vec<Pending>,
    /// Records in a production EHR, or possibly in one.
    used: Vec<(u64, Went)>,
    /// The stamped values of those, and until what uptime each is remembered.
    values: Vec<(SentValue, u64, Went)>,
    /// What is on its way right now, in test mode too ([`Outbox::begin`]).
    flying: (Vec<u64>, Vec<SentValue>),
    /// Every number in `used` that was forgotten is below this one.
    forgotten: u64,
    /// Highest `n` ever kept.
    last_n: u32,
}

impl Default for Outbox {
    fn default() -> Self {
        Self::new()
    }
}

impl Outbox {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: Vec::new(),
            used: Vec::new(),
            values: Vec::new(),
            flying: (Vec::new(), Vec::new()),
            forgotten: 0,
            last_n: 0,
        }
    }

    /// Ask this before a release, after [`Outbox::expire`].  A value inside
    /// its time is never dropped to make room, so there has to be room for
    /// the largest release: every record of one device.
    #[must_use]
    pub fn has_room(&self) -> bool {
        self.pending.len() < MAX_PENDING && self.values.len() + RECS_PER_AGENT <= MAX_VALUES
    }

    /// The `n` of the next [`Pending`].  Never one that was kept before, or a
    /// late `retry 3` could repeat somebody else's results.
    #[must_use]
    pub fn next_n(&self) -> u32 {
        self.last_n.saturating_add(1)
    }

    /// Take the readings of `r` for one try, right before anything goes out;
    /// [`Outbox::first`] gives them back.  `false`: another release sent one
    /// of them since the list was made, or is sending it (2026-12-24, when an
    /// app could release beside the console).
    pub fn begin(&mut self, r: &Release) -> bool {
        let (numbers, values) = (numbers(r), sent_values(r));
        let taken = |n: &u64| *n < self.forgotten || self.used(*n) || self.flying.0.contains(n);
        let known =
            |v: &SentValue| self.values.iter().any(|(k, ..)| k == v) || self.flying.1.contains(v);
        if numbers.iter().any(taken) || values.iter().any(known) {
            return false;
        }
        self.flying.0.extend(numbers);
        self.flying.1.extend(values);
        true
    }

    /// The outcome of the first try, made at uptime `now_ms`.  A send that is
    /// settled later by a retry or [`Outbox::discard`] has been entered here.
    pub fn first(&mut self, p: Pending, o: &Outcome, now_ms: u64) {
        self.expire(now_ms);
        self.flying.0.retain(|n| !p.numbers.contains(n));
        self.flying.1.retain(|v| !p.values.contains(v));
        // A test uses nothing up: the readings still have to reach the EHR.
        if p.mode == Mode::Production && matches!(o, Outcome::Accepted | Outcome::Unknown) {
            let went = Went {
                to: p.to.clone(),
                accepted: false,
            };
            for n in &p.numbers {
                if !self.used.iter().any(|(k, w)| k == n && w.to == p.to) {
                    self.used.push((*n, went.clone()));
                }
            }
            for v in &p.values {
                let until = now_ms.saturating_add(VALUE_MS);
                let mut known = self.values.iter_mut();
                match known.find(|(k, _, w)| k == v && w.to == p.to) {
                    Some((_, t, _)) => *t = until.max(*t),
                    None => self.values.push((v.clone(), until, went.clone())),
                }
            }
            if *o == Outcome::Accepted {
                self.accepted(&p);
            }
        }
        if *o == Outcome::Unknown {
            self.last_n = self.last_n.max(p.n);
            // Kept even without room: `has_room` stops the next release, and
            // forgetting a send that may have arrived is worse.
            self.pending.push(p);
        }
    }

    /// The server has all of `p`, which was entered before.  What a test
    /// server took says nothing about the same values in an EHR.
    fn accepted(&mut self, p: &Pending) {
        if p.mode != Mode::Production {
            return;
        }
        for (n, w) in &mut self.used {
            w.accepted |= w.to == p.to && p.numbers.contains(n);
        }
        for (v, _, w) in &mut self.values {
            w.accepted |= w.to == p.to && p.values.contains(v);
        }
    }

    /// The outcome of a retry.  Only acceptance settles it: after a refusal
    /// the first copy may still be filed.
    pub fn retried(&mut self, n: u32, o: &Outcome) {
        if *o != Outcome::Accepted {
            return;
        }
        if let Some(i) = self.pending.iter().position(|p| p.n == n) {
            let p = self.pending.remove(i);
            self.accepted(&p);
        }
    }

    /// Forget an unconfirmed send; its readings stay used, and unsure.
    pub fn discard(&mut self, n: u32) -> bool {
        let before = self.pending.len();
        self.pending.retain(|p| p.n != n);
        self.pending.len() < before
    }

    /// The record was sent to a production EHR, or may have been.
    #[must_use]
    pub fn used(&self, number: u64) -> bool {
        self.before(number, None).is_some()
    }

    /// What is known of a record that was sent to a production EHR, for a set
    /// that goes `to`.
    #[must_use]
    pub fn before(&self, number: u64, to: Option<&To>) -> Option<Before> {
        let used = self.used.iter().filter(|(n, _)| *n == number);
        worst(used.map(|(_, w)| w.before(to)))
    }

    /// This stamped value was sent to a production EHR, or may have been, under
    /// whatever record number.  `stamp` is the reading's
    /// `at_unix`.  Never ask it for a reading that is not `stamped`.
    #[must_use]
    pub fn used_reading(&self, device: &DeviceId, mdc: u32, value: &str, stamp: u64) -> bool {
        self.before_reading(device, mdc, value, stamp, None)
            .is_some()
    }

    /// The same question as [`Outbox::used_reading`], with what is known.
    #[must_use]
    pub fn before_reading(
        &self,
        device: &DeviceId,
        mdc: u32,
        value: &str,
        stamp: u64,
        to: Option<&To>,
    ) -> Option<Before> {
        let same = |v: &SentValue| {
            (&v.device, v.mdc, v.value.as_str(), v.stamp) == (device, mdc, value, stamp)
        };
        let values = self.values.iter().filter(|(v, ..)| same(v));
        worst(values.map(|(.., w)| w.before(to)))
    }

    /// Forget the values whose time is over, but none of a send that still
    /// has no answer: nobody knows yet whether the EHR has it.
    pub fn expire(&mut self, now_ms: u64) {
        let pending = &self.pending;
        let open = |v: &SentValue, w: &Went| {
            let mut all = pending.iter();
            all.any(|p| p.mode == Mode::Production && p.to == w.to && p.values.contains(v))
        };
        self.values
            .retain(|(v, until, w)| now_ms < *until || open(v, w));
    }

    /// A production send with stamped values has no answer yet.
    #[must_use]
    pub fn stamps_open(&self) -> bool {
        let mut all = self.pending.iter();
        all.any(|p| p.mode == Mode::Production && !p.values.is_empty())
    }

    /// Records below `oldest_kept` are gone from the device's store (of all
    /// devices) and cannot be offered again; this keeps `used` bounded.
    pub fn forget_below(&mut self, oldest_kept: u64) {
        // A release that was opened before may still hold one of them.
        let gone = self.used.iter().map(|(n, _)| *n);
        let gone = gone.filter(|n| *n < oldest_kept).max();
        if let Some(n) = gone {
            self.forgotten = self.forgotten.max(n.saturating_add(1));
        }
        self.used.retain(|(n, _)| *n >= oldest_kept);
    }

    #[must_use]
    pub fn get(&self, n: u32) -> Option<&Pending> {
        self.pending.iter().find(|p| p.n == n)
    }

    #[must_use]
    pub fn unconfirmed(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hl7_msg::{Patient, Txt};
    use crate::med_send::Part;

    fn tx<const N: usize>(s: &str) -> Txt<N> {
        Txt::from_raw(s.as_bytes()).expect("fits")
    }

    /// Smith, `12345` of HOSP (OID 1.2.3), F, 1980-01-01, changed by `f`.
    fn pat(f: impl FnOnce(&mut Patient)) -> Patient {
        let mut p = Patient {
            id_count: 1,
            family: tx("SMITH"),
            given: tx("ANNA"),
            birth: tx("19800101"),
            sex: tx("F"),
            ..Patient::default()
        };
        p.ids[0].id = tx("12345");
        p.ids[0].authority = tx("HOSP");
        p.ids[0].authority_oid = tx("1.2.3");
        p.ids[0].id_type = tx("MR");
        f(&mut p);
        p
    }

    fn on_list(patient: Patient, visit: &str, discharged: bool) -> Listed {
        Listed {
            patient,
            visit: visit.into(),
            discharged,
        }
    }

    fn find(list: &[Listed], looked_up: Option<&[Patient]>) -> Result<Subject, NoPatient> {
        subject("12345", "HOSP", list, looked_up)
    }

    mod subject_rules {
        use super::*;

        #[test]
        fn found_by_name_or_oid() {
            let s = find(&[], Some(&[pat(|_| {})])).unwrap();
            assert_eq!(
                s,
                Subject {
                    id: "12345".into(),
                    authority: "HOSP".into(),
                    authority_oid: "1.2.3".into(),
                    id_type: "MR".into(),
                    family: "SMITH".into(),
                    given: "ANNA".into(),
                    birth: "19800101".into(),
                    sex: "F".into(),
                    visit: None,
                    fhir_id: None,
                }
            );
            assert_eq!(subject("12345", "1.2.3", &[], Some(&[pat(|_| {})])), Ok(s));
            // Any kept identifier counts, not only the first.
            let second = pat(|p| {
                p.ids[1] = p.ids[0].clone();
                p.ids[0].id = tx("777");
                p.id_count = 2;
            });
            assert_eq!(find(&[], Some(&[second])).unwrap().id, "12345");
            // A slot past `id_count` is not an identifier.
            let stale = pat(|p| {
                p.ids[1] = p.ids[0].clone();
                p.ids[0].id = tx("777");
            });
            assert_eq!(find(&[], Some(&[stale])), Err(NoPatient::NotFound));
        }

        #[test]
        fn not_found() {
            let listed = [on_list(pat(|_| {}), "V1", false)];
            assert_eq!(find(&[], None), Err(NoPatient::NotFound));
            // The lookup decides; the list alone does not stand in for it.
            assert_eq!(find(&listed, Some(&[])), Err(NoPatient::NotFound));
            for id in ["12345 ", "012345", "1234", ""] {
                let r = subject(id, "HOSP", &listed, Some(&[pat(|_| {})]));
                assert_eq!(r, Err(NoPatient::NotFound), "{id:?}");
            }
            let lower = pat(|p| p.ids[0].id = tx("a1"));
            let r = subject("A1", "HOSP", &[], Some(&[lower]));
            assert_eq!(r, Err(NoPatient::NotFound), "byte for byte");
        }

        #[test]
        fn several() {
            let two = [pat(|_| {}), pat(|p| p.given = tx("EVA"))];
            assert_eq!(find(&[], Some(&two)), Err(NoPatient::Several));
            let [a, b] = two.map(|p| on_list(p, "V1", false));
            assert_eq!(find(&[a, b], None), Err(NoPatient::Several));
            // The same number of another issuer is another patient.
            let other = pat(|p| {
                p.ids[0].authority = tx("ELSE");
                p.ids[0].authority_oid = tx("9.9");
            });
            assert!(find(&[], Some(&[other, pat(|_| {})])).is_ok());
        }

        /// HL7 has no "inactive"; only the FHIR search gives it.
        #[test]
        fn inactive_and_all_others_have_a_text() {
            use NoPatient::*;
            let all = [
                NotFound,
                Several,
                Inactive,
                Deceased,
                Discharged,
                NoBirth,
                NoName,
                OtherAuthority,
                Disagree,
                OtherPerson,
                Unreadable,
            ];
            // Never to be taken for "there is no such patient".
            assert!(Unreadable.as_str().contains("could not be read"));
            for (i, a) in all.iter().enumerate() {
                assert!(!a.as_str().is_empty());
                assert!(all[i + 1..].iter().all(|b| a.as_str() != b.as_str()));
            }
        }

        /// A record nobody can check against the person (review, 2026-12-23).
        #[test]
        fn no_name_stops_the_release() {
            for (family, given, ok) in [
                ("", "", false),
                ("\"\"", "\"\"", false),
                ("", "\"\"", false),
                (" ", "", false),
                ("SMITH", "", true),
                ("\"\"", "ANNA", true),
            ] {
                let p = pat(|p| (p.family, p.given) = (tx(family), tx(given)));
                let want = (!ok).then_some(NoPatient::NoName);
                assert_eq!(find(&[], Some(&[p.clone()])).err(), want, "{family:?}");
                let list = [on_list(p.clone(), "V1", false)];
                assert_eq!(find(&list, None).err(), want, "{family:?} {given:?}");
                // Another record of the list needs no name.
                assert!(find(&list, Some(&[pat(|_| {})])).is_ok());
            }
        }

        #[test]
        fn deceased() {
            let died = pat(|p| p.died = tx("20261201"));
            let dead = pat(|p| p.dead = tx("Y"));
            for p in [died, dead] {
                let r = find(&[], Some(&[p.clone()]));
                assert_eq!(r, Err(NoPatient::Deceased));
                let list = [on_list(p, "V1", false)];
                assert_eq!(find(&list, None), Err(NoPatient::Deceased));
                // Only the admission list knows it so far.
                let r = find(&list, Some(&[pat(|_| {})]));
                assert_eq!(r, Err(NoPatient::Deceased));
            }
            for said in ["N", "n", "No", "NO", " N ", "", "  ", "\"\""] {
                let alive = pat(|p| p.dead = tx(said));
                assert!(find(&[], Some(&[alive])).is_ok(), "{said:?}");
            }
            for said in ["Y", "y", "0", "U", "NOT", "N N", "\"N\""] {
                let p = pat(|p| p.dead = tx(said));
                let r = find(&[], Some(&[p]));
                assert_eq!(r, Err(NoPatient::Deceased), "{said:?}");
            }
        }

        #[test]
        fn discharged() {
            let left = on_list(pat(|_| {}), "V1", true);
            let list = [left.clone()];
            assert_eq!(find(&list, None), Err(NoPatient::Discharged));
            // With a lookup it does not matter, and gives no visit number.
            let s = find(&list, Some(&[pat(|_| {})])).unwrap();
            assert_eq!(s.visit, None);
            // Back in hospital: the present stay counts.
            let list = [left, on_list(pat(|_| {}), "V2", false)];
            for looked in [None, Some(&[pat(|_| {})][..])] {
                assert_eq!(find(&list, looked).unwrap().visit.as_deref(), Some("V2"));
            }
        }

        #[test]
        fn no_birth() {
            for b in ["", "1980", "198001", "19801301", "19800230", "\"\""] {
                let p = pat(|p| p.birth = tx(b));
                let r = find(&[], Some(&[p]));
                assert_eq!(r, Err(NoPatient::NoBirth), "{b:?}");
            }
            // Before 1970, and with a time of day.
            for (b, want) in [("19240229", "19240229"), ("198001012330", "19800101")] {
                let p = pat(|p| p.birth = tx(b));
                assert_eq!(find(&[], Some(&[p])).unwrap().birth, want);
            }
        }

        #[test]
        fn other_authority() {
            let p = pat(|_| {});
            for a in ["ELSE", "hosp", "1.2", ""] {
                let r = subject("12345", a, &[], Some(&[p.clone()]));
                assert_eq!(r, Err(NoPatient::OtherAuthority), "{a:?}");
            }
            // An issuer nobody named never equals one that is not configured.
            let none = pat(|p| {
                p.ids[0].authority = Txt::new();
                p.ids[0].authority_oid = Txt::new();
            });
            let r = subject("12345", "", &[], Some(&[none]));
            assert_eq!(r, Err(NoPatient::OtherAuthority));
        }

        #[test]
        fn disagree() {
            type Change = fn(&mut Patient);
            let bad: [Change; 3] = [
                |p| p.birth = tx("19800102"),
                |p| p.birth = tx("1981"),
                |p| p.sex = tx("M"),
            ];
            let ok: [Change; 7] = [
                // HL7's "unknown" says as little as an empty field.
                |p| p.sex = tx("U"),
                |_| {},
                |p| p.sex = Txt::new(),
                |p| p.sex = tx("\"\""),
                |p| p.birth = Txt::new(),
                |p| p.birth = tx("1980"),
                // Married since: names are for the clinician to compare.
                |p| p.family = tx("JONES"),
            ];
            let want = Err(NoPatient::Disagree);
            let s = find(&[], Some(&[pat(|_| {})])).unwrap();
            for f in bad {
                for left in [false, true] {
                    let list = [on_list(pat(f), "V1", left)];
                    assert_eq!(find(&list, Some(&[pat(|_| {})])), want);
                    assert_eq!(agree(&s, &list, "HOSP"), Err(NoPatient::Disagree));
                }
                // The list against itself.
                let list = [
                    on_list(pat(f), "V1", true),
                    on_list(pat(|_| {}), "V2", false),
                ];
                assert_eq!(find(&list, None), want);
            }
            for f in ok {
                let list = [on_list(pat(f), "V1", false)];
                let r = find(&list, Some(&[pat(|_| {})])).unwrap();
                assert_eq!(r.visit.as_deref(), Some("V1"));
                assert_eq!(agree(&s, &list, "1.2.3"), Ok(()));
            }
            // No sex from the lookup, one on the list.
            for none in ["", "U"] {
                let no_sex = pat(|p| p.sex = tx(none));
                let list = [on_list(pat(|_| {}), "", false)];
                let s = find(&list, Some(&[no_sex])).unwrap();
                assert_eq!(s.sex, none, "passed on as received");
                assert_eq!(agree(&s, &list, "HOSP"), Ok(()));
            }
            // Another issuer's 12345 says nothing about this patient.
            let other = pat(|p| {
                p.ids[0].authority = tx("ELSE");
                p.ids[0].authority_oid = Txt::new();
                p.sex = tx("M");
            });
            assert_eq!(agree(&s, &[on_list(other, "", false)], "HOSP"), Ok(()));
            let dead = on_list(pat(|p| p.dead = tx("Y")), "", false);
            assert_eq!(agree(&s, &[dead], "HOSP"), Err(NoPatient::Deceased));
        }

        #[test]
        fn a_visit_number_only_when_there_is_one() {
            let me = [pat(|_| {})];
            let on = |v: &str| on_list(pat(|_| {}), v, false);
            // Sent on, `""` would tell the EHR to delete the number.
            for none in ["", "\"\""] {
                assert_eq!(find(&[on(none)], Some(&me)).unwrap().visit, None);
            }
            let r = find(&[on("V1"), on("V2")], Some(&me)).unwrap();
            assert_eq!(r.visit, None, "which stay is not known");
        }

        /// The clinician must never confirm half a name.
        #[test]
        fn a_name_that_is_not_utf8_stops_it() {
            let bad: [fn(&mut Patient); 2] = [
                |p| p.family = Txt::from_raw(b"M\xFCller").unwrap(),
                |p| p.given = Txt::from_raw(b"J\xFCrgen").unwrap(),
            ];
            for f in bad {
                let r = find(&[], Some(&[pat(f)]));
                assert_eq!(r, Err(NoPatient::Unreadable));
                let list = [on_list(pat(f), "V1", false)];
                assert_eq!(find(&list, None), Err(NoPatient::Unreadable));
                // Not the record used: its name is neither shown nor sent.
                assert!(find(&list, Some(&[pat(|_| {})])).is_ok());
            }
        }

        /// Sent, but not understood, is not the same as not sent.
        #[test]
        fn unreadable_fields_stop_it() {
            type Change = fn(&mut Patient);
            let bad: [Change; 10] = [
                |p| p.dead = Txt::from_raw(b"\xFF").unwrap(),
                |p| p.died = Txt::from_raw(b"\xFF").unwrap(),
                |p| p.sex = Txt::from_raw(b"\xFF").unwrap(),
                |p| p.birth = Txt::from_raw(b"\xFF").unwrap(),
                |p| p.birth = tx("1980-05-05"),
                |p| p.birth = tx("-0500"),
                |p| p.birth = tx("19800"),
                |p| p.birth_unread = true,
                |p| p.sex_unread = true,
                |p| p.death_unread = true,
            ];
            let good = [pat(|_| {})];
            let s = find(&[], Some(&good)).unwrap();
            let want = Err(NoPatient::Unreadable);
            for (i, f) in bad.into_iter().enumerate() {
                assert_eq!(find(&[], Some(&[pat(f)])), want, "looked up {i}");
                let list = [on_list(pat(f), "V1", false)];
                assert_eq!(find(&list, None), want, "list {i}");
                assert_eq!(find(&list, Some(&good)), want, "both {i}");
                assert_eq!(agree(&s, &list, "HOSP"), Err(NoPatient::Unreadable));
            }
            // What can be read decides first.
            let p = pat(|p| {
                p.death_unread = true;
                p.dead = tx("Y");
            });
            assert_eq!(find(&[], Some(&[p])), Err(NoPatient::Deceased));
            // A year with its UTC offset is only a year.
            let p = pat(|p| p.birth = tx("1980-0500"));
            assert_eq!(find(&[], Some(&[p])), Err(NoPatient::NoBirth));
        }

        fn looked_up(ids: &str, dead: &str) -> Vec<Patient> {
            let gap = "|".repeat(22);
            let m = format!(
                "MSH|^~\\&|MPI|H|N|D|20261223||RSP^K22^RSP_K21|S1|P|2.5\r\
                 MSA|AA|C1\rQAK|C1|OK\r\
                 PID|1||{ids}||SMITH^ANNA||19800101|F{gap}{dead}\r"
            );
            crate::hl7_msg::parse_rsp_k22(m.as_bytes(), b"C1", &[])
                .unwrap()
                .patients
        }

        #[test]
        fn read_through_the_parser() {
            let me = "12345^^^HOSP^MR";
            let want = Err(NoPatient::Unreadable);
            assert!(find(&[], Some(&looked_up(me, ""))).is_ok());
            assert_eq!(find(&[], Some(&looked_up(me, "DECEASED-YES"))), want);
            // The matching identifier is the fifth.
            let fifth = looked_up(&format!("1~2~3~4~{me}"), "");
            assert_eq!(find(&[], Some(&fifth)), want);
            // Also beside a record that does match: it may be a second one.
            let two = [fifth[0].clone(), pat(|_| {})];
            assert_eq!(find(&[], Some(&two)), want);
            // The fourth, with empty ones between: nothing was dropped.
            let fourth = looked_up(&format!("1~~2~3~{me}"), "");
            assert!(find(&[], Some(&fourth)).is_ok());
        }

        /// One emergency patient with many numbers must not stop every
        /// release: only a death does, unless it is clearly somebody else's.
        #[test]
        fn a_listed_record_with_dropped_ids() {
            fn many(p: &mut Patient) {
                p.ids[0].id = tx("777");
                p.ids_dropped = 1;
            }
            let good = [pat(|_| {})];
            let s = find(&[], Some(&good)).unwrap();
            type Change = fn(&mut Patient);
            // With a lookup, without one, and through `agree`.
            let check = |f: &[Change], want: Result<(), NoPatient>| {
                let p = pat(|p| {
                    many(p);
                    f.iter().for_each(|f| f(p));
                });
                let list = [on_list(p, "V1", false)];
                let r = find(&list, Some(&good)).map(|s| assert_eq!(s.visit, None));
                assert_eq!(r, want);
                assert_eq!(agree(&s, &list, "HOSP"), want);
                assert_eq!(find(&list, None), Err(NoPatient::NotFound));
                let [l] = list;
                let list = [l, on_list(pat(|_| {}), "V2", false)];
                let r = find(&list, None);
                assert_eq!(r.map(|s| s.visit), want.map(|()| Some("V2".into())));
            };
            let deaths: [(Change, NoPatient); 4] = [
                (|p| p.dead = tx("Y"), NoPatient::Deceased),
                (|p| p.died = tx("20261201"), NoPatient::Deceased),
                (|p| p.death_unread = true, NoPatient::Unreadable),
                (
                    |p| p.dead = Txt::from_raw(b"\xFF").unwrap(),
                    NoPatient::Unreadable,
                ),
            ];
            let same: Change = |_| {};
            let other_sex: Change = |p| p.sex = tx("M");
            // Missing, partial but fitting, unreadable.
            let vague: [Change; 7] = [
                |p| p.birth = Txt::new(),
                |p| p.birth = tx("\"\""),
                |p| p.birth = tx("1980"),
                |p| p.birth = tx("198001"),
                |p| p.birth = tx("1980-05-05"),
                |p| p.birth = Txt::from_raw(b"\xFF").unwrap(),
                |p| {
                    p.birth = Txt::new();
                    p.birth_unread = true;
                },
            ];
            let other_birth: Change = |p| p.birth = tx("19800102");
            for (dead, why) in deaths {
                check(&[dead, same], Err(why));
                check(&[dead, other_sex], Err(why));
                check(&[dead, other_birth], Ok(()));
                for v in vague {
                    check(&[dead, v], Err(why));
                    check(&[dead, v, other_sex], Ok(()));
                }
            }
            // The living never stop anything.
            for f in vague.into_iter().chain([same, other_sex, other_birth]) {
                check(&[f], Ok(()));
            }
            // It does match, so the dropped ones do not matter.
            let list = [on_list(pat(|p| p.ids_dropped = 1), "V1", false)];
            assert!(find(&list, Some(&good)).unwrap().visit.is_some());
        }

        /// Accepted 2026-12-23: one number and name under two OIDs, one of them
        /// the configured issuer.  It goes on as long as nothing disagrees,
        /// but no stay is certain.
        #[test]
        fn one_name_under_two_oids() {
            let twin = |f: fn(&mut Patient)| {
                pat(|p| {
                    p.ids[0].authority_oid = tx("9.9");
                    f(p);
                })
            };
            let go = |list: &[Listed], up: Option<&[Patient]>| {
                subject("12345", "1.2.3", list, up).map(|s| (s.authority_oid, s.visit))
            };
            let fine = Ok(("1.2.3".into(), None));
            let cases: [(fn(&mut Patient), Option<NoPatient>); 5] = [
                (|_| {}, None),
                (|p| p.birth = tx("19800102"), Some(NoPatient::Disagree)),
                (|p| p.sex = tx("M"), Some(NoPatient::Disagree)),
                (|p| p.dead = tx("Y"), Some(NoPatient::Deceased)),
                (|p| p.death_unread = true, Some(NoPatient::Unreadable)),
            ];
            for (f, stop) in cases {
                let want = stop.map_or(fine.clone(), Err);
                assert_eq!(go(&[], Some(&[pat(|_| {}), twin(f)])), want);
                assert_eq!(go(&[], Some(&[twin(f), pat(|_| {})])), want);
                let stays = [
                    on_list(pat(|_| {}), "V1", false),
                    on_list(twin(f), "V2", false),
                ];
                assert_eq!(go(&stays, None), want);
            }
        }

        fn name_only(p: &mut Patient) {
            p.ids[0].authority_oid = Txt::new();
        }

        fn oid_only(p: &mut Patient) {
            p.ids[0].authority = Txt::new();
        }

        /// One issuer, known by name here and by OID there.
        #[test]
        fn an_issuer_under_two_names() {
            let good = [pat(|_| {})];
            let s = find(&[], Some(&good)).unwrap();
            let forms: [(&str, fn(&mut Patient)); 2] = [("1.2.3", name_only), ("HOSP", oid_only)];
            for (configured, form) in forms {
                let list = [on_list(pat(form), "V1", false)];
                let r = subject("12345", configured, &list, Some(&good));
                assert_eq!(r.unwrap().visit.as_deref(), Some("V1"));
                assert_eq!(agree(&s, &list, configured), Ok(()));
                let other = pat(|p| {
                    form(p);
                    p.sex = tx("M");
                });
                let list = [on_list(other, "V1", false)];
                let r = subject("12345", configured, &list, Some(&good));
                assert_eq!(r, Err(NoPatient::Disagree));
                let r = agree(&s, &list, configured);
                assert_eq!(r, Err(NoPatient::Disagree));
                // Two records of the number are two, whatever name is used.
                let two = [pat(|_| {}), pat(form)];
                let r = subject("12345", configured, &[], Some(&two));
                assert_eq!(r, Err(NoPatient::Several));
                let list = two.map(|p| on_list(p, "V1", false));
                let r = subject("12345", configured, &list, None);
                assert_eq!(r, Err(NoPatient::Several));
            }
        }

        /// No issuer at all, or a name where only the OID is known: nobody
        /// can tell whose number it is.
        #[test]
        fn an_issuer_that_cannot_be_decided() {
            let cases: [(Patient, fn(&mut Patient)); 7] = [
                (pat(|_| {}), |p| {
                    name_only(p);
                    oid_only(p);
                }),
                (pat(oid_only), |p| {
                    name_only(p);
                    p.ids[0].authority = tx("CLINIC");
                }),
                // The same name, but another OID.
                (pat(|_| {}), |p| p.ids[0].authority_oid = tx("9.9")),
                // Deleted or unreadable is not another issuer's name.
                (pat(|_| {}), |p| {
                    name_only(p);
                    p.ids[0].authority = tx("\"\"");
                }),
                (pat(|_| {}), |p| {
                    name_only(p);
                    p.ids[0].authority = Txt::from_raw(b"\xFF").unwrap();
                }),
                (pat(|_| {}), |p| {
                    oid_only(p);
                    p.ids[0].authority_oid = tx("\"\"");
                }),
                (pat(|_| {}), |p| {
                    oid_only(p);
                    p.ids[0].authority_oid = Txt::from_raw(b"\xFF").unwrap();
                }),
            ];
            for (known, f) in cases {
                let known = [known];
                let go = |change: fn(&mut Patient)| {
                    let p = pat(|p| {
                        f(p);
                        change(p);
                    });
                    let list = [on_list(p, "V9", false)];
                    let r = subject("12345", "1.2.3", &list, Some(&known));
                    let s = subject("12345", "1.2.3", &[], Some(&known)).unwrap();
                    let a = agree(&s, &list, "1.2.3");
                    assert_eq!(a.err(), r.as_ref().err().copied());
                    r.map(|s| s.visit)
                };
                assert_eq!(go(|_| {}), Ok(None), "no visit number from it");
                assert_eq!(go(|p| p.sex = tx("M")), Err(NoPatient::Disagree));
                let r = go(|p| p.birth = tx("19800102"));
                assert_eq!(r, Err(NoPatient::Disagree));
                // It may be this patient, so what it says still stops.
                assert_eq!(go(|p| p.dead = tx("Y")), Err(NoPatient::Deceased));
                assert_eq!(go(|p| p.death_unread = true), Err(NoPatient::Unreadable));
            }
        }
    }

    // ── The questions ───────────────────────────────────────────────────────

    /// 2026-12-23 10:45:00 UTC.
    const NOW: u64 = 1_798_022_700;
    const MS: u64 = 5_000_000;

    fn part(name: &str, value: &str, ucum: &str) -> Part {
        Part {
            loinc: "1-1".into(),
            also: Vec::new(),
            mdc: 1,
            name: name.into(),
            value: value.into(),
            ucum: ucum.into(),
        }
    }

    fn reading(number: u64, p: Part, at_unix: u64) -> Reading {
        Reading {
            numbers: alloc::vec![number],
            name: p.name.clone(),
            panel: None,
            parts: alloc::vec![p],
            at_unix,
            stamped: false,
        }
    }

    fn oximeter() -> Offer {
        Offer {
            device: DeviceId {
                peer: [1; 32],
                sys_id: [1; 8],
            },
            label: "Oximeter-Room-4".into(),
            readings: alloc::vec![
                reading(1, part("SpO2", "97.0", "%"), NOW - 180),
                reading(2, part("pulse rate", "71", "/min"), NOW - 170),
                reading(3, part("pulse rate", "72", "/min"), NOW - 60),
            ],
            left: alloc::vec![(Left::Old, 2), (Left::NoCode, 1)],
        }
    }

    fn cuff() -> Offer {
        let mut r = reading(4, part("systolic", "120", "mm[Hg]"), NOW - 60);
        r.parts[0].mdc = 18949;
        r.name = "blood pressure".into();
        r.numbers.push(5);
        r.parts.push(part("diastolic", "80", "mm[Hg]"));
        r.parts[1].mdc = 18950;
        r.stamped = true;
        Offer {
            device: DeviceId {
                peer: [2; 32],
                sys_id: [2; 8],
            },
            label: "BP-Cart-2".into(),
            readings: alloc::vec![r],
            left: Vec::new(),
        }
    }

    fn who() -> Subject {
        find(&[], Some(&[pat(|_| {})])).unwrap()
    }

    fn begin(mode: Mode, offers: Vec<Offer>, offset: Option<i16>) -> (Flow, Vec<String>) {
        match Flow::start("ehr-main", mode, 7, who(), offers, offset, NOW, MS) {
            (Some(f), Step::Ask(l)) => (f, l),
            other => panic!("{other:?}"),
        }
    }

    fn say(f: Flow, line: &str) -> (Flow, Vec<String>) {
        match f.answer(line, MS) {
            (Some(f), Step::Ask(l)) => (f, l),
            other => panic!("{line:?}: {other:?}"),
        }
    }

    fn ended(r: &(Option<Flow>, Step)) -> bool {
        matches!(r, (None, Step::Ended(t)) if !t.is_empty())
    }

    #[test]
    fn flow_happy_path() {
        let (f, l) = begin(Mode::Production, alloc::vec![oximeter()], Some(0));
        assert_eq!(
            l,
            [
                "Patient: SMITH, ANNA   born 1980-01-01   sex F   ID 12345 (HOSP)",
                "Which device?",
                "   1  Oximeter-Room-4     3 readings, last 10:44",
            ]
        );
        let (f, l) = say(f, "1");
        assert_eq!(
            l,
            [
                "Oximeter-Room-4, last 15 minutes:",
                "   1  SpO2             97.0 %        received 10:42",
                "   2  pulse rate       71 /min       received 10:42",
                "   3  pulse rate       72 /min       received 10:44",
                "Not offered: 2 (older than 15 minutes), 1 (no approved code)",
                "Which readings? (numbers, or cancel)",
            ]
        );
        let (f, l) = say(f, "1 2");
        assert_eq!(
            l,
            [
                "Send to ehr-main for SMITH, ANNA, born 1980-01-01, ID 12345,",
                "from Oximeter-Room-4:",
                "  SpO2 97.0 %   received 10:42",
                "  pulse rate 71 /min   received 10:42",
                "Type yes to send.",
            ]
        );
        let (None, Step::Send(r)) = f.answer("yes", MS) else {
            panic!("not sent")
        };
        assert_eq!(
            r,
            Release {
                dest: "ehr-main".into(),
                mode: Mode::Production,
                checked: Checked::Clinician(7),
                app: None,
                subject: who(),
                device_id: oximeter().device,
                label: "Oximeter-Room-4".into(),
                readings: oximeter().readings[..2].to_vec(),
            }
        );
    }

    #[test]
    fn the_chosen_device_is_the_one_sent() {
        // One device has nothing: it takes no number, but is not hidden.
        let mut empty = oximeter();
        empty.label = "Scale-1".into();
        empty.readings.clear();
        let (f, l) = begin(
            Mode::Production,
            alloc::vec![empty, oximeter(), cuff()],
            Some(60),
        );
        assert_eq!(
            l[2..],
            [
                "   1  Oximeter-Room-4     3 readings, last 11:44",
                "   2  BP-Cart-2           1 reading, last 11:44",
                "Nothing from Scale-1: 2 (older than 15 minutes), 1 (no approved code)",
            ]
        );
        let (f, l) = say(f, "2");
        assert_eq!(
            l[1],
            "   1  blood pressure   systolic 120 mm[Hg], diastolic 80 mm[Hg]  measured 11:44"
        );
        let (f, l) = say(f, "1");
        assert!(l[2].ends_with("80 mm[Hg]   measured 11:44"), "{l:?}");
        let (None, Step::Send(r)) = f.answer("yes", MS) else {
            panic!("not sent")
        };
        assert_eq!(
            (r.label.as_str(), &r.readings),
            ("BP-Cart-2", &cuff().readings)
        );
    }

    #[test]
    fn only_yes_sends() {
        let start = || begin(Mode::Production, alloc::vec![oximeter()], Some(0)).0;
        for l in [
            "y",
            "YES",
            "Yes",
            "yes please",
            "yes ",
            " yes",
            "",
            "cancel",
            "1",
        ] {
            let (f, _) = say(say(start(), "1").0, "1 2");
            assert!(ended(&f.answer(l, MS)), "{l:?}");
        }
        for l in [
            "0", "4", "9", "1 1", "all", "1 9", "1,2", "+1", "01", "1-2", "", "cancel", "yes",
        ] {
            let (f, _) = say(start(), "1");
            assert!(ended(&f.answer(l, MS)), "{l:?}");
        }
        for l in ["0", "2", "1 1", "Oximeter-Room-4", "", "cancel", "yes"] {
            assert!(ended(&start().answer(l, MS)), "{l:?}");
        }
    }

    #[test]
    fn a_wrong_number_is_named_as_such() {
        let start = || begin(Mode::Production, alloc::vec![oximeter()], Some(0)).0;
        let text = |f: Flow, l: &str| match f.answer(l, MS) {
            (None, Step::Ended(t)) => t,
            other => panic!("{other:?}"),
        };
        let wrong = "Not one of the numbers shown; nothing was sent";
        for l in ["2", "0", "Oximeter-Room-4", "yes"] {
            assert_eq!(text(start(), l), wrong, "{l:?}");
        }
        for l in ["4", "1 9", "1,2", "all"] {
            assert_eq!(text(say(start(), "1").0, l), wrong, "{l:?}");
        }
        let twice = text(say(start(), "1").0, "1 1");
        assert_eq!(twice, "The same number twice; nothing was sent");
        for f in [
            start(),
            say(start(), "1").0,
            say(say(start(), "1").0, "1").0,
        ] {
            assert_eq!(text(f, "cancel"), "Cancelled; nothing was sent");
        }
    }

    #[test]
    fn a_flow_says_when_it_is_over() {
        let (f, _) = begin(Mode::Production, alloc::vec![oximeter()], Some(0));
        assert!(!f.expired(MS + ANSWER_MS));
        assert!(f.expired(MS + ANSWER_MS + 1));
        let (Some(f), _) = f.answer("1", MS + 1000) else {
            panic!()
        };
        assert!(!f.expired(MS + 1000 + ANSWER_MS));
        assert!(f.expired(MS + 1001 + ANSWER_MS));
    }

    /// A log line with `{:?}` must not become a leak.
    #[test]
    fn debug_shows_no_patient_data() {
        let s = Subject {
            visit: Some("VISIT9".into()),
            fhir_id: Some("FHIR9".into()),
            ..who()
        };
        let o = cuff();
        let listed = on_list(pat(|_| {}), "VISIT9", false);
        let r = Flow::start(
            "e",
            Mode::Test,
            1,
            s.clone(),
            alloc::vec![o.clone()],
            None,
            NOW,
            MS,
        );
        let mut all = format!("{s:?} {listed:?} {o:?} {r:?}");
        let (Some(f), _) = r else { panic!() };
        let r = say(say(f, "1").0, "1").0.answer("yes", MS);
        all += &format!("{r:?}");
        let (_, Step::Send(rel)) = r else { panic!() };
        let mut p = pending(3, Mode::Test, &[4]);
        p.body = b"SMITH".to_vec();
        p.values = sent_values(&rel);
        let mut b = Outbox::new();
        b.first(p.clone(), &Outcome::Unknown, MS);
        all += &format!("{rel:?} {p:?} {b:?} {:?}", p.values);
        for secret in [
            "SMITH",
            "ANNA",
            "12345",
            "19800101",
            "1980-01-01",
            "VISIT9",
            "FHIR9",
            "120",
            "80",
            "83, 77",
        ] {
            assert!(!all.contains(secret), "{secret}: {all}");
        }
        // Still of use for finding a fault.
        assert!(all.contains("n: 3"), "{all}");
    }

    #[test]
    fn a_missing_name_part_keeps_its_place() {
        for (family, given, want) in [
            ("", "ANNA", "(none), ANNA"),
            ("MEIER", "", "MEIER, (none)"),
            ("", "", "(no name)"),
        ] {
            let s = Subject {
                family: family.into(),
                given: given.into(),
                ..who()
            };
            assert_eq!(full_name(&s), want);
        }
    }

    #[test]
    fn hidden_characters_are_replaced() {
        for c in [
            '\u{61c}',
            '\u{ad}',
            '\u{180e}',
            '\u{e0000}',
            '\u{e0041}',
            '\u{e007f}',
            '\u{200b}',
            '\u{feff}',
        ] {
            assert_eq!(clean(&format!("A{c}B")), "A?B", "{:x}", u32::from(c));
        }
        assert_eq!(clean("Öztürk 李"), "Öztürk 李");
    }

    #[test]
    fn answers_expire() {
        let start = || begin(Mode::Production, alloc::vec![oximeter()], Some(0)).0;
        assert!(start().answer("1", MS + 120_000).0.is_some());
        assert!(ended(&start().answer("1", MS + 120_001)));
        // Every answer starts the two minutes again.
        let last = || {
            let (Some(f), _) = start().answer("1", MS + 120_000) else {
                panic!()
            };
            let (Some(f), _) = f.answer("1", MS + 240_000) else {
                panic!()
            };
            f
        };
        let r = last().answer("yes", MS + 360_000);
        assert!(matches!(r, (None, Step::Send(_))));
        for l in ["yes", "cancel", "1", ""] {
            assert!(ended(&last().answer(l, MS + 360_001)), "{l:?}");
        }
    }

    /// The numbers mean the readings that were shown, whatever the store does.
    #[test]
    fn list_is_frozen() {
        let mut store = alloc::vec![oximeter()];
        let (f, _) = begin(Mode::Production, store.clone(), Some(0));
        store[0]
            .readings
            .insert(0, reading(9, part("SpO2", "50", "%"), NOW));
        let (f, _) = say(f, "1");
        store.clear();
        // Typed in any order, sent in the order shown.
        let (f, _) = say(f, "3 1");
        let (None, Step::Send(r)) = f.answer("yes", MS) else {
            panic!("not sent")
        };
        let shown = oximeter().readings;
        assert_eq!(r.readings, [shown[0].clone(), shown[2].clone()]);
    }

    #[test]
    fn prompt_shows_date_when_not_today() {
        let mut o = oximeter();
        // 23:58 the day before, ten minutes ago.
        let now = NOW - NOW % 86_400 + 480;
        o.readings.truncate(2);
        o.readings[0].at_unix = now - 600;
        o.readings[1].at_unix = now - 60;
        let go = |offset, at_ms| {
            let (Some(f), Step::Ask(a)) = Flow::start(
                "e",
                Mode::Test,
                1,
                who(),
                alloc::vec![o.clone()],
                offset,
                now,
                MS,
            ) else {
                panic!()
            };
            let (Some(f), Step::Ask(b)) = f.answer("1", at_ms) else {
                panic!()
            };
            let (Some(_), Step::Ask(c)) = f.answer("1", at_ms) else {
                panic!()
            };
            [a[2].clone(), b[1].clone(), b[2].clone(), c[2].clone()]
        };
        let [a, b1, b2, c] = go(None, MS);
        assert!(a.ends_with("last 00:07Z"), "{a}");
        assert!(b1.ends_with("received 2026-12-22 23:58Z"), "{b1}");
        assert!(b2.ends_with("received 00:07Z"), "{b2}");
        assert!(c.ends_with("   received 2026-12-22 23:58Z"), "{c}");
        // One hour west it is still the same day.
        let [_, b1, b2, _] = go(Some(-60), MS);
        assert!(b1.ends_with("received 22:58"), "{b1}");
        assert!(b2.ends_with("received 23:07"), "{b2}");
        // Midnight passes while the clinician chooses.
        o.readings[0].at_unix = now;
        let late = now + 86_400 - 480 - 60;
        let mut o2 = o.clone();
        o2.readings.truncate(1);
        o2.readings[0].at_unix = late;
        let (Some(f), _) = Flow::start("e", Mode::Test, 1, who(), alloc::vec![o2], None, late, MS)
        else {
            panic!()
        };
        let (_, Step::Ask(b)) = f.answer("1", MS + 60_000) else {
            panic!()
        };
        assert!(b[1].ends_with("received 2026-12-23 23:59Z"), "{}", b[1]);
    }

    #[test]
    fn test_mode_says_test() {
        for (mode, want) in [(Mode::Test, true), (Mode::Production, false)] {
            let (f, _) = begin(mode, alloc::vec![oximeter()], Some(0));
            let (_, l) = say(say(f, "1").0, "1");
            assert_eq!(l.iter().any(|x| x.contains("TEST")), want, "{l:?}");
        }
    }

    #[test]
    fn nothing_offered_ends_at_once() {
        let mut a = oximeter();
        a.readings.clear();
        let mut b = cuff();
        b.readings.clear();
        b.left = alloc::vec![(Left::NoCode, 2), (Left::Used, 1), (Left::Unsure, 1)];
        let r = Flow::start("e", Mode::Test, 1, who(), alloc::vec![a, b], None, NOW, MS);
        let (None, Step::Ended(t)) = r else { panic!() };
        assert_eq!(
            t,
            "Nothing to send: 2 (older than 15 minutes), 3 (no approved code), \
             1 (already sent), 1 (already sent, or not confirmed)"
        );
        let r = Flow::start("e", Mode::Test, 1, who(), Vec::new(), None, NOW, MS);
        assert!(ended(&r));
    }

    /// Names come from other systems; none may drive the terminal or turn
    /// the line around.
    #[test]
    fn no_control_character_reaches_the_console() {
        let nasty = "A\u{1b}[2J\r\n\u{9b}1m\u{7f}\u{202e}Ö";
        let s = Subject {
            id: nasty.into(),
            authority: nasty.into(),
            authority_oid: nasty.into(),
            id_type: nasty.into(),
            family: nasty.into(),
            given: nasty.into(),
            birth: nasty.into(),
            sex: nasty.into(),
            visit: Some(nasty.into()),
            fhir_id: Some(nasty.into()),
        };
        let mut o = oximeter();
        o.label = nasty.into();
        o.readings[0] = reading(1, part(nasty, nasty, nasty), NOW);
        let r = Flow::start(
            nasty,
            Mode::Test,
            1,
            s.clone(),
            alloc::vec![o],
            None,
            NOW,
            MS,
        );
        let (Some(f), Step::Ask(a)) = r else { panic!() };
        let (f, b) = say(f, "1");
        let (f, c) = say(f, "1");
        for l in a.iter().chain(&b).chain(&c) {
            assert!(
                !l.chars().any(|c| c.is_control() || c == '\u{202e}'),
                "{l:?}"
            );
        }
        assert!(a[0].contains("A?[2J???1m??Ö"), "{}", a[0]);
        // Shown cleaned, passed on as received.
        let (None, Step::Send(r)) = f.answer("yes", MS) else {
            panic!("not sent")
        };
        assert_eq!(r.subject, s);
    }

    // ── A release from named readings (2026-12-24) ──────────────────────────

    const APP: App = App {
        user: 0x8000_0021,
        hash: 5,
    };

    fn claim<'a>(id: &'a str, family: &'a str, birth: &'a str) -> Claim<'a> {
        Claim { id, family, birth }
    }

    #[test]
    fn three_things_must_fit() {
        let of = |family: &str| Subject {
            family: family.into(),
            ..who()
        };
        let fits = |typed: &str, record: &str| {
            claim_fits(&claim("12345", typed, "1980-01-01"), &of(record))
        };
        for (typed, record) in [
            ("smith", "SMITH"),
            ("SMITH", "smith"),
            (" Smith ", "SMITH"),
            ("müller", "MÜLLER"),
            ("Smith-Jones", "SMITH-JONES"),
            // The last letter has two small forms; the whole word decides.
            ("Παππάς", "ΠΑΠΠΆΣ"),
        ] {
            assert_eq!(fits(typed, record), Ok(()), "{typed} {record}");
        }
        let no = Err(NoPatient::OtherPerson);
        for (typed, record) in [
            ("Smyth", "SMITH"),
            ("Smith-Jones", "Smith"),
            ("Smith", "Smith-Jones"),
            ("Smith Jones", "Smith-Jones"),
            ("müller", "MULLER"),
            ("mueller", "MÜLLER"),
            ("", "SMITH"),
            ("SMITH", ""),
            // Two blanks, or two of HL7's delete marks, are equal and nobody.
            ("", ""),
            (" ", " "),
            ("\"\"", "\"\""),
        ] {
            assert_eq!(fits(typed, record), no, "{typed:?} {record:?}");
        }
        for birth in [
            "1980-01-02",
            "1980-01-01 ",
            "19800101",
            "1980-1-1",
            "01.01.1980",
            "",
        ] {
            assert_eq!(claim_fits(&claim("12345", "smith", birth), &who()), no);
        }
        for id in ["12346", "", " 12345", "012345"] {
            assert_eq!(claim_fits(&claim(id, "smith", "1980-01-01"), &who()), no);
        }
        // Equal texts that are no day.
        for birth in ["", "1980", "19801301"] {
            let s = Subject {
                birth: birth.into(),
                ..who()
            };
            for typed in ["", "1980", "1980-13-01", "--"] {
                assert_eq!(claim_fits(&claim("12345", "smith", typed), &s), no);
            }
        }
    }

    #[test]
    fn half_a_claim_asks_no_server() {
        assert!(claim("12345", "Smith", "1980-02-29").whole());
        for (id, family, birth) in [
            ("", "Smith", "1980-01-01"),
            ("12345", " ", "1980-01-01"),
            ("12345", "\"\"", "1980-01-01"),
            ("12345", "Smith", ""),
            ("12345", "Smith", "19800101"),
            ("12345", "Smith", "1980-0101"),
            ("12345", "Smith", "1981-02-29"),
            ("12345", "Smith", "1980-01-01T00:00"),
        ] {
            assert!(!claim(id, family, birth).whole(), "{id} {family} {birth}");
        }
    }

    /// An app hears the same whether the number, the name or the day is
    /// wrong, or missing in the record; and an ID alone tells it nothing
    /// about the person (2026-12-24).
    #[test]
    fn an_id_alone_tells_an_app_nothing_about_a_person() {
        use NoPatient::*;
        let r = |f: &str, b: &str| (String::from(f), String::from(b));
        let c = claim("12345", "smith", "1980-01-01");
        let states = [
            Several, Inactive, Deceased, Discharged, Disagree, Unreadable,
        ];
        for e in states {
            assert_eq!(e.for_claim(&c, &[r("SMITH", "19800101")]), e);
            for other in [
                &[][..],
                &[r("Jones", "19800101")],
                &[r("Smith", "19800102")],
                &[r("Smith", "")],
                &[r("Smith", "19800101"), r("Jones", "19800101")],
            ] {
                assert_eq!(e.for_claim(&c, other), OtherPerson, "{e:?}");
            }
        }
        for e in [NotFound, OtherAuthority, NoBirth, NoName, OtherPerson] {
            assert_eq!(e.for_claim(&c, &[r("Smith", "19800101")]), OtherPerson);
        }
    }

    #[test]
    fn a_death_is_told_only_with_the_right_name_and_day() {
        let found = [pat(|p| p.dead = tx("Y"))];
        let heard = |family, birth| {
            let c = claim("12345", family, birth);
            subject("12345", "HOSP", &[], Some(&found[..]))
                .map(|_| ())
                .map_err(|e| e.for_claim(&c, &persons("12345", "HOSP", &[], Some(&found[..]))))
        };
        assert_eq!(heard("Smith", "1980-01-01"), Err(NoPatient::Deceased));
        assert_eq!(heard("Jones", "1980-01-01"), Err(NoPatient::OtherPerson));
        assert_eq!(heard("Smith", "1980-01-02"), Err(NoPatient::OtherPerson));
    }

    fn prepared(mode: Mode) -> Flow {
        Flow::prepared("ehr-main", mode, APP, who(), MS)
    }

    /// An id goes into a request to the hospital's server.
    #[test]
    fn an_id_that_is_no_id_fits_nobody() {
        let long = "1".repeat(129);
        for id in [&long, "123\n45", "\u{7f}1", "1\u{85}2"] {
            assert!(!claim(id, "Smith", "1980-01-01").whole(), "{id:?}");
        }
        assert!(claim(&long[1..], "Smith", "1980-01-01").whole());
    }

    #[test]
    fn an_app_is_never_the_clinician() {
        let named = || name(&cuff().device, &[4]).unwrap();
        for user in [APP.user, 0x8000_0000, 0x8000_0031, u32::MAX] {
            let r = named().confirmed(user, MS);
            assert_eq!(r.err(), Some(NotReleased::NotAPerson), "{user:#x}");
        }
        assert!(named().confirmed(0x7fff_ffff, MS).is_ok());
        // Also when the app's number is a small one.
        let app = App { user: 9, ..APP };
        let f = Flow::prepared("ehr-main", Mode::Test, app, who(), MS);
        let f = f.named(
            alloc::vec![cuff()],
            None,
            (NOW, MS),
            &cuff().device.short(),
            &[4],
        );
        assert_eq!(
            f.unwrap().confirmed(9, MS).err(),
            Some(NotReleased::NotAPerson)
        );
    }

    #[test]
    fn a_named_flow_says_what_it_rests_on() {
        assert_eq!(prepared(Mode::Test).dest(), "ehr-main");
        assert!(!prepared(Mode::Test).all_stamped() && prepared(Mode::Test).left().is_empty());
        for (o, stamped) in [(oximeter(), false), (cuff(), true)] {
            let mut o = o;
            o.left = alloc::vec![(Left::Old, 2)];
            for r in &mut o.readings {
                r.stamped = stamped;
            }
            let (id, n) = (o.device.short(), o.readings[0].numbers[0]);
            let f = prepared(Mode::Test).named(alloc::vec![o], None, (NOW, MS), &id, &[n]);
            let f = f.unwrap();
            assert_eq!(f.all_stamped(), stamped);
            assert_eq!(f.left(), [(Left::Old, 2)]);
        }
    }

    fn name(device: &DeviceId, readings: &[u64]) -> Result<Flow, NotOffered> {
        let store = alloc::vec![oximeter(), cuff()];
        prepared(Mode::Production).named(store, Some(0), (NOW, MS), &device.short(), readings)
    }

    fn by_app(server: &str, app: App) -> Unattended {
        Unattended::for_test(app.user, app.hash, server)
    }

    #[test]
    fn named_readings_must_be_offered() {
        let (ox, bp) = (oximeter().device, cuff().device);
        for (device, readings) in [
            (&ox, &[][..]),
            (&ox, &[9]),
            // One that is not there spoils the whole set.
            (&ox, &[1, 9]),
            (&ox, &[1, 1]),
            // Another device's.
            (&ox, &[4]),
            (&ox, &[1, 4]),
            (&bp, &[1]),
            // The second number of a pressure names nothing.
            (&bp, &[5]),
            (&bp, &[4, 5]),
        ] {
            assert_eq!(name(device, readings).err(), Some(NotOffered));
        }
        for device in ["", "Oximeter-Room-4", &ox.short()[..11]] {
            let f = prepared(Mode::Test);
            let r = f.named(alloc::vec![oximeter()], None, (NOW, MS), device, &[1]);
            assert_eq!(r.err(), Some(NotOffered), "{device:?}");
        }
        // Used or gone since: the store of this moment decides.
        let mut now = oximeter();
        now.readings.remove(0);
        for store in [alloc::vec![now], Vec::new()] {
            let f = prepared(Mode::Test);
            let r = f.named(store, None, (NOW, MS), &ox.short(), &[1]);
            assert_eq!(r.err(), Some(NotOffered));
        }
        assert!(name(&bp, &[4]).is_ok());
    }

    #[test]
    fn what_is_shown_is_what_a_clinician_releases() {
        let f = name(&oximeter().device, &[3, 1]).unwrap();
        assert_eq!(
            f.lines(MS),
            [
                "Send to ehr-main for SMITH, ANNA, born 1980-01-01, ID 12345,",
                "from Oximeter-Room-4:",
                "  SpO2 97.0 %   received 10:42",
                "  pulse rate 72 /min   received 10:44",
            ]
        );
        assert_eq!(f.question(), "Type yes to send.");
        let r = f.confirmed(9, MS).unwrap();
        let all = oximeter().readings;
        assert_eq!(
            r,
            Release {
                dest: "ehr-main".into(),
                mode: Mode::Production,
                checked: Checked::Clinician(9),
                app: Some(APP),
                subject: who(),
                device_id: oximeter().device,
                label: "Oximeter-Room-4".into(),
                readings: alloc::vec![all[0].clone(), all[2].clone()],
            }
        );
    }

    #[test]
    fn unattended_needs_the_proof_of_this_very_call() {
        let named = || name(&cuff().device, &[4]).unwrap();
        let r = named().unattended(&by_app("ehr-main", APP), MS).unwrap();
        assert_eq!((r.checked, r.app), (Checked::Nobody, Some(APP)));
        // Remembered exactly like a confirmed one.
        let c = named().confirmed(9, MS).unwrap();
        assert!(sent_values(&r) == sent_values(&c) && !sent_values(&r).is_empty());
        assert_eq!(r.readings, c.readings);
        for wrong in [
            by_app("other", APP),
            by_app("ehr-main", App { user: 1, ..APP }),
            by_app("ehr-main", App { hash: 6, ..APP }),
        ] {
            let e = named().unattended(&wrong, MS).err();
            assert_eq!(e, Some(NotReleased::OtherCall));
        }
    }

    #[test]
    fn late_or_unnamed_is_not_released() {
        let proof = by_app("ehr-main", APP);
        let named = || name(&oximeter().device, &[1]).unwrap();
        let (last, late) = (MS + ANSWER_MS, MS + ANSWER_MS + 1);
        assert!(named().confirmed(9, last).is_ok());
        assert!(named().unattended(&proof, last).is_ok());
        assert_eq!(named().confirmed(9, late).err(), Some(NotReleased::Late));
        let r = named().unattended(&proof, late);
        assert_eq!(r.err(), Some(NotReleased::Late));
        // Each question has its own two minutes, but a late one stays late.
        let mut f = named();
        f.asked(last);
        assert!(f.clone().confirmed(9, last + ANSWER_MS).is_ok());
        f.asked(last + ANSWER_MS + 1);
        let r = f.confirmed(9, last + ANSWER_MS + 1);
        assert_eq!(r.err(), Some(NotReleased::Late));
        // Naming readings does not revive one either.
        let store = alloc::vec![oximeter()];
        let f =
            prepared(Mode::Test).named(store, None, (NOW, late), &oximeter().device.short(), &[1]);
        assert_eq!(f.unwrap().confirmed(9, late).err(), Some(NotReleased::Late));
        // Nothing was named.
        let f = || prepared(Mode::Test);
        assert!(f().lines(MS).is_empty());
        assert_eq!(f().confirmed(9, MS).err(), Some(NotReleased::NotNamed));
        let r = f().unattended(&proof, MS);
        assert_eq!(r.err(), Some(NotReleased::NotNamed));
        // The two ways of asking do not mix: a typed line never releases an
        // app's set, which would name the app as the clinician.
        for l in ["yes", "1"] {
            assert!(ended(&named().answer(l, MS)), "{l}");
        }
        let (f, _) = begin(Mode::Production, alloc::vec![oximeter()], Some(0));
        let (f, _) = say(say(f, "1").0, "1");
        assert_eq!(f.confirmed(9, MS).err(), Some(NotReleased::OtherCall));
    }

    #[test]
    fn a_named_flow_prints_no_patient_data() {
        let f = name(&cuff().device, &[4]).unwrap();
        let mut all = format!("{f:?}");
        all += &format!("{:?}", f.confirmed(9, MS));
        for secret in ["SMITH", "ANNA", "12345", "1980", "120"] {
            assert!(!all.contains(secret), "{secret}: {all}");
        }
    }

    /// Between the list and the release another send may have taken a reading,
    /// or be under way with it.
    #[test]
    fn two_sends_never_share_a_reading() {
        let make = |mode, o: Offer| Release {
            dest: "ehr-main".into(),
            mode,
            checked: Checked::Nobody,
            app: Some(APP),
            subject: who(),
            device_id: o.device,
            label: o.label,
            readings: o.readings,
        };
        let entry = |r: &Release| Pending {
            values: sent_values(r),
            numbers: numbers(r),
            ..pending(1, r.mode, &[])
        };
        for mode in [Mode::Production, Mode::Test] {
            for o in [oximeter(), cuff()] {
                let (mut b, r) = (Outbox::new(), make(mode, o.clone()));
                assert!(b.begin(&r));
                assert!(!b.begin(&r), "under way");
                // One of them is enough.
                let mut one = r.clone();
                one.readings.truncate(1);
                assert!(!b.begin(&one));
                b.first(entry(&r), &Outcome::NotSent, MS);
                assert!(b.begin(&r), "free again");
                b.first(entry(&r), &Outcome::Accepted, MS);
                assert_eq!(b.begin(&r), mode == Mode::Test, "used up");
            }
        }
        // Uploaded again under a new number.
        let (mut b, r) = (Outbox::new(), make(Mode::Production, cuff()));
        let mut again = r.clone();
        again.readings[0].numbers = alloc::vec![40, 41];
        assert!(b.begin(&r) && !b.begin(&again));
        b.first(entry(&r), &Outcome::Unknown, MS);
        assert!(!b.begin(&again));
        // The store dropped the record while another release still held it.
        let (mut b, r) = (Outbox::new(), make(Mode::Production, oximeter()));
        assert!(b.begin(&r));
        b.first(entry(&r), &Outcome::Accepted, MS);
        b.forget_below(100);
        assert!(!b.used(1) && !b.begin(&r));
        let mut new = r.clone();
        new.readings.truncate(1);
        new.readings[0].numbers = alloc::vec![100];
        assert!(b.begin(&new));
        // A refused `begin` holds nothing back.
        let mut b = Outbox::new();
        assert!(b.begin(&new));
        let mut both = r.clone();
        both.readings[0].numbers = alloc::vec![100];
        assert!(!b.begin(&both));
        assert!(b.begin(&make(Mode::Test, oximeter())));
    }

    // ── Outcomes ────────────────────────────────────────────────────────────

    fn pending(n: u32, mode: Mode, numbers: &[u64]) -> Pending {
        Pending {
            n,
            dest: "ehr-main".into(),
            mode,
            reference: "NX1".into(),
            body: b"MSH".to_vec(),
            numbers: numbers.to_vec(),
            values: Vec::new(),
            to: Arc::new(to("ehr", "1")),
            checked: Checked::Clinician(7),
        }
    }

    fn to(server: &str, id: &str) -> To {
        let s = Subject {
            id: id.into(),
            authority: "HOSP".into(),
            ..Subject::default()
        };
        To::new(server.into(), &s)
    }

    mod outbox_rules {
        use super::*;

        #[test]
        fn first_outcome() {
            let table = [
                (Mode::Production, Outcome::Accepted, true, 0),
                (Mode::Production, Outcome::Unknown, true, 1),
                (Mode::Production, Outcome::Refused("AE".into()), false, 0),
                (Mode::Production, Outcome::NotSent, false, 0),
                (Mode::Test, Outcome::Accepted, false, 0),
                (Mode::Test, Outcome::Unknown, false, 1),
                (Mode::Test, Outcome::Refused("AE".into()), false, 0),
                (Mode::Test, Outcome::NotSent, false, 0),
            ];
            for (mode, o, used, waiting) in table {
                let mut b = Outbox::new();
                b.first(pending(1, mode, &[10, 11]), &o, MS);
                assert_eq!((b.used(10), b.used(11)), (used, used), "{mode:?} {o:?}");
                assert!(!b.used(12));
                assert_eq!(b.unconfirmed(), waiting, "{mode:?} {o:?}");
                assert_eq!(b.get(1).is_some(), waiting == 1);
            }
        }

        #[test]
        fn retry_and_discard() {
            for mode in [Mode::Production, Mode::Test] {
                let used = mode == Mode::Production;
                let mut b = Outbox::new();
                b.first(pending(1, mode, &[10]), &Outcome::Unknown, MS);
                b.first(pending(2, mode, &[20]), &Outcome::Unknown, MS);
                // The first copy may have been filed whatever the retry says.
                for o in [
                    Outcome::Refused("AR".into()),
                    Outcome::NotSent,
                    Outcome::Unknown,
                ] {
                    b.retried(1, &o);
                    assert_eq!(b.get(1), Some(&pending(1, mode, &[10])), "{o:?}");
                    assert_eq!(b.used(10), used);
                }
                b.retried(9, &Outcome::Accepted);
                assert_eq!(b.unconfirmed(), 2);
                b.retried(1, &Outcome::Accepted);
                assert!(b.get(1).is_none());
                assert!(!b.discard(1));
                assert!(b.discard(2));
                assert_eq!(b.unconfirmed(), 0);
                assert_eq!((b.used(10), b.used(20)), (used, used));
            }
        }

        /// Only an answer of the server makes "already sent" out of "may have
        /// arrived"; a person who discards the send does not.
        #[test]
        fn what_is_known_of_a_send() {
            let mut b = Outbox::new();
            let v = SentValue {
                device: oximeter().device,
                mdc: 1,
                value: "97".into(),
                stamp: 5,
            };
            let p = |n, number| Pending {
                values: alloc::vec![SentValue {
                    stamp: number,
                    ..v.clone()
                }],
                ..pending(n, Mode::Production, &[number])
            };
            let known = |b: &Outbox, n| {
                let (a, c) = (
                    b.before(n, Some(&to("ehr", "1"))),
                    b.before_reading(&oximeter().device, 1, "97", n, Some(&to("ehr", "1"))),
                );
                assert_eq!(a, c);
                a
            };
            b.first(p(1, 10), &Outcome::Accepted, MS);
            b.first(p(1, 20), &Outcome::Unknown, MS);
            b.first(p(2, 30), &Outcome::Unknown, MS);
            assert_eq!(known(&b, 10), Some(Before::Accepted));
            assert_eq!(known(&b, 20), Some(Before::Unsure));
            for o in [Outcome::Refused("AR".into()), Outcome::NotSent] {
                b.retried(1, &o);
                assert_eq!(known(&b, 20), Some(Before::Unsure), "{o:?}");
            }
            b.retried(1, &Outcome::Accepted);
            assert_eq!(known(&b, 20), Some(Before::Accepted));
            assert!(b.discard(2));
            assert_eq!(known(&b, 30), Some(Before::Unsure));
            assert_eq!(known(&b, 40), None);
        }

        fn one_value(n: u32, mode: Mode, at: &To) -> Pending {
            Pending {
                to: Arc::new(at.clone()),
                ..sent(n, mode, cuff())
            }
        }

        fn known(b: &Outbox, at: Option<&To>) -> [Option<Before>; 2] {
            let of = b.before_reading(&cuff().device, 18949, "120", NOW - 60, at);
            [b.before(4, at), of]
        }

        /// Filed for somebody else, or by another server, is not "sent".
        #[test]
        fn sent_counts_only_for_its_patient_and_server() {
            let here = to("ehr", "1");
            let mut oid = here.clone();
            oid.authority_oid = "1.2".into();
            let mut b = Outbox::new();
            b.first(
                one_value(1, Mode::Production, &here),
                &Outcome::Accepted,
                MS,
            );
            assert_eq!(known(&b, Some(&here)), [Some(Before::Accepted); 2]);
            for other in [to("ehr", "2"), to("ehr changed", "1"), oid] {
                assert_eq!(known(&b, Some(&other)), [Some(Before::Elsewhere); 2]);
            }
            assert_eq!(known(&b, None), [Some(Before::Elsewhere); 2]);
            // An unknown server or patient is not the same one twice.
            for nobody in [to("", "1"), to("ehr", "")] {
                let mut b = Outbox::new();
                b.first(
                    one_value(1, Mode::Production, &nobody),
                    &Outcome::Accepted,
                    MS,
                );
                assert_eq!(known(&b, Some(&nobody)), [Some(Before::Elsewhere); 2]);
            }
            // Without an answer it is unsure for everybody.
            let mut b = Outbox::new();
            b.first(one_value(1, Mode::Production, &here), &Outcome::Unknown, MS);
            assert_eq!(known(&b, Some(&here)), [Some(Before::Unsure); 2]);
            assert_eq!(known(&b, Some(&to("two", "1"))), [Some(Before::Unsure); 2]);
        }

        /// The same value went to a test entry and to the EHR, both without
        /// an answer.  The test server's answer settles nothing in the EHR.
        #[test]
        fn a_test_retry_settles_no_production_send() {
            let here = to("ehr", "1");
            let mut b = Outbox::new();
            b.first(one_value(1, Mode::Test, &here), &Outcome::Unknown, MS);
            b.first(one_value(2, Mode::Production, &here), &Outcome::Unknown, MS);
            b.retried(1, &Outcome::Accepted);
            assert!(b.get(1).is_none(), "the test send itself is settled");
            assert_eq!(known(&b, Some(&here)), [Some(Before::Unsure); 2]);
            b.retried(2, &Outcome::Accepted);
            assert_eq!(known(&b, Some(&here)), [Some(Before::Accepted); 2]);
        }

        /// 35 minutes are over and the send has no answer yet.
        #[test]
        fn an_open_send_keeps_its_values() {
            const LATE: u64 = MS + 60 * 60 * 1000;
            let here = to("ehr", "1");
            let of = |b: &Outbox| known(b, Some(&here))[1];
            for mode in [Mode::Test, Mode::Production] {
                let mut b = Outbox::new();
                b.first(one_value(1, mode, &here), &Outcome::Unknown, MS);
                b.expire(LATE);
                let kept = mode == Mode::Production;
                assert_eq!(of(&b), kept.then_some(Before::Unsure));
                assert_eq!(b.stamps_open(), kept);
                b.discard(1);
                assert!(!b.stamps_open());
                b.expire(LATE);
                assert_eq!(of(&b), None);
            }
        }

        #[test]
        fn room_for_eight() {
            let mut b = Outbox::new();
            for i in 1..=8 {
                assert!(b.has_room());
                assert_eq!(b.next_n(), i);
                b.first(pending(i, Mode::Test, &[]), &Outcome::Unknown, MS);
            }
            assert!(!b.has_room());
            assert!(b.discard(8));
            assert!(b.has_room());
            // `retry 8` must not come to mean another send.
            assert_eq!(b.next_n(), 9);
        }

        /// The release of `o`'s readings, as the service would keep it.
        fn sent(n: u32, mode: Mode, o: Offer) -> Pending {
            let r = Release {
                dest: "ehr-main".into(),
                mode,
                checked: Checked::Clinician(1),
                app: None,
                subject: who(),
                device_id: o.device,
                label: o.label,
                readings: o.readings,
            };
            Pending {
                values: sent_values(&r),
                ..pending(n, mode, &[4, 5])
            }
        }

        /// The store forgets a sent record, the device uploads the reading
        /// again and it gets a new number.
        #[test]
        fn a_stamped_reading_is_known_without_its_number() {
            const AT: u64 = NOW - 60;
            for o in [Outcome::Accepted, Outcome::Unknown] {
                let mut b = Outbox::new();
                b.first(sent(1, Mode::Production, cuff()), &o, MS);
                b.forget_below(100);
                assert!(!b.used(4));
                // Each half of the pressure for itself.
                assert!(b.used_reading(&cuff().device, 18949, "120", AT));
                assert!(b.used_reading(&cuff().device, 18950, "80", AT));
                assert!(!b.used_reading(&cuff().device, 18949, "80", AT));
                assert!(!b.used_reading(&cuff().device, 18949, "120.0", AT));
                assert!(!b.used_reading(&cuff().device, 18949, "120", AT + 1));
                assert!(!b.used_reading(&oximeter().device, 18949, "120", AT));
                // Settling an unknown send does not free its readings.
                b.discard(1);
                assert!(b.used_reading(&cuff().device, 18949, "120", AT));
            }
            for (mode, o) in [
                (Mode::Production, Outcome::Refused("AE".into())),
                (Mode::Production, Outcome::NotSent),
                (Mode::Test, Outcome::Accepted),
                (Mode::Test, Outcome::Unknown),
            ] {
                let mut b = Outbox::new();
                b.first(sent(1, mode, cuff()), &o, MS);
                b.discard(1);
                assert!(
                    !b.used_reading(&cuff().device, 18949, "120", AT),
                    "{mode:?} {o:?}"
                );
            }
            // Two unstamped readings cannot be told apart.
            assert!(sent(1, Mode::Production, oximeter()).values.is_empty());
        }

        /// Another label or a clock set anew does not make it a new reading;
        /// another device with that label does.
        #[test]
        fn the_label_does_not_count() {
            let mut o = cuff();
            o.label = "Renamed".into();
            let mut b = Outbox::new();
            b.first(sent(1, Mode::Production, o), &Outcome::Accepted, MS);
            assert!(b.used_reading(&cuff().device, 18949, "120", NOW - 60));
            let mut other = cuff().device;
            other.sys_id = [9; 8];
            assert!(!b.used_reading(&other, 18949, "120", NOW - 60));
        }

        /// 30 minutes, and the 5 a stamp may lie ahead of the clock.
        #[test]
        fn values_expire_by_uptime() {
            const KEPT: u64 = 35 * 60 * 1000;
            for stamp in [NOW - 60, NOW + 200] {
                let mut o = cuff();
                o.readings[0].at_unix = stamp;
                let mut b = Outbox::new();
                b.first(sent(1, Mode::Production, o), &Outcome::Accepted, MS);
                b.expire(MS + KEPT - 1);
                assert!(b.used_reading(&cuff().device, 18949, "120", stamp));
                b.expire(MS + KEPT);
                assert!(!b.used_reading(&cuff().device, 18949, "120", stamp));
            }
        }

        #[test]
        fn no_release_while_the_values_are_full() {
            let mut b = Outbox::new();
            let mut n = 0;
            while b.has_room() {
                let mut o = cuff();
                o.readings[0].at_unix = NOW + n;
                b.first(sent(1, Mode::Production, o), &Outcome::Accepted, MS);
                n += 1;
                assert!(n < 1000);
            }
            assert_eq!(b.unconfirmed(), 0);
            // The largest release still fitted, and nothing was dropped.
            assert!(b.values.len() <= MAX_VALUES);
            assert!(b.used_reading(&cuff().device, 18949, "120", NOW));
            // The same reading again takes no more place.
            let before = b.values.len();
            let mut o = cuff();
            o.readings[0].at_unix = NOW;
            b.first(sent(1, Mode::Production, o), &Outcome::Accepted, MS);
            assert_eq!(b.values.len(), before);
            b.expire(MS + 35 * 60 * 1000);
            assert!(b.has_room());
        }

        #[test]
        fn used_stays_bounded() {
            let mut b = Outbox::new();
            for i in 0..100 {
                b.first(
                    pending(1, Mode::Production, &[i, i]),
                    &Outcome::Accepted,
                    MS,
                );
            }
            assert_eq!(b.used.len(), 100);
            b.forget_below(98);
            assert_eq!(b.used.len(), 2);
            assert!(!b.used(97) && b.used(98) && b.used(99));
        }
    }
}
