//! Patient data over FHIR, shaped to US Core (2026-12-12).  Pure leaf over
//! `hl7_msg` / `hl7_store`: no clock, no I/O, no lock.  The glue
//! (`fhir_uscore_svc`) owns the routes, the scope check and the audit row.
//!
//! What is served, read-only, from what the HL7 v2 listener keeps in RAM:
//!
//!   census location      -> Patient + Encounter
//!   order row (ORC/OBR)  -> ServiceRequest
//!   result row (OBX)     -> Observation
//!   11073 measurement    -> Observation (no patient: an agent is not bound
//!                           to one, so it never claims a US Core profile)
//!
//! THE CLAIM, exactly: a resource carries a US Core profile URL in
//! `meta.profile` only when it holds every element that profile requires,
//! and [`validate`] is the same rule set turned on a posted resource.  The
//! rule set is this file's reading of US Core [`US_CORE_VERSION`]; it has
//! NOT been run against the HL7 validator or the Inferno test kit, the
//! endpoint is not a "US Core Server" (no SMART launch, four resource types
//! only) and nothing here may be called certified.
//!
//! Decisions worth knowing before changing this file:
//!
//! - A row that lacks a required element is still served, WITHOUT the
//!   profile claim (a result with no PID has no subject; an order with no
//!   OBR has no code).  Dropping it would hide data the console shows.
//! - `Observation.category = laboratory` and the lab profile are claimed
//!   only for a result whose OBX-3 names LOINC (`LN`).  ORU^R01 carries
//!   any kind of result and the device keeps no OBR-24; calling a local
//!   code "laboratory" would be a guess.
//! - Sender timestamps have no zone unless they say one.  A FHIR `dateTime`
//!   with a time MUST have a zone, so a zoneless stamp is cut to its date.
//! - Unknown search parameters are REFUSED (400), not ignored.  FHIR lets a
//!   server ignore them; a client that believes `patient=` narrowed a
//!   search which the server ignored would be handed other patients' rows.
//! - Logical ids: `p-`/`e-` + a 64-bit FNV-1a of the keying text (stable
//!   across requests, not a secret: a client that may read the resource
//!   reads the identifier too); `o-`/`r-` + the store's row number;
//!   `d-` + agent hash + the agent's observation number.
//! - No text of a posted resource is ever echoed by [`validate`].

extern crate alloc;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use super::hl7_msg::{Coded, PatientId, Txt};
use super::hl7_store::{Bed, OrderRow, ResultRow, Store};
use crate::kernel::json_lite::{self, Value};

/// The US Core release the element rules were read from.
pub const US_CORE_VERSION: &str = "6.1.0";

pub const PROFILE_PATIENT: &str = "http://hl7.org/fhir/us/core/StructureDefinition/us-core-patient";
pub const PROFILE_ENCOUNTER: &str =
    "http://hl7.org/fhir/us/core/StructureDefinition/us-core-encounter";
pub const PROFILE_OBSERVATION_LAB: &str =
    "http://hl7.org/fhir/us/core/StructureDefinition/us-core-observation-lab";
pub const PROFILE_SERVICE_REQUEST: &str =
    "http://hl7.org/fhir/us/core/StructureDefinition/us-core-servicerequest";

const SYS_LOINC: &str = "http://loinc.org";
const SYS_OBS_CATEGORY: &str = "http://terminology.hl7.org/CodeSystem/observation-category";
const SYS_ACT_CODE: &str = "http://terminology.hl7.org/CodeSystem/v3-ActCode";
const SYS_NULL_FLAVOR: &str = "http://terminology.hl7.org/CodeSystem/v3-NullFlavor";
const SYS_V2_0004: &str = "http://terminology.hl7.org/CodeSystem/v2-0004";
const SYS_V2_0203: &str = "http://terminology.hl7.org/CodeSystem/v2-0203";
const SYS_INTERPRETATION: &str =
    "http://terminology.hl7.org/CodeSystem/v3-ObservationInterpretation";
const SYS_DAR: &str = "http://terminology.hl7.org/CodeSystem/data-absent-reason";
const EXT_DAR: &str = "http://hl7.org/fhir/StructureDefinition/data-absent-reason";
/// ISO/IEEE 11073-10101 nomenclature, as FHIR names it.
const SYS_MDC: &str = "urn:iso:std:iso:11073:10101";
/// Identifier / code systems the sender named only by an HL7 v2 short name.
/// URNs because the project owns no domain (as `fhir_profile::PROFILE_URL`).
const SYS_AUTHORITY_PREFIX: &str = "urn:nexusai:hl7v2:assigning-authority:";
const SYS_NO_AUTHORITY: &str = "urn:nexusai:hl7v2:no-assigning-authority";
const SYS_CODING_PREFIX: &str = "urn:nexusai:hl7v2:coding-system:";
const SYS_PLACER: &str = "urn:nexusai:hl7v2:placer-order-number";
const SYS_FILLER: &str = "urn:nexusai:hl7v2:filler-order-number";
const SYS_VISIT: &str = "urn:nexusai:hl7v2:visit-number";

/// Most entries one search answers with (`_count` can only lower it).  The
/// stores behind it hold fewer rows than this in total.
pub const MAX_ENTRIES: usize = 1024;
/// Longest logical id FHIR allows.
const ID_MAX: usize = 64;

// ── Resource types ──────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rt {
    Patient,
    Encounter,
    Observation,
    ServiceRequest,
}

impl Rt {
    pub const ALL: [Rt; 4] = [
        Rt::Patient,
        Rt::Encounter,
        Rt::Observation,
        Rt::ServiceRequest,
    ];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Rt::Patient => "Patient",
            Rt::Encounter => "Encounter",
            Rt::Observation => "Observation",
            Rt::ServiceRequest => "ServiceRequest",
        }
    }

    fn from_name(s: &[u8]) -> Option<Rt> {
        Rt::ALL.into_iter().find(|r| r.name().as_bytes() == s)
    }

    /// The profile a served resource of this type claims when it can.
    #[must_use]
    pub fn profile(self) -> &'static str {
        match self {
            Rt::Patient => PROFILE_PATIENT,
            Rt::Encounter => PROFILE_ENCOUNTER,
            Rt::Observation => PROFILE_OBSERVATION_LAB,
            Rt::ServiceRequest => PROFILE_SERVICE_REQUEST,
        }
    }
}

// ── A 11073 measurement, as the glue hands it over ──────────────────────────

/// One measurement from the 11073 store.  Plain data so this leaf does not
/// depend on the `ieee-11073` feature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceObs {
    /// Hash of the agent (verified peer identity + system-id); see
    /// [`fnv64`].
    pub agent: u64,
    /// The agent's observation number (newest = highest).
    pub number: u32,
    /// MDC nomenclature code of the quantity (0 = unknown).
    pub code: u16,
    /// Short name of the quantity for `code.text`.
    pub code_name: &'static str,
    /// MDC code of the unit (0 = unknown) and its short name.
    pub unit: u16,
    pub unit_name: &'static str,
    /// The value as text; emitted as a number when it is one.
    pub value: String,
    /// The agent's own date `YYYY-MM-DD`, when it sent a valid stamp (its
    /// clock has no zone, so the time of day is not carried).
    pub date: Option<String>,
}

// ── Small helpers ───────────────────────────────────────────────────────────

/// 64-bit FNV-1a.  An id generator, not a security function.
#[must_use]
pub fn fnv64(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for &b in *p {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        // Part separator, so ("ab","c") and ("a","bc") differ.
        h ^= 0x1F;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The text of a field when it is usable in a resource: non-empty UTF-8
/// with no control character.  Anything else is treated as not sent.
fn txt<const N: usize>(t: &Txt<N>) -> Option<&str> {
    match t.as_str() {
        Some(s) if !s.is_empty() && !s.chars().any(char::is_control) => Some(s),
        _ => None,
    }
}

fn patient_id(id: &PatientId) -> String {
    let mut s = String::from("p-");
    let _ = write!(
        s,
        "{:016x}",
        fnv64(&[id.authority.as_bytes(), id.id.as_bytes()])
    );
    s
}

fn encounter_id(b: &Bed) -> String {
    let v = &b.visit;
    let k = b.patient.key();
    let mut s = String::from("e-");
    let _ = write!(
        s,
        "{:016x}",
        fnv64(&[
            k.authority.as_bytes(),
            k.id.as_bytes(),
            v.visit_number.as_bytes(),
            v.facility.as_bytes(),
            v.poc.as_bytes(),
            v.room.as_bytes(),
            v.bed.as_bytes(),
        ])
    );
    s
}

fn row_id(prefix: char, seq: u64) -> String {
    let mut s = String::new();
    let _ = write!(s, "{prefix}-{seq}");
    s
}

fn device_obs_id(d: &DeviceObs) -> String {
    let mut s = String::new();
    let _ = write!(s, "d-{:016x}-{}", d.agent, d.number);
    s
}

/// `urn:` systems carry sender text: keep the characters a URN may hold and
/// percent-encode the rest.
fn urn_with(prefix: &str, tail: &str) -> String {
    let mut s = String::from(prefix);
    for &b in tail.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_') {
            s.push(char::from(b));
        } else {
            let _ = write!(s, "%{b:02X}");
        }
    }
    s
}

fn identifier_system(id: &PatientId) -> String {
    match txt(&id.authority) {
        Some(a) => urn_with(SYS_AUTHORITY_PREFIX, a),
        None => String::from(SYS_NO_AUTHORITY),
    }
}

/// The FHIR system of an HL7 v2 coding-system name (CWE.3).
fn coding_system(sys: &str) -> Option<String> {
    if sys.is_empty() {
        return None;
    }
    if sys.eq_ignore_ascii_case("LN") || sys.eq_ignore_ascii_case("LOINC") {
        return Some(String::from(SYS_LOINC));
    }
    Some(urn_with(SYS_CODING_PREFIX, sys))
}

fn is_loinc(c: &Coded) -> bool {
    txt(&c.system).is_some_and(|s| s.eq_ignore_ascii_case("LN") || s.eq_ignore_ascii_case("LOINC"))
        && txt(&c.code).is_some()
}

fn all_digits(b: &[u8]) -> bool {
    !b.is_empty() && b.iter().all(u8::is_ascii_digit)
}

fn num2(b: &[u8]) -> u32 {
    b.iter()
        .fold(0u32, |n, d| n * 10 + u32::from(d.wrapping_sub(b'0')))
}

/// HL7 v2 `TS` (`YYYY[MM[DD[HHMM[SS[.S…]]]]][+/-ZZZZ]`) as a FHIR `date` or
/// `dateTime`.  `None` when it is not a valid stamp.  With `date_only`, or
/// when the stamp has a time but no zone, the result stops at the day.
#[must_use]
pub fn ts_to_fhir(ts: &str, date_only: bool) -> Option<String> {
    let b = ts.as_bytes();
    let (main, zone) = match b.iter().rposition(|&c| c == b'+' || c == b'-') {
        Some(i) => (b.get(..i)?, Some(b.get(i..)?)),
        None => (b, None),
    };
    let main = match main.iter().position(|&c| c == b'.') {
        Some(i) => {
            if !all_digits(main.get(i + 1..)?) {
                return None;
            }
            main.get(..i)?
        }
        None => main,
    };
    if !all_digits(main) || !matches!(main.len(), 4 | 6 | 8 | 12 | 14) {
        return None;
    }
    let year = num2(main.get(..4)?);
    if year == 0 {
        return None;
    }
    let mut out = String::new();
    let _ = write!(out, "{year:04}");
    if main.len() < 6 {
        return Some(out);
    }
    let month = num2(main.get(4..6)?);
    if !(1..=12).contains(&month) {
        return None;
    }
    let _ = write!(out, "-{month:02}");
    if main.len() < 8 {
        return Some(out);
    }
    let day = num2(main.get(6..8)?);
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if !(1..=max_day).contains(&day) {
        return None;
    }
    let _ = write!(out, "-{day:02}");
    if main.len() < 12 || date_only {
        return Some(out);
    }
    let Some(z) = zone else {
        // A time without a zone is not a FHIR dateTime.
        return Some(out);
    };
    if z.len() != 5 || !all_digits(z.get(1..)?) {
        return None;
    }
    let (hh, mm) = (num2(main.get(8..10)?), num2(main.get(10..12)?));
    let ss = if main.len() == 14 {
        num2(main.get(12..14)?)
    } else {
        0
    };
    let (zh, zm) = (num2(z.get(1..3)?), num2(z.get(3..5)?));
    if hh > 23 || mm > 59 || ss > 59 || zh > 14 || zm > 59 {
        return None;
    }
    let sign = char::from(*z.first()?);
    let _ = write!(out, "T{hh:02}:{mm:02}:{ss:02}{sign}{zh:02}:{zm:02}");
    Some(out)
}

/// True iff `s` is a JSON number (RFC 8259 §6) of sane length.
fn is_json_number(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 32 {
        return false;
    }
    let mut i = 0;
    if b.first() == Some(&b'-') {
        i = 1;
    }
    let int_start = i;
    while b.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if i == int_start || (i - int_start > 1 && b.get(int_start) == Some(&b'0')) {
        return false;
    }
    if b.get(i) == Some(&b'.') {
        i += 1;
        let f = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == f {
            return false;
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let e = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == e {
            return false;
        }
    }
    i == b.len()
}

// ── JSON writer ─────────────────────────────────────────────────────────────

/// Comma-managing JSON writer; every string goes through [`J::quoted`], so
/// sender text can never leave its position.
struct J {
    buf: Vec<u8>,
    comma: bool,
}

impl J {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            comma: false,
        }
    }

    fn sep(&mut self) {
        if self.comma {
            self.buf.push(b',');
        }
    }

    fn quoted(&mut self, s: &str) {
        self.buf.push(b'"');
        for &b in s.as_bytes() {
            match b {
                b'"' => self.buf.extend_from_slice(b"\\\""),
                b'\\' => self.buf.extend_from_slice(b"\\\\"),
                0x00..=0x1F | 0x7F => {
                    let mut t = String::new();
                    let _ = write!(t, "\\u{b:04x}");
                    self.buf.extend_from_slice(t.as_bytes());
                }
                _ => self.buf.push(b),
            }
        }
        self.buf.push(b'"');
    }

    fn key(&mut self, k: &str) {
        self.sep();
        self.quoted(k);
        self.buf.push(b':');
        self.comma = false;
    }

    fn open(&mut self, c: u8) {
        self.sep();
        self.buf.push(c);
        self.comma = false;
    }

    fn close(&mut self, c: u8) {
        self.buf.push(c);
        self.comma = true;
    }

    fn obj(&mut self) {
        self.open(b'{');
    }
    fn end_obj(&mut self) {
        self.close(b'}');
    }
    fn arr(&mut self) {
        self.open(b'[');
    }
    fn end_arr(&mut self) {
        self.close(b']');
    }

    fn s(&mut self, k: &str, v: &str) {
        self.key(k);
        self.quoted(v);
        self.comma = true;
    }

    fn val_s(&mut self, v: &str) {
        self.sep();
        self.quoted(v);
        self.comma = true;
    }

    /// A raw token the caller has checked (a number).
    fn raw(&mut self, k: &str, token: &str) {
        self.key(k);
        self.buf.extend_from_slice(token.as_bytes());
        self.comma = true;
    }

    fn num(&mut self, k: &str, n: usize) {
        let mut t = String::new();
        let _ = write!(t, "{n}");
        self.raw(k, &t);
    }

    /// Splice a finished JSON value in as the next array element.
    fn splice(&mut self, json: &[u8]) {
        self.sep();
        self.buf.extend_from_slice(json);
        self.comma = true;
    }

    fn head(&mut self, rt: Rt, id: &str, profile: Option<&str>) {
        self.obj();
        self.s("resourceType", rt.name());
        self.s("id", id);
        if let Some(p) = profile {
            self.key("meta");
            self.obj();
            self.key("profile");
            self.arr();
            self.val_s(p);
            self.end_arr();
            self.end_obj();
        }
    }

    /// `"key":{"coding":[{"system":…,"code":…}]}`.
    fn concept(&mut self, k: &str, system: &str, code: &str) {
        self.key(k);
        self.concept_value(system, code);
    }

    fn concept_value(&mut self, system: &str, code: &str) {
        self.obj();
        self.key("coding");
        self.arr();
        self.obj();
        self.s("system", system);
        self.s("code", code);
        self.end_obj();
        self.end_arr();
        self.end_obj();
    }

    /// A CodeableConcept from an HL7 v2 coded element.  Returns false (and
    /// writes nothing) when the element is empty.
    fn coded(&mut self, k: &str, c: &Coded) -> bool {
        let (code, text) = (txt(&c.code), txt(&c.text));
        if code.is_none() && text.is_none() {
            return false;
        }
        self.key(k);
        self.obj();
        if let Some(code) = code {
            self.key("coding");
            self.arr();
            self.obj();
            if let Some(sys) = txt(&c.system).and_then(coding_system) {
                self.s("system", &sys);
            }
            self.s("code", code);
            if let Some(t) = text {
                self.s("display", t);
            }
            self.end_obj();
            self.end_arr();
        }
        if let Some(t) = text.or(code) {
            self.s("text", t);
        }
        self.end_obj();
        true
    }

    fn reference(&mut self, k: &str, target: &str) {
        self.key(k);
        self.obj();
        self.s("reference", target);
        self.end_obj();
    }

    fn subject(&mut self, id: &PatientId) {
        let mut r = String::from("Patient/");
        r.push_str(&patient_id(id));
        self.reference("subject", &r);
    }

    fn identifier(&mut self, system: &str, value: &str, v2_type: Option<&str>) {
        self.obj();
        if let Some(t) = v2_type {
            self.concept("type", SYS_V2_0203, t);
        }
        self.s("system", system);
        self.s("value", value);
        self.end_obj();
    }
}

// ── Builders ────────────────────────────────────────────────────────────────

fn gender(sex: &str) -> &'static str {
    match sex {
        "M" | "m" => "male",
        "F" | "f" => "female",
        "O" | "o" | "A" | "a" | "N" | "n" => "other",
        _ => "unknown",
    }
}

fn write_patient_ids(j: &mut J, ids: &[PatientId]) {
    j.key("identifier");
    j.arr();
    for id in ids {
        if let Some(v) = txt(&id.id) {
            j.identifier(&identifier_system(id), v, txt(&id.id_type));
        }
    }
    j.end_arr();
}

/// A Patient from a census location: identifier, name and gender are all
/// there (name and gender by their "unknown" forms when the sender left
/// them out), so the profile is claimed.
fn patient_from_bed(b: &Bed) -> Vec<u8> {
    let p = &b.patient;
    let mut j = J::new();
    j.head(Rt::Patient, &patient_id(p.key()), Some(PROFILE_PATIENT));
    let n = usize::from(p.id_count).clamp(1, p.ids.len());
    write_patient_ids(&mut j, p.ids.get(..n).unwrap_or(&[]));
    j.key("name");
    j.arr();
    j.obj();
    let (family, given) = (txt(&p.family), txt(&p.given));
    if family.is_none() && given.is_none() {
        j.key("extension");
        j.arr();
        j.obj();
        j.s("url", EXT_DAR);
        j.s("valueCode", "unknown");
        j.end_obj();
        j.end_arr();
    }
    if let Some(f) = family {
        j.s("family", f);
    }
    if let Some(g) = given {
        j.key("given");
        j.arr();
        j.val_s(g);
        j.end_arr();
    }
    j.end_obj();
    j.end_arr();
    j.s("gender", gender(txt(&p.sex).unwrap_or("")));
    if let Some(d) = txt(&p.birth).and_then(|t| ts_to_fhir(t, true)) {
        j.s("birthDate", &d);
    }
    j.end_obj();
    j.buf
}

/// A Patient known only as the PID-3 of an order or result: an identifier
/// and nothing else, so no profile is claimed.
fn patient_from_id(id: &PatientId) -> Vec<u8> {
    let mut j = J::new();
    j.head(Rt::Patient, &patient_id(id), None);
    write_patient_ids(&mut j, core::slice::from_ref(id));
    j.end_obj();
    j.buf
}

fn act_class(class: &str) -> Option<&'static str> {
    match class {
        "I" => Some("IMP"),
        "O" => Some("AMB"),
        "E" => Some("EMER"),
        "P" => Some("PRENC"),
        "R" => Some("IMP"),
        _ => None,
    }
}

fn encounter_from_bed(b: &Bed) -> Vec<u8> {
    let v = &b.visit;
    let class = txt(&v.class);
    // `type` is required by the profile; the only type the sender gave is
    // the PV1-2 patient class.
    let profile = class.map(|_| PROFILE_ENCOUNTER);
    let mut j = J::new();
    j.head(Rt::Encounter, &encounter_id(b), profile);
    if let Some(n) = txt(&v.visit_number) {
        j.key("identifier");
        j.arr();
        j.identifier(SYS_VISIT, n, Some("VN"));
        j.end_arr();
    }
    // In the census = the ADT system says the patient is there now.
    j.s("status", "in-progress");
    j.key("class");
    j.obj();
    match class.and_then(act_class) {
        Some(c) => {
            j.s("system", SYS_ACT_CODE);
            j.s("code", c);
        }
        None => {
            j.s("system", SYS_NULL_FLAVOR);
            j.s("code", "UNK");
        }
    }
    j.end_obj();
    if let Some(c) = class {
        j.key("type");
        j.arr();
        j.concept_value(SYS_V2_0004, c);
        j.end_arr();
    }
    j.subject(b.patient.key());
    let mut place = String::new();
    for part in [&v.facility, &v.poc, &v.room, &v.bed] {
        if let Some(t) = txt(part) {
            if !place.is_empty() {
                place.push(' ');
            }
            place.push_str(t);
        }
    }
    if !place.is_empty() {
        j.key("location");
        j.arr();
        j.obj();
        j.key("location");
        j.obj();
        j.s("display", &place);
        j.end_obj();
        j.end_obj();
        j.end_arr();
    }
    j.end_obj();
    j.buf
}

fn order_status(o: &super::hl7_msg::Order) -> &'static str {
    match (txt(&o.control).unwrap_or(""), txt(&o.status).unwrap_or("")) {
        ("CA" | "OC" | "CR", _) | (_, "CA") => "revoked",
        ("DC" | "OD" | "DR", _) | (_, "DC") => "revoked",
        ("HD" | "OH" | "HR", _) | (_, "HD") => "on-hold",
        (_, "CM") => "completed",
        (_, "ER") => "entered-in-error",
        ("", "") => "unknown",
        _ => "active",
    }
}

fn service_request_from_row(r: &OrderRow) -> Vec<u8> {
    let o = &r.order;
    let has_code = txt(&o.service.code).is_some() || txt(&o.service.text).is_some();
    let profile = (has_code && r.patient.is_some()).then_some(PROFILE_SERVICE_REQUEST);
    let mut j = J::new();
    j.head(Rt::ServiceRequest, &row_id('o', r.seq), profile);
    let (placer, filler) = (txt(&o.placer), txt(&o.filler));
    if placer.is_some() || filler.is_some() {
        j.key("identifier");
        j.arr();
        if let Some(p) = placer {
            j.identifier(SYS_PLACER, p, Some("PLAC"));
        }
        if let Some(f) = filler {
            j.identifier(SYS_FILLER, f, Some("FILL"));
        }
        j.end_arr();
    }
    j.s("status", order_status(o));
    j.s("intent", "order");
    j.coded("code", &o.service);
    if let Some(p) = &r.patient {
        j.subject(p);
    }
    if let Some(t) = txt(&o.requested).and_then(|t| ts_to_fhir(t, false)) {
        j.s("occurrenceDateTime", &t);
    }
    j.end_obj();
    j.buf
}

fn obs_status(s: &str) -> &'static str {
    match s {
        "F" => "final",
        "P" | "R" | "S" | "I" => "preliminary",
        "C" => "corrected",
        "A" => "amended",
        "X" | "D" => "cancelled",
        "W" => "entered-in-error",
        _ => "unknown",
    }
}

fn interpretation_known(f: &str) -> bool {
    matches!(
        f,
        "H" | "L" | "HH" | "LL" | "N" | "A" | "AA" | "HU" | "LU" | ">" | "<"
    )
}

/// The lab profile is claimed for a result with a patient and a LOINC code.
fn result_is_lab(r: &ResultRow) -> bool {
    r.patient.is_some() && is_loinc(&r.obx.id)
}

fn observation_from_row(r: &ResultRow) -> Vec<u8> {
    let x = &r.obx;
    let lab = result_is_lab(r);
    let mut j = J::new();
    j.head(
        Rt::Observation,
        &row_id('r', r.seq),
        lab.then_some(PROFILE_OBSERVATION_LAB),
    );
    j.s("status", obs_status(txt(&x.status).unwrap_or("")));
    if lab {
        j.key("category");
        j.arr();
        j.concept_value(SYS_OBS_CATEGORY, "laboratory");
        j.end_arr();
    }
    if !j.coded("code", &x.id) {
        // `code` is required by base FHIR; say that the sender gave none.
        j.key("code");
        j.obj();
        j.s("text", "not stated by the sender");
        j.end_obj();
    }
    if let Some(p) = &r.patient {
        j.subject(p);
    }
    if let Some(t) = txt(&x.time).and_then(|t| ts_to_fhir(t, false)) {
        j.s("effectiveDateTime", &t);
    }
    match txt(&x.value) {
        Some(v) if !x.value_omitted => {
            let numeric = txt(&x.value_type).is_some_and(|t| t == "NM" || t == "SN");
            if numeric && is_json_number(v) {
                j.key("valueQuantity");
                j.obj();
                j.raw("value", v);
                if let Some(u) = txt(&x.units) {
                    j.s("unit", u);
                }
                j.end_obj();
            } else {
                j.s("valueString", v);
            }
        }
        _ => {
            // Not sent, or longer than the device keeps.
            let why = if x.value_omitted {
                "unsupported"
            } else {
                "unknown"
            };
            j.concept("dataAbsentReason", SYS_DAR, why);
        }
    }
    if let Some(flags) = txt(&x.flags) {
        let known: Vec<&str> = flags
            .split(',')
            .filter(|f| interpretation_known(f))
            .collect();
        if !known.is_empty() {
            j.key("interpretation");
            j.arr();
            for f in known {
                j.concept_value(SYS_INTERPRETATION, f);
            }
            j.end_arr();
        }
    }
    if let Some(range) = txt(&x.range) {
        j.key("referenceRange");
        j.arr();
        j.obj();
        j.s("text", range);
        j.end_obj();
        j.end_arr();
    }
    j.end_obj();
    j.buf
}

fn observation_from_device(d: &DeviceObs) -> Vec<u8> {
    let mut j = J::new();
    j.head(Rt::Observation, &device_obs_id(d), None);
    // The manager cannot tell a final from a preliminary reading.
    j.s("status", "unknown");
    j.key("code");
    j.obj();
    if d.code != 0 {
        let mut c = String::new();
        let _ = write!(c, "{}", d.code);
        j.key("coding");
        j.arr();
        j.obj();
        j.s("system", SYS_MDC);
        j.s("code", &c);
        j.end_obj();
        j.end_arr();
    }
    j.s(
        "text",
        if d.code_name.is_empty() {
            "not stated by the device"
        } else {
            d.code_name
        },
    );
    j.end_obj();
    if let Some(date) = &d.date {
        j.s("effectiveDateTime", date);
    }
    if is_json_number(&d.value) {
        j.key("valueQuantity");
        j.obj();
        j.raw("value", &d.value);
        if !d.unit_name.is_empty() {
            j.s("unit", d.unit_name);
        }
        if d.unit != 0 {
            let mut c = String::new();
            let _ = write!(c, "{}", d.unit);
            j.s("system", SYS_MDC);
            j.s("code", &c);
        }
        j.end_obj();
    } else {
        j.concept("dataAbsentReason", SYS_DAR, "not-a-number");
    }
    j.key("device");
    j.obj();
    let mut disp = String::from("IEEE 11073 agent ");
    let _ = write!(disp, "{:016x}", d.agent);
    j.s("display", &disp);
    j.end_obj();
    j.end_obj();
    j.buf
}

// ── Requests ────────────────────────────────────────────────────────────────

/// `[system|]code` search token.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Token {
    pub system: Option<String>,
    pub code: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Params {
    pub id: Option<String>,
    /// Logical id of the patient (a leading `Patient/` is removed).
    pub patient: Option<String>,
    pub identifier: Option<Token>,
    pub category: Option<Token>,
    pub code: Option<Token>,
    pub count: Option<usize>,
    /// `_offset`: matches to skip (paging, 2026-12-13).
    pub offset: Option<usize>,
    /// `_sort`: the one key this type sorts by, and whether descending.
    pub sort: Option<(SortKey, bool)>,
    /// `_include=<Type>:patient`: add each match's Patient to the page.
    pub include_patient: bool,
}

/// What a search can be sorted by.  One key per type, a FIXED list like the
/// search parameters: an unknown key is 400, never ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    /// Observation `date` (OBX-14 / the agent's own date).
    Date,
    /// ServiceRequest `occurrence` (the requested time).
    Occurrence,
}

impl SortKey {
    fn name(self) -> &'static str {
        match self {
            SortKey::Date => "date",
            SortKey::Occurrence => "occurrence",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Read(Rt, String),
    Search(Rt, Params),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReqError {
    /// Not a path this module serves.
    NotFound,
    /// Fixed text; never echoes the request.
    Bad(&'static str),
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(s: &[u8]) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while let Some(&b) = s.get(i) {
        match b {
            b'%' => {
                let v = hex(*s.get(i + 1)?)? * 16 + hex(*s.get(i + 2)?)?;
                out.push(v);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            _ => {
                out.push(b);
                i += 1;
            }
        }
    }
    let t = String::from_utf8(out).ok()?;
    if t.chars().any(char::is_control) {
        return None;
    }
    Some(t)
}

fn id_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= ID_MAX
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

fn token(v: &str) -> Token {
    match v.split_once('|') {
        Some((sys, code)) => Token {
            system: (!sys.is_empty()).then(|| String::from(sys)),
            code: String::from(code),
        },
        None => Token {
            system: None,
            code: String::from(v),
        },
    }
}

const BAD_PARAM: &str = "A search parameter is not supported for this resource type.";
const BAD_VALUE: &str = "A search parameter value is not valid.";
const BAD_TWICE: &str = "A search parameter is given more than once.";

fn set<T>(slot: &mut Option<T>, v: T) -> Result<(), ReqError> {
    if slot.is_some() {
        return Err(ReqError::Bad(BAD_TWICE));
    }
    *slot = Some(v);
    Ok(())
}

fn parse_params(rt: Rt, query: &[u8]) -> Result<Params, ReqError> {
    let mut p = Params::default();
    for pair in query.split(|&b| b == b'&').filter(|s| !s.is_empty()) {
        let (k, v) = match pair.iter().position(|&b| b == b'=') {
            Some(i) => (
                pair.get(..i).unwrap_or(&[]),
                pair.get(i + 1..).unwrap_or(&[]),
            ),
            None => (pair, &[][..]),
        };
        let k = percent_decode(k).ok_or(ReqError::Bad(BAD_VALUE))?;
        let v = percent_decode(v).ok_or(ReqError::Bad(BAD_VALUE))?;
        match (k.as_str(), rt) {
            ("_format", _) => {
                if !matches!(
                    v.as_str(),
                    "json" | "application/json" | "application/fhir+json"
                ) {
                    return Err(ReqError::Bad("Only JSON is served."));
                }
            }
            ("_count", _) => {
                let n: usize = v.parse().map_err(|_| ReqError::Bad(BAD_VALUE))?;
                set(&mut p.count, n)?;
            }
            ("_offset", _) => {
                let n: usize = v.parse().map_err(|_| ReqError::Bad(BAD_VALUE))?;
                set(&mut p.offset, n)?;
            }
            ("_sort", Rt::Observation | Rt::ServiceRequest) => {
                let (desc, name) = match v.strip_prefix('-') {
                    Some(n) => (true, n),
                    None => (false, v.as_str()),
                };
                let key = match (name, rt) {
                    ("date", Rt::Observation) => SortKey::Date,
                    ("occurrence", Rt::ServiceRequest) => SortKey::Occurrence,
                    _ => return Err(ReqError::Bad(BAD_VALUE)),
                };
                set(&mut p.sort, (key, desc))?;
            }
            ("_include", Rt::Encounter | Rt::Observation | Rt::ServiceRequest) => {
                // `<Type>:patient` or `<Type>:subject`, optionally with the
                // target type; the source type must be the one searched.
                let mut parts = v.split(':');
                let ok = parts.next() == Some(rt.name())
                    && matches!(parts.next(), Some("patient" | "subject"))
                    && matches!(parts.next(), None | Some("Patient"))
                    && parts.next().is_none();
                if !ok {
                    return Err(ReqError::Bad(BAD_VALUE));
                }
                if p.include_patient {
                    return Err(ReqError::Bad(BAD_TWICE));
                }
                p.include_patient = true;
            }
            ("_id", _) => {
                if !id_ok(&v) {
                    return Err(ReqError::Bad(BAD_VALUE));
                }
                set(&mut p.id, v)?;
            }
            ("identifier", Rt::Patient) => {
                let t = token(&v);
                if t.code.is_empty() {
                    return Err(ReqError::Bad(BAD_VALUE));
                }
                set(&mut p.identifier, t)?;
            }
            ("patient" | "subject", Rt::Encounter | Rt::Observation | Rt::ServiceRequest) => {
                let id = v.strip_prefix("Patient/").unwrap_or(&v);
                if !id_ok(id) {
                    return Err(ReqError::Bad(BAD_VALUE));
                }
                set(&mut p.patient, String::from(id))?;
            }
            ("category", Rt::Observation) => set(&mut p.category, token(&v))?,
            ("code", Rt::Observation | Rt::ServiceRequest) => {
                let t = token(&v);
                if t.code.is_empty() {
                    return Err(ReqError::Bad(BAD_VALUE));
                }
                set(&mut p.code, t)?;
            }
            _ => return Err(ReqError::Bad(BAD_PARAM)),
        }
    }
    Ok(p)
}

/// Take a request path (`/fhir/<Type>[/<id>][?query]`) apart.
pub fn parse_target(path: &[u8]) -> Result<Target, ReqError> {
    let rest = path.strip_prefix(b"/fhir/").ok_or(ReqError::NotFound)?;
    let (p, q) = match rest.iter().position(|&b| b == b'?') {
        Some(i) => (
            rest.get(..i).unwrap_or(&[]),
            rest.get(i + 1..).unwrap_or(&[]),
        ),
        None => (rest, &[][..]),
    };
    let mut segs = p.split(|&b| b == b'/');
    let rt = segs
        .next()
        .and_then(Rt::from_name)
        .ok_or(ReqError::NotFound)?;
    match (segs.next(), segs.next()) {
        (None, _) => Ok(Target::Search(rt, parse_params(rt, q)?)),
        (Some(id), None) => {
            let id = core::str::from_utf8(id).map_err(|_| ReqError::NotFound)?;
            if !id_ok(id) {
                return Err(ReqError::NotFound);
            }
            // A read takes no search parameter (only `_format`).
            let extra = parse_params(rt, q)?;
            if extra != Params::default() {
                return Err(ReqError::Bad(BAD_PARAM));
            }
            Ok(Target::Read(rt, String::from(id)))
        }
        _ => Err(ReqError::NotFound),
    }
}

// ── Collecting what matches ─────────────────────────────────────────────────

fn token_matches_coded(t: &Token, c: &Coded) -> bool {
    if txt(&c.code) != Some(t.code.as_str()) {
        return false;
    }
    match &t.system {
        None => true,
        Some(sys) => txt(&c.system).and_then(coding_system).as_deref() == Some(sys.as_str()),
    }
}

fn patient_matches(p: &Params, id: Option<&PatientId>) -> bool {
    match (&p.patient, id) {
        (None, _) => true,
        (Some(want), Some(id)) => *want == patient_id(id),
        (Some(_), None) => false,
    }
}

fn id_matches(p: &Params, id: &str) -> bool {
    p.id.as_deref().is_none_or(|want| want == id)
}

fn identifier_matches(t: &Token, id: &PatientId) -> bool {
    txt(&id.id) == Some(t.code.as_str())
        && t.system
            .as_deref()
            .is_none_or(|s| s == identifier_system(id))
}

fn collect_patients(s: &Store, p: &Params, out: &mut Vec<Vec<u8>>) {
    let mut seen: Vec<String> = Vec::new();
    for b in s.census() {
        let pid = patient_id(b.patient.key());
        if seen.contains(&pid) {
            continue;
        }
        let n = usize::from(b.patient.id_count).clamp(1, b.patient.ids.len());
        let ids = b.patient.ids.get(..n).unwrap_or(&[]);
        let hit = id_matches(p, &pid)
            && p.identifier
                .as_ref()
                .is_none_or(|t| ids.iter().any(|i| identifier_matches(t, i)));
        seen.push(pid);
        if hit {
            out.push(patient_from_bed(b));
        }
    }
    // Patients the census does not hold but an order or result names.
    let named = s
        .orders()
        .filter_map(|o| o.patient.as_ref())
        .chain(s.results().filter_map(|r| r.patient.as_ref()));
    for id in named {
        let pid = patient_id(id);
        if seen.contains(&pid) {
            continue;
        }
        let hit = id_matches(p, &pid)
            && p.identifier
                .as_ref()
                .is_none_or(|t| identifier_matches(t, id));
        seen.push(pid);
        if hit {
            out.push(patient_from_id(id));
        }
    }
}

/// One match: the resource, whose patient it names, and its sort stamp.
struct Hit {
    body: Vec<u8>,
    /// Logical id of the Patient the resource refers to.
    patient: Option<String>,
    /// Leading digits of the sender's stamp (`YYYYMMDD[HHMMSS]`).  Senders'
    /// stamps mostly carry no zone, so the order is by the stamp AS SENT,
    /// not by instant.
    when: Option<String>,
}

fn stamp_key(ts: Option<&str>) -> Option<String> {
    let k: String = ts?
        .bytes()
        .filter(|b| *b != b'-')
        .take_while(u8::is_ascii_digit)
        .take(14)
        .map(char::from)
        .collect();
    (k.len() >= 4).then_some(k)
}

fn collect(rt: Rt, s: &Store, dev: &[DeviceObs], p: &Params) -> Vec<Hit> {
    let mut out = Vec::new();
    match rt {
        Rt::Patient => {
            let mut bodies = Vec::new();
            collect_patients(s, p, &mut bodies);
            out.extend(bodies.into_iter().map(|body| Hit {
                body,
                patient: None,
                when: None,
            }));
        }
        Rt::Encounter => {
            for b in s.census() {
                if id_matches(p, &encounter_id(b)) && patient_matches(p, Some(b.patient.key())) {
                    out.push(Hit {
                        body: encounter_from_bed(b),
                        patient: Some(patient_id(b.patient.key())),
                        when: None,
                    });
                }
            }
        }
        Rt::ServiceRequest => {
            for r in s.orders() {
                if id_matches(p, &row_id('o', r.seq))
                    && patient_matches(p, r.patient.as_ref())
                    && p.code
                        .as_ref()
                        .is_none_or(|t| token_matches_coded(t, &r.order.service))
                {
                    out.push(Hit {
                        body: service_request_from_row(r),
                        patient: r.patient.as_ref().map(patient_id),
                        when: stamp_key(txt(&r.order.requested)),
                    });
                }
            }
        }
        Rt::Observation => {
            let category_ok = |lab: bool| match &p.category {
                None => true,
                Some(t) => {
                    lab && t.code == "laboratory"
                        && t.system.as_deref().is_none_or(|s| s == SYS_OBS_CATEGORY)
                }
            };
            for r in s.results() {
                if id_matches(p, &row_id('r', r.seq))
                    && patient_matches(p, r.patient.as_ref())
                    && category_ok(result_is_lab(r))
                    && p.code
                        .as_ref()
                        .is_none_or(|t| token_matches_coded(t, &r.obx.id))
                {
                    out.push(Hit {
                        body: observation_from_row(r),
                        patient: r.patient.as_ref().map(patient_id),
                        when: stamp_key(txt(&r.obx.time)),
                    });
                }
            }
            for d in dev {
                let code_ok = p.code.as_ref().is_none_or(|t| {
                    let mut c = String::new();
                    let _ = write!(c, "{}", d.code);
                    d.code != 0 && t.code == c && t.system.as_deref().is_none_or(|s| s == SYS_MDC)
                });
                if id_matches(p, &device_obs_id(d))
                    && patient_matches(p, None)
                    && category_ok(false)
                    && code_ok
                {
                    out.push(Hit {
                        body: observation_from_device(d),
                        patient: None,
                        when: stamp_key(d.date.as_deref()),
                    });
                }
            }
        }
    }
    out
}

// ── Answers ─────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    BadRequest,
    NotFound,
}

pub struct Reply {
    pub status: Status,
    pub body: Vec<u8>,
    /// Patient-data resources in the body (for the audit row).
    pub resources: usize,
}

/// An OperationOutcome with one issue of fixed text.
#[must_use]
pub fn outcome(severity: &str, code: &str, text: &str) -> Vec<u8> {
    let mut j = J::new();
    j.obj();
    j.s("resourceType", "OperationOutcome");
    j.key("issue");
    j.arr();
    j.obj();
    j.s("severity", severity);
    j.s("code", code);
    j.s("diagnostics", text);
    j.end_obj();
    j.end_arr();
    j.end_obj();
    j.buf
}

fn refuse(e: ReqError) -> Reply {
    let (status, body) = match e {
        ReqError::NotFound => (
            Status::NotFound,
            outcome("error", "not-found", "No such resource."),
        ),
        ReqError::Bad(text) => (Status::BadRequest, outcome("error", "invalid", text)),
    };
    Reply {
        status,
        body,
        resources: 0,
    }
}

/// Answer `GET <path>` from what the stores hold.
#[must_use]
pub fn answer(path: &[u8], store: &Store, dev: &[DeviceObs]) -> Reply {
    match parse_target(path) {
        Err(e) => refuse(e),
        Ok(Target::Read(rt, id)) => {
            let p = Params {
                id: Some(id),
                ..Params::default()
            };
            match collect(rt, store, dev, &p).into_iter().next() {
                Some(hit) => Reply {
                    status: Status::Ok,
                    body: hit.body,
                    resources: 1,
                },
                None => refuse(ReqError::NotFound),
            }
        }
        Ok(Target::Search(rt, p)) => search(rt, &p, store, dev),
    }
}

fn search(rt: Rt, p: &Params, store: &Store, dev: &[DeviceObs]) -> Reply {
    let mut all = collect(rt, store, dev, p);
    if let Some((_, desc)) = p.sort {
        // Stable; a match with no stamp goes last in both directions.
        all.sort_by(|a, b| match (&a.when, &b.when) {
            (Some(x), Some(y)) if desc => y.cmp(x),
            (Some(x), Some(y)) => x.cmp(y),
            (Some(_), None) => core::cmp::Ordering::Less,
            (None, Some(_)) => core::cmp::Ordering::Greater,
            (None, None) => core::cmp::Ordering::Equal,
        });
    }
    let total = all.len();
    let take = p.count.unwrap_or(MAX_ENTRIES).min(MAX_ENTRIES);
    let offset = p.offset.unwrap_or(0).min(total);
    let page = all.get(offset..).unwrap_or(&[]);
    let page = page.get(..take.min(page.len())).unwrap_or(&[]);
    let end = offset + page.len();

    let mut j = J::new();
    j.obj();
    j.s("resourceType", "Bundle");
    j.s("type", "searchset");
    j.num("total", total);
    // Paging links, rebuilt from the PARSED parameters (never the request
    // text).  The stores are RAM rings that change between two requests, so
    // a page is a view of that moment, not of a kept result set.
    j.key("link");
    j.arr();
    let mut link = |j: &mut J, rel: &str, at: usize| {
        j.obj();
        j.s("relation", rel);
        j.s("url", &search_url(rt, p, at));
        j.end_obj();
    };
    link(&mut j, "self", offset);
    if offset > 0 && take > 0 {
        link(&mut j, "previous", offset.saturating_sub(take));
    }
    if end < total && take > 0 {
        link(&mut j, "next", end);
    }
    j.end_arr();
    j.key("entry");
    j.arr();
    let mut sent = 0;
    let mut entry = |j: &mut J, body: &[u8], mode: &str| {
        j.obj();
        j.key("resource");
        j.comma = false;
        j.splice(body);
        j.key("search");
        j.obj();
        j.s("mode", mode);
        j.end_obj();
        j.end_obj();
    };
    for h in page {
        entry(&mut j, &h.body, "match");
        sent += 1;
    }
    if p.include_patient {
        let mut seen: Vec<&str> = Vec::new();
        for pid in page.iter().filter_map(|h| h.patient.as_deref()) {
            if seen.contains(&pid) {
                continue;
            }
            seen.push(pid);
            let want = Params {
                id: Some(String::from(pid)),
                ..Params::default()
            };
            if let Some(pat) = collect(Rt::Patient, store, dev, &want).into_iter().next() {
                entry(&mut j, &pat.body, "include");
                sent += 1;
            }
        }
    }
    j.end_arr();
    j.end_obj();
    Reply {
        status: Status::Ok,
        body: j.buf,
        resources: sent,
    }
}

fn percent_encode(s: &str, out: &mut String) {
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
}

/// The search as a server-relative URL with `_offset = at`.
fn search_url(rt: Rt, p: &Params, at: usize) -> String {
    let mut u = String::from("/fhir/");
    u.push_str(rt.name());
    let mut sep = '?';
    let mut add = |u: &mut String, k: &str, v: &str| {
        u.push(sep);
        sep = '&';
        u.push_str(k);
        u.push('=');
        percent_encode(v, u);
    };
    let tok = |t: &Token| match &t.system {
        Some(sys) => {
            let mut v = sys.clone();
            v.push('|');
            v.push_str(&t.code);
            v
        }
        None => t.code.clone(),
    };
    let mut n = String::new();
    if let Some(id) = &p.id {
        add(&mut u, "_id", id);
    }
    if let Some(id) = &p.patient {
        add(&mut u, "patient", id);
    }
    if let Some(t) = &p.identifier {
        add(&mut u, "identifier", &tok(t));
    }
    if let Some(t) = &p.category {
        add(&mut u, "category", &tok(t));
    }
    if let Some(t) = &p.code {
        add(&mut u, "code", &tok(t));
    }
    if let Some((k, desc)) = p.sort {
        if desc {
            n.push('-');
        }
        n.push_str(k.name());
        add(&mut u, "_sort", &n);
    }
    if p.include_patient {
        n.clear();
        n.push_str(rt.name());
        n.push_str(":patient");
        add(&mut u, "_include", &n);
    }
    if let Some(c) = p.count {
        n.clear();
        let _ = write!(n, "{c}");
        add(&mut u, "_count", &n);
    }
    if at > 0 {
        n.clear();
        let _ = write!(n, "{at}");
        add(&mut u, "_offset", &n);
    }
    u
}

/// The `rest.resource` entries of the CapabilityStatement for the four
/// types, each a JSON object, comma-separated, with NO leading or trailing
/// comma.  Listed only by a build that registered the routes.
#[must_use]
pub fn capability_resources() -> Vec<u8> {
    let params: [(Rt, &[(&str, &str)]); 4] = [
        (Rt::Patient, &[("_id", "token"), ("identifier", "token")]),
        (Rt::Encounter, &[("_id", "token"), ("patient", "reference")]),
        (
            Rt::Observation,
            &[
                ("_id", "token"),
                ("patient", "reference"),
                ("category", "token"),
                ("code", "token"),
            ],
        ),
        (
            Rt::ServiceRequest,
            &[
                ("_id", "token"),
                ("patient", "reference"),
                ("code", "token"),
            ],
        ),
    ];
    let mut j = J::new();
    for (rt, sp) in params {
        j.obj();
        j.s("type", rt.name());
        j.key("supportedProfile");
        j.arr();
        j.val_s(rt.profile());
        j.end_arr();
        j.key("interaction");
        j.arr();
        for code in ["read", "search-type"] {
            j.obj();
            j.s("code", code);
            j.end_obj();
        }
        j.end_arr();
        j.key("searchParam");
        j.arr();
        for (name, kind) in sp {
            j.obj();
            j.s("name", name);
            j.s("type", kind);
            j.end_obj();
        }
        j.end_arr();
        if rt != Rt::Patient {
            j.key("searchInclude");
            j.arr();
            let mut inc = String::from(rt.name());
            inc.push_str(":patient");
            j.val_s(&inc);
            j.end_arr();
        }
        j.key("operation");
        j.arr();
        j.obj();
        j.s("name", "validate");
        j.s(
            "definition",
            "http://hl7.org/fhir/OperationDefinition/Resource-validate",
        );
        j.end_obj();
        j.end_arr();
        j.end_obj();
    }
    j.buf
}

// ── $validate ───────────────────────────────────────────────────────────────

/// One finding; both strings are fixed text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Issue {
    pub expression: &'static str,
    pub text: &'static str,
}

/// At most this many issues are reported for one resource.
pub const MAX_ISSUES: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    /// The body is not something the operation takes (HTTP 400).
    Rejected(&'static str),
    /// Validation ran; empty = the resource meets the profile's required
    /// elements as this device reads them.
    Issues(Vec<Issue>),
}

struct Ck {
    issues: Vec<Issue>,
}

impl Ck {
    fn add(&mut self, expression: &'static str, text: &'static str) {
        if self.issues.len() < MAX_ISSUES {
            self.issues.push(Issue { expression, text });
        }
    }

    fn code_in(&mut self, v: &Value, key: &str, set: &[&str], expr: &'static str) {
        match v.get(key).and_then(Value::as_str) {
            Some(s) if set.contains(&s) => {}
            Some(_) => self.add(expr, "The code is not in the required value set."),
            None => self.add(expr, "A required element is missing."),
        }
    }

    fn reference(&mut self, v: &Value, key: &str, expr: &'static str) {
        let ok = v
            .get(key)
            .and_then(|s| s.get("reference"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if !ok {
            self.add(expr, "A required reference is missing.");
        }
    }

    /// A CodeableConcept with a coding (that has a code) or a text.
    fn concept(&mut self, v: Option<&Value>, expr: &'static str) {
        if !v.is_some_and(concept_ok) {
            self.add(
                expr,
                "A required coded element is missing or has neither a coding nor a text.",
            );
        }
    }
}

fn concept_ok(c: &Value) -> bool {
    let coded = c.get("coding").and_then(Value::as_arr).is_some_and(|a| {
        a.iter().any(|x| {
            x.get("code")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        })
    });
    coded
        || c.get("text")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
}

fn has_coding(c: &Value, system: &str, code: &str) -> bool {
    c.get("coding").and_then(Value::as_arr).is_some_and(|a| {
        a.iter().any(|x| {
            x.get("system").and_then(Value::as_str) == Some(system)
                && x.get("code").and_then(Value::as_str) == Some(code)
        })
    })
}

fn has_dar_extension(v: &Value) -> bool {
    v.get("extension").and_then(Value::as_arr).is_some_and(|a| {
        a.iter()
            .any(|e| e.get("url").and_then(Value::as_str) == Some(EXT_DAR))
    })
}

fn date_ok(s: &str) -> bool {
    let b = s.as_bytes();
    let digits = |r: core::ops::Range<usize>| b.get(r).is_some_and(all_digits);
    match b.len() {
        4 => digits(0..4),
        7 => digits(0..4) && b.get(4) == Some(&b'-') && digits(5..7),
        10 => {
            digits(0..4)
                && b.get(4) == Some(&b'-')
                && digits(5..7)
                && b.get(7) == Some(&b'-')
                && digits(8..10)
        }
        _ => false,
    }
}

const OBS_STATUS: &[&str] = &[
    "registered",
    "preliminary",
    "final",
    "amended",
    "corrected",
    "cancelled",
    "entered-in-error",
    "unknown",
];
const ENC_STATUS: &[&str] = &[
    "planned",
    "arrived",
    "triaged",
    "in-progress",
    "onleave",
    "finished",
    "cancelled",
    "entered-in-error",
    "unknown",
];
const REQ_STATUS: &[&str] = &[
    "draft",
    "active",
    "on-hold",
    "revoked",
    "completed",
    "entered-in-error",
    "unknown",
];
const REQ_INTENT: &[&str] = &[
    "proposal",
    "plan",
    "directive",
    "order",
    "original-order",
    "reflex-order",
    "filler-order",
    "instance-order",
    "option",
];

fn check_patient(root: &Value, ck: &mut Ck) {
    match root.get("identifier").and_then(Value::as_arr) {
        Some(a) if !a.is_empty() => {
            let ok = a.iter().all(|i| {
                let has = |k: &str| {
                    i.get(k)
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                };
                has("system") && has("value")
            });
            if !ok {
                ck.add(
                    "Patient.identifier",
                    "Every identifier needs a system and a value.",
                );
            }
        }
        _ => ck.add("Patient.identifier", "A required element is missing."),
    }
    match root.get("name").and_then(Value::as_arr) {
        Some(a) if !a.is_empty() => {
            let ok = a.iter().all(|n| {
                n.get("family").and_then(Value::as_str).is_some()
                    || n.get("given").and_then(Value::as_arr).is_some()
                    || has_dar_extension(n)
            });
            if !ok {
                ck.add(
                    "Patient.name",
                    "Every name needs a family name, a given name or a data-absent-reason.",
                );
            }
        }
        _ => ck.add("Patient.name", "A required element is missing."),
    }
    ck.code_in(
        root,
        "gender",
        &["male", "female", "other", "unknown"],
        "Patient.gender",
    );
    if let Some(d) = root.get("birthDate") {
        if !d.as_str().is_some_and(date_ok) {
            ck.add("Patient.birthDate", "The value is not a FHIR date.");
        }
    }
}

fn check_encounter(root: &Value, ck: &mut Ck) {
    ck.code_in(root, "status", ENC_STATUS, "Encounter.status");
    let class_ok = root
        .get("class")
        .and_then(|c| c.get("code"))
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if !class_ok {
        ck.add("Encounter.class", "A required element is missing.");
    }
    match root.get("type").and_then(Value::as_arr) {
        Some(a) if !a.is_empty() && a.iter().all(concept_ok) => {}
        _ => ck.add(
            "Encounter.type",
            "A required coded element is missing or has neither a coding nor a text.",
        ),
    }
    ck.reference(root, "subject", "Encounter.subject");
}

fn check_observation(root: &Value, ck: &mut Ck) {
    ck.code_in(root, "status", OBS_STATUS, "Observation.status");
    let lab = root
        .get("category")
        .and_then(Value::as_arr)
        .is_some_and(|a| {
            a.iter()
                .any(|c| has_coding(c, SYS_OBS_CATEGORY, "laboratory"))
        });
    if !lab {
        ck.add(
            "Observation.category",
            "The laboratory category is required by this profile.",
        );
    }
    ck.concept(root.get("code"), "Observation.code");
    ck.reference(root, "subject", "Observation.subject");
    let has_value = root.as_obj().is_some_and(|o| {
        o.iter().any(|(k, _)| {
            k.starts_with("value")
                || k == "dataAbsentReason"
                || k == "component"
                || k == "hasMember"
        })
    });
    if !has_value {
        ck.add(
            "Observation",
            "A value, a data-absent-reason, a component or a member is required.",
        );
    }
}

fn check_service_request(root: &Value, ck: &mut Ck) {
    ck.code_in(root, "status", REQ_STATUS, "ServiceRequest.status");
    ck.code_in(root, "intent", REQ_INTENT, "ServiceRequest.intent");
    ck.concept(root.get("code"), "ServiceRequest.code");
    ck.reference(root, "subject", "ServiceRequest.subject");
}

/// Check a posted resource of type `rt` against the required elements of
/// its US Core profile.  Stores nothing, echoes nothing.
#[must_use]
pub fn validate(rt: Rt, body: &[u8]) -> Checked {
    let Ok(text) = core::str::from_utf8(body) else {
        return Checked::Rejected("The body is not UTF-8 text.");
    };
    let root = match json_lite::parse(text) {
        Ok(v) => v,
        Err(json_lite::JsonError::DepthExceeded) => {
            return Checked::Rejected("The JSON is nested too deeply.");
        }
        Err(_) => return Checked::Rejected("The body is not valid JSON."),
    };
    if root.as_obj().is_none() {
        return Checked::Rejected("The body is not a JSON object.");
    }
    if root.get("resourceType").and_then(Value::as_str) != Some(rt.name()) {
        return Checked::Rejected("The resourceType is not the one this endpoint validates.");
    }
    let mut ck = Ck { issues: Vec::new() };
    match rt {
        Rt::Patient => check_patient(&root, &mut ck),
        Rt::Encounter => check_encounter(&root, &mut ck),
        Rt::Observation => check_observation(&root, &mut ck),
        Rt::ServiceRequest => check_service_request(&root, &mut ck),
    }
    Checked::Issues(ck.issues)
}

/// The OperationOutcome for a [`validate`] result, and whether the request
/// was rejected (HTTP 400) rather than checked (HTTP 200).
#[must_use]
pub fn validation_outcome(c: &Checked) -> (bool, Vec<u8>) {
    match c {
        Checked::Rejected(text) => (true, outcome("error", "invalid", text)),
        Checked::Issues(issues) if issues.is_empty() => (
            false,
            outcome(
                "information",
                "informational",
                "The resource holds the elements the profile requires.",
            ),
        ),
        Checked::Issues(issues) => {
            let mut j = J::new();
            j.obj();
            j.s("resourceType", "OperationOutcome");
            j.key("issue");
            j.arr();
            for i in issues {
                j.obj();
                j.s("severity", "error");
                j.s("code", "invariant");
                j.s("diagnostics", i.text);
                j.key("expression");
                j.arr();
                j.val_s(i.expression);
                j.end_arr();
                j.end_obj();
            }
            j.end_arr();
            j.end_obj();
            (false, j.buf)
        }
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::super::hl7_msg::parse;
    use super::*;

    fn feed(s: &mut Store, mtype: &str, rest: &str) {
        let m = format!("MSH|^~\\&|S|F|R|G|20261212||{mtype}|C|P|2.5\r{rest}");
        let t = parse(m.as_bytes()).expect("parse").expect("processed");
        s.apply(t, 1000);
    }

    fn sample() -> Store {
        let mut s = Store::new();
        feed(
            &mut s,
            "ADT^A01",
            "EVN|A01|20261212\rPID|1||M100^^^HOSP^MR||Doe^Jane||19800229|F\rPV1|1|I|ICU^2^B^MAIN||||||||||||||||V77\r",
        );
        feed(
            &mut s,
            "ADT^A01",
            "PID|1||M200^^^HOSP^MR\rPV1|1||WARD^1^A\r",
        );
        feed(
            &mut s,
            "ORM^O01",
            "PID|1||M100^^^HOSP^MR\rORC|NW|P1|F1\rOBR|1|P1|F1|2345-7^Glucose^LN||20261212\rORC|NW|P2\r",
        );
        feed(
            &mut s,
            "ORU^R01",
            "PID|1||M100^^^HOSP^MR\rOBR|1|P1|F1|2345-7^Glucose^LN\rOBX|1|NM|2345-7^Glucose^LN||5.4|mmol/L|3.9-5.6|N|||F|||20261212093000+0100\rOBX|2|ST|LOCAL1^Note^L||see \"chart\"\\\\||||||P\r",
        );
        feed(
            &mut s,
            "ORU^R01",
            "PID|1||M300^^^HOSP^MR\rOBR|1|||2345-7^Glucose^LN\rOBX|1|NM|2345-7^Glucose^LN||7.1|mmol/L|||||F\r",
        );
        s
    }

    fn dev() -> Vec<DeviceObs> {
        vec![DeviceObs {
            agent: 0xABCD,
            number: 7,
            code: 19384,
            code_name: "SpO2",
            unit: 544,
            unit_name: "%",
            value: String::from("97"),
            date: Some(String::from("2026-12-12")),
        }]
    }

    fn get(path: &str, s: &Store) -> (Status, Value, usize) {
        let r = answer(path.as_bytes(), s, &dev());
        let text = core::str::from_utf8(&r.body).expect("utf8");
        (
            r.status,
            json_lite::parse(text).expect("valid JSON"),
            r.resources,
        )
    }

    fn entries(v: &Value) -> Vec<&Value> {
        v.get("entry")
            .and_then(Value::as_arr)
            .expect("entry")
            .iter()
            .map(|e| e.get("resource").expect("resource"))
            .collect()
    }

    fn profile_of(r: &Value) -> Option<&str> {
        r.get("meta")?.get("profile")?.as_arr()?.first()?.as_str()
    }

    #[test]
    fn timestamps() {
        assert_eq!(ts_to_fhir("2026", false).as_deref(), Some("2026"));
        assert_eq!(ts_to_fhir("202612", false).as_deref(), Some("2026-12"));
        assert_eq!(
            ts_to_fhir("20261212093000", false).as_deref(),
            Some("2026-12-12")
        );
        assert_eq!(
            ts_to_fhir("20261212093000.123-0500", false).as_deref(),
            Some("2026-12-12T09:30:00-05:00")
        );
        assert_eq!(
            ts_to_fhir("202612120930+0100", true).as_deref(),
            Some("2026-12-12")
        );
        assert_eq!(ts_to_fhir("19800229", true).as_deref(), Some("1980-02-29"));
        for bad in [
            "",
            "20261301",
            "20260230",
            "2026121",
            "x",
            "20261212250000+0000",
            "19000229",
        ] {
            assert_eq!(ts_to_fhir(bad, false), None, "{bad}");
        }
    }

    #[test]
    fn patient_search_and_read() {
        let s = sample();
        let (st, b, n) = get("/fhir/Patient", &s);
        assert_eq!(st, Status::Ok);
        // Two census patients and one named only by a result.
        assert_eq!(n, 3);
        assert_eq!(b.get("total"), Some(&Value::Num(3.0)));

        let (_, b, n) = get("/fhir/Patient?identifier=M100", &s);
        assert_eq!(n, 1);
        let p = entries(&b)[0];
        assert_eq!(profile_of(p), Some(PROFILE_PATIENT));
        assert_eq!(p.get("gender").and_then(Value::as_str), Some("female"));
        assert_eq!(
            p.get("birthDate").and_then(Value::as_str),
            Some("1980-02-29")
        );
        let id = p.get("id").and_then(Value::as_str).expect("id").to_string();

        let (st, r, n) = get(&format!("/fhir/Patient/{id}"), &s);
        assert_eq!((st, n), (Status::Ok, 1));
        assert_eq!(r.get("id").and_then(Value::as_str), Some(id.as_str()));

        // System-qualified identifier: the right system matches, another does not.
        let sys = "urn:nexusai:hl7v2:assigning-authority:HOSP";
        let (_, _, n) = get(&format!("/fhir/Patient?identifier={sys}%7CM100"), &s);
        assert_eq!(n, 1);
        let (_, _, n) = get("/fhir/Patient?identifier=urn:other%7CM100", &s);
        assert_eq!(n, 0);

        assert_eq!(
            get("/fhir/Patient/p-0000000000000000", &s).0,
            Status::NotFound
        );
    }

    #[test]
    fn patient_without_demographics_claims_what_it_has() {
        let s = sample();
        // Census patient with no name and no sex: unknown forms, profile kept.
        let (_, b, _) = get("/fhir/Patient?identifier=M200", &s);
        let p = entries(&b)[0];
        assert_eq!(profile_of(p), Some(PROFILE_PATIENT));
        assert_eq!(p.get("gender").and_then(Value::as_str), Some("unknown"));
        // Patient named only by a result: identifier only, no profile.
        let (_, b, _) = get("/fhir/Patient?identifier=M300", &s);
        let p = entries(&b)[0];
        assert_eq!(profile_of(p), None);
        assert!(p.get("name").is_none());
    }

    #[test]
    fn observations_filter_by_patient_category_code() {
        let s = sample();
        let (_, b, _) = get("/fhir/Patient?identifier=M100", &s);
        let pid = entries(&b)[0]
            .get("id")
            .and_then(Value::as_str)
            .expect("id")
            .to_string();

        // No filter: three result rows and one device measurement.
        assert_eq!(get("/fhir/Observation", &s).2, 4);
        // One patient: that patient's two rows, never the device row.
        let (_, b, n) = get(&format!("/fhir/Observation?patient=Patient/{pid}"), &s);
        assert_eq!(n, 2);
        for o in entries(&b) {
            let subj = o
                .get("subject")
                .and_then(|s| s.get("reference"))
                .and_then(Value::as_str);
            assert_eq!(subj, Some(format!("Patient/{pid}").as_str()));
        }
        // Laboratory: only the LOINC-coded row.
        let (_, b, n) = get(
            &format!("/fhir/Observation?patient={pid}&category=laboratory"),
            &s,
        );
        assert_eq!(n, 1);
        let o = entries(&b)[0];
        assert_eq!(profile_of(o), Some(PROFILE_OBSERVATION_LAB));
        assert_eq!(
            o.get("effectiveDateTime").and_then(Value::as_str),
            Some("2026-12-12T09:30:00+01:00")
        );
        let q = o.get("valueQuantity").expect("quantity");
        assert_eq!(q.get("unit").and_then(Value::as_str), Some("mmol/L"));
        // Code with the LOINC system.
        let (_, _, n) = get("/fhir/Observation?code=http://loinc.org%7C2345-7", &s);
        assert_eq!(n, 2);
        let (_, _, n) = get("/fhir/Observation?code=LOCAL1", &s);
        assert_eq!(n, 1);
        // Another category matches nothing rather than everything.
        assert_eq!(get("/fhir/Observation?category=vital-signs", &s).2, 0);
    }

    #[test]
    fn sender_text_stays_inside_its_string() {
        let s = sample();
        let (_, b, _) = get("/fhir/Observation?code=LOCAL1", &s);
        let o = entries(&b)[0];
        // The quote and backslash the sender put in OBX-5 came back as text.
        assert_eq!(
            o.get("valueString").and_then(Value::as_str),
            Some("see \"chart\"\\\\")
        );
        assert_eq!(profile_of(o), None);
        assert_eq!(o.get("status").and_then(Value::as_str), Some("preliminary"));
    }

    #[test]
    fn device_measurement_has_no_patient_and_no_profile() {
        let s = Store::new();
        let (_, b, n) = get("/fhir/Observation", &s);
        assert_eq!(n, 1);
        let o = entries(&b)[0];
        assert_eq!(profile_of(o), None);
        assert!(o.get("subject").is_none());
        assert_eq!(
            o.get("id").and_then(Value::as_str),
            Some("d-000000000000abcd-7")
        );
        let (st, _, _) = get("/fhir/Observation/d-000000000000abcd-7", &s);
        assert_eq!(st, Status::Ok);
        let (_, _, n) = get(
            "/fhir/Observation?code=urn:iso:std:iso:11073:10101%7C19384",
            &s,
        );
        assert_eq!(n, 1);
    }

    #[test]
    fn orders_and_encounters() {
        let s = sample();
        let (_, b, n) = get("/fhir/ServiceRequest", &s);
        assert_eq!(n, 2);
        let rs = entries(&b);
        assert_eq!(profile_of(rs[0]), Some(PROFILE_SERVICE_REQUEST));
        assert_eq!(
            rs[0].get("occurrenceDateTime").and_then(Value::as_str),
            Some("2026-12-12")
        );
        // The ORC with no OBR has no code, so it claims nothing.
        assert_eq!(profile_of(rs[1]), None);
        assert!(rs[1].get("code").is_none());

        let (_, b, n) = get("/fhir/Encounter", &s);
        assert_eq!(n, 2);
        let with_class: Vec<_> = entries(&b)
            .into_iter()
            .filter(|e| profile_of(e) == Some(PROFILE_ENCOUNTER))
            .collect();
        assert_eq!(with_class.len(), 1);
        let class = with_class[0].get("class").expect("class");
        assert_eq!(class.get("code").and_then(Value::as_str), Some("IMP"));
    }

    #[test]
    fn every_claimed_profile_passes_the_checker() {
        let s = sample();
        let mut claimed = 0;
        for rt in Rt::ALL {
            let r = answer(format!("/fhir/{}", rt.name()).as_bytes(), &s, &dev());
            let text = core::str::from_utf8(&r.body).expect("utf8");
            let b = json_lite::parse(text).expect("json");
            for res in entries(&b) {
                let Some(id) = res.get("id").and_then(Value::as_str) else {
                    panic!("no id");
                };
                let one = answer(format!("/fhir/{}/{id}", rt.name()).as_bytes(), &s, &dev());
                assert_eq!(one.status, Status::Ok);
                let verdict = validate(rt, &one.body);
                if profile_of(res).is_some() {
                    claimed += 1;
                    assert_eq!(verdict, Checked::Issues(Vec::new()), "{}/{id}", rt.name());
                } else {
                    // Unclaimed resources are exactly the ones that fail.
                    assert!(
                        matches!(&verdict, Checked::Issues(i) if !i.is_empty()),
                        "{}/{id} claims nothing but passes",
                        rt.name()
                    );
                }
            }
        }
        // Patient x2, Encounter x1, Observation x2, ServiceRequest x1.
        assert_eq!(claimed, 6);
    }

    #[test]
    fn requests_are_refused_not_widened() {
        let s = sample();
        for bad in [
            "/fhir/Observation?subject:Patient.name=x",
            "/fhir/Patient?patient=p-1",
            "/fhir/Observation?patient=a&patient=b",
            "/fhir/Observation?patient=..%2F",
            "/fhir/Observation?_count=many",
            "/fhir/Patient?_format=xml",
            "/fhir/Patient?identifier=",
            "/fhir/Patient?identifier=%zz",
            "/fhir/Patient/p-1?identifier=M100",
        ] {
            let (st, b, n) = get(bad, &s);
            assert_eq!(st, Status::BadRequest, "{bad}");
            assert_eq!(n, 0);
            assert_eq!(
                b.get("resourceType").and_then(Value::as_str),
                Some("OperationOutcome")
            );
        }
        for missing in [
            "/fhir/Device",
            "/fhir/Patient/a/b",
            "/fhir/Patient/bad_id",
            "/other/Patient",
        ] {
            assert_eq!(get(missing, &s).0, Status::NotFound, "{missing}");
        }
        // `_count` only lowers; total still says how many matched.
        let (_, b, n) = get("/fhir/Observation?_count=1&_format=json", &s);
        assert_eq!(n, 1);
        assert_eq!(b.get("total"), Some(&Value::Num(4.0)));
    }

    fn link<'a>(b: &'a Value, rel: &str) -> Option<&'a str> {
        b.get("link")?
            .as_arr()?
            .iter()
            .find(|l| l.get("relation").and_then(Value::as_str) == Some(rel))?
            .get("url")?
            .as_str()
    }

    #[test]
    fn pages_follow_next_links_to_the_end() {
        let s = sample();
        let mut url = String::from("/fhir/Observation?_count=1&_sort=-date");
        let mut ids = Vec::new();
        let mut stamps = Vec::new();
        for _ in 0..8 {
            let (st, b, n) = get(&url, &s);
            assert_eq!(st, Status::Ok, "{url}");
            assert_eq!(n, 1);
            assert_eq!(b.get("total"), Some(&Value::Num(4.0)));
            let e = entries(&b);
            let r = e.first().expect("one entry");
            ids.push(String::from(
                r.get("id").and_then(Value::as_str).expect("id"),
            ));
            stamps.push(
                r.get("effectiveDateTime")
                    .and_then(Value::as_str)
                    .map(|t| t.get(..10).unwrap_or(t).replace('-', "")),
            );
            match link(&b, "next") {
                Some(next) => url = String::from(next),
                None => break,
            }
        }
        assert_eq!(ids.len(), 4);
        let mut uniq = ids.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), 4);
        // Descending by day, the unstamped ones last.
        let firsts: Vec<_> = stamps.iter().take_while(|s| s.is_some()).collect();
        assert!(firsts.windows(2).all(|w| w[0] >= w[1]), "{stamps:?}");
        assert!(stamps.iter().skip(firsts.len()).all(Option::is_none));
        // The last page links back, and an offset past the end is empty.
        let (_, b, _) = get(&url, &s);
        assert!(link(&b, "previous").is_some());
        let (_, b, n) = get("/fhir/Observation?_offset=99", &s);
        assert_eq!(n, 0);
        assert!(link(&b, "next").is_none());
    }

    #[test]
    fn include_adds_each_patient_once_and_links_keep_the_search() {
        let s = sample();
        let (st, b, n) = get(
            "/fhir/Observation?code=http://loinc.org%7C2345-7&_include=Observation:patient&_count=1",
            &s,
        );
        assert_eq!(st, Status::Ok);
        let modes: Vec<_> = b
            .get("entry")
            .and_then(Value::as_arr)
            .expect("entry")
            .iter()
            .map(|e| {
                (
                    e.get("search")
                        .and_then(|m| m.get("mode"))
                        .and_then(Value::as_str),
                    e.get("resource")
                        .and_then(|r| r.get("resourceType"))
                        .and_then(Value::as_str),
                )
            })
            .collect();
        assert_eq!(
            modes,
            [
                (Some("match"), Some("Observation")),
                (Some("include"), Some("Patient"))
            ]
        );
        assert_eq!(n, 2);
        assert_eq!(
            link(&b, "self"),
            Some("/fhir/Observation?code=http%3A%2F%2Floinc.org%7C2345-7&_include=Observation%3Apatient&_count=1")
        );
        for bad in [
            "/fhir/Observation?_sort=value",
            "/fhir/Observation?_sort=occurrence",
            "/fhir/Patient?_sort=date",
            "/fhir/Observation?_include=Encounter:patient",
            "/fhir/Observation?_include=Observation:performer",
            "/fhir/Patient?_include=Patient:organization",
            "/fhir/Observation?_offset=-1",
            "/fhir/Observation/r-1?_offset=1",
        ] {
            assert_eq!(get(bad, &s).0, Status::BadRequest, "{bad}");
        }
    }

    #[test]
    fn validate_reports_fixed_text_only() {
        let secret = "ZZ-SECRET-NAME";
        let body = format!(
            r#"{{"resourceType":"Patient","name":[{{"text":"{secret}"}}],"gender":"{secret}","birthDate":"12/12/2026"}}"#
        );
        let c = validate(Rt::Patient, body.as_bytes());
        let Checked::Issues(issues) = &c else {
            panic!("rejected");
        };
        let where_: Vec<_> = issues.iter().map(|i| i.expression).collect();
        assert_eq!(
            where_,
            [
                "Patient.identifier",
                "Patient.name",
                "Patient.gender",
                "Patient.birthDate"
            ]
        );
        let (rejected, out) = validation_outcome(&c);
        assert!(!rejected);
        let text = core::str::from_utf8(&out).expect("utf8");
        assert!(!text.contains(secret));
        json_lite::parse(text).expect("json");

        assert!(matches!(
            validate(Rt::Observation, body.as_bytes()),
            Checked::Rejected(_)
        ));
        assert!(matches!(
            validate(Rt::Patient, b"[1]"),
            Checked::Rejected(_)
        ));
        assert!(matches!(
            validate(Rt::Patient, &[0xFF, 0xFE]),
            Checked::Rejected(_)
        ));
        let (rejected, _) = validation_outcome(&Checked::Rejected("x"));
        assert!(rejected);
    }

    #[test]
    fn capability_fragment_is_json_and_lists_four_types() {
        let mut wrapped = Vec::from(&b"["[..]);
        wrapped.extend_from_slice(&capability_resources());
        wrapped.push(b']');
        let v = json_lite::parse(core::str::from_utf8(&wrapped).expect("utf8")).expect("json");
        let types: Vec<_> = v
            .as_arr()
            .expect("array")
            .iter()
            .filter_map(|r| r.get("type").and_then(Value::as_str))
            .collect();
        assert_eq!(
            types,
            ["Patient", "Encounter", "Observation", "ServiceRequest"]
        );
    }
}
