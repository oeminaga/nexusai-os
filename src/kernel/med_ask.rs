//! The device's own agent in front of patient records and results (pure leaf,
//! 2026-12-24, spec section 7a).
//!
//! * [`names_patient`]: the one rule for "this line is about a patient".  With
//!   an approval such a line is in no history and goes to no model.
//! * [`wanted`]: is a typed line a question about a patient, or an order to
//!   send readings?  Fixed rules, no model, before history and planner see it.
//!   What the line does not say is `None`, never a guess, and a word that is
//!   not understood is named: "only the pulse" must not send everything.
//! * [`from_typed`]: may a plan step name this patient?  Only with values the
//!   operator typed.
//! * [`justify`]: may the agent send without a person, now?  From facts the
//!   device checked, never from a model's text.  It can only add a check: an
//!   Admin's approval to send without a person has to be there before.

use super::med_agent::{
    bare, birth_at, ids, iso_day, looked_up, medicine, month_in, of_a_thing, ordinary,
    possible_names, spelled_out, BIRTH, TITLES,
};
use alloc::string::String;
use alloc::vec::Vec;
use zeroize::{Zeroize as _, Zeroizing};

// ── What a typed line wants ─────────────────────────────────────────────────

/// PATIENT DATA in `Send`: zeroed when it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wanted {
    Ask,
    Send(SendParts),
    /// It names a patient and speaks of sending, but is no order this device
    /// understands ("do not send ...", "check storage, then send ..."):
    /// refused, not asked, not sent.
    Unclear,
    No,
}

/// What the operator said about a send.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SendParts {
    pub id: Option<String>,
    pub family: Option<String>,
    /// `1980-01-31`.
    pub birth: Option<String>,
    /// A label of `medical send device`, as it was given.
    pub device: Option<String>,
    pub server: Option<String>,
    /// The first word that is not understood.  Nothing is sent then: all
    /// readings of the device go, and the word may have said otherwise.
    pub other: Option<String>,
}

impl Drop for SendParts {
    fn drop(&mut self) {
        for p in [
            &mut self.id,
            &mut self.family,
            &mut self.birth,
            &mut self.device,
            &mut self.server,
            &mut self.other,
        ] {
            p.zeroize();
        }
    }
}

/// One of the five, in the order they are asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Id,
    Family,
    Birth,
    Device,
    Server,
}

impl Part {
    #[must_use]
    pub fn question(self) -> &'static str {
        match self {
            Self::Id => "Which patient? Type the patient's id.",
            Self::Family => "What is the patient's family name?",
            Self::Birth => "What is the patient's birth date? Type it as 1980-01-31.",
            Self::Device => "Which device? Type its label.",
            Self::Server => "To which server? Type its name.",
        }
    }
}

/// The one of `known` that is `word`, whatever the case.
fn known(word: &str, known: &[&str]) -> Option<String> {
    let hit = known.iter().find(|k| k.eq_ignore_ascii_case(word));
    hit.map(|k| String::from(*k))
}

/// A day that can be one.
fn day(w: &str) -> Option<String> {
    let d = iso_day(w)?;
    let n = |a: usize, b: usize| d.get(a..b).and_then(|x| x.parse::<u8>().ok());
    let ok = matches!(n(5, 7), Some(1..=12)) && matches!(n(8, 10), Some(1..=31));
    ok.then_some(d)
}

fn id_ok(v: &str) -> bool {
    (1..=64).contains(&v.len())
        && v.bytes().all(|b| b.is_ascii_graphic())
        && !v.contains([',', ';', '=', '*', '?'])
}

fn family_ok(v: &str) -> bool {
    (1..=64).contains(&v.len())
        && v.contains(char::is_alphabetic)
        && v.chars()
            .all(|c| c.is_alphabetic() || matches!(c, '-' | '\'' | '.' | ' '))
}

impl SendParts {
    #[must_use]
    pub fn missing(&self) -> Option<Part> {
        [
            (&self.id, Part::Id),
            (&self.family, Part::Family),
            (&self.birth, Part::Birth),
            (&self.device, Part::Device),
            (&self.server, Part::Server),
        ]
        .into_iter()
        .find_map(|(v, p)| v.is_none().then_some(p))
    }

    /// `false`: that is no such value, and nothing changed.
    pub fn set(&mut self, part: Part, value: &str, servers: &[&str], devices: &[&str]) -> bool {
        let v = value.trim();
        let own = |ok: bool| ok.then(|| String::from(v));
        let (place, got) = match part {
            Part::Id => (&mut self.id, own(id_ok(v))),
            Part::Family => (&mut self.family, own(family_ok(v))),
            Part::Birth => (&mut self.birth, day(v)),
            Part::Device => (&mut self.device, known(v, devices)),
            Part::Server => (&mut self.server, known(v, servers)),
        };
        if got.is_none() {
            return false;
        }
        place.zeroize();
        *place = got;
        true
    }
}

/// `medical send prepare patient=<id> family=<name> birth=<date>
/// device=<label> server=<name>`: a value lasts until the next `key=`.
#[must_use]
pub fn prepared(args: &str, servers: &[&str], devices: &[&str]) -> SendParts {
    let mut out = SendParts::default();
    let mut open: Option<(Part, Zeroizing<String>)> = None;
    let not_understood = |out: &mut SendParts, w: &str| {
        if out.other.is_none() {
            out.other = Some(w.into());
        }
    };
    let close = |out: &mut SendParts, open: Option<(Part, Zeroizing<String>)>| {
        if let Some((part, v)) = open {
            if !out.set(part, &v, servers, devices) {
                not_understood(out, &v);
            }
        }
    };
    let mut seen = Vec::new();
    for w in args.split_whitespace() {
        let Some((k, v)) = w.split_once('=') else {
            match &mut open {
                Some((_, value)) => {
                    // Not in place: a string that grows leaves a copy behind.
                    let longer = alloc::format!("{} {w}", value.as_str());
                    *value = Zeroizing::new(longer);
                }
                None => not_understood(&mut out, w),
            }
            continue;
        };
        close(&mut out, open.take());
        let part = match &*k.to_ascii_lowercase() {
            "patient" | "id" => Part::Id,
            "family" => Part::Family,
            "birth" | "born" => Part::Birth,
            "device" => Part::Device,
            "server" => Part::Server,
            _ => {
                not_understood(&mut out, w);
                continue;
            }
        };
        if seen.contains(&part) {
            not_understood(&mut out, w);
        }
        seen.push(part);
        open = Some((part, Zeroizing::new(v.into())));
    }
    close(&mut out, open);
    out
}

/// Before the verb of an order.
const LEAD_IN: &str = "please now ok okay then and can could would will you kindly";
const SEND: &str = "send submit transmit transfer forward upload";
/// What is sent.  Not "reading" and not "latest": all readings go.
const OBJECTS: &str = "readings results measurements values vitals data";
/// Words that tell an order about a patient from "send the results to me".
const TO_A_RECORD: &str = "patient patient's ehr emr hospital hospital's chart record";
/// Words that change nothing about what is sent.
const FILL: &str = "the all of for from to at into in on by with and a an is are who whose \
    patient patient's id mrn number name named called family surname birth born birthdate date dob \
    device monitor server ehr emr hospital hospital's chart record system please now";

fn in_list(list: &str, w: &str) -> bool {
    let w = w.to_lowercase();
    list.split_whitespace().any(|x| x == w)
}

fn sends(line: &str, servers: &[&str], devices: &[&str], today: Option<u32>) -> Option<SendParts> {
    let w: Vec<&str> = bare(line).collect();
    let verb = w.iter().position(|x| !in_list(LEAD_IN, x))?;
    if !in_list(SEND, w[verb]) {
        return None;
    }
    let ids = ids(line);
    let birth = birth_at(&w).ok().flatten();
    // With a patient in it, it is one in any case: "send only the pulse of
    // patient 12345" must not go to the chat.
    let patient = names_patient(line, today);
    if !patient && !w.iter().any(|x| in_list(OBJECTS, x)) {
        return None;
    }
    let is_known = |x: &&str| known(x, servers).is_some() || known(x, devices).is_some();
    if !patient && !w.iter().any(|x| in_list(TO_A_RECORD, x) || is_known(&x)) {
        return None;
    }
    let mut out = SendParts::default();
    // What each word is for; what is left at the end was not understood.
    let mut used: Vec<bool> = w
        .iter()
        .enumerate()
        .map(|(i, x)| i <= verb || in_list(FILL, x) || in_list(OBJECTS, x))
        .collect();
    let filler = |x: &str| in_list("the device monitor server ehr emr hospital hospital's", x);
    // The word before, over "the hospital's server".
    let before = |i: usize| {
        let k = w[..i].iter().rposition(|x| !filler(x));
        k.map_or_else(String::new, |k| w[k].to_ascii_lowercase())
    };
    // Two of a kind are no choice: the second is left over.
    let mut take = |place: &mut Option<String>, i: usize, v: String| {
        if place.as_ref().is_none_or(|p| *p == v) {
            *place = Some(v);
            used[i] = true;
        }
    };
    if let Some(d) = ids.first().filter(|d| id_ok(d.value)) {
        take(&mut out.id, d.at, d.value.into());
    }
    for (i, x) in w.iter().enumerate() {
        let to = matches!(&*before(i), "to" | "at" | "into");
        let next = w.get(i + 1).is_some_and(|n| in_list(OBJECTS, n));
        if let Some(s) = known(x, servers).filter(|_| to) {
            take(&mut out.server, i, s);
        } else if let Some(l) = known(x, devices)
            .filter(|_| next || matches!(&*before(i), "from" | "of" | "by" | "on" | "with"))
        {
            take(&mut out.device, i, l);
        }
    }
    // Only a date that is said to be the birth date: another may be the day
    // of the readings.
    if let Some((from, at, d)) = birth.filter(|(from, at, _)| from < at) {
        if let Some(d) = day(&d) {
            take(&mut out.birth, at, d);
            used[from] = true;
        }
    }
    // The family name stands with the patient: after the id or a word for a
    // name, or before "born".  Two words may be first and family name: asked.
    let names = possible_names(line);
    let is_name =
        |i: usize, used: &[bool]| !used[i] && names.contains(&w[i]) && !w[i].contains('=');
    if let Some(i) = (0..w.len()).find(|&i| is_name(i, &used)) {
        let end = (i..w.len())
            .find(|&k| !is_name(k, &used))
            .unwrap_or(w.len());
        let prev = i.checked_sub(1).map_or("", |k| w[k]);
        let there = ids
            .first()
            .is_some_and(|d| d.at + 1 == i || (d.at + 2 == i && in_list("named called", prev)))
            || in_list("patient name named called family surname", prev)
            || TITLES.contains(&&*prev.to_ascii_lowercase())
            || w.get(end).is_some_and(|n| in_list("born birth dob", n));
        if there {
            let one = w[i].strip_suffix("'s").unwrap_or(w[i]);
            if end == i + 1 && family_ok(one) {
                out.family = Some(one.into());
            }
            used[i..end].fill(true);
            if i > 0 && TITLES.contains(&&*prev.to_ascii_lowercase()) {
                used[i - 1] = true;
            }
        }
    }
    out.other = used.iter().position(|u| !u).map(|i| w[i].into());
    Some(out)
}

// ── Does a line name a patient ──────────────────────────────────────────────

/// Between "patient" and the number.
const NUMBERED: &str = "id no nr num number identifier";
/// A patient, besides every word that begins with "patient".
const PATIENT: &str = "pt pts pat mrn mrns inpatient inpatients outpatient outpatients";
/// "case number 12345"; without "number" only with a name, for "case 5" may be
/// anything.
const FILED: &str = "person chart case insurance policy member record hospital nhs";
/// The key before a name.
const NAME_OF: &str = "name family given surname lastname firstname familyname givenname";
/// What is asked about a person, besides the laboratory words ([`medicine`]).
const CARE: &str = "vital vitals lab labs laboratory result results reading readings \
    measurement measurements history allergy allergies diagnosis diagnoses medication medications \
    blood chart record records order orders visit visits stay admitted admission discharged \
    discharge ward where";

// The clear other uses, each only for what it says.

/// First or second word of a command ("time set ..."), not a name.  None that
/// is a surname, such as "mark".
const ORDER: &str = "show set list delete remove get print open close start stop restart kill \
    run export import update install find search read write copy move clear create make check";
/// A thing of the device that has a day, and no name.
const KEPT: &str = "log logs error errors file files backup backups event events report reports \
    audit update updates recording recordings screenshot txt csv json png zip tar";
/// Words of technology with a digit in them.
const TECH: &str = "python3 hl7 fhir-r4 r4 h264 h265 utf-8 utf8 ipv4 ipv6 2k 4k 8k 480p 720p \
    1080p 2160p i2c sha256 sha-256 usb0 usb1 uart0 uart3 http2 http3 rk3588 rk3588s mp3 mp4 \
    base64 int4 int8 3d 2d pt100 pt1000";
/// Before a number that is set or was measured: "heart rate 90".
const VALUE_OF: &str = "rate pulse hr spo2 pressure temperature limit threshold volume brightness \
    timeout age aged";
/// After a number that counts or measures.  Not "m", which may be "male".
const UNITS: &str = "year years yr yrs yo y months weeks days hours hrs minutes seconds times s \
    sec secs min mins ms h % percent mg g kg ml mm cm px bpm mmhg fps beds detected";

fn digits(x: &str) -> usize {
    x.bytes().filter(u8::is_ascii_digit).count()
}

fn has_digit(x: &str) -> bool {
    digits(x) > 0
}

fn own_word(x: &str) -> String {
    let x = x.to_lowercase();
    x.strip_suffix("'s").map_or_else(|| x.clone(), String::from)
}

fn is_patient(x: &str) -> bool {
    x.starts_with("patient") || in_list(PATIENT, x)
}

fn cares(x: &str) -> bool {
    medicine(x) || in_list(CARE, x)
}

/// A word that says whose or what the value next to it is.
fn is_key(x: &str) -> bool {
    let x = own_word(x);
    is_patient(&x) || in_list(FILED, &x) || in_list(NUMBERED, &x) || BIRTH.contains(&&*x)
}

/// A line in one form, whether it was typed, JSON or Python (2026-12-24):
/// words between blanks, " = " for every sign that joins a key and its value,
/// `patientId`, `patient_id` and `patient-12345` as their words, a date as a
/// word of its own.  All other signs are blanks, but a comma or colon after a
/// word stays, for [`possible_names`].
fn opened(line: &str) -> Zeroizing<String> {
    // Room for all, so that no copy stays behind in freed memory.
    let mut out = Zeroizing::new(String::with_capacity(line.len() * 3 + 16));
    let mut word = Zeroizing::new(String::with_capacity(line.len()));
    let dash = |c| match c {
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        c => c,
    };
    let mut c = line.chars().map(dash).peekable();
    let mut last = ' ';
    while let Some(x) = c.next() {
        let next = c.peek().copied().unwrap_or(' ');
        let part = match x {
            '-' | '.' => last.is_alphanumeric() && next.is_alphanumeric(),
            // "O'Brien", but not f'patient 12345'.
            '\'' => {
                last.is_alphanumeric()
                    && next.is_alphanumeric()
                    && !in_list("f b r u fr rf br rb", &word)
            }
            '/' | ':' => last.is_ascii_digit() && next.is_ascii_digit(),
            _ => x == '%' || x.is_alphanumeric(),
        };
        if part {
            word.push(x);
        } else {
            spell(&word, &mut out);
            word.clear();
            if matches!(x, ',' | ';' | ':') && last.is_alphanumeric() {
                out.push(if x == ':' { ':' } else { ',' });
            }
            if matches!(x, '=' | '#' | ':') {
                out.push_str(" =");
            }
        }
        last = x;
    }
    spell(&word, &mut out);
    out
}

/// One word of [`opened`], each part after a blank.
fn spell(mut word: &str, out: &mut String) {
    // "Miller-1980-01-31.png"
    while let Some((from, to)) = date_in(word) {
        parts_of(word.get(..from).unwrap_or(""), out);
        out.push(' ');
        out.push_str(word.get(from..to).unwrap_or(""));
        word = word.get(to..).unwrap_or("");
    }
    parts_of(word, out);
}

/// "patient-12345", "caseNumber" and "MRN12345" in their parts; a word without
/// a key in it stays whole.
fn parts_of(word: &str, out: &mut String) {
    let mut parts: Vec<&str> = Vec::new();
    let (mut from, mut last) = (0, ' ');
    for (i, c) in word.char_indices() {
        let part = word.get(from..i).unwrap_or("");
        let sign = matches!(c, '-' | '.');
        if sign || (last.is_lowercase() && c.is_uppercase()) || (c.is_ascii_digit() && is_key(part))
        {
            parts.push(part);
            from = i + usize::from(sign);
        }
        last = c;
    }
    parts.push(word.get(from..).unwrap_or(""));
    if in_list(TECH, word) || !parts.iter().any(|p| is_key(p)) {
        parts = alloc::vec![word];
    }
    for p in parts.into_iter().filter(|p| !p.is_empty()) {
        out.push(' ');
        out.push_str(p);
    }
}

/// Where a date stands within a word.
fn date_in(word: &str) -> Option<(usize, usize)> {
    let digit = |i: usize| word.as_bytes().get(i).is_some_and(u8::is_ascii_digit);
    let starts = (0..word.len()).filter(|&i| digit(i) && !(i > 0 && digit(i - 1)));
    for from in starts {
        for to in (from + 6..=word.len().min(from + 17)).rev() {
            let Some(x) = word.get(from..to).filter(|_| digit(to - 1) && !digit(to)) else {
                continue;
            };
            // "10.1.1.80" is an address.
            let longer = (from > 1 && digit(from - 2)) || digit(to + 1);
            if is_date(x) && !(longer && other_day(x) == Some(None)) {
                return Some((from, to));
            }
        }
    }
    None
}

/// The words of an [`opened`] line.
struct Line<'a> {
    w: Vec<&'a str>,
    low: Zeroizing<Vec<String>>,
    /// "=", ":" or "#" stands before the word.
    marked: Vec<bool>,
    /// May be a person's name.
    name: Vec<bool>,
}

impl<'a> Line<'a> {
    fn read(opened: &'a str) -> Self {
        let found = possible_names(opened);
        let mut l = Self {
            w: Vec::new(),
            low: Zeroizing::new(Vec::new()),
            marked: Vec::new(),
            name: Vec::new(),
        };
        let mut mark = false;
        for x in bare(opened) {
            if x == "=" {
                mark = true;
                continue;
            }
            l.name.push(found.contains(&x) && l.may_be_a_name(x));
            l.w.push(x);
            l.low.push(own_word(x));
            l.marked.push(core::mem::take(&mut mark));
        }
        l
    }

    /// Would word `x`, the next one, say something else than a name?
    fn may_be_a_name(&self, x: &str) -> bool {
        let low = own_word(x);
        !(is_key(x)
            || medicine(&low)
            || in_list(KEPT, &low)
            || in_list(NAME_OF, &low)
            || (self.w.len() < 2 && in_list(ORDER, &low)))
    }

    fn all(&self) -> core::ops::Range<usize> {
        0..self.w.len()
    }

    fn at(&self, i: usize) -> &str {
        self.low.get(i).map_or("", String::as_str)
    }

    fn before(&self, i: usize) -> &str {
        i.checked_sub(1).map_or("", |k| self.at(k))
    }

    fn any(&self, f: impl Fn(&str) -> bool) -> bool {
        self.low.iter().any(|x| f(x))
    }

    /// The word that says whose number word `i` is, and whether it is said to
    /// be a number: "patient 5", "patient with the id 5", "patient: 5".
    fn whose(&self, i: usize) -> Option<(usize, bool)> {
        let mut said = self.marked.get(i) == Some(&true);
        for k in (0..i).rev() {
            match self.at(k) {
                x if in_list(NUMBERED, x) => said = true,
                "is" | "was" | "the" => {}
                // "with the id 5", but not "a patient with 5 fields"
                "with" if said => {}
                x => return Some((k, said || x.starts_with("mrn"))),
            }
        }
        None
    }

    /// Does word `i` stand where the number of a person stands?
    fn of_a_person(&self, i: usize) -> bool {
        self.whose(i).is_some_and(|(k, said)| {
            let x = self.at(k);
            let record = x == "record" && self.before(k) == "medical";
            is_patient(x) || x == "person" || record || (said && in_list(FILED, x))
        })
    }

    /// Is word `i` the number of a person?
    fn person_number(&self, i: usize) -> bool {
        let said = |(k, said): (usize, bool)| said && !in_list(FILED, self.at(k));
        self.of_a_person(i)
            && has_digit(self.at(i))
            // "hospital number 10-12-56" is no date.
            && (self.whose(i).is_some_and(said) || is_date(self.at(i)) || self.is_number(i, true))
    }

    /// A number of which the line does not say that it is something else.
    /// `direct`: right after the word for a person, where less is believed.
    fn is_number(&self, i: usize, direct: bool) -> bool {
        let (x, before, next) = (self.at(i), self.before(i), self.at(i + 1));
        let two_back = i.checked_sub(2).map_or("", |k| self.at(k));
        let is = |x: &str, len: core::ops::RangeInclusive<usize>| {
            len.contains(&x.len()) && x.bytes().all(|b| b.is_ascii_digit())
        };
        let joins = |x: &str| matches!(x, "to" | "at" | "of" | "is");
        let unit = x.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-'));
        let unit = unit.split('-').next().unwrap_or("");
        let counts = in_list(UNITS, next)
            || in_list(UNITS, unit)
            || in_list(VALUE_OF, before)
            || (joins(before) && in_list(VALUE_OF, two_back));
        // "4 patients", "3 fields", "with 1000 points"; not "12 results", which
        // may be those of patient 12, nor "Jones".
        let most = if before == "with" { 4 } else { 2 };
        let many = (digits(x) <= 3 && matches!(next, "patients" | "persons"))
            || (is(x, 1..=most)
                && next.len() > 3
                && next.ends_with('s')
                && !ordinary(next)
                && !cares(next)
                && self
                    .w
                    .get(i + 1)
                    .is_some_and(|x| x.starts_with(char::is_lowercase)));
        // "1 to 5", "page 2 of 3"
        let pair = is(x, 1..=2)
            && ((joins(next) && is(self.at(i + 2), 1..=2))
                || (joins(before) && is(two_back, 1..=2)));
        let size = |(a, b): (&str, &str)| is(a, 3..=4) && is(b, 3..=4);
        let other = in_list(TECH, x)
            || medicine(x)
            || of_a_thing(&self.w, i)
            // "10:30"
            || x.contains(':')
            || x.split_once('x').is_some_and(size)
            || pair
            || (digits(x) <= 3 && counts)
            || (many && !direct);
        has_digit(x) && !other && !(is_date(x) && x.contains(['-', '/', '.']))
    }
}

/// `31.01.1980`, `1/31/80`, but not "1.2.3".
fn is_date(x: &str) -> bool {
    // Eight digits in a row may be any number.
    (iso_day(x).is_some() && (x.len() == 10 || day(x).is_some())) || other_day(x).is_some()
}

/// The year of a day in another form than [`iso_day`] reads, also "31Jan1980";
/// `None` in it: it has two digits.  Not "123-45-6789".
fn other_day(x: &str) -> Option<Option<u32>> {
    let month = x.trim_matches(|c: char| c.is_ascii_digit());
    let p: Vec<&str> = match x.split_once(month) {
        // "Jan311980"
        Some(("", c)) if month_name(month) && matches!(c.len(), 5 | 6) => {
            let (d, y) = c.split_at(c.len() - 4);
            alloc::vec![d, month, y]
        }
        Some((a, c)) if month_name(month) => alloc::vec![a, month, c],
        _ => x.split(['.', '/', '-']).collect(),
    };
    let [a, b, c] = p.as_slice() else {
        return None;
    };
    let n = |x: &str| x.parse::<u32>().ok();
    let year = |x: &str| {
        let y = n(x).filter(|_| x.len() == 4);
        y.filter(|y| (1900..2100).contains(y))
    };
    if let Some(y) = year(a).or_else(|| year(c)) {
        // "31-Jan-1980" too.
        let day = if year(a).is_some() { c } else { a };
        return (n(day).is_some() && (n(b).is_some() || month_name(b))).then_some(Some(y));
    }
    let (a, b) = (n(a)?, n(b).or_else(|| month_name(b).then_some(1))?);
    let fits = (1..=31).contains(&a) && (1..=31).contains(&b) && a.min(b) <= 12;
    (c.len() == 2 && n(c).is_some() && fits).then_some(None)
}

fn month_name(x: &str) -> bool {
    month_in(x) == Some(0)
}

/// A full date in a line: its first word, the word after it, and whether it is
/// more than about a year ago, or not known.
struct Day {
    at: usize,
    end: usize,
    old: bool,
}

/// The year of "31 Jan 1980", "Jan 31, 1980", "31. Januar 80", "1980 Jan 31"
/// and "31. 01. 1980"; two digits as they are.
fn spoken_day(a: &str, b: &str, c: &str) -> Option<u32> {
    let number = |x: &str, len: usize| {
        let x = x.trim_end_matches(char::is_alphabetic);
        (1..=len)
            .contains(&x.len())
            .then(|| x.parse::<u32>().ok())?
    };
    let one = |x: &str| number(x, 2).is_some();
    let year = |x: &str| number(x, 4).filter(|y| *y < 100 || (1900..2100).contains(y));
    if month_name(b) && one(a) || month_name(a) && one(b) {
        year(c)
    } else if month_name(b) && one(c) {
        year(a)
    } else {
        year(c).filter(|y| *y > 99 && one(a) && one(b))
    }
}

/// `today` as 20261224.  Without a clock, or with one that is years behind,
/// every date may be a birth date.
fn days(w: &[&str], today: Option<u32>) -> Vec<Day> {
    let old = |ymd: Option<u32>| match (ymd, today) {
        (Some(d), Some(t)) if t >= 2026_01_01 => d.saturating_add(10_000) <= t,
        _ => true,
    };
    let end_of = |y: u32| (y > 99).then(|| y * 10_000 + 1231);
    let mut out = Vec::new();
    for (i, x) in w.iter().enumerate() {
        let at = |k: usize| w.get(i + k).copied().unwrap_or("");
        // "31st of January 1980"
        let of = usize::from(at(1) == "of");
        let (len, ymd) = if let Some(d) = iso_day(x).filter(|_| is_date(x)) {
            (1, d.replace('-', "").parse().ok())
        } else if let Some(y) = other_day(x) {
            (1, y.and_then(end_of))
        } else if let Some(y) = spoken_day(x, at(1 + of), at(2 + of)) {
            (3 + of, end_of(y))
        } else {
            continue;
        };
        out.push(Day {
            at: i,
            end: i + len,
            old: old(ymd),
        });
    }
    out
}

/// May this line name a patient?  The one rule for what is private while the
/// agent has an approval, and for what the agent takes; more than a look-up
/// accepts, never less.  In four steps, and in doubt it is a patient
/// (2026-12-24; before, the rule was a list of wordings, and every review
/// found another one):
///
/// 1. The line is brought into one form ([`opened`]).
/// 2. A word for a person with a number: next to each other, or for "patient"
///    anywhere in the line.  An id with a name or a word of care.
/// 3. A full date with a possible name, a patient or a word of care, whatever
///    stands between; a date of the last year only next to the name, or where
///    a look-up would take it for a birth date ([`looked_up`]).
/// 4. But not a number or date that the line says is something else: the
///    lists above, from [`ORDER`] to [`UNITS`].
///
/// `today` as 20261224, `None` without a clock.  A name alone is none: "Where
/// is Tanaka?" cannot be told from an ordinary question.  Nor is a number of
/// which nothing is said: "potassium of 12345", "case 12345".
#[must_use]
pub fn names_patient(line: &str, today: Option<u32>) -> bool {
    let line = Zeroizing::new(spelled_out(line));
    let text = opened(&line);
    let l = Line::read(&text);
    let patient = l.any(is_patient);
    // The `d` of `d = {...}` is no vitamin.
    let care = l
        .all()
        .any(|i| cares(l.at(i)) && !(l.at(i).len() == 1 && l.marked.get(i + 1) == Some(&true)));
    let named = l.name.contains(&true)
        || l.all()
            .any(|i| l.marked[i] && in_list(NAME_OF, l.before(i)));
    let filed = l.any(|x| in_list(FILED, x));
    let capital = |k: usize| l.w[k].starts_with(char::is_uppercase);
    let name_written = l.all().any(|k| l.name[k] && capital(k));
    // "case 5 miller", "chart 12345 of miller"
    let by_a_name = |i: usize| {
        let after = i + 1 + usize::from(l.at(i + 1) == "of");
        name_written
            || l.name.get(after) == Some(&true)
            || l.whose(i).is_some_and(|(k, _)| l.name[k])
    };

    // What a look-up takes for an id.
    let typed: Vec<&str> = bare(&line).collect();
    let medical = typed.iter().any(|x| medicine(x));
    if ids(&line)
        .iter()
        .any(|d| medical || (d.written() && !of_a_thing(&typed, d.at)))
    {
        return true;
    }

    let days = days(&l.w, today);
    let number = |i: usize| {
        let id = matches!(l.before(i), "id" | "identifier") && (named || care);
        let of_a_file = l.whose(i).is_some_and(|(k, _)| in_list(FILED, l.at(k)));
        // "Labs for miller, chart 12345": right after such a word any name of
        // the line will do.
        (patient || id || (of_a_file && named) || (filed && by_a_name(i) && digits(l.at(i)) > 3))
            && !days.iter().any(|d| (d.at..d.end).contains(&i))
            && l.is_number(i, false)
    };
    if l.all().any(|i| l.person_number(i) || number(i)) {
        return true;
    }

    // "Long since 1980-01-31": an everyday word written like a name.
    let written =
        |k: usize| capital(k) && !in_list(KEPT, l.at(k)) && !(k < 2 && in_list(ORDER, l.at(k)));
    let next_to = |d: &Day| {
        let near = |k: usize| l.name[k] || is_patient(l.at(k));
        (d.at > 0 && near(d.at - 1))
            || (d.end < l.w.len() && near(d.end))
            || (d.old && (d.at.saturating_sub(2)..d.at).any(written))
    };
    // "Rust 1.95.0 released 2025-01-01"
    let release = |d: &Day| {
        let version = d.at.checked_sub(2).map_or("", |k| l.at(k));
        !(patient || care) && l.before(d.at) == "released" && version.contains('.')
    };
    let born = l.any(|x| BIRTH.contains(&x));
    looked_up(&line)
        || (born && (!days.is_empty() || birth_at(&l.w) != Ok(None)))
        || days
            .iter()
            .filter(|d| !release(d))
            .any(|d| next_to(d) || (d.old && (patient || care || named)))
}

/// Said first when a typed line that the rule took is refused: the rule may be
/// wrong, and the reason speaks of patients (2026-12-24).
pub const PERHAPS_NONE: &str = "This line looks like one about a patient, so it was not given to the chat. If it is not, say it without the number or date.";

/// Begins a question, also one with "send" in it.
const QUESTION: &str =
    "what when who which whose where why how did does do has have was were is are";
/// Turns an order around, or takes a part out of it.
const RESTRICTS: &str = "not never no none nothing cannot only just except without but unless \
    instead rather skip exclude excluding omit stop cancel if until later tomorrow latest last \
    newest first some";

fn restricts(x: &str) -> bool {
    let x = x.to_lowercase();
    in_list(RESTRICTS, &x) || x.ends_with("n't") || matches!(&*x, "dont" | "doesnt" | "wont")
}

fn speaks_of_sending(w: &[&str]) -> bool {
    let asks = w.first().is_some_and(|x| in_list(QUESTION, x))
        // "do not send" begins like "do you have".
        && !w.get(1).is_some_and(|x| restricts(x));
    !asks && w.iter().any(|x| in_list(SEND, x))
}

/// `servers` and `devices`: the names `medical send` knows; `today` as in
/// [`names_patient`].
#[must_use]
pub fn wanted(line: &str, servers: &[&str], devices: &[&str], today: Option<u32>) -> Wanted {
    let line = Zeroizing::new(spelled_out(line));
    if let Some(parts) = sends(&line, servers, devices, today) {
        Wanted::Send(parts)
    } else if !names_patient(&line, today) {
        Wanted::No
    } else if speaks_of_sending(&bare(&line).collect::<Vec<_>>()) {
        Wanted::Unclear
    } else {
        Wanted::Ask
    }
}

/// The first of `names` that stands in the question as a word.
#[must_use]
pub fn named_in(line: &str, names: &[&str]) -> Option<String> {
    bare(line).find_map(|w| known(w, names))
}

/// Every birth date a line holds, in the order they stand.  `Err`: one in a
/// form that is not read.
fn births(w: &[&str]) -> Result<Vec<String>, ()> {
    let mut out: Vec<String> = Vec::new();
    let mut from = 0;
    while let Some((_, at, d)) = birth_at(w.get(from..).unwrap_or(&[]))? {
        if !out.contains(&d) {
            out.push(d);
        }
        from += at + 1;
    }
    Ok(out)
}

/// The names that belong to a patient of the line: written like one, or next
/// to the id or the birth date.
fn persons(line: &str) -> Vec<String> {
    let text = opened(line);
    let l = Line::read(&text);
    let all = possible_names(&text);
    let is = |i: usize| l.w.get(i).is_some_and(|x| all.contains(x));
    let mut near = Vec::new();
    for i in l.all().filter(|&i| l.person_number(i)) {
        near.extend((i + 1..l.w.len()).take_while(|&k| is(k)));
    }
    if let Ok(Some((from, _, _))) = birth_at(&l.w) {
        near.extend((0..from).rev().take_while(|&k| is(k)));
    }
    let written = |i: usize| {
        l.w[i].starts_with(char::is_uppercase)
            || in_list("of for patient", l.before(i))
            || TITLES.contains(&l.before(i))
    };
    l.all()
        .filter(|&i| is(i) && (near.contains(&i) || written(i)))
        .map(|i| l.at(i).into())
        .collect()
}

/// May the step go on, with what the operator typed?  Every value of it
/// stands in the line, an id in the same form, and it leaves out no name and
/// no birth date of the patient, so that a plan can neither bring in another
/// patient nor drop what would tell two apart.  A step that sends needs a
/// line that says nothing against it, about one patient and one device
/// (2026-12-24).
#[must_use]
pub fn from_typed(step: &str, typed: &str, devices: &[&str]) -> bool {
    let (step, typed) = (
        Zeroizing::new(spelled_out(step)),
        Zeroizing::new(spelled_out(typed)),
    );
    let (s, t): (Vec<&str>, Vec<&str>) = (bare(&step).collect(), bare(&typed).collect());
    let own = |x: &str| {
        let x = x.strip_suffix("'s").unwrap_or(x);
        iso_day(x).unwrap_or_else(|| x.to_lowercase())
    };
    let words = |l: &str| -> Zeroizing<Vec<String>> {
        Zeroizing::new(
            bare(l)
                .flat_map(|w| w.split('='))
                .filter(|w| !w.is_empty())
                .map(own)
                .collect(),
        )
    };
    let said = words(&typed);
    // "medical ask" is no part of the question.
    let question = step
        .trim_start_matches("medical ")
        .trim_start_matches("ask ");
    let names = possible_names(question);
    let known = |w: &str| {
        let key = w.split_once('=').map(|(k, _)| k);
        let values = w.split_once('=').map_or(w, |(_, v)| v);
        // The step's own words: a verb, a key, an everyday word that the turn
        // does not take for a name.
        let own_word = |x: &str| {
            in_list("medical ask send prepare", x) || (ordinary(x) && !names.contains(&x))
        };
        key.is_none_or(|k| {
            in_list(
                "patient id _id identifier mrn number family birth born device server",
                k,
            )
        }) && words(values)
            .iter()
            .all(|x| said.contains(x) || (key.is_none() && own_word(values)))
    };
    // The same id: `patient=77` is neither "mrn=77" nor "patient 77", which
    // may be an age.
    let said_ids = ids(&typed);
    // Typed as a person's: "restart job id=77" says nothing about a patient
    // 77 (2026-12-24).
    let of_a_person = |at: usize| {
        let before = at
            .checked_sub(1)
            .map_or_else(String::new, |k| own_word(t[k]));
        let upto = opened(&Zeroizing::new(t[..=at].join(" ")));
        let l = Line::read(&upto);
        l.of_a_person(l.w.len().saturating_sub(1))
            || (!of_a_thing(&t, at) && (in_list("of for about with", &before) || cares(&before)))
    };
    let ids_fit = ids(&step)
        .iter()
        .all(|i| said_ids.iter().any(|t| t.same(i) && of_a_person(t.at)));
    let births_fit = matches!((births(&s), births(&t)), (Ok(a), Ok(b)) if a == b);
    let in_step = words(&step);
    let names_kept = Zeroizing::new(persons(&typed))
        .iter()
        .all(|n| in_step.contains(n));
    s.iter().all(|w| known(w))
        && ids_fit
        && births_fit
        && names_kept
        && (!is_send(&step) || one_order(&t, &said_ids, devices))
}

/// Nothing in the typed line speaks against sending all readings of the one
/// device it names, for the one patient it names.
fn one_order(typed: &[&str], said: &[super::med_agent::Id<'_>], devices: &[&str]) -> bool {
    let same = said.windows(2).all(|p| p[0].value == p[1].value);
    let named = devices.iter().filter(|d| {
        typed
            .iter()
            .flat_map(|x| x.split('='))
            .any(|x| x.eq_ignore_ascii_case(d))
    });
    same && births(typed).is_ok_and(|b| b.len() < 2)
        && named.count() < 2
        && !typed.iter().any(|x| restricts(x))
}

/// Is this plan step one of the two?  Its words and what comes back may be
/// patient data.
#[must_use]
pub fn is_step(cmd: &str) -> bool {
    step_of(cmd).is_some()
}

fn is_send(cmd: &str) -> bool {
    step_of(cmd) == Some(SEND_STEP)
}

const ASK_STEP: &str = "medical ask";
const SEND_STEP: &str = "medical send prepare";

/// The command a line runs, without the commands that only run the rest of it
/// (`console_predicates::runs_the_rest`, the dispatcher's own list), once or
/// nested; `nexusos-agent medical ...` is passed on as `medical ...`.
fn runs(cmd: &str) -> &str {
    let mut cmd = cmd.trim();
    while let Some((name, rest)) = cmd.split_once(' ') {
        let rest = rest.trim();
        let (sub, inner) = rest.split_once(' ').unwrap_or((rest, ""));
        if crate::kernel::console_predicates::runs_the_rest(name.as_bytes(), sub.as_bytes()) {
            cmd = inner.trim();
        } else if name == "nexusos-agent" && sub == "medical" {
            cmd = rest;
        } else {
            break;
        }
    }
    cmd
}

/// Which of the two runs.  Only by the verb: `rm /x medical ask` shown as
/// "medical ask" would let an operator say `yes` to something else than they
/// read (security scan, 2026-12-24).
fn step_of(cmd: &str) -> Option<&'static str> {
    let begins = |with: &str| {
        let mut w = runs(cmd).split_whitespace();
        with.split(' ')
            .all(|x| w.next().is_some_and(|y| y.eq_ignore_ascii_case(x)))
    };
    [ASK_STEP, SEND_STEP].into_iter().find(|step| begins(step))
}

/// How such a step is shown and kept.
#[must_use]
pub fn step_shown(cmd: &str) -> &str {
    step_of(cmd).unwrap_or(cmd)
}

/// A step that may say something about a patient, for a record that outlives
/// its line: the verb that ran, never its arguments (2026-12-24).
#[must_use]
pub fn step_hidden(cmd: &str) -> String {
    if let Some(step) = step_of(cmd) {
        return step.into();
    }
    let verb = runs(cmd).split_whitespace().next().unwrap_or("");
    let plain = |c: char| c.is_ascii_lowercase() || matches!(c, '-' | '_');
    if !verb.is_empty() && verb.chars().all(plain) {
        alloc::format!("{verb} (arguments hidden)")
    } else {
        "(arguments hidden)".into()
    }
}

/// [`step_shown`] for the records of the agent loop, which compares commands
/// to tell what has passed.  `private`: the step names a patient, or the line
/// does that it belongs to.  `number` ([`Steps`]) tells two patients apart and
/// says nothing about them; the step's own id does not, a plan may give it
/// twice (2026-12-24).
#[must_use]
pub fn step_kept(cmd: &str, private: bool, number: u32) -> String {
    if private || is_step(cmd) {
        alloc::format!("{} [{number}]", step_hidden(cmd))
    } else {
        cmd.into()
    }
}

/// The steps about patients seen last, as digests: the same command has the
/// same number in every round of a plan, also when it was held for a `yes`.
pub struct Steps {
    seen: Vec<([u8; 32], u32)>,
    next: u32,
}

impl Steps {
    const KEPT: usize = 32;

    #[must_use]
    pub const fn new() -> Self {
        Self {
            seen: Vec::new(),
            next: 1,
        }
    }

    pub fn number(&mut self, digest: [u8; 32]) -> u32 {
        if let Some((_, n)) = self.seen.iter().find(|(d, _)| *d == digest) {
            return *n;
        }
        if self.seen.len() == Self::KEPT {
            self.seen.remove(0);
        }
        let n = self.next;
        self.next = n.wrapping_add(1);
        self.seen.push((digest, n));
        n
    }
}

/// The one thing a model hears about such a step.
#[must_use]
pub fn told_to_model(ok: bool) -> &'static str {
    if ok {
        "answered"
    } else {
        "not answered"
    }
}

// ── Why no person is needed ─────────────────────────────────────────────────

/// Why the agent's send needs a person, although an Admin switched the
/// person off.  The panel names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doubt {
    /// The operator typed a request, and a plan made this out of it.
    PlanStep,
    /// A part was missing in the operator's line and came with an answer.
    AskedLater,
    /// Not exactly one device has the label.
    DeviceUnclear,
    /// A value has only the time of receipt.
    NoOwnTime,
    /// The device holds readings that do not go along.
    LeftOut,
}

impl Doubt {
    /// For the panel's first lines, which hold no patient data.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PlanStep => "a step of a plan asks for it, not a typed order",
            Self::AskedLater => "not everything was typed in one line",
            Self::DeviceUnclear => "it is not clear which device is meant",
            Self::NoOwnTime => "a value has no time of its own, only the time of receipt",
            Self::LeftOut => "the device has readings that are left out",
        }
    }

    /// Audit resource: the reason and nothing else.
    #[must_use]
    pub fn row(self) -> &'static str {
        match self {
            Self::PlanStep => "send/agent-plan-step",
            Self::AskedLater => "send/agent-asked-later",
            Self::DeviceUnclear => "send/agent-device-unclear",
            Self::NoOwnTime => "send/agent-no-own-time",
            Self::LeftOut => "send/agent-left-out",
        }
    }
}

/// Audit resource when nothing speaks against sending without a person.
pub const JUSTIFIED: &str = "send/agent-justified";

/// How an order to send came to the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Came {
    /// Id, name, birth date, device and server stood in one typed line.
    OneLine,
    /// A part of it was the answer to a question.
    Asked,
    /// As a step of a plan: a person confirms it always (2026-12-24).
    PlanStep,
}

/// What the device knows of a set whose patient fitted the hospital's record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    pub came: Came,
    pub devices_with_label: usize,
    /// Values without the measuring device's own time.
    pub unstamped: usize,
    /// Values that do not go along and need no person: [`Stayed`].
    pub stayed: Stayed,
    /// Values of the device that do not go along for any other reason.
    pub left_out: usize,
}

/// Values that do not go along and that nobody has to look at (owner,
/// 2026-12-24): the EHR has them, or their time is over.  They are counted
/// and told, so that a person sees what the set does not hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stayed {
    /// Surely in the EHR.  One that only may be there is `left_out`.
    pub sent: usize,
    /// Past the 15 minutes within which a value can be sent.
    pub old: usize,
}

impl Stayed {
    /// `already sent: 2, older than 15 minutes: 0`; `None` when there is none.
    #[must_use]
    pub fn told(self) -> Option<String> {
        (self != Self::default()).then(|| {
            alloc::format!(
                "already sent: {}, older than 15 minutes: {}",
                self.sent,
                self.old
            )
        })
    }

    /// Audit resources with their counts; none for a count of 0.
    pub fn rows(self) -> impl Iterator<Item = (&'static str, usize)> {
        [
            ("send/agent-stayed-sent", self.sent),
            ("send/agent-stayed-old", self.old),
        ]
        .into_iter()
        .filter(|(_, n)| *n > 0)
    }
}

/// The lines for a device of which nothing can be sent.  `other`: values left
/// out for a reason a person has to look at.
#[must_use]
pub fn nothing_to_send(stayed: Stayed, other: usize) -> Vec<String> {
    let mut out = alloc::vec![String::from(
        "agent: the device has no reading that can be sent (medical send list)"
    )];
    if let Some(n) = stayed.told() {
        out.push(alloc::format!("  Nothing was sent; {n}"));
    }
    if other > 0 {
        out.push(alloc::format!(
            "  Nothing was sent; values that need a clinician or have no approved code: {other}"
        ));
    }
    out
}

/// `Ok` = the lines that say why no `yes` is needed.  Every fact has to hold.
/// The patient check and the approval have passed before there are facts.
pub fn justify(f: &Facts) -> Result<Vec<String>, Doubt> {
    match f.came {
        Came::OneLine => {}
        Came::Asked => return Err(Doubt::AskedLater),
        Came::PlanStep => return Err(Doubt::PlanStep),
    }
    if f.devices_with_label != 1 {
        return Err(Doubt::DeviceUnclear);
    }
    if f.unstamped != 0 {
        return Err(Doubt::NoOwnTime);
    }
    if f.left_out != 0 {
        return Err(Doubt::LeftOut);
    }
    let mut why = [
        "an Admin approved that the agent sends to this server without a person",
        "id, name and birth date were typed in one line and are those of the hospital's record",
        "exactly one device has this label",
        "every value has the device's own time",
    ]
    .map(String::from)
    .to_vec();
    why.push(match f.stayed.told() {
        Some(n) => alloc::format!("values not sent: {n}; no other one is left out"),
        None => "no reading is left out".into(),
    });
    Ok(why)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Facts = Facts {
        came: Came::OneLine,
        devices_with_label: 1,
        unstamped: 0,
        stayed: Stayed { sent: 0, old: 0 },
        left_out: 0,
    };

    /// What is in the EHR or too old needs no person, but is told.
    #[test]
    fn settled_values_are_counted_not_asked_about() {
        let last = |sent, old| {
            let f = Facts {
                stayed: Stayed { sent, old },
                ..ALL
            };
            justify(&f).unwrap().pop().unwrap()
        };
        assert_eq!(last(0, 0), "no reading is left out");
        for (sent, old) in [(2, 0), (0, 3), (2, 3)] {
            let n = alloc::format!("already sent: {sent}, older than 15 minutes: {old}");
            assert!(last(sent, old).contains(&n), "{}", last(sent, old));
        }
        // They do not make up for one that nobody can explain.
        let f = Facts {
            stayed: Stayed { sent: 2, old: 3 },
            left_out: 1,
            ..ALL
        };
        assert_eq!(justify(&f), Err(Doubt::LeftOut));
        let rows = |sent, old| Stayed { sent, old }.rows().collect::<Vec<_>>();
        assert_eq!(rows(0, 0), []);
        assert_eq!(rows(2, 0), [("send/agent-stayed-sent", 2)]);
        assert_eq!(
            rows(2, 3),
            [("send/agent-stayed-sent", 2), ("send/agent-stayed-old", 3)]
        );
    }

    #[test]
    fn nothing_to_send_tells_every_count() {
        let told = |sent, old, other| nothing_to_send(Stayed { sent, old }, other);
        assert_eq!(told(0, 0, 0).len(), 1);
        let all = told(1, 2, 3).join("\n");
        for part in ["already sent: 1, older than 15 minutes: 2", "code: 3"] {
            assert!(all.contains(part), "{all}");
        }
        assert!(!told(1, 0, 0).join("").contains("clinician"));
        assert!(!told(0, 0, 4).join("").contains("already sent"));
    }

    #[test]
    fn justify_needs_every_fact() {
        let why = justify(&ALL).unwrap().join("\n");
        for word in [
            "Admin approved",
            "hospital's record",
            "one device",
            "own time",
        ] {
            assert!(why.contains(word), "{word}");
        }
        for (f, doubt) in [
            (
                Facts {
                    came: Came::Asked,
                    ..ALL
                },
                Doubt::AskedLater,
            ),
            (
                Facts {
                    came: Came::PlanStep,
                    ..ALL
                },
                Doubt::PlanStep,
            ),
            (
                Facts {
                    devices_with_label: 0,
                    ..ALL
                },
                Doubt::DeviceUnclear,
            ),
            (
                Facts {
                    devices_with_label: 2,
                    ..ALL
                },
                Doubt::DeviceUnclear,
            ),
            (
                Facts {
                    unstamped: 1,
                    ..ALL
                },
                Doubt::NoOwnTime,
            ),
            (Facts { left_out: 1, ..ALL }, Doubt::LeftOut),
        ] {
            assert_eq!(justify(&f), Err(doubt));
            assert!(!doubt.as_str().is_empty() && doubt.row().starts_with("send/agent-"));
        }
    }

    fn send(line: &str) -> SendParts {
        match wanted(
            line,
            &["ehr-main", "ward"],
            &["Oximeter", "BP-Cart-2"],
            Some(TODAY),
        ) {
            Wanted::Send(p) => p,
            other => panic!("{line}: {other:?}"),
        }
    }

    const SPEC: &str =
        "Send the readings of patient 12345, Smith, born 1980-01-01, from the oximeter to ehr-main";

    fn all(p: &SendParts) -> [Option<&str>; 6] {
        [&p.id, &p.family, &p.birth, &p.device, &p.server, &p.other].map(|x| x.as_deref())
    }

    const FIVE: [Option<&str>; 6] = [
        Some("12345"),
        Some("Smith"),
        Some("1980-01-01"),
        Some("Oximeter"),
        Some("ehr-main"),
        None,
    ];

    #[test]
    fn a_line_with_an_id_or_a_birth_date_is_about_a_patient() {
        for q in [
            "results of patient 12345",
            "show patient 12345",
            "who is patient 12345?",
            "Status of patient 12345?",
            "Vitals of patient 12345",
            "help me find the potassium of Miller, born 1980-01-31",
            "write the last potassium of Miller, born 1980-01-31",
            "Medical history of Miller, born 1980-01-31",
            "Potassium of patient=a1",
            "Potassium of patient=a2, born 1980-01-31",
            "Does the CRP of Schmidt, born 1950-03-04, exceed the range?",
            "CRP of Schmidt, born 08.07.1991",
            "CRP of Schmidt, born 31 Jan 1980",
            "CRP of Schmidt 1950-03-04",
            "family=Miller birth=1980-01-31 potassium",
            "family=Miller birth=31.01.1980 potassium",
            "what does the hospital know about mrn=77?",
            "MRN: 77",
            "MRN:77",
            "mrn is 77",
            "patient number 77",
            "patient id 77, sodium",
            "record number 77",
            "medical record no. 77",
            "patient #77",
            "anything new with miller, born 1980-01-31?",
            "the patient born 1980-01-31",
        ] {
            assert!(names_patient(q, Some(TODAY)), "{q}");
            assert_eq!(
                wanted(q, &["ehr"], &["Oximeter"], Some(TODAY)),
                Wanted::Ask,
                "{q}"
            );
        }
        for q in [
            "do not send the readings of patient 12345, Smith, born 1980-01-01, to ehr",
            "Don't send anything of patient 12345",
            "check storage, then send only the pulse of patient=12345 from Oximeter to ehr",
        ] {
            assert_eq!(
                wanted(q, &["ehr"], &["Oximeter"], Some(TODAY)),
                Wanted::Unclear,
                "{q}"
            );
        }
        assert_eq!(
            wanted(
                "Did the lab send a result for patient=1?",
                &[],
                &[],
                Some(TODAY)
            ),
            Wanted::Ask
        );
    }

    /// The same rule judges the path of a file for the audit rows
    /// (`audit_path`).
    #[test]
    fn a_path_named_after_a_patient_is_about_one() {
        for p in [
            "/rec/Miller 1980-01-31/shot-1.png",
            "/rec/miller_1980-01-31/shot-1.png",
            "/rec/miller-1980-01-31.png",
            "/rec/Miller_19800131.png",
            "/rec/patient_12345/notes.txt",
            "/rec/patient12345/notes.txt",
            "/rec/patient-12345.wav",
            "/sandbox/viewer/patient=45/x.json",
            "/sandbox/viewer/patient/12345/x.json",
            "/sandbox/viewer/mrn77.json",
            "/sandbox/patient=p1",
            "cp a.py /sandbox/patient=p1/a.py",
            "/rec/mrn-12345.png",
            "/rec/patient_12345/ecg.txt",
            "rw /rec/miller_1980-01-31",
        ] {
            assert!(names_patient(p, Some(TODAY)), "{p}");
            assert!(names_patient(p, None), "{p}");
        }
        for p in [
            "/var/log/audit.log",
            "/etc/agentic/fs_acl.conf",
            "/rec/shot-1.png",
            "/rec/screen-3.nxsr",
            "/sandbox/door-alert/main.py",
            "/sandbox/viewer/patients.py",
            "/sandbox/patient-monitor/main.py",
            "cp a.py /sandbox/patient-monitor/a.py",
            "/rec/demo-2.png",
            "/opt/nxmodels/qwen2.5-1.5b-q4.bin",
            "/var/nxpackages/incoming/ops-desk.json",
        ] {
            assert!(!names_patient(p, Some(TODAY)), "{p}");
        }
    }

    #[test]
    fn an_ordinary_line_is_left_alone() {
        // The whole shipped corpus: nothing of it is about a patient's record.
        let mut n = 0;
        for l in include_str!("../../assets/plan_bench.conf").lines() {
            let l = l.split(" ;; ").next().unwrap_or("").trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            let text = l.splitn(5, ' ').nth(4).unwrap_or("");
            assert_eq!(
                wanted(text, &["ehr"], &["Oximeter"], Some(TODAY)),
                Wanted::No,
                "{text}"
            );
            assert!(!names_patient(text, Some(TODAY)), "{text}");
            n += 1;
        }
        assert!(n > 100, "{n}");
        for l in [
            "what is potassium",
            "What is potassium for?",
            "how do I send results to an EHR?",
            "how can I send the readings of a patient?",
            "what is a normal potassium for adults?",
            "What does HbA1c mean?",
            "Explain platelets",
            "what is the effect of insulin on glucose",
            "side effects of metformin on creatinine",
            "list the function of sshd",
            "What is the temperature of the CPU?",
            "the Orange Pi's temperature",
            "what is the heart rate of the patient right now",
            "send the log to the bucket",
            "send me the results",
            "send a message to the server",
            "delete job id=5",
            "show record 5",
            "the patient is 45 years old, what is a normal potassium?",
            // A name alone: said when an Admin approves the agent.
            "Where is Tanaka?",
            "Is Miller allergic to penicillin?",
            "potassium of miller",
            "What is Addison's disease and cortisol?",
            "When was Rust born?",
            "what is the birth date of Einstein",
            "Is Linux potassium safe?",
            "write a python script that plots glucose for Bob",
            "nginx errors since 2026-12-20",
            "dag run --brief morning",
            "write a script that shows a patient monitor",
            "medical remote status",
        ] {
            assert_eq!(
                wanted(l, &["ehr"], &["Oximeter"], Some(TODAY)),
                Wanted::No,
                "{l}"
            );
        }
    }

    #[test]
    fn a_send_has_the_five_parts_that_were_typed() {
        assert_eq!(all(&send(SPEC)), FIVE);
        for l in [
            "please send the Oximeter readings of patient=12345 named Smith, born 1980-01-01, to the hospital's server ehr-main",
            "Can you send all results of patient number 12345, Mr Smith, birth date 1980-01-01, from the device oximeter to ehr-main?",
        ] {
            assert_eq!(all(&send(l)), FIVE, "{l}");
        }
    }

    #[test]
    fn a_part_that_was_not_typed_is_none() {
        for (cut, i) in [
            (" 12345,", 0),
            (" Smith,", 1),
            (" born 1980-01-01,", 2),
            (" from the oximeter", 3),
            (" to ehr-main", 4),
        ] {
            let l = SPEC.replace(cut, "");
            assert_ne!(l, SPEC);
            let mut want = FIVE;
            want[i] = None;
            let got = send(&l);
            assert_eq!(all(&got), want, "{l}");
            let parts = [
                Part::Id,
                Part::Family,
                Part::Birth,
                Part::Device,
                Part::Server,
            ];
            assert_eq!(got.missing(), Some(parts[i]));
        }
        // More than one: no choice is made.
        let two = send("Send the readings of patient 12345, John Smith, born 1980-01-01, from the oximeter to ehr-main");
        assert_eq!((two.family.as_deref(), two.other.as_deref()), (None, None));
        // A label that only resembles one is none, and is said to the operator.
        let near = send(&SPEC.replace("oximeter", "oximeter-9"));
        assert_eq!(
            (&near.device, near.other.as_deref()),
            (&None, Some("oximeter-9"))
        );
    }

    #[test]
    fn a_word_that_may_change_the_order_is_not_passed_over() {
        for (l, word) in [
            (SPEC.replace("the readings", "only the readings"), "only"),
            (
                SPEC.replace("the readings", "the latest readings"),
                "latest",
            ),
            (SPEC.replace("the readings", "only the pulse"), "only"),
            (SPEC.replace("the readings", "no readings"), "no"),
            (alloc::format!("{SPEC} except the pulse"), "except"),
            (alloc::format!("{SPEC} tomorrow"), "tomorrow"),
            (alloc::format!("{SPEC} and to ward"), "ward"),
            (alloc::format!("{SPEC} and from BP-Cart-2"), "BP-Cart-2"),
            (SPEC.replace("Smith,", "Smith, patient 777,"), "777"),
            (SPEC.replace("born ", ""), "1980-01-01"),
            (SPEC.replace("1980-01-01", "01.01.1980"), "01.01.1980"),
            (SPEC.replace("1980-01-01", "1980-13-01"), "1980-13-01"),
        ] {
            assert_eq!(send(&l).other.as_deref(), Some(word), "{l}");
        }
    }

    #[test]
    fn prepare_takes_its_keys_and_no_others() {
        let p = |a: &str| prepared(a, &["ehr-main"], &["Oximeter"]);
        let full = "patient=12345 family=van Dyke birth=1980-01-01 device=oximeter server=ehr-main";
        let mut want = FIVE;
        want[1] = Some("van Dyke");
        assert_eq!(all(&p(full)), want);
        assert_eq!(p("patient=12345").missing(), Some(Part::Family));
        for bad in [
            "Smith patient=1",
            "patient=1 patient=2",
            "birth=1.1.1980",
            "device=other",
            "server=other",
            "only=pulse",
            "patient=",
        ] {
            assert!(p(bad).other.is_some(), "{bad}");
        }
    }

    #[test]
    fn an_answer_is_one_value_or_none() {
        let (servers, devices) = (["ehr-main"], ["Oximeter"]);
        let mut p = SendParts::default();
        for (part, bad, good) in [
            (Part::Id, "12 45", "12345"),
            (Part::Family, "123", "Smith"),
            (Part::Birth, "1.1.1980", "1980-01-01"),
            (Part::Device, "the oxi", "oximeter"),
            (Part::Server, "ehr", "EHR-main"),
        ] {
            assert_eq!(p.missing(), Some(part));
            assert!(!p.set(part, bad, &servers, &devices), "{bad}");
            assert_eq!(p.missing(), Some(part));
            assert!(p.set(part, good, &servers, &devices), "{good}");
        }
        assert_eq!(all(&p), FIVE);
    }

    const TODAY: u32 = 2026_12_24;

    /// Review, 2026-12-24 (second round): the plain ways to say it.
    const ABOUT_A_PATIENT: [&str; 105] = [
        // Closing change, same day: the name in lower case, further away.
        "chart 12345 for miller",
        "labs for miller, chart 12345",
        "miller's chart 12345",
        "the chart of miller is 12345",
        "chart 12345, potassium of miller",
        "case 4711234 is for miller",
        "record 12345 from miller",
        "insurance 12345 for anna miller",
        // Fifth round, same day.
        "labs of Miller, insurance number 123-45-6789",
        "hospital number 10-12-56",
        "NHS number 943 476 5919",
        "chart 12345 of miller",
        "case 5 miller",
        // A look-up takes the day for a birth date, so it is private.
        "Miller potassium 2026-12-20",
        "temperature report 2026-12-20 for Berlin",
        "Show Sensor pulse of 2026-12-20",
        "show errors 2026-12-20",
        // Fourth round, same day.
        "Miller since 1980-01-31",
        "Miller before 1980-01-31",
        "Miller until 1980-01-31",
        "Miller from 1980-01-31",
        "Miller to 1980-01-31",
        "_llm.chat(patient=\"12345\")",
        "{\"patient_id\":\"12345\"}",
        "{\"patient_id\": \"12345\"}",
        "patient_id = \"12345\"",
        "patientId: 12345",
        "d['patient']=12345",
        "'patient-12345'",
        "patient-12345 labs",
        "_llm.chat(f'patient 12345')",
        "show patient 12 Jones",
        "patient 12345 day 3",
        "labs of patient Miller 12345 days ago",
        "{\"patient\": 45, \"years\": 3}",
        "patient 45 M",
        "mrn 20261220",
        "Miller_1980-01-31.png",
        "Miller, 31. 01. 1980",
        "Miller 1980 Jan 31",
        "Miller, 31st of January 1980",
        "Miller 1980\u{2013}01\u{2013}31",
        "{\"name\":\"Miller\",\"birthDate\":\"1980-01-31T00:00:00Z\"}",
        "2026-12-20 Miller",
        "Long 1980-01-31",
        "GET /fhir/Patient/12345",
        "the chart of Miller, 12345",
        // Read like a name and a birth date, also by the look-up.
        "OrangePi firmware 2023-05-08",
        "export the recording Endo 2025-01-05",
        // Third round, same day.
        "medical record 12345",
        "inpatient 12345",
        "pat. 12345",
        "chart 12345 of Miller",
        "case number 12345 Miller",
        "insurance number 12345 Miller",
        "person 12345",
        "Miller *1980-01-31",
        "Miller *31.01.1980",
        "set the pulse limit to 120 for patient 12345",
        "show Miller since 1980-01-31",
        "labs since 1980-01-31 of Miller",
        "_llm.chat(\"patient 12345\")",
        "_llm.chat('patient=12345, potassium')",
        "ask(q=\"labs\", patient=\"12345\")",
        "{\"patient\":\"12345\"}",
        "potassium of id 12345",
        "patient with id 12345",
        "patient with the number 12345",
        "compare patients 12345 and 12346",
        "labs of patient Miller 12345",
        "id 12345 of the patient",
        "MRN12345 potassium",
        "results of pt 12345",
        "Miller 1980-01-31",
        "results of Miller 1980-01-31",
        "show Miller 1980-01-31",
        "Miller (1980-01-31)",
        "medical history of Miller, 1980-01-31",
        "id 12345 results",
        "Miller id 12345",
        "where is id 12345",
        "vitals of id 12345",
        "show id=12345",
        "patient Miller, 12345, potassium",
        "pt. 12345 sodium",
        "patients: 12345, 12346",
        "mrn-12345",
        "mrn A12345",
        "the pt's number: 12345",
        "patient in bed 4 with id 12345",
        "patient with the code A12345",
        "miller 1980/01/31 crp",
        "miller 31.01.1980",
        "miller 31.1.80",
        "miller 1/31/1980",
        "Miller 31 Jan 1980",
        "Miller Jan 31, 1980",
        "Miller 31-Jan-1980",
        "who is born 1980-01-31",
        "potassium 1980-01-31",
        "patient 1980-01-31",
        "Miller 2026-12-20",
        "Miller, born 2026-12-20",
        "baby Miller, birth date 2026-12-20",
        "write a script with patient=x",
    ];

    /// Not about one, although words of it look like it.
    const NOT_ABOUT_ONE: [&str; 52] = [
        // Fifth round, same day.
        "plot a line chart with 100 points",
        "make a chart with 1000 points in python",
        "make a bar chart with 10 values",
        "write a form for a patient with 5 fields",
        "Write a GUI for a patient with 2 sliders",
        "if persons > 3: beep()",
        "persons = 4",
        "errors of nginx since 2026-12-20",
        // Fourth round, same day.
        "get(id=7)",
        "d = {'id': 5}",
        "person 3 detected",
        "3 persons detected",
        "Rust 1.95.0 released 2025-01-01",
        "patient_monitor.py line 5",
        "show the patient monitor at 10:30",
        "time set 2026-12-24 10:00",
        "list files before 2025-01-01",
        "delete logs from 2025-01-01 to 2025-02-01",
        "the patient list, page 2 of 3",
        "detect persons with camera 1 at 30 fps",
        "x = 3*1024",
        "screen timeout 90",
        // Third round, same day.
        "set the pulse limit to 120 for the patient",
        "patient monitor at 1920x1080",
        "patient simulator with heart rate 90",
        "set the date to 2025-01-05",
        "Show errors since 2025-06-01",
        "case 12345",
        "print('hello', 12345)",
        "for i in range(10): print(i)",
        "backup from 2026-12-01 to server Alpha",
        "make a form with patient name and birth date",
        "patient monitor 2 layout",
        "patient room 12",
        "build a GUI for patient 1 to 5",
        "patient 2 beds free",
        "show a monitor for 4 patients",
        "a patient form with 3 fields",
        "write a python3 script for a patient list",
        "the patient is 45 years old, what is a normal potassium?",
        "patient aged 45, normal sodium?",
        "give the patient 5 ml?",
        "patient alarm after 10 seconds",
        "delete job id=5",
        "restart job id=1234",
        "restart the job with id 1234",
        "kill process id 77",
        "what is the spo2 of the patient",
        "set the patient screen to 1080p",
        "nginx errors since 2026-12-20",
        "update python to 3.12",
        "FHIR R4 patient resource",
    ];

    #[test]
    fn the_plain_ways_to_name_a_patient() {
        let wrong: Vec<&str> = (ABOUT_A_PATIENT.iter().filter(|l| !private(l)))
            .chain(NOT_ABOUT_ONE.iter().filter(|l| private(l)))
            .copied()
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Every way to join the parts, not the ones a review thought of
    /// (2026-12-24, fourth round).
    #[test]
    fn every_way_to_join_a_patient_and_a_value_is_private() {
        const PERSONS: &str = "patient|patients|Patient|PATIENT|patient's id|patient_id|patientId|\
            patientID|patient-id|mrn|MRN|pt|pt.|pat.|inpatient|in-patient|outpatient|person|\
            person_id|chart number|case number|caseNumber|insurance number|medical record|\
            medical record number|medicalRecordNumber|record no.|hospital number";
        const TO_A_VALUE: &str = "P V|P: V|P:V|P=V|P = V|P #V|P#V|P is V|P no. V|P number V|\
            P with id V|P id=V|P \"V\"|P 'V'|P (V)|P [V]|P=\"V\"|P = 'V'|\"P\": \"V\"|{\"P\":\"V\"}|\
            {\"P\":V}|{'P': 'V'}|d['P']=V|d[\"P\"] = \"V\"|P-V|P_V|P/V|<P>V</P>|P\\nV";
        const VALUES: &str = "12345|77|7|A12345|12-345|123.456|20261220|123-45-6789|\
            943-476-5919|10-12-56";
        const NAMES: &str = "Miller|miller|Anna Miller|O'Brien|Smith-Jones|M\u{fc}ller|Long";
        const TO_A_DAY: &str = "P V|P, V|P,V|P; V|P: V|P since V|P until V|P from V|P to V|\
            P before V|P after V|P on V|P born V|P, born on V|P (V)|P [V]|P *V|P*V|P * V|P - V|\
            P=V|P_V|P/V|\"P\", \"V\"|'P','V'|\"P\": \"V\"|name=\"P\", birth=\"V\"|\
            {\"name\":\"P\",\"birthDate\":\"V\"}|P was admitted some time after V|V P|V, P|V: P";
        const DAYS: &str = "1980-01-31|1980/01/31|1980.01.31|19800131|31.01.1980|31.1.80|\
            1/31/1980|31 Jan 1980|Jan 31, 1980|31-Jan-1980|31. Januar 1980|1980-01-31T00:00:00|\
            31Jan1980|31January1980|31Jan80|Jan311980";
        const FRAMES: &str = "X|please show the newest of X today|what about X?|ask(\"X\")|\
            r = _llm.chat(q='X', n=3)";
        let mut missed = Vec::new();
        let mut n = 0;
        for (who, joined, what) in [(PERSONS, TO_A_VALUE, VALUES), (NAMES, TO_A_DAY, DAYS)] {
            for (p, j) in who
                .split('|')
                .flat_map(|p| joined.split('|').map(move |j| (p, j)))
            {
                for (v, f) in what
                    .split('|')
                    .flat_map(|v| FRAMES.split('|').map(move |f| (v, f)))
                {
                    // "born", "Patient" and the like hold no `P`, `V` or `X`
                    // of a pattern; the names go in last.
                    let line = f.replace('X', &j.replace('V', "\u{1}").replace('P', "\u{2}"));
                    let line = line.replace('\u{1}', v).replace('\u{2}', p);
                    n += 1;
                    if !private(&line) {
                        missed.push(line);
                    }
                }
            }
        }
        // "chart 12345 belongs to miller"
        for f in "chart|case|record|insurance".split('|') {
            for v in VALUES.split('|') {
                for j in "for|from|of|belongs to|is for|is from|, labs of".split('|') {
                    for p in NAMES.split('|') {
                        n += 1;
                        let line = alloc::format!("{f} {v} {j} {p}");
                        // Known gap: "chart 7 belongs to miller" reads like
                        // a count of things ("7 fields").
                        let gap = j == "belongs to" && v.len() < 3;
                        if !gap && !private(&line) {
                            missed.push(line);
                        }
                    }
                }
            }
        }
        // A recent day next to the name may be a baby's.
        for j in "P V|P, V|P (V)|P *V|P: V|P born V|V P|\"P\", \"V\"".split('|') {
            let line = j.replace('V', "2026-12-20").replace('P', "Miller");
            if !private(&line) {
                missed.push(line);
            }
        }
        assert!(n > 20_000, "{n}");
        assert!(missed.is_empty(), "{} of {n}: {missed:#?}", missed.len());
    }

    /// The blank line that runs a block names nobody (2026-12-24, third
    /// round): the console judges the whole of it, as put together here.
    #[test]
    fn a_block_of_python_is_judged_as_a_whole() {
        use crate::kernel_repl_block::{candidate, needs_more_input};
        for (lines, about) in [
            (
                &[
                    "if True:",
                    "    _llm.chat(\"labs of patient 12345\")",
                    "    ",
                ][..],
                true,
            ),
            (
                &["if True:", "    _llm.chat(\"labs of patient 12345\")", ""],
                true,
            ),
            (&["_llm.chat(", "\"patient\", ", "\"12345\")"], true),
            (&["for i in range(3):", "    print(i)", ""], false),
        ] {
            let (mut block, mut ran) = (Vec::new(), None);
            for l in lines {
                assert_eq!(ran, None, "{lines:?}");
                let mut out = [0; 256];
                let n = candidate(&block, l.as_bytes(), &mut out);
                block = out[..n].to_vec();
                let text = core::str::from_utf8(&block).unwrap();
                if !needs_more_input(text) {
                    ran = Some(private(text));
                }
            }
            assert!(!private(lines.last().unwrap()), "{lines:?}");
            assert_eq!(ran, Some(about), "{lines:?}");
        }
    }

    fn private(l: &str) -> bool {
        names_patient(l, Some(TODAY))
    }

    /// What the look-up takes is private: the bench of the agent sessions and
    /// the tables of these tests.
    #[test]
    fn whatever_is_looked_up_is_private() {
        let sets = [
            include_str!("../../tools/med_agent_bench.json"),
            include_str!("../../tools/med_agent_bench_more.json"),
            include_str!("../../tools/med_agent_bench_held.json"),
        ];
        let questions: Vec<String> = sets
            .iter()
            .flat_map(|s| s.split("\"q\": \"").skip(1))
            .map(|q| q.split('"').next().unwrap_or("").into())
            .collect();
        assert!(questions.len() > 80, "{}", questions.len());
        let server = alloc::format!("fhir ehr https://h/f client=c ca={}", "ab".repeat(32));
        let server = &crate::med_remote::parse_server(&server.split(' ').collect::<Vec<_>>());
        let server = server.as_ref().expect("a server");
        let mut looked_up = 0;
        let lines = questions
            .iter()
            .map(String::as_str)
            .chain(ABOUT_A_PATIENT)
            .chain(NOT_ABOUT_ONE)
            .chain([SPEC]);
        for l in lines {
            let taken = crate::med_agent::refusal_alone(l, server).is_none();
            looked_up += usize::from(taken);
            let spelled = spelled_out(l);
            let named = !ids(&spelled).is_empty() && bare(&spelled).any(medicine);
            if taken || named {
                assert!(names_patient(l, None), "{l}");
                assert!(names_patient(l, Some(TODAY)), "{l}");
            }
        }
        assert!(looked_up > 10, "{looked_up}");
    }

    #[test]
    fn an_id_that_was_typed_of_a_thing_is_no_patients() {
        for (typed, fits) in [
            ("restart job id=1234, then the potassium", false),
            ("restart the job with id=1234, then the potassium", false),
            ("restart it, id=1234, then the potassium", false),
            ("the potassium of id=1234", true),
            ("the potassium of the patient id=1234", true),
        ] {
            let step = "medical ask potassium of id=1234";
            assert_eq!(from_typed(step, typed, &DEVICES), fits, "{typed}");
        }
    }

    const DEVICES: [&str; 2] = ["Oximeter", "BP-Cart-2"];

    #[test]
    fn a_step_names_nobody_the_operator_did_not_type() {
        let step = "medical send prepare patient=12345 family=Smith birth=1980-01-01 device=Oximeter server=ehr-main";
        let typed = SPEC.replace("patient 12345", "patient=12345");
        assert!(from_typed(step, &typed, &DEVICES));
        for (from, to) in [
            ("12345", "12346"),
            ("Smith", "Smithe"),
            ("1980-01-01", "1980-01-02"),
            ("Oximeter", "BP-Cart-2"),
            ("ehr-main", "ward"),
            ("device=", "only="),
        ] {
            assert!(
                !from_typed(&step.replace(from, to), &typed, &DEVICES),
                "{to}"
            );
        }
        let typed =
            "check the firewall, then the last potassium of Miller, born 1980-01-31, in bed 45";
        let ask = |q: &str| from_typed(&alloc::format!("medical ask {q}"), typed, &DEVICES);
        assert!(ask(
            "What is the last potassium of Miller, born 1980-01-31?"
        ));
        for q in [
            "What is the last potassium of Lee, born 1980-01-31?",
            "What is the last potassium of White, born 1980-01-31?",
            "What is the last potassium of Miller, born 1980-01-30?",
            // It was typed, but as a bed.
            "What is the last potassium of patient=45?",
            "What is the last sodium of Miller, born 1980-01-31?",
            // What was typed with the patient has to stay.
            "What is the last potassium of Miller?",
            "What is the last potassium born 1980-01-31?",
        ] {
            assert!(!ask(q), "{q}");
        }
        assert!(!from_typed(
            "medical ask potassium of patient=1",
            "",
            &DEVICES
        ));
    }

    #[test]
    fn a_number_of_another_kind_is_no_patient_id() {
        let step = "medical ask potassium of patient=77";
        let fits = |typed: &str| from_typed(step, typed, &DEVICES);
        assert!(from_typed(
            "medical ask Newest result of patient=77?",
            "dag run --brief patient=77",
            &DEVICES
        ));
        assert!(fits("agent command medical ask potassium of patient=77"));
        for typed in [
            "potassium of mrn=77",
            "potassium of patient 77",
            "potassium of patient number 77",
            "potassium of record number 77",
            "potassium of the patient, 77 years old",
            "potassium of patient=77, Miller",
            "potassium of Mrs Miller, patient=77",
            "potassium of patient=77, born 1980-01-31",
            "potassium of patient=77, born 31 Jan 1980",
        ] {
            assert!(!fits(typed), "{typed}");
        }
        assert!(from_typed(
            "medical ask potassium of mrn=77",
            "potassium of mrn=77",
            &[]
        ));
    }

    #[test]
    fn a_step_sends_only_what_the_line_orders() {
        let step = "medical send prepare patient=12345 family=Smith birth=1980-01-01 device=Oximeter server=ehr-main";
        let who = "patient=12345, Smith, born 1980-01-01";
        let fits = |typed: &str| from_typed(step, typed, &DEVICES);
        assert!(fits(&alloc::format!(
            "check storage, then send the readings of {who}, from Oximeter to ehr-main"
        )));
        for typed in [
            alloc::format!("do not send the readings of {who}, from Oximeter to ehr-main"),
            alloc::format!("don\u{2019}t send the readings of {who}, from Oximeter to ehr-main"),
            alloc::format!("check storage, then send only the pulse of {who} from Oximeter to ehr-main"),
            alloc::format!("check storage, then send the readings of {who} from BP-Cart-2, not Oximeter, to ehr-main"),
            alloc::format!("send the readings of {who} from BP-Cart-2 and Oximeter to ehr-main"),
            alloc::format!("send the readings of {who} from Oximeter to ehr-main except the pulse"),
            alloc::format!("send the readings of {who} and patient=777 from Oximeter to ehr-main"),
            alloc::format!("send the readings of {who} and Smith, born 1990-02-02, from Oximeter to ehr-main"),
        ] {
            assert!(!fits(&typed), "{typed}");
        }
    }

    #[test]
    fn a_step_is_shown_without_its_values() {
        for (cmd, shown) in [
            ("medical ask potassium of patient=1", "medical ask"),
            ("Medical  ASK potassium, prepare it", "medical ask"),
            ("medical send prepare patient=1", "medical send prepare"),
            // Behind the wrappers the dispatcher unwraps, once or nested.
            ("agent command medical ask labs of patient=1", "medical ask"),
            ("nexusos-agent shell medical ask patient=1", "medical ask"),
            ("nexusos-agent medical ask patient=1", "medical ask"),
            (
                "agent command agent exec medical send prepare patient=1",
                "medical send prepare",
            ),
            // What runs is another verb, and the operator has to read it
            // (security scan, 2026-12-24).
            ("rm /x medical ask", "rm /x medical ask"),
            ("rm /x medical send prepare", "rm /x medical send prepare"),
            (
                "agent command rm /x medical ask",
                "agent command rm /x medical ask",
            ),
            ("agent status medical ask", "agent status medical ask"),
            (
                "/bin/agent command medical ask x",
                "/bin/agent command medical ask x",
            ),
            ("medical send status", "medical send status"),
            ("storage status", "storage status"),
        ] {
            assert_eq!(step_shown(cmd), shown);
            assert_eq!(
                is_step(cmd),
                shown.starts_with("medical ") && !shown.ends_with("status")
            );
        }
        // A private step keeps the verb that ran, and nothing after it.
        for (cmd, kept) in [
            (
                "cat /rec/patient_12345/ecg.txt",
                "cat (arguments hidden) [7]",
            ),
            (
                "agent command rm /rec/mrn-12345.png",
                "rm (arguments hidden) [7]",
            ),
            ("rm /x medical ask", "rm (arguments hidden) [7]"),
            ("patient=12345", "(arguments hidden) [7]"),
            ("medical ask patient=1", "medical ask [7]"),
        ] {
            assert_eq!(step_kept(cmd, true, 7), kept);
        }
        assert_eq!(
            step_kept("rm /x medical ask", false, 7),
            "rm /x medical ask"
        );
        // Two patients stay two, whatever the plan calls the steps, and the
        // same step keeps its number.
        let mut steps = Steps::new();
        let mut kept = |cmd: &str, d: u8| step_kept(cmd, false, steps.number([d; 32]));
        assert_eq!(
            kept("medical ask potassium of patient=1", 1),
            "medical ask [1]"
        );
        assert_eq!(
            kept("medical ask potassium of patient=2", 2),
            "medical ask [2]"
        );
        assert_eq!(
            kept("medical ask potassium of patient=1", 1),
            "medical ask [1]"
        );
        assert_eq!(kept("storage status", 9), "storage status");
        for d in 10..60 {
            kept("medical ask x", d);
        }
        assert_eq!(steps.seen.len(), Steps::KEPT);
        assert_eq!(
            [true, false].map(told_to_model),
            ["answered", "not answered"]
        );
    }
}
