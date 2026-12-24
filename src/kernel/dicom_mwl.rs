//! DICOM Modality Worklist (2026-12-13): the kept HL7 orders answered as
//! worklist items.  Pure leaf over `hl7_msg` / `hl7_store`: no clock, no
//! I/O, no lock.  The glue (`dicom_scp`) owns the association, the grants
//! and the audit row; tests are inline (mounted by
//! `tests/kernel_unit_tests.rs`).
//!
//! What it is: a C-FIND on the Modality Worklist Information Model
//! (`1.2.840.10008.5.1.4.31`) is answered from the orders the HL7 v2
//! listener keeps in RAM (at most 64, gone at restart).  One item per
//! ORDER, taken from its newest row; an order whose newest row cancels,
//! discontinues, holds or completes it is not listed.
//!
//! THIS IS A REMOTE READER OF KEPT PATIENT DATA.  The glue serves it only
//! to a client certificate with the DICOM query grant AND only while the
//! operator switch for remote reads (`medstream enable fhir`, off by
//! default) is on - owner decision 2026-12-13: the existing switch, not a
//! new one.
//!
//! Decisions worth knowing before changing this file:
//!
//! - The identifier is Implicit VR Little Endian (the only syntax the SCP
//!   negotiates for queries).  Every byte is untrusted: bounded walks,
//!   checked slicing, exact lengths, a depth cap on sequences.
//! - A matching value on an attribute this file cannot match is REFUSED
//!   (`Refusal::UnsupportedMatch`), not ignored: a modality that believes
//!   its filter applied would show another room's patients.  The same
//!   attribute with an empty value is a return key and comes back empty.
//! - An order that lacks a value never matches a filter on it.  An HL7
//!   order with no modality is therefore invisible to a query for `CT`;
//!   only senders that fill IPC-5 / OBR-24 (and IPC-9 for a station
//!   filter) feed a filtered worklist.
//! - Matching is on BYTES: case-sensitive, no character-set conversion of
//!   the query.  An answer with letters outside ASCII is UTF-8 and says so
//!   (Specific Character Set `ISO_IR 192`, 2026-12-23).
//! - Sequences other than the Scheduled Procedure Step Sequence are not
//!   matched; one that is asked for comes back empty.
//! - Study Instance UID: the sender's (IPC-3 / ZDS-1) when it is a valid
//!   UID, else `2.25.<n>` with `n` derived from the patient identifier and
//!   the order numbers - stable for the same order, a hash and therefore
//!   not a guaranteed-unique UID.
//! - `Refusal` and every error text carry no identifier bytes.
//!
//! Written from the DICOM standard's text (PS3.4 Annex K) as remembered
//! and host-tested against hand-built identifiers; NOT run against a
//! modality, dcmtk `findscu` or any conformance tool.

extern crate alloc;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use super::hl7_msg::Txt;
use super::hl7_store::{OrderKey, Store};

/// Modality Worklist Information Model - FIND.
pub const SOP_MODALITY_WORKLIST_FIND: &str = "1.2.840.10008.5.1.4.31";

/// Elements read from one identifier, nested ones included.
pub const MAX_QUERY_ELEMENTS: usize = 128;
/// Nesting of sequences inside the identifier.
pub const MAX_DEPTH: usize = 4;
/// Longest matching value of one key.
pub const MAX_KEY_VALUE: usize = 64;

const TAG_ITEM: u32 = 0xFFFE_E000;
const TAG_ITEM_END: u32 = 0xFFFE_E00D;
const TAG_SEQ_END: u32 = 0xFFFE_E0DD;
const UNDEFINED: u32 = 0xFFFF_FFFF;

const TAG_CHARSET: u32 = 0x0008_0005;
const TAG_SPS_SEQ: u32 = 0x0040_0100;

/// The attributes an item can answer with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Accession,
    PatientName,
    PatientId,
    BirthDate,
    Sex,
    StudyUid,
    ProcedureDescription,
    ProcedureId,
    // Inside the Scheduled Procedure Step Sequence:
    Modality,
    StationAe,
    StartDate,
    StartTime,
    StepDescription,
    StepId,
}

/// How a key is matched (PS3.4 C.2.2.2).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rule {
    /// Exact or `*` / `?` wildcard.
    Text,
    /// Exact only (UIDs, codes).
    Exact,
    /// `YYYYMMDD` or a range.
    Date,
    /// `HHMMSS` or a range, compared on the leading six digits.
    Time,
}

struct KeyDef {
    tag: u32,
    key: Key,
    rule: Rule,
    in_step: bool,
    /// Padding byte of the value representation (UI pads with NUL).
    pad: u8,
}

const fn kd(tag: u32, key: Key, rule: Rule, in_step: bool) -> KeyDef {
    KeyDef {
        tag,
        key,
        rule,
        in_step,
        pad: b' ',
    }
}

const KEYS: [KeyDef; 14] = [
    kd(0x0008_0050, Key::Accession, Rule::Text, false),
    kd(0x0010_0010, Key::PatientName, Rule::Text, false),
    kd(0x0010_0020, Key::PatientId, Rule::Text, false),
    kd(0x0010_0030, Key::BirthDate, Rule::Date, false),
    kd(0x0010_0040, Key::Sex, Rule::Exact, false),
    KeyDef {
        tag: 0x0020_000D,
        key: Key::StudyUid,
        rule: Rule::Exact,
        in_step: false,
        pad: 0,
    },
    kd(0x0032_1060, Key::ProcedureDescription, Rule::Text, false),
    kd(0x0040_1001, Key::ProcedureId, Rule::Text, false),
    kd(0x0008_0060, Key::Modality, Rule::Exact, true),
    kd(0x0040_0001, Key::StationAe, Rule::Text, true),
    kd(0x0040_0002, Key::StartDate, Rule::Date, true),
    kd(0x0040_0003, Key::StartTime, Rule::Time, true),
    kd(0x0040_0007, Key::StepDescription, Rule::Text, true),
    kd(0x0040_0009, Key::StepId, Rule::Text, true),
];

fn key_def(tag: u32, in_step: bool) -> Option<&'static KeyDef> {
    KEYS.iter().find(|k| k.tag == tag && k.in_step == in_step)
}

// ── One worklist item ───────────────────────────────────────────────────────

/// One order as a worklist item.  Empty string = the order does not say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Item {
    pub accession: String,
    /// `family^given`.
    pub patient_name: String,
    pub patient_id: String,
    pub birth_date: String,
    pub sex: String,
    pub study_uid: String,
    pub procedure_description: String,
    pub procedure_id: String,
    pub modality: String,
    pub station_ae: String,
    pub start_date: String,
    pub start_time: String,
    pub step_description: String,
    pub step_id: String,
}

impl Item {
    fn get(&self, k: Key) -> &str {
        match k {
            Key::Accession => &self.accession,
            Key::PatientName => &self.patient_name,
            Key::PatientId => &self.patient_id,
            Key::BirthDate => &self.birth_date,
            Key::Sex => &self.sex,
            Key::StudyUid => &self.study_uid,
            Key::ProcedureDescription => &self.procedure_description,
            Key::ProcedureId => &self.procedure_id,
            Key::Modality => &self.modality,
            Key::StationAe => &self.station_ae,
            Key::StartDate => &self.start_date,
            Key::StartTime => &self.start_time,
            Key::StepDescription => &self.step_description,
            Key::StepId => &self.step_id,
        }
    }
}

fn txt<const N: usize>(t: &Txt<N>) -> &str {
    t.as_str().unwrap_or("")
}

fn fnv64(seed: u64, parts: &[&str]) -> u64 {
    let mut h = seed;
    for p in parts {
        for b in p.bytes().chain(core::iter::once(0x1F)) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
    }
    h
}

fn uid_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && !s.starts_with('.')
        && !s.ends_with('.')
}

/// `YYYYMMDD` and `HHMMSS` out of an HL7 time stamp.
fn split_stamp(ts: &str) -> (String, String) {
    let digits: String = ts.chars().take_while(char::is_ascii_digit).collect();
    if digits.len() < 8 {
        return (String::new(), String::new());
    }
    let (date, rest) = digits.split_at(8);
    let time: String = rest.chars().take(6).collect();
    // HHMM is a valid TM; a lone hour digit is not.
    let time = if time.len() % 2 == 0 {
        time
    } else {
        String::new()
    };
    (String::from(date), time)
}

/// The order's state says it is still to be done.
fn listed(control: &str, status: &str) -> bool {
    !matches!(
        control,
        "CA" | "OC" | "CR" | "DC" | "OD" | "DR" | "HD" | "OH" | "HR"
    ) && !matches!(status, "CA" | "DC" | "HD" | "CM" | "ER")
}

/// The worklist the store holds now: one item per order (same patient and
/// same placer number, else filler number), from its newest row.  An order
/// with no patient identifier or no order number is not an item - a
/// modality could not tie the pictures back to it.  `hide_done` = the
/// operator switch `hide-done-exams`: leave out what a modality reported
/// completed ([`Store::exam_done`]).
#[must_use]
pub fn items(store: &Store, hide_done: bool) -> Vec<Item> {
    let open = entries(store)
        .into_iter()
        .filter(|e| e.open && !(hide_done && e.exam_done));
    open.map(|e| e.item).collect()
}

/// One kept order as the worklist has it, done and cancelled ones too.
pub struct Entry {
    pub key: OrderKey,
    pub item: Item,
    /// Still to be done, as the ordering system says.
    pub open: bool,
    /// Done, as the modality says.
    pub exam_done: bool,
}

/// Every kept order once, from its newest row.
#[must_use]
pub fn entries(store: &Store) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    for row in store.orders().rev() {
        let o = &row.order;
        let Some(pid) = row.patient.as_ref() else {
            continue;
        };
        let patient_id = txt(&pid.id);
        let number = if o.placer.is_empty() {
            txt(&o.filler)
        } else {
            txt(&o.placer)
        };
        if patient_id.is_empty() || number.is_empty() {
            continue;
        }
        let Some(key) = row.key() else {
            continue;
        };
        if out.iter().any(|e| e.key.same_order(&key)) {
            continue;
        }
        let mut it = Item {
            patient_id: String::from(patient_id),
            ..Item::default()
        };
        // Name, birth date and sex only when the census holds the patient
        // (an order row keeps the identifier alone).
        if let Some(bed) = store.census().iter().find(|b| b.patient.same_as(pid)) {
            let p = &bed.patient;
            it.patient_name = String::from(txt(&p.family));
            if !p.given.is_empty() {
                it.patient_name.push('^');
                it.patient_name.push_str(txt(&p.given));
            }
            it.birth_date = split_stamp(txt(&p.birth)).0;
            it.sex = match txt(&p.sex) {
                s @ ("M" | "F" | "O") => String::from(s),
                _ => String::new(),
            };
        }
        it.accession = String::from(if o.accession.is_empty() {
            txt(&o.filler)
        } else {
            txt(&o.accession)
        });
        it.procedure_id = String::from(if o.procedure_id.is_empty() {
            number
        } else {
            txt(&o.procedure_id)
        });
        it.procedure_description = String::from(txt(&o.service.text));
        it.step_description = it.procedure_description.clone();
        it.step_id = if o.step_id.is_empty() {
            it.procedure_id.clone()
        } else {
            String::from(txt(&o.step_id))
        };
        it.modality = String::from(txt(&o.modality));
        it.station_ae = String::from(txt(&o.station_ae));
        let when = if o.scheduled.is_empty() {
            txt(&o.requested)
        } else {
            txt(&o.scheduled)
        };
        (it.start_date, it.start_time) = split_stamp(when);
        it.study_uid = if uid_ok(txt(&o.study_uid)) {
            String::from(txt(&o.study_uid))
        } else {
            let parts = [patient_id, txt(&o.placer), txt(&o.filler)];
            let n = (u128::from(fnv64(0xCBF2_9CE4_8422_2325, &parts)) << 64)
                | u128::from(fnv64(0x8422_2325_CBF2_9CE4, &parts));
            let mut u = String::from("2.25.");
            let _ = write!(u, "{n}");
            u
        };
        out.push(Entry {
            key,
            item: it,
            open: listed(txt(&o.control), txt(&o.status)),
            exam_done: store.exam_done(row),
        });
    }
    out
}

// ── The query ───────────────────────────────────────────────────────────────

/// Why an identifier is refused.  Content-free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The identifier is not a well-formed Implicit VR data set.
    Malformed,
    /// More elements, deeper nesting or a longer value than the caps.
    TooLarge,
    /// A matching value on an attribute this SCP cannot match.
    UnsupportedMatch,
    /// A value that is not valid for its attribute (a date range, ...).
    BadValue,
    /// Allocation failed.
    OutOfMemory,
}

impl Refusal {
    /// DIMSE status (PS3.4 K.4.1.1.4, same codes as the Q/R find).
    #[must_use]
    pub fn status(self) -> u16 {
        match self {
            Self::OutOfMemory => 0xA700,
            Self::Malformed | Self::TooLarge | Self::BadValue => 0xA900,
            Self::UnsupportedMatch => 0xC002,
        }
    }

    /// Static label for the log and the Error Comment.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::Malformed => "identifier-malformed",
            Self::TooLarge => "identifier-too-large",
            Self::UnsupportedMatch => "matching-key-not-supported",
            Self::BadValue => "matching-value-invalid",
            Self::OutOfMemory => "out-of-resources",
        }
    }
}

/// One requested attribute, in the order it was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Want {
    /// An attribute an item can answer; `value` empty = return key only.
    Known(Key, Vec<u8>),
    /// Any other attribute, to be returned empty.
    Other(u32),
    /// Any other sequence, to be returned empty.
    OtherSeq(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    top: Vec<Want>,
    /// `Some` when the Scheduled Procedure Step Sequence was asked for.
    step: Option<Vec<Want>>,
}

struct Rd<'a> {
    b: &'a [u8],
    budget: usize,
}

impl<'a> Rd<'a> {
    /// Tag and length of the next element.
    fn head(&mut self) -> Result<(u32, u32), Refusal> {
        let (h, rest) = self.b.split_first_chunk::<8>().ok_or(Refusal::Malformed)?;
        self.b = rest;
        if self.budget == 0 {
            return Err(Refusal::TooLarge);
        }
        self.budget -= 1;
        let tag = (u32::from(u16::from_le_bytes([h[0], h[1]])) << 16)
            | u32::from(u16::from_le_bytes([h[2], h[3]]));
        Ok((tag, u32::from_le_bytes([h[4], h[5], h[6], h[7]])))
    }

    fn take(&mut self, n: u32) -> Result<&'a [u8], Refusal> {
        let n = usize::try_from(n).map_err(|_| Refusal::Malformed)?;
        if self.b.len() < n {
            return Err(Refusal::Malformed);
        }
        let (h, t) = self.b.split_at(n);
        self.b = t;
        Ok(h)
    }
}

fn trim(mut v: &[u8]) -> &[u8] {
    while let Some((&last, rest)) = v.split_last() {
        if last == 0 || last == b' ' {
            v = rest;
        } else {
            break;
        }
    }
    while let Some((&b' ', rest)) = v.split_first() {
        v = rest;
    }
    v
}

fn digits(v: &[u8], lens: &[usize]) -> bool {
    lens.contains(&v.len()) && v.iter().all(u8::is_ascii_digit)
}

/// `a`, `a-b`, `a-` or `-b`, each end checked by `ok`.
fn range_ok(v: &[u8], ok: impl Fn(&[u8]) -> bool) -> bool {
    match v.iter().position(|&b| b == b'-') {
        None => ok(v),
        Some(i) => {
            let (a, b) = (&v[..i], &v[i + 1..]);
            (!a.is_empty() || !b.is_empty()) && (a.is_empty() || ok(a)) && (b.is_empty() || ok(b))
        }
    }
}

fn known(def: &KeyDef, value: &[u8]) -> Result<Want, Refusal> {
    let v = trim(value);
    // `*` alone is universal matching, the same as an empty value.
    let v: &[u8] = if v == b"*" { &[] } else { v };
    if v.len() > MAX_KEY_VALUE {
        return Err(Refusal::TooLarge);
    }
    if v.contains(&b'\\') {
        // A list of values: not matched here.
        return Err(Refusal::UnsupportedMatch);
    }
    let valid = v.is_empty()
        || match def.rule {
            Rule::Text => true,
            Rule::Exact => !v.contains(&b'*') && !v.contains(&b'?'),
            Rule::Date => range_ok(v, |d| digits(d, &[8])),
            Rule::Time => range_ok(v, |t| {
                // Fractions are compared away; HH, HHMM or HHMMSS.
                let whole = t.split(|&b| b == b'.').next().unwrap_or(t);
                digits(whole, &[2, 4, 6])
            }),
        };
    if !valid {
        return Err(Refusal::BadValue);
    }
    let mut kept: Vec<u8> = Vec::new();
    kept.try_reserve_exact(v.len())
        .map_err(|_| Refusal::OutOfMemory)?;
    kept.extend_from_slice(v);
    Ok(Want::Known(def.key, kept))
}

/// Skip the content of a sequence element whose header was just read.
fn skip_sequence(r: &mut Rd<'_>, len: u32, depth: usize) -> Result<(), Refusal> {
    if depth >= MAX_DEPTH {
        return Err(Refusal::TooLarge);
    }
    if len != UNDEFINED {
        r.take(len)?;
        return Ok(());
    }
    loop {
        let (tag, ilen) = r.head()?;
        match tag {
            TAG_SEQ_END if ilen == 0 => return Ok(()),
            TAG_ITEM if ilen != UNDEFINED => {
                r.take(ilen)?;
            }
            TAG_ITEM => loop {
                let (t, l) = r.head()?;
                if t == TAG_ITEM_END && l == 0 {
                    break;
                }
                // Only a sequence may have an undefined length.
                skip_sequence(r, l, depth + 1)?;
            },
            _ => return Err(Refusal::Malformed),
        }
    }
}

fn push_want(v: &mut Vec<Want>, w: Want) -> Result<(), Refusal> {
    v.try_reserve(1).map_err(|_| Refusal::OutOfMemory)?;
    v.push(w);
    Ok(())
}

/// The elements of the one item of the Scheduled Procedure Step Sequence.
fn step_elements(r: &mut Rd<'_>, until_delim: bool, out: &mut Vec<Want>) -> Result<(), Refusal> {
    let mut last = 0u32;
    loop {
        if !until_delim && r.b.is_empty() {
            return Ok(());
        }
        let (tag, len) = r.head()?;
        if until_delim && tag == TAG_ITEM_END && len == 0 {
            return Ok(());
        }
        if tag <= last {
            return Err(Refusal::Malformed);
        }
        last = tag;
        if tag & 0xFFFF == 0 || (tag >> 16) & 1 == 1 {
            // Group length / private: neither matched nor returned.
            skip_sequence(r, len, 1)?;
            continue;
        }
        match key_def(tag, true) {
            Some(def) if len != UNDEFINED => {
                let v = r.take(len)?;
                push_want(out, known(def, v)?)?;
            }
            Some(_) => return Err(Refusal::Malformed),
            None if len == UNDEFINED => {
                skip_sequence(r, len, 1)?;
                push_want(out, Want::OtherSeq(tag))?;
            }
            None => {
                let v = r.take(len)?;
                // A nested sequence with a defined length looks like a
                // value here; both are returned empty.  A plain matching
                // value on an attribute we cannot match is refused.
                let is_item_list = v.len() >= 8 && v[..4] == [0xFE, 0xFF, 0x00, 0xE0];
                if !is_item_list && !trim(v).is_empty() {
                    return Err(Refusal::UnsupportedMatch);
                }
                push_want(
                    out,
                    if is_item_list {
                        Want::OtherSeq(tag)
                    } else {
                        Want::Other(tag)
                    },
                )?;
            }
        }
    }
}

/// Parse a worklist C-FIND identifier.
pub fn parse_query(identifier: &[u8]) -> Result<Query, Refusal> {
    let mut r = Rd {
        b: identifier,
        budget: MAX_QUERY_ELEMENTS,
    };
    let mut q = Query {
        top: Vec::new(),
        step: None,
    };
    let mut last = 0u32;
    while !r.b.is_empty() {
        let (tag, len) = r.head()?;
        if tag <= last || tag >= TAG_ITEM_END {
            return Err(Refusal::Malformed);
        }
        last = tag;
        if tag & 0xFFFF == 0 || (tag >> 16) & 1 == 1 {
            skip_sequence(&mut r, len, 0)?;
            continue;
        }
        if tag == TAG_CHARSET {
            // Matching is on bytes whatever it says.
            r.take(len)?;
            continue;
        }
        if tag == TAG_SPS_SEQ {
            let mut wants = Vec::new();
            if len == UNDEFINED {
                let mut items = 0;
                loop {
                    let (t, l) = r.head()?;
                    match t {
                        TAG_SEQ_END if l == 0 => break,
                        TAG_ITEM => {
                            items += 1;
                            if items > 1 {
                                return Err(Refusal::UnsupportedMatch);
                            }
                            if l == UNDEFINED {
                                step_elements(&mut r, true, &mut wants)?;
                            } else {
                                let mut inner = Rd {
                                    b: r.take(l)?,
                                    budget: r.budget,
                                };
                                step_elements(&mut inner, false, &mut wants)?;
                                r.budget = inner.budget;
                            }
                        }
                        _ => return Err(Refusal::Malformed),
                    }
                }
            } else {
                let mut seq = Rd {
                    b: r.take(len)?,
                    budget: r.budget,
                };
                let mut items = 0;
                while !seq.b.is_empty() {
                    let (t, l) = seq.head()?;
                    if t != TAG_ITEM {
                        return Err(Refusal::Malformed);
                    }
                    items += 1;
                    if items > 1 {
                        return Err(Refusal::UnsupportedMatch);
                    }
                    if l == UNDEFINED {
                        step_elements(&mut seq, true, &mut wants)?;
                    } else {
                        let mut inner = Rd {
                            b: seq.take(l)?,
                            budget: seq.budget,
                        };
                        step_elements(&mut inner, false, &mut wants)?;
                        seq.budget = inner.budget;
                    }
                }
                r.budget = seq.budget;
            }
            q.step = Some(wants);
            continue;
        }
        match key_def(tag, false) {
            Some(def) if len != UNDEFINED => {
                let v = r.take(len)?;
                push_want(&mut q.top, known(def, v)?)?;
            }
            Some(_) => return Err(Refusal::Malformed),
            None if len == UNDEFINED => {
                skip_sequence(&mut r, len, 0)?;
                push_want(&mut q.top, Want::OtherSeq(tag))?;
            }
            None => {
                let v = r.take(len)?;
                let is_item_list = v.len() >= 8 && v[..4] == [0xFE, 0xFF, 0x00, 0xE0];
                if !is_item_list && !trim(v).is_empty() {
                    return Err(Refusal::UnsupportedMatch);
                }
                push_want(
                    &mut q.top,
                    if is_item_list {
                        Want::OtherSeq(tag)
                    } else {
                        Want::Other(tag)
                    },
                )?;
            }
        }
    }
    Ok(q)
}

// ── Matching ────────────────────────────────────────────────────────────────

fn wild(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star, mut mark) = (None, 0usize);
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some(p);
                mark = t;
                p += 1;
            }
            Some(&c) if c == b'?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some(s) => {
                    p = s + 1;
                    mark += 1;
                    t = mark;
                }
                None => return false,
            },
        }
    }
    pattern[p.min(pattern.len())..].iter().all(|&c| c == b'*')
}

fn in_range(want: &[u8], have: &[u8], width: usize) -> bool {
    // Compare on `width` leading digits, the stored value padded with 0.
    let norm = |v: &[u8]| -> Vec<u8> {
        let mut d: Vec<u8> = v
            .iter()
            .copied()
            .take_while(u8::is_ascii_digit)
            .take(width)
            .collect();
        d.resize(width, b'0');
        d
    };
    let have = norm(have);
    match want.iter().position(|&b| b == b'-') {
        None => norm(want) == have,
        Some(i) => {
            let (a, b) = (&want[..i], &want[i + 1..]);
            (a.is_empty() || norm(a) <= have) && (b.is_empty() || have <= norm(b))
        }
    }
}

fn key_matches(key: Key, want: &[u8], item: &Item) -> bool {
    if want.is_empty() {
        return true;
    }
    let have = item.get(key).as_bytes();
    if have.is_empty() {
        return false;
    }
    let rule = KEYS
        .iter()
        .find(|k| k.key == key)
        .map_or(Rule::Exact, |k| k.rule);
    match rule {
        Rule::Text => wild(want, have),
        Rule::Exact => want == have,
        Rule::Date => in_range(want, have, 8),
        Rule::Time => in_range(want, have, 6),
    }
}

#[must_use]
pub fn matches(q: &Query, item: &Item) -> bool {
    q.top
        .iter()
        .chain(q.step.iter().flatten())
        .all(|w| match w {
            Want::Known(k, v) => key_matches(*k, v, item),
            _ => true,
        })
}

// ── The response ────────────────────────────────────────────────────────────

fn push_elem(out: &mut Vec<u8>, tag: u32, value: &[u8], pad: u8) {
    let odd = value.len() & 1;
    out.extend_from_slice(&((tag >> 16) as u16).to_le_bytes());
    out.extend_from_slice(&((tag & 0xFFFF) as u16).to_le_bytes());
    out.extend_from_slice(&((value.len() + odd) as u32).to_le_bytes());
    out.extend_from_slice(value);
    if odd != 0 {
        out.push(pad);
    }
}

fn encode_wants(wants: &[Want], in_step: bool, item: &Item, out: &mut Vec<u8>) {
    for w in wants {
        match w {
            Want::Known(k, _) => {
                if let Some(def) = KEYS.iter().find(|d| d.key == *k && d.in_step == in_step) {
                    push_elem(out, def.tag, item.get(*k).as_bytes(), def.pad);
                }
            }
            Want::Other(tag) | Want::OtherSeq(tag) => push_elem(out, *tag, &[], b' '),
        }
    }
}

/// The response identifier for one matching item: every attribute asked
/// for, in the query's (ascending) order, Implicit VR Little Endian with
/// defined lengths.  The store holds UTF-8: an item with a letter outside
/// ASCII says so in Specific Character Set (0008,0005), or the modality would
/// show another name (2026-12-23).
#[must_use]
pub fn encode(q: &Query, item: &Item) -> Vec<u8> {
    let mut out = Vec::new();
    let mut step_done = q.step.is_none();
    // Where (0008,0005) belongs among the ascending tags.
    let mut charset_at = 0;
    let mut emit_step = |out: &mut Vec<u8>| {
        let Some(step) = &q.step else { return };
        let mut inner = Vec::new();
        if step.is_empty() {
            // The sequence was asked for with no item: everything known.
            let all: Vec<Want> = KEYS
                .iter()
                .filter(|d| d.in_step)
                .map(|d| Want::Known(d.key, Vec::new()))
                .collect();
            encode_wants(&all, true, item, &mut inner);
        } else {
            encode_wants(step, true, item, &mut inner);
        }
        let mut seq = Vec::new();
        push_elem(&mut seq, TAG_ITEM, &inner, 0);
        push_elem(out, TAG_SPS_SEQ, &seq, 0);
    };
    for w in &q.top {
        let tag = match w {
            Want::Known(k, _) => KEYS
                .iter()
                .find(|d| d.key == *k && !d.in_step)
                .map_or(0, |d| d.tag),
            Want::Other(t) | Want::OtherSeq(t) => *t,
        };
        if !step_done && tag > TAG_SPS_SEQ {
            emit_step(&mut out);
            step_done = true;
        }
        encode_wants(core::slice::from_ref(w), false, item, &mut out);
        if tag < TAG_CHARSET {
            charset_at = out.len();
        }
    }
    if !step_done {
        emit_step(&mut out);
    }
    if KEYS.iter().any(|d| !item.get(d.key).is_ascii()) {
        let mut set = Vec::new();
        push_elem(&mut set, TAG_CHARSET, b"ISO_IR 192", b' ');
        out.splice(charset_at..charset_at, set);
    }
    out
}

/// Answer a query from the store: the response identifiers, newest order
/// first.
#[must_use]
pub fn answer(q: &Query, store: &Store, hide_done: bool) -> Vec<Vec<u8>> {
    items(store, hide_done)
        .iter()
        .filter(|i| matches(q, i))
        .map(|i| encode(q, i))
        .collect()
}

// ── Tests (host-target only; mounted by tests/kernel_unit_tests.rs) ─────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hl7_msg;

    fn feed(s: &mut Store, mtype: &str, control: &str, body: &str) {
        let m = format!("MSH|^~\\&|RIS|HOSP|NEXUS|RAD|20261213||{mtype}|{control}|P|2.5.1\r{body}");
        let typed = hl7_msg::parse(m.as_bytes())
            .expect("parse")
            .expect("processed type");
        s.apply(typed, 1);
    }

    /// 2026-12-23: a Latin-1 order goes out as UTF-8 and says so.
    #[test]
    fn a_name_outside_ascii_declares_its_character_set() {
        let mut s = Store::new();
        for (kind, rest) in [
            ("ADT^A01", "PV1|1|I|W^1^A\r"),
            ("ORM^O01", "ORC|NW|P1\rOBR|1|P1||CT^Head\r"),
        ] {
            let m = format!(
                "MSH|^~\\&|RIS|H|N|R|20261213||{kind}|M1|P|2.5.1||||||8859/1\r\
                 PID|1||M1^^^H^MR||M\u{fc}ller^Eva||19800229|F\r{rest}"
            );
            let m: Vec<u8> = m.chars().map(|c| c as u8).collect();
            s.apply(hl7_msg::parse(&m).unwrap().unwrap(), 1);
        }
        let all = items(&s, false);
        // PatientName (0010,0010), universal match.
        let q = parse_query(&[0x10, 0, 0x10, 0, 0, 0, 0, 0]).unwrap_or_else(|_| panic!("query"));
        let out = encode(&q, &all[0]);
        assert_eq!(&out[..18], b"\x08\0\x05\0\x0a\0\0\0ISO_IR 192");
        let name = "M\u{fc}ller^Eva".as_bytes();
        assert_eq!(&out[26..26 + name.len()], name);
        // Behind a lower tag, here (0008,0001).
        let low = [8, 0, 1, 0, 0, 0, 0, 0, 0x10, 0, 0x10, 0, 0, 0, 0, 0];
        let low = parse_query(&low).unwrap_or_else(|_| panic!("query"));
        let out = encode(&low, &all[0]);
        assert_eq!(&out[..12], b"\x08\0\x01\0\0\0\0\0\x08\0\x05\0");
        // ASCII only: nothing is added.
        let plain = items(&sample(), false);
        let out = encode(&q, &plain[0]);
        assert_eq!(&out[..4], b"\x10\0\x10\0");
    }

    fn sample() -> Store {
        let mut s = Store::new();
        feed(
            &mut s,
            "ADT^A01",
            "A1",
            "PID|1||M100^^^HOSP^MR||Doe^Jane||19800229|F\rPV1|1|I|RAD^1^A\r",
        );
        // An imaging order with the IPC segment.
        feed(
            &mut s,
            "OMI^O23",
            "O1",
            "PID|1||M100^^^HOSP^MR\rORC|NW|PL1|FL1\rTQ1|1||||||20261214093000\r\
             OBR|1|PL1|FL1|71020^Chest X-ray^C4\r\
             IPC|ACC1|RP1|1.2.840.99.1|SPS1|CR^Computed Radiography||||XRAY_ROOM1\r",
        );
        // An older-style order: OBR-18/19/20/24, ZDS, quantity/timing.
        feed(
            &mut s,
            "ORM^O01",
            "O2",
            "PID|1||M200^^^HOSP^MR\rORC|NW|PL2|||||^^^20261215\r\
             OBR|1|PL2||CTHEAD^CT head^L||||||||||||||ACC2|RP2|SPS2||||CT\r\
             ZDS|1.2.840.99.2^X^Application^DICOM\r",
        );
        // An order that is then cancelled, and one with no patient.
        feed(
            &mut s,
            "ORM^O01",
            "O3",
            "PID|1||M100^^^HOSP^MR\rORC|NW|PL3\r",
        );
        feed(
            &mut s,
            "ORM^O01",
            "O4",
            "PID|1||M100^^^HOSP^MR\rORC|CA|PL3\r",
        );
        feed(&mut s, "ORM^O01", "O5", "ORC|NW|PL9\r");
        s
    }

    fn el(tag: u32, v: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        push_elem(&mut o, tag, v, b' ');
        o
    }

    /// A query with the given top-level elements and one SPS item.
    fn query(
        top_before: &[(u32, &[u8])],
        step: &[(u32, &[u8])],
        top_after: &[(u32, &[u8])],
    ) -> Vec<u8> {
        let mut q = Vec::new();
        for (t, v) in top_before {
            q.extend(el(*t, v));
        }
        let mut inner = Vec::new();
        for (t, v) in step {
            inner.extend(el(*t, v));
        }
        let mut seq = Vec::new();
        push_elem(&mut seq, TAG_ITEM, &inner, 0);
        push_elem(&mut q, TAG_SPS_SEQ, &seq, 0);
        for (t, v) in top_after {
            q.extend(el(*t, v));
        }
        q
    }

    /// Read a flat Implicit VR data set back as (tag, value) pairs.
    fn read(mut b: &[u8]) -> Vec<(u32, Vec<u8>)> {
        let mut out = Vec::new();
        while !b.is_empty() {
            let tag = (u32::from(u16::from_le_bytes([b[0], b[1]])) << 16)
                | u32::from(u16::from_le_bytes([b[2], b[3]]));
            let len = u32::from_le_bytes([b[4], b[5], b[6], b[7]]) as usize;
            out.push((tag, b[8..8 + len].to_vec()));
            b = &b[8 + len..];
        }
        out
    }

    #[test]
    fn items_come_from_the_newest_row_of_each_open_order() {
        let it = items(&sample(), false);
        // PL2 (newest first), then PL1; PL3 was cancelled, PL9 has no patient.
        assert_eq!(it.len(), 2);
        let ct = &it[0];
        assert_eq!(
            (
                ct.patient_id.as_str(),
                ct.accession.as_str(),
                ct.modality.as_str()
            ),
            ("M200", "ACC2", "CT")
        );
        assert_eq!(
            (ct.procedure_id.as_str(), ct.step_id.as_str()),
            ("RP2", "SPS2")
        );
        assert_eq!(ct.study_uid, "1.2.840.99.2");
        assert_eq!(
            (ct.start_date.as_str(), ct.start_time.as_str()),
            ("20261215", "")
        );
        // Not in the census: no name.
        assert_eq!(ct.patient_name, "");
        let cr = &it[1];
        assert_eq!(cr.patient_name, "Doe^Jane");
        assert_eq!((cr.birth_date.as_str(), cr.sex.as_str()), ("19800229", "F"));
        assert_eq!(
            (
                cr.modality.as_str(),
                cr.station_ae.as_str(),
                cr.accession.as_str()
            ),
            ("CR", "XRAY_ROOM1", "ACC1")
        );
        assert_eq!(
            (cr.start_date.as_str(), cr.start_time.as_str()),
            ("20261214", "093000")
        );
        assert_eq!(cr.study_uid, "1.2.840.99.1");
        assert_eq!(cr.procedure_description, "Chest X-ray");
    }

    #[test]
    fn a_missing_study_uid_is_generated_and_stable() {
        let mut s = Store::new();
        feed(
            &mut s,
            "ORM^O01",
            "O1",
            "PID|1||M1\rORC|NW|PL1\rZDS|not a uid\r",
        );
        let a = items(&s, false);
        let b = items(&s, false);
        assert!(a[0].study_uid.starts_with("2.25."));
        assert!(uid_ok(&a[0].study_uid));
        assert_eq!(a[0].study_uid, b[0].study_uid);
    }

    #[test]
    fn a_typical_modality_query_filters_and_returns_what_was_asked() {
        let s = sample();
        let q = parse_query(&query(
            &[(0x0008_0050, b""), (0x0010_0010, b""), (0x0010_0020, b"")],
            &[
                (0x0008_0060, b"CR"),
                (0x0040_0001, b"XRAY_*"),
                (0x0040_0002, b"20261214-20261215"),
                (0x0040_0003, b""),
                (0x0040_0006, b""),
                (0x0040_0009, b""),
            ],
            &[(0x0040_1001, b""), (0x0040_1003, b"")],
        ))
        .unwrap();
        let rsp = answer(&q, &s, false);
        assert_eq!(rsp.len(), 1);
        let top = read(&rsp[0]);
        let tags: Vec<u32> = top.iter().map(|(t, _)| *t).collect();
        assert_eq!(
            tags,
            [
                0x0008_0050,
                0x0010_0010,
                0x0010_0020,
                0x0040_0100,
                0x0040_1001,
                0x0040_1003
            ]
        );
        assert!(tags.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(top[0].1, b"ACC1");
        assert_eq!(top[1].1, b"Doe^Jane");
        assert_eq!(top[2].1, b"M100");
        assert_eq!(top[4].1, b"RP1 ");
        assert_eq!(top[5].1, b"");
        // The sequence holds one item with the step attributes.
        let item = read(&top[3].1);
        assert_eq!(item[0].0, TAG_ITEM);
        let step = read(&item[0].1);
        assert_eq!(step[0], (0x0008_0060, b"CR".to_vec()));
        assert_eq!(step[1], (0x0040_0001, b"XRAY_ROOM1".to_vec()));
        assert_eq!(step[2], (0x0040_0002, b"20261214".to_vec()));
        assert_eq!(step[3], (0x0040_0003, b"093000".to_vec()));
        assert_eq!(step[4], (0x0040_0006, Vec::new()));
        assert_eq!(step[5], (0x0040_0009, b"SPS1".to_vec()));
        // Every length is even.
        assert!(top.iter().chain(step.iter()).all(|(_, v)| v.len() % 2 == 0));
    }

    #[test]
    fn filters_narrow_and_a_missing_value_never_matches() {
        let s = sample();
        let count = |top: &[(u32, &[u8])], step: &[(u32, &[u8])]| {
            answer(&parse_query(&query(top, step, &[])).unwrap(), &s, false).len()
        };
        assert_eq!(count(&[], &[]), 2);
        assert_eq!(count(&[(0x0010_0020, b"M100")], &[]), 1);
        assert_eq!(count(&[(0x0010_0020, b"M?00")], &[]), 2);
        assert_eq!(count(&[(0x0010_0020, b"*")], &[]), 2);
        assert_eq!(count(&[(0x0010_0010, b"Doe*")], &[]), 1);
        assert_eq!(count(&[(0x0010_0010, b"doe*")], &[]), 0);
        assert_eq!(count(&[(0x0008_0050, b"ACC2 ")], &[]), 1);
        assert_eq!(count(&[], &[(0x0008_0060, b"CT")]), 1);
        assert_eq!(count(&[], &[(0x0008_0060, b"MR")]), 0);
        // The CT order names no station: a station filter leaves it out.
        assert_eq!(count(&[], &[(0x0040_0001, b"*ROOM*")]), 1);
        assert_eq!(count(&[], &[(0x0040_0002, b"20261215")]), 1);
        assert_eq!(count(&[], &[(0x0040_0002, b"-20261214")]), 1);
        assert_eq!(count(&[], &[(0x0040_0002, b"20261216-")]), 0);
        // Time: the CT order has a date only, so a time filter drops it.
        assert_eq!(count(&[], &[(0x0040_0003, b"0900-1000")]), 1);
        assert_eq!(count(&[], &[(0x0040_0003, b"1000-")]), 0);
        assert_eq!(count(&[(0x0020_000D, b"1.2.840.99.2\0")], &[]), 1);
    }

    #[test]
    fn sequence_forms_and_an_empty_sequence() {
        let s = sample();
        // Undefined-length sequence and item.
        let mut q = Vec::new();
        q.extend(el(0x0010_0020, b""));
        q.extend_from_slice(&[0x40, 0x00, 0x00, 0x01, 0xFF, 0xFF, 0xFF, 0xFF]);
        q.extend_from_slice(&[0xFE, 0xFF, 0x00, 0xE0, 0xFF, 0xFF, 0xFF, 0xFF]);
        q.extend(el(0x0008_0060, b"CT"));
        q.extend_from_slice(&[0xFE, 0xFF, 0x0D, 0xE0, 0, 0, 0, 0]);
        q.extend_from_slice(&[0xFE, 0xFF, 0xDD, 0xE0, 0, 0, 0, 0]);
        let parsed = parse_query(&q).unwrap();
        assert_eq!(answer(&parsed, &s, false).len(), 1);
        // A zero-length sequence returns every step attribute known.
        let mut q = el(0x0010_0020, b"M200");
        q.extend(el(TAG_SPS_SEQ, &[]));
        let rsp = answer(&parse_query(&q).unwrap(), &s, false);
        let top = read(&rsp[0]);
        let step = read(&read(&top[1].1)[0].1);
        assert_eq!(step.len(), 6);
        assert_eq!(step[0], (0x0008_0060, b"CT".to_vec()));
        // Another sequence that is asked for comes back empty.
        let mut q = el(0x0010_0020, b"M200");
        q.extend(el(0x0032_1064, &el(TAG_ITEM, &el(0x0008_0100, b""))));
        let rsp = answer(&parse_query(&q).unwrap(), &s, false);
        assert_eq!(read(&rsp[0])[1], (0x0032_1064, Vec::new()));
    }

    #[test]
    fn identifiers_are_refused_not_widened() {
        let refusal = |q: &[u8]| parse_query(q).unwrap_err();
        // A matching value on an attribute that cannot be matched.
        assert_eq!(refusal(&el(0x0010_1030, b"70")), Refusal::UnsupportedMatch);
        assert_eq!(
            refusal(&query(&[], &[(0x0040_0010, b"STATION1")], &[])),
            Refusal::UnsupportedMatch
        );
        // A list of values, two step items.
        assert_eq!(
            refusal(&el(0x0010_0020, b"A\\B ")),
            Refusal::UnsupportedMatch
        );
        let two = [el(TAG_ITEM, &[]), el(TAG_ITEM, &[])].concat();
        assert_eq!(refusal(&el(TAG_SPS_SEQ, &two)), Refusal::UnsupportedMatch);
        // Values that are not valid for the attribute.
        assert_eq!(
            refusal(&query(&[], &[(0x0040_0002, b"today ")], &[])),
            Refusal::BadValue
        );
        assert_eq!(
            refusal(&query(&[], &[(0x0008_0060, b"C*")], &[])),
            Refusal::BadValue
        );
        assert_eq!(refusal(&el(0x0010_0030, b"1980")), Refusal::BadValue);
        // Out of order, too long, cut short.
        let unordered = [el(0x0010_0020, b""), el(0x0010_0010, b"")].concat();
        assert_eq!(refusal(&unordered), Refusal::Malformed);
        assert_eq!(refusal(&el(0x0010_0020, &[b'A'; 80])), Refusal::TooLarge);
        let many: Vec<u8> = (0..200u32)
            .flat_map(|i| el(0x0011_0000 + 0x0001_0000 * 2 * i + 0x10, b""))
            .collect();
        assert_eq!(refusal(&many), Refusal::TooLarge);
        let whole = query(&[(0x0010_0020, b"M1")], &[(0x0008_0060, b"CT")], &[]);
        for cut in 1..whole.len() {
            if parse_query(&whole[..cut]).is_ok() {
                // Only a cut on an element boundary can still be a data set.
                assert!(cut == 10, "cut {cut}");
            }
        }
        // No panic on noise.
        for seed in 0..64u8 {
            let noise: Vec<u8> = (0..97u32)
                .map(|i| (i as u8).wrapping_mul(seed) ^ seed)
                .collect();
            let _ = parse_query(&noise);
        }
    }

    #[test]
    fn refusals_carry_status_and_fixed_text() {
        assert_eq!(Refusal::UnsupportedMatch.status(), 0xC002);
        assert_eq!(Refusal::Malformed.status(), 0xA900);
        assert_eq!(Refusal::OutOfMemory.status(), 0xA700);
        assert_eq!(Refusal::BadValue.reason(), "matching-value-invalid");
    }
}
