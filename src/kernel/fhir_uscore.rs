//! Patient data over FHIR, shaped to US Core (2026-12-12).  Pure leaf over
//! `hl7_msg` / `hl7_store`: no clock, no I/O, no lock.  The glue
//! (`fhir_uscore_svc`) owns the routes, the scope check and the audit row.
//!
//! What is served, read-only, from what the HL7 v2 listener keeps in RAM:
//!
//!   census location      -> Patient + Encounter
//!   discharged stay      -> Patient + Encounter (finished)
//!   order row (ORC/OBR)  -> ServiceRequest
//!   result row (OBX)     -> Observation, and the report's Specimen
//!   whoever and whatever those name -> Practitioner, Organization, Location
//!   the message each row came from  -> Provenance
//!   11073 measurement    -> Observation (no patient: an agent is not bound
//!                           to one, so it never claims a US Core profile)
//!
//! THE CLAIM, exactly: a resource carries a US Core profile URL in
//! `meta.profile` only when it holds every element that profile requires,
//! and [`validate`] is the same rule set turned on a posted resource.  The
//! rule set is this file's reading of US Core [`US_CORE_VERSION`].  Since
//! 2026-12-22 the output is also checked from outside, with synthetic data:
//! `make test-fhir-validator` (the HL7 validator) and `make
//! test-fhir-inferno` (five groups of the Inferno US Core kit, with the
//! gaps that remain listed in `tools/fhir_check/inferno_known.json`).  The
//! CapabilityStatement names us-core-server in `instantiates` (owner
//! decision 2026-12-22, `docs/superpowers/specs/2026-12-22-us-core-gap-
//! closure-design.md`).  That is a self-declaration: there is no SMART App
//! Launch, and nothing here may be called certified.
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
//! - The sender's words for a code go into `text`.  `Coding.display` of a
//!   published system must be that system's own wording, which the device
//!   does not hold, so it is left out there.
//! - A LOINC vital-sign code (heart rate, SpO2, ...) in an ORU is category
//!   `vital-signs`, never laboratory, and claims no profile: FHIR's own
//!   vital-signs profile also needs a time and a UCUM unit, which only the
//!   sender can give.
//! - Dates without a zone are compared as UTC days in a date search.
//! - Provenance, Practitioner, Organization and Location are not stored:
//!   they are built on request from the rows that name them, and go with
//!   those rows.  What cannot be stated is left out: a provider without an
//!   identifier and a family name is only a `display`, a message without
//!   MSH-4 or a usable time has no Provenance.
//! - A page ends at [`PAGE_BYTES`], whatever `_count` asked for: a response
//!   the TLS buffer cannot hold closes the connection.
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

use super::hl7_msg::{
    Address, AdtEvent, Coded, PatientId, Person, Phone, PhoneUse, Source, Txt, Visit, RACES,
};
use super::hl7_store::{Bed, OrderRow, ResultRow, SpecimenRow, Store};
use crate::kernel::json_lite::{self, Value};
use crate::kernel::time_civil;

/// The US Core release the element rules were read from.
pub const US_CORE_VERSION: &str = "6.1.0";

pub const PROFILE_PATIENT: &str = "http://hl7.org/fhir/us/core/StructureDefinition/us-core-patient";
pub const PROFILE_ENCOUNTER: &str =
    "http://hl7.org/fhir/us/core/StructureDefinition/us-core-encounter";
pub const PROFILE_OBSERVATION_LAB: &str =
    "http://hl7.org/fhir/us/core/StructureDefinition/us-core-observation-lab";
pub const PROFILE_SERVICE_REQUEST: &str =
    "http://hl7.org/fhir/us/core/StructureDefinition/us-core-servicerequest";
pub const PROFILE_PRACTITIONER: &str =
    "http://hl7.org/fhir/us/core/StructureDefinition/us-core-practitioner";
pub const PROFILE_ORGANIZATION: &str =
    "http://hl7.org/fhir/us/core/StructureDefinition/us-core-organization";
pub const PROFILE_LOCATION: &str =
    "http://hl7.org/fhir/us/core/StructureDefinition/us-core-location";
pub const PROFILE_SPECIMEN: &str =
    "http://hl7.org/fhir/us/core/StructureDefinition/us-core-specimen";
pub const PROFILE_PROVENANCE: &str =
    "http://hl7.org/fhir/us/core/StructureDefinition/us-core-provenance";
const EXT_RACE: &str = "http://hl7.org/fhir/us/core/StructureDefinition/us-core-race";
const EXT_ETHNICITY: &str = "http://hl7.org/fhir/us/core/StructureDefinition/us-core-ethnicity";
const SYS_CDC_RACE: &str = "urn:oid:2.16.840.1.113883.6.238";
const SYS_LANGUAGE: &str = "urn:ietf:bcp:47";
const SYS_PARTICIPATION: &str = "http://terminology.hl7.org/CodeSystem/v3-ParticipationType";
const SYS_DISPOSITION: &str = "urn:nexusai:hl7v2:coding-system:HL70112";
const SYS_PROV_AGENT: &str = "http://terminology.hl7.org/CodeSystem/provenance-participant-type";
const SYS_PROV_US: &str =
    "http://hl7.org/fhir/us/core/CodeSystem/us-core-provenance-participant-type";
const SYS_NPI: &str = "http://hl7.org/fhir/sid/us-npi";
const SYS_URI: &str = "urn:ietf:rfc:3986";
const SYS_ENC_STATUS: &str = "http://hl7.org/fhir/encounter-status";
const SYS_OBS_STATUS: &str = "http://hl7.org/fhir/observation-status";
const SYS_REQ_STATUS: &str = "http://hl7.org/fhir/request-status";

const SYS_LOINC: &str = "http://loinc.org";
const SYS_OBS_CATEGORY: &str = "http://terminology.hl7.org/CodeSystem/observation-category";
const SYS_ACT_CODE: &str = "http://terminology.hl7.org/CodeSystem/v3-ActCode";
const SYS_NULL_FLAVOR: &str = "http://terminology.hl7.org/CodeSystem/v3-NullFlavor";
const SYS_V2_0004: &str = "http://terminology.hl7.org/CodeSystem/v2-0004";
/// Service sections as US Core names them (SNOMED CT).
const SYS_SNOMED: &str = "http://snomed.info/sct";
const CAT_LAB: &str = "108252007";
const CAT_IMAGING: &str = "363679005";
const SYS_UCUM: &str = "http://unitsofmeasure.org";
const SYS_V2_0203: &str = "http://terminology.hl7.org/CodeSystem/v2-0203";
const SYS_INTERPRETATION: &str =
    "http://terminology.hl7.org/CodeSystem/v3-ObservationInterpretation";
const SYS_GENDER: &str = "http://hl7.org/fhir/administrative-gender";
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
const SYS_FACILITY: &str = "urn:nexusai:hl7v2:sending-facility";
const SYS_SPECIMEN: &str = "urn:nexusai:hl7v2:specimen-number";
const SYS_VISIT: &str = "urn:nexusai:hl7v2:visit-number";

/// Most entries one search answers with (`_count` can only lower it).  The
/// stores behind it hold fewer rows than this in total.
pub const MAX_ENTRIES: usize = 1024;
/// Bytes of entries one page holds; at least one match is always sent.
/// `https` sends a response as one TLS record out of a 16384-byte buffer
/// (`tls::queue_record_bytes`), and the response headers need about 1 KiB.
pub const PAGE_BYTES: usize = 13_500;
/// Longest URL a search may be rebuilt to; a longer one is refused.
const MAX_URL: usize = 1_200;
/// Longest logical id FHIR allows.
const ID_MAX: usize = 64;

// ── Resource types ──────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rt {
    Patient,
    Encounter,
    Observation,
    ServiceRequest,
    Practitioner,
    Organization,
    Location,
    Specimen,
    Provenance,
}

impl Rt {
    pub const ALL: [Rt; 9] = [
        Rt::Patient,
        Rt::Encounter,
        Rt::Observation,
        Rt::ServiceRequest,
        Rt::Practitioner,
        Rt::Organization,
        Rt::Location,
        Rt::Specimen,
        Rt::Provenance,
    ];
    /// The types that hold a record of their own: these have a `$validate`
    /// and a Provenance.
    pub const RECORDS: [Rt; 4] = [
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
            Rt::Practitioner => "Practitioner",
            Rt::Organization => "Organization",
            Rt::Location => "Location",
            Rt::Specimen => "Specimen",
            Rt::Provenance => "Provenance",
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
            Rt::Practitioner => PROFILE_PRACTITIONER,
            Rt::Organization => PROFILE_ORGANIZATION,
            Rt::Location => PROFILE_LOCATION,
            Rt::Specimen => PROFILE_SPECIMEN,
            Rt::Provenance => PROFILE_PROVENANCE,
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
/// with no control character.  Anything else is treated as not sent, and so
/// is `""`, HL7's "delete this value".
fn txt<const N: usize>(t: &Txt<N>) -> Option<&str> {
    match t.as_str() {
        Some(s) if !s.is_empty() && s != "\"\"" && !s.chars().any(char::is_control) => Some(s),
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

fn hashed(prefix: &str, parts: &[&[u8]]) -> String {
    let mut s = String::from(prefix);
    let _ = write!(s, "{:016x}", fnv64(parts));
    s
}

/// By visit number when there is one, so that a transfer does not turn the
/// stay into another Encounter (2026-12-22); else by place.
fn encounter_id(b: &Bed) -> String {
    let v = &b.visit;
    let k = b.patient.key();
    let (auth, id) = (k.authority.as_bytes(), k.id.as_bytes());
    if v.visit_number.is_empty() {
        hashed(
            "e-",
            &[
                auth,
                id,
                v.facility.as_bytes(),
                v.poc.as_bytes(),
                v.room.as_bytes(),
                v.bed.as_bytes(),
            ],
        )
    } else {
        hashed("e-", &[auth, id, v.visit_number.as_bytes()])
    }
}

fn place(v: &Visit) -> Option<String> {
    let mut place = String::new();
    for part in [&v.facility, &v.poc, &v.room, &v.bed] {
        if let Some(t) = txt(part) {
            if !place.is_empty() {
                place.push(' ');
            }
            place.push_str(t);
        }
    }
    (!place.is_empty()).then_some(place)
}

fn location_id(v: &Visit) -> String {
    hashed(
        "l-",
        &[
            v.facility.as_bytes(),
            v.poc.as_bytes(),
            v.room.as_bytes(),
            v.bed.as_bytes(),
        ],
    )
}

/// Logical id of a provider who can be a Practitioner: US Core wants an
/// identifier and a family name.
fn practitioner_id(p: &Person) -> Option<String> {
    txt(&p.family)?;
    let id = txt(&p.id)?;
    // A number nobody vouches for is one facility's own: the name keeps two
    // people with the same one apart.
    let name: [&[u8]; 2] = if practitioner_system(p) == SYS_NO_AUTHORITY {
        [p.family.as_bytes(), p.given.as_bytes()]
    } else {
        [b"", b""]
    };
    Some(hashed(
        "pr-",
        &[
            p.authority.as_bytes(),
            p.id_type.as_bytes(),
            id.as_bytes(),
            name[0],
            name[1],
        ],
    ))
}

/// US National Provider Identifier: ten digits whose Luhn sum, with the
/// prefix 80840, is a multiple of ten.  US Core refuses any other value.
fn is_npi(s: &str) -> bool {
    if s.len() != 10 || !all_digits(s.as_bytes()) {
        return false;
    }
    let sum: u32 = s
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let d = u32::from(b - b'0');
            if i % 2 == 1 {
                d * 2 / 10 + d * 2 % 10
            } else {
                d
            }
        })
        .sum();
    (sum + 24) % 10 == 0
}

fn practitioner_system(p: &Person) -> String {
    let says_npi = |t: Option<&str>| t.is_some_and(|t| t.eq_ignore_ascii_case("NPI"));
    if (says_npi(txt(&p.id_type)) || says_npi(txt(&p.authority))) && txt(&p.id).is_some_and(is_npi)
    {
        return String::from(SYS_NPI);
    }
    txt(&p.authority).map_or_else(
        || String::from(SYS_NO_AUTHORITY),
        |a| urn_with(SYS_AUTHORITY_PREFIX, a),
    )
}

fn person_name(p: &Person) -> Option<String> {
    match (txt(&p.given), txt(&p.family)) {
        (Some(g), Some(f)) => Some([g, " ", f].concat()),
        (g, f) => g.or(f).map(String::from),
    }
}

fn organization_id(s: &Source) -> Option<String> {
    let name = txt(&s.facility)?;
    Some(hashed("org-", &[name.as_bytes(), s.oid.as_bytes()]))
}

/// When the record was handed over: MSH-7 when it is a full instant, else
/// the device's own time of receipt.
fn recorded(s: &Source) -> Option<String> {
    let sent = txt(&s.sent).and_then(|t| {
        let digits = t.bytes().take_while(u8::is_ascii_digit).count();
        // `ts_to_fhir` writes `:00` for seconds nobody sent.
        ts_to_fhir(t, false).filter(|f| digits == 14 && f.contains('T'))
    });
    sent.or_else(|| {
        let iso = time_civil::iso8601_utc(s.received_unix?);
        core::str::from_utf8(&iso).ok().map(String::from)
    })
}

fn row_id(prefix: char, seq: u64) -> String {
    let mut s = String::new();
    let _ = write!(s, "{prefix}-{seq}");
    s
}

fn device_obs_id(d: &DeviceObs) -> String {
    device_id(d.agent, d.number)
}

fn device_id(agent: u64, number: u32) -> String {
    let mut s = String::new();
    let _ = write!(s, "d-{agent:016x}-{number}");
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
    if sys.eq_ignore_ascii_case("HL70487") {
        return Some(String::from(
            "http://terminology.hl7.org/CodeSystem/v2-0487",
        ));
    }
    if sys.eq_ignore_ascii_case("SCT") {
        return Some(String::from(SYS_SNOMED));
    }
    Some(urn_with(SYS_CODING_PREFIX, sys))
}

fn is_loinc(c: &Coded) -> bool {
    txt(&c.system).is_some_and(|s| s.eq_ignore_ascii_case("LN") || s.eq_ignore_ascii_case("LOINC"))
        && txt(&c.code).is_some()
}

/// LOINC codes FHIR R4 reserves for its vital-signs profiles.
fn is_vital_sign(c: &Coded) -> bool {
    is_loinc(c)
        && matches!(
            txt(&c.code),
            Some(
                "85353-1"
                    | "9279-1"
                    | "8867-4"
                    | "2708-6"
                    | "59408-5"
                    | "8310-5"
                    | "8302-2"
                    | "9843-4"
                    | "29463-7"
                    | "39156-5"
                    | "85354-9"
                    | "8480-6"
                    | "8462-4"
                    | "8478-0"
            )
        )
}

/// A 11073-10101 code as FHIR writes it: `partition * 2^16 + code`.
fn mdc_code(partition: u32, code: u16) -> String {
    let mut c = String::new();
    let _ = write!(c, "{}", (partition << 16) | u32::from(code));
    c
}

/// Partitions of the quantities this device can name and of all units.
const MDC_PART_SCADA: u32 = 2;
const MDC_PART_DIM: u32 = 4;

/// The coded quantity of a measurement.  Only for a code the device has a
/// name for: those are all partition 2, and the store does not keep the
/// partition an agent sent with any other.
fn device_code(d: &DeviceObs) -> Option<String> {
    (d.code != 0 && !matches!(d.code_name, "" | "other" | "unknown"))
        .then(|| mdc_code(MDC_PART_SCADA, d.code))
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
            let sys = txt(&c.system).and_then(coding_system);
            if let Some(sys) = &sys {
                self.s("system", sys);
            }
            self.s("code", code);
            // `display` is the CODE SYSTEM's wording; for a published one
            // the sender's words are only `text` below.
            if let Some(t) = text.filter(|_| !sys.is_some_and(|s| s.starts_with("http"))) {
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

    /// [`J::coded`] in an array, for an element the caller knows is there.
    fn coded_list(&mut self, k: &str, c: &Coded) {
        if txt(&c.code).is_none() && txt(&c.text).is_none() {
            return;
        }
        let mut one = J::new();
        one.obj();
        one.coded("x", c);
        self.key(k);
        self.arr();
        // `{"x":` is dropped: `coded` writes a key and its value.
        self.splice(one.buf.get(5..).unwrap_or(&[]));
        self.end_arr();
    }

    /// The data-absent-reason extension of a HumanName nobody gave.
    fn name_unknown(&mut self) {
        self.key("extension");
        self.arr();
        self.obj();
        self.s("url", EXT_DAR);
        self.s("valueCode", "unknown");
        self.end_obj();
        self.end_arr();
    }

    fn reference(&mut self, k: &str, target: &str) {
        self.key(k);
        self.obj();
        self.s("reference", target);
        self.end_obj();
    }

    fn period(&mut self, k: &str, from: Option<&str>, to: Option<&str>) {
        // FHIR refuses a period that ends before it starts.
        let to = to.filter(|t| from.is_none_or(|f| in_order(f, t)));
        if from.is_none() && to.is_none() {
            return;
        }
        self.key(k);
        self.obj();
        if let Some(t) = from {
            self.s("start", t);
        }
        if let Some(t) = to {
            self.s("end", t);
        }
        self.end_obj();
    }

    fn phones<'a>(&mut self, phones: impl Iterator<Item = &'a Phone>) {
        let mut open = false;
        for t in phones {
            let Some(v) = txt(&t.value) else { continue };
            if !open {
                self.key("telecom");
                self.arr();
                open = true;
            }
            self.obj();
            self.s("system", if t.email { "email" } else { "phone" });
            self.s("value", v);
            match t.usage {
                PhoneUse::Home => self.s("use", "home"),
                PhoneUse::Work => self.s("use", "work"),
                PhoneUse::Mobile => self.s("use", "mobile"),
                PhoneUse::Unstated => {}
            }
            self.end_obj();
        }
        if open {
            self.end_arr();
        }
    }

    fn address(&mut self, a: &Address) {
        let parts = [
            ("city", txt(&a.city)),
            ("state", txt(&a.state)),
            ("postalCode", txt(&a.zip)),
            ("country", txt(&a.country)),
        ];
        let lines = [txt(&a.line), txt(&a.line2)];
        if parts.iter().all(|p| p.1.is_none()) && lines.iter().all(Option::is_none) {
            return;
        }
        self.key("address");
        self.arr();
        self.obj();
        match txt(&a.kind) {
            Some("H") => self.s("use", "home"),
            Some("B" | "O") => self.s("use", "work"),
            Some("C") => self.s("use", "temp"),
            _ => {}
        }
        if lines.iter().any(Option::is_some) {
            self.key("line");
            self.arr();
            for l in lines.into_iter().flatten() {
                self.val_s(l);
            }
            self.end_arr();
        }
        for (k, v) in parts {
            if let Some(v) = v {
                self.s(k, v);
            }
        }
        self.end_obj();
        self.end_arr();
    }

    /// Reference to a provider; one who cannot be a Practitioner is named
    /// only.  Writes nothing for nobody.
    fn person(&mut self, k: &str, p: &Person) {
        let (id, name) = (practitioner_id(p), person_name(p));
        if id.is_none() && name.is_none() {
            return;
        }
        self.key(k);
        self.obj();
        if let Some(id) = id {
            self.s("reference", &["Practitioner/", &id].concat());
        }
        if let Some(n) = name {
            self.s("display", &n);
        }
        self.end_obj();
    }

    /// One US Core race / ethnicity extension.
    fn cdc_extension(&mut self, url: &str, codes: &[(&str, &str)]) {
        let Some((_, first)) = codes.first() else {
            return;
        };
        self.obj();
        self.key("extension");
        self.arr();
        for (code, words) in codes {
            self.obj();
            self.s("url", "ombCategory");
            self.key("valueCoding");
            self.obj();
            self.s("system", SYS_CDC_RACE);
            self.s("code", code);
            self.s("display", words);
            self.end_obj();
            self.end_obj();
        }
        let mut text = String::from(*first);
        for (_, words) in codes.iter().skip(1) {
            text.push_str(", ");
            text.push_str(words);
        }
        self.obj();
        self.s("url", "text");
        self.s("valueString", &text);
        self.end_obj();
        self.end_arr();
        self.s("url", url);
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

fn in_order(from: &str, to: &str) -> bool {
    matches!((date_span(from), date_span(to)), (Some(a), Some(b)) if a.0 < b.1)
}

/// PID-15 as BCP 47: ISO 639 codes of two or three letters this file knows.
fn language(code: &str) -> Option<&'static str> {
    const KNOWN: [(&str, &str, &str); 17] = [
        ("en", "eng", "eng"),
        ("es", "spa", "spa"),
        ("de", "ger", "deu"),
        ("fr", "fre", "fra"),
        ("it", "ita", "ita"),
        ("pt", "por", "por"),
        ("ru", "rus", "rus"),
        ("zh", "chi", "zho"),
        ("ja", "jpn", "jpn"),
        ("ko", "kor", "kor"),
        ("vi", "vie", "vie"),
        ("ar", "ara", "ara"),
        ("tr", "tur", "tur"),
        ("pl", "pol", "pol"),
        ("tl", "tgl", "tgl"),
        ("hi", "hin", "hin"),
        ("nl", "dut", "nld"),
    ];
    KNOWN
        .iter()
        .find(|(a, b, c)| [a, b, c].iter().any(|k| k.eq_ignore_ascii_case(code)))
        .map(|k| k.0)
}

/// PID-29, a date or an instant.
fn death_date(p: &super::hl7_msg::Patient) -> Option<String> {
    txt(&p.died).and_then(|t| ts_to_fhir(t, false))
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
    if p.races != 0 || p.hispanic.is_some() {
        j.key("extension");
        j.arr();
        let races: Vec<(&str, &str)> = RACES
            .iter()
            .enumerate()
            .filter(|(i, _)| p.races & (1 << i) != 0)
            .map(|(_, r)| *r)
            .collect();
        j.cdc_extension(EXT_RACE, &races);
        let ethnicity = match p.hispanic {
            Some(true) => &[("2135-2", "Hispanic or Latino")][..],
            Some(false) => &[("2186-5", "Not Hispanic or Latino")][..],
            None => &[],
        };
        j.cdc_extension(EXT_ETHNICITY, ethnicity);
        j.end_arr();
    }
    let n = usize::from(p.id_count).clamp(1, p.ids.len());
    write_patient_ids(&mut j, p.ids.get(..n).unwrap_or(&[]));
    j.key("name");
    j.arr();
    j.obj();
    match txt(&p.name_type) {
        Some("L") => j.s("use", "official"),
        Some("D") => j.s("use", "usual"),
        _ => {}
    }
    let (family, given) = (txt(&p.family), txt(&p.given));
    if family.is_none() && given.is_none() {
        j.name_unknown();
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
    if let Some(x) = txt(&p.suffix) {
        j.key("suffix");
        j.arr();
        j.val_s(x);
        j.end_arr();
    }
    j.end_obj();
    if let Some(f) = txt(&p.old_family) {
        j.obj();
        j.s("use", "maiden");
        j.s("family", f);
        if let Some(g) = txt(&p.old_given) {
            j.key("given");
            j.arr();
            j.val_s(g);
            j.end_arr();
        }
        let until = txt(&p.old_until).and_then(|t| ts_to_fhir(t, false));
        j.period("period", None, until.as_deref());
        j.end_obj();
    }
    j.end_arr();
    j.phones(p.phones.iter());
    j.s("gender", gender(txt(&p.sex).unwrap_or("")));
    if let Some(d) = txt(&p.birth).and_then(|t| ts_to_fhir(t, true)) {
        j.s("birthDate", &d);
    }
    let denied = txt(&p.dead) == Some("N");
    if let Some(t) = death_date(p) {
        // A date and "not dead" in one message: neither is passed on.
        if !denied {
            j.s("deceasedDateTime", &t);
        }
    } else if let Some(dead) = txt(&p.dead).filter(|d| matches!(*d, "Y" | "N")) {
        j.raw(
            "deceasedBoolean",
            if dead == "Y" { "true" } else { "false" },
        );
    }
    j.address(&p.address);
    if let Some(l) = txt(&p.language).and_then(language) {
        j.key("communication");
        j.arr();
        j.obj();
        j.concept("language", SYS_LANGUAGE, l);
        j.end_obj();
        j.end_arr();
    }
    j.end_obj();
    j.buf
}

/// A Patient known only as the PID-3 of an order or result: the name and
/// gender take their "unknown" forms, as for a census patient sent without
/// them.  A result that claims the lab profile points here, and its subject
/// must then be a US Core patient too (HL7 validator, 2026-12-22).
fn patient_from_id(id: &PatientId) -> Vec<u8> {
    let mut j = J::new();
    j.head(Rt::Patient, &patient_id(id), Some(PROFILE_PATIENT));
    write_patient_ids(&mut j, core::slice::from_ref(id));
    j.key("name");
    j.arr();
    j.obj();
    j.name_unknown();
    j.end_obj();
    j.end_arr();
    j.s("gender", "unknown");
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

/// PV1-44.  EVN-2 is not used: it is the time of the last event.
fn encounter_start(b: &Bed) -> Option<String> {
    txt(&b.visit.admitted).and_then(|t| ts_to_fhir(t, false))
}

fn is_over(b: &Bed) -> bool {
    b.last_event == AdtEvent::A03
}

fn encounter_end(b: &Bed) -> Option<String> {
    txt(&b.visit.discharged)
        .filter(|_| is_over(b))
        .and_then(|t| ts_to_fhir(t, false))
}

fn encounter_status(b: &Bed) -> &'static str {
    if is_over(b) {
        "finished"
    } else {
        "in-progress"
    }
}

fn encounter_class(b: &Bed) -> (&'static str, &'static str) {
    match txt(&b.visit.class).and_then(act_class) {
        Some(c) => (SYS_ACT_CODE, c),
        None => (SYS_NULL_FLAVOR, "UNK"),
    }
}

/// PV1-36 as sent.  HL7 table 0112 is user-defined and has no published
/// code system, so the code gets the device's name for that table.
fn disposition(b: &Bed) -> Option<&str> {
    txt(&b.visit.disposition.code).filter(|_| is_over(b))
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
    j.s("status", encounter_status(b));
    j.key("class");
    j.obj();
    let (system, code) = encounter_class(b);
    j.s("system", system);
    j.s("code", code);
    j.end_obj();
    if let Some(c) = class {
        j.key("type");
        j.arr();
        j.concept_value(SYS_V2_0004, c);
        j.end_arr();
    }
    j.subject(b.patient.key());
    if !v.people.is_empty() {
        j.key("participant");
        j.arr();
        for p in &v.people {
            j.obj();
            j.key("type");
            j.arr();
            j.concept_value(SYS_PARTICIPATION, p.role);
            j.end_arr();
            let at = |t| txt(t).and_then(|t| ts_to_fhir(t, false));
            j.period("period", at(&p.from).as_deref(), at(&p.to).as_deref());
            j.person("individual", p);
            j.end_obj();
        }
        j.end_arr();
    }
    let (from, to) = (encounter_start(b), encounter_end(b));
    j.period("period", from.as_deref(), to.as_deref());
    j.coded_list("reasonCode", &v.reason);
    if let Some(code) = disposition(b) {
        j.key("hospitalization");
        j.obj();
        j.concept("dischargeDisposition", SYS_DISPOSITION, code);
        j.end_obj();
    }
    if let Some(place) = place(v) {
        j.key("location");
        j.arr();
        j.obj();
        j.key("location");
        j.obj();
        j.s("reference", &["Location/", &location_id(v)].concat());
        j.s("display", &place);
        j.end_obj();
        j.end_obj();
        j.end_arr();
    }
    j.end_obj();
    j.buf
}

/// The parts of a Practitioner, from the visits and orders that name them.
struct Provider<'a> {
    id: String,
    who: &'a Person,
    phone: Option<&'a Phone>,
    address: Option<&'a Address>,
}

fn stays(s: &Store) -> impl Iterator<Item = &Bed> {
    s.census().iter().chain(s.discharged().rev())
}

/// Everyone once.  The newest order comes first: only orders carry a way
/// to reach the provider.
fn providers(s: &Store) -> Vec<Provider<'_>> {
    let ordered = s.orders().rev().map(|r| {
        let o = &r.order;
        (
            &o.requester,
            Some(&o.requester_phone),
            Some(&o.requester_address),
        )
    });
    let seen = stays(s)
        .flat_map(|b| b.visit.people.iter())
        .map(|p| (p, None, None));
    let mut out: Vec<Provider<'_>> = Vec::new();
    for (who, phone, address) in ordered.chain(seen) {
        if let Some(id) = practitioner_id(who) {
            if !out.iter().any(|p| p.id == id) {
                out.push(Provider {
                    id,
                    who,
                    phone,
                    address,
                });
            }
        }
    }
    out
}

fn practitioner_from(p: &Provider<'_>) -> Vec<u8> {
    let mut j = J::new();
    j.head(Rt::Practitioner, &p.id, Some(PROFILE_PRACTITIONER));
    j.key("identifier");
    j.arr();
    if let Some(id) = txt(&p.who.id) {
        j.identifier(&practitioner_system(p.who), id, None);
    }
    j.end_arr();
    j.key("name");
    j.arr();
    j.obj();
    if let Some(f) = txt(&p.who.family) {
        j.s("family", f);
    }
    if let Some(g) = txt(&p.who.given) {
        j.key("given");
        j.arr();
        j.val_s(g);
        j.end_arr();
    }
    j.end_obj();
    j.end_arr();
    j.phones(p.phone.into_iter());
    if let Some(a) = p.address {
        j.address(a);
    }
    j.end_obj();
    j.buf
}

/// The sending facilities (MSH-4) of everything kept, each once.
fn organizations(s: &Store) -> Vec<(String, &Source)> {
    let mut out: Vec<(String, &Source)> = Vec::new();
    let all = stays(s)
        .flat_map(|b| b.earlier.iter().chain(core::iter::once(&b.source)))
        .chain(s.orders().map(|r| &r.source))
        .chain(s.results().map(|r| &r.source));
    for src in all {
        if let Some(id) = organization_id(src) {
            if !out.iter().any(|o| o.0 == id) {
                out.push((id, src));
            }
        }
    }
    out
}

fn organization_from(id: &str, src: &Source) -> Vec<u8> {
    let name = txt(&src.facility).unwrap_or("");
    let mut j = J::new();
    j.head(Rt::Organization, id, Some(PROFILE_ORGANIZATION));
    j.key("identifier");
    j.arr();
    match txt(&src.oid) {
        Some(oid) if oid.bytes().all(|b| b.is_ascii_digit() || b == b'.') => {
            j.identifier(SYS_URI, &["urn:oid:", oid].concat(), None);
        }
        _ => j.identifier(SYS_FACILITY, name, None),
    }
    j.end_arr();
    // It has just sent a message.
    j.raw("active", "true");
    j.s("name", name);
    j.end_obj();
    j.buf
}

fn location_from(id: &str, name: &str) -> Vec<u8> {
    let mut j = J::new();
    j.head(Rt::Location, id, Some(PROFILE_LOCATION));
    j.s("name", name);
    j.end_obj();
    j.buf
}

fn specimen_from(r: &SpecimenRow) -> Vec<u8> {
    let x = &r.specimen;
    let mut j = J::new();
    // The profile wants a subject.
    let profile = r.patient.is_some().then_some(PROFILE_SPECIMEN);
    j.head(Rt::Specimen, &row_id('s', r.seq), profile);
    if let Some(n) = txt(&x.id) {
        j.key("identifier");
        j.arr();
        j.identifier(SYS_SPECIMEN, n, None);
        j.end_arr();
    }
    j.coded("type", &x.kind);
    if let Some(p) = &r.patient {
        j.subject(p);
    }
    let at = txt(&x.collected).and_then(|t| ts_to_fhir(t, false));
    if at.is_some() || !x.site.is_empty() {
        j.key("collection");
        j.obj();
        if let Some(t) = at {
            j.s("collectedDateTime", &t);
        }
        j.coded("bodySite", &x.site);
        j.end_obj();
    }
    j.coded_list("condition", &x.condition);
    j.end_obj();
    j.buf
}

/// [`provenance`], when the search asked for it.
fn from_whom(
    p: &Params,
    rt: Rt,
    id: &str,
    src: &Source,
    author: Option<&Person>,
    earlier: &[Source],
) -> Option<alloc::boxed::Box<Hit>> {
    if !p.revinclude {
        return None;
    }
    provenance(rt, id, src, author, earlier).map(alloc::boxed::Box::new)
}

/// Where a record came from.  `None` when the message named no facility or
/// no time can be given for it, or an earlier sender of a part of it cannot
/// be named.
fn provenance(
    rt: Rt,
    id: &str,
    src: &Source,
    author: Option<&Person>,
    earlier: &[Source],
) -> Option<Hit> {
    let before: Option<Vec<String>> = earlier.iter().map(organization_id).collect();
    let before = before?;
    let org = ["Organization/", &organization_id(src)?].concat();
    let when = recorded(src)?;
    let own = ["v-", id].concat();
    let mut j = J::new();
    j.head(Rt::Provenance, &own, Some(PROFILE_PROVENANCE));
    j.key("target");
    j.arr();
    j.obj();
    j.s("reference", &[rt.name(), "/", id].concat());
    j.end_obj();
    j.end_arr();
    j.s("recorded", &when);
    j.key("agent");
    j.arr();
    j.obj();
    j.concept("type", SYS_PROV_AGENT, "author");
    match author.filter(|p| practitioner_id(p).is_some()) {
        // ORC-12, as HL7's v2-to-FHIR guide maps it.
        Some(p) => {
            j.person("who", p);
            j.reference("onBehalfOf", &org);
        }
        None => j.reference("who", &org),
    }
    j.end_obj();
    for o in &before {
        j.obj();
        j.concept("type", SYS_PROV_AGENT, "author");
        j.reference("who", &["Organization/", o].concat());
        j.end_obj();
    }
    j.obj();
    j.concept("type", SYS_PROV_US, "transmitter");
    j.reference("who", &org);
    j.end_obj();
    j.end_arr();
    j.end_obj();
    Some(Hit {
        id: own,
        body: j.buf,
        ..Hit::default()
    })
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

/// The US Core service category, from what the sender said: the message type
/// (OML = laboratory, OMI = imaging) or OBR-24, the section (HL7 table 0074).
fn order_category(r: &OrderRow) -> Option<&'static str> {
    use super::hl7_msg::OrderKind;
    match (r.kind, txt(&r.order.modality).unwrap_or("")) {
        (OrderKind::Oml, _) | (_, "LAB" | "CH" | "HM" | "MB" | "SR" | "TX" | "IMM") => {
            Some(CAT_LAB)
        }
        (OrderKind::Omi, _)
        | (_, "RAD" | "RUS" | "RX" | "CT" | "NMR" | "NMS" | "MR" | "CUS" | "VUS") => {
            Some(CAT_IMAGING)
        }
        _ => None,
    }
}

fn authored_on(r: &OrderRow) -> Option<String> {
    txt(&r.order.authored).and_then(|t| ts_to_fhir(t, false))
}

fn result_time(r: &ResultRow) -> Option<String> {
    txt(&r.obx.time).and_then(|t| ts_to_fhir(t, false))
}

fn service_request_from_row(r: &OrderRow) -> Vec<u8> {
    let o = &r.order;
    let has_code = txt(&o.service.code).is_some() || txt(&o.service.text).is_some();
    let profile = r.patient.is_some().then_some(PROFILE_SERVICE_REQUEST);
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
    if let Some(c) = order_category(r) {
        j.key("category");
        j.arr();
        j.concept_value(SYS_SNOMED, c);
        j.end_arr();
    }
    if has_code {
        j.coded("code", &o.service);
    } else {
        // Known from its cancel message only: US Core's form for a required
        // code nobody gave (Inferno, 2026-12-22).
        j.key("code");
        j.concept_value(SYS_DAR, "unknown");
    }
    if let Some(p) = &r.patient {
        j.subject(p);
    }
    let at = |t| txt(t).and_then(|t| ts_to_fhir(t, false));
    match (at(&o.from), at(&o.to)) {
        (Some(f), Some(t)) if in_order(&f, &t) => {
            j.period("occurrencePeriod", Some(&f), Some(&t));
        }
        _ => {
            if let Some(t) = at(&o.requested) {
                j.s("occurrenceDateTime", &t);
            }
        }
    }
    if let Some(t) = authored_on(r) {
        j.s("authoredOn", &t);
    }
    j.person("requester", &o.requester);
    j.coded_list("reasonCode", &o.reason);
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

/// The lab profile is claimed for a result with a patient and a LOINC code
/// that is not a vital sign.
fn result_is_lab(r: &ResultRow) -> bool {
    r.patient.is_some() && is_loinc(&r.obx.id) && !is_vital_sign(&r.obx.id)
}

/// A CE/CWE/CNE value of exactly `code^text^system` with a PUBLISHED system.
/// Anything else stays the text as sent: an escaped `^` in the sender's words
/// looks like a component here, and alternate codings would be lost.
fn coded_value(x: &super::hl7_msg::Obx) -> Option<(&str, &str, String)> {
    if !matches!(txt(&x.value_type)?, "CE" | "CWE" | "CNE") {
        return None;
    }
    let mut parts = txt(&x.value)?.split('^');
    let (code, text, sys) = (parts.next()?, parts.next()?, parts.next()?);
    if code.is_empty() || parts.next().is_some() {
        return None;
    }
    let sys = coding_system(sys).filter(|s| s.starts_with("http"))?;
    Some((code, text, sys))
}

fn result_category(r: &ResultRow) -> Option<&'static str> {
    if result_is_lab(r) {
        Some("laboratory")
    } else if is_vital_sign(&r.obx.id) {
        Some("vital-signs")
    } else {
        None
    }
}

fn observation_from_row(r: &ResultRow, specimen: Option<u64>) -> Vec<u8> {
    let x = &r.obx;
    let lab = result_is_lab(r);
    let mut j = J::new();
    j.head(
        Rt::Observation,
        &row_id('r', r.seq),
        lab.then_some(PROFILE_OBSERVATION_LAB),
    );
    j.s("status", obs_status(txt(&x.status).unwrap_or("")));
    if let Some(c) = result_category(r) {
        j.key("category");
        j.arr();
        j.concept_value(SYS_OBS_CATEGORY, c);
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
    if let Some(t) = result_time(r) {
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
                    if x.units_ucum {
                        j.s("system", SYS_UCUM);
                        j.s("code", u);
                    }
                }
                j.end_obj();
            } else if let Some((code, text, sys)) = coded_value(x) {
                j.key("valueCodeableConcept");
                j.obj();
                j.key("coding");
                j.arr();
                j.obj();
                j.s("system", &sys);
                j.s("code", code);
                j.end_obj();
                j.end_arr();
                j.s("text", if text.is_empty() { code } else { text });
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
    if let Some(seq) = specimen {
        j.reference("specimen", &["Specimen/", &row_id('s', seq)].concat());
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
    if let Some(c) = device_code(d) {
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
            j.s("system", SYS_MDC);
            j.s("code", &mdc_code(MDC_PART_DIM, d.unit));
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
    /// `name`: start of the family or given name, or of the name of a place
    /// or organization; any case.
    pub name: Option<String>,
    pub family: Option<String>,
    /// Patient `death-date`.
    pub died: Vec<DateBound>,
    /// Any one of them (`status=a,b`, the only list taken).
    pub status: Vec<Token>,
    pub class: Option<Token>,
    pub kind: Option<Token>,
    pub disposition: Option<Token>,
    /// Logical id of the Location.
    pub location: Option<String>,
    /// No address of a place or organization is ever known, so this one
    /// matches nothing.
    pub address: Option<String>,
    pub gender: Option<Token>,
    /// Patient `birthdate`, Encounter / Observation `date`, ServiceRequest
    /// `authored`; every bound must hold.
    pub dates: Vec<DateBound>,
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
    /// `_revinclude=Provenance:target`: add each match's Provenance.
    pub revinclude: bool,
}

/// Most date bounds one search takes (`ge` and `le` make a range).
const DATES_MAX: usize = 4;
/// Most values in one `status` list (more than any type has).
const STATUS_MAX: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateOp {
    Eq,
    Gt,
    Lt,
    Ge,
    Le,
}

/// One date search value: the comparator and the span the date covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DateBound {
    op: DateOp,
    span: (i64, i64),
    /// As given, for the paging links.
    raw: String,
}

/// Seconds `[from, to)` a FHIR date or dateTime covers.  A date is a UTC
/// day; a time must carry its zone (as the served ones do).
fn date_span(s: &str) -> Option<(i64, i64)> {
    fn days(y: i64, m: i64, d: i64) -> i64 {
        // Days since 1970-01-01 (proleptic Gregorian, March-based year).
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
        era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
    }
    let (date, time) = match s.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (s, None),
    };
    // `ts_to_fhir` is the one judge of a calendar date.
    let b = date.as_bytes();
    let shape = match b.len() {
        4 => true,
        7 => b.get(4) == Some(&b'-'),
        10 => b.get(4) == Some(&b'-') && b.get(7) == Some(&b'-'),
        _ => false,
    };
    let compact: String = date.chars().filter(|c| *c != '-').collect();
    if !shape || ts_to_fhir(&compact, true)?.len() != date.len() {
        return None;
    }
    let part = |r: core::ops::Range<usize>| b.get(r).map(|x| i64::from(num2(x)));
    let y = part(0..4)?;
    let day = |d: i64| d * 86_400;
    let Some(time) = time else {
        return Some(match (part(5..7), part(8..10)) {
            (None, _) => (day(days(y, 1, 1)), day(days(y + 1, 1, 1))),
            (Some(m), None) => {
                let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
                (day(days(y, m, 1)), day(days(ny, nm, 1)))
            }
            (Some(m), Some(d)) => (day(days(y, m, d)), day(days(y, m, d) + 1)),
        });
    };
    let midnight = day(days(y, part(5..7)?, part(8..10)?));
    let (clock, zone) = match time.strip_suffix('Z') {
        Some(c) => (c, 0),
        None => {
            let at = time.len().checked_sub(6)?;
            let (c, z) = (time.get(..at)?, time.get(at..)?.as_bytes());
            let sign = match z.first()? {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let (h, m) = (z.get(1..3)?, z.get(4..6)?);
            if z.get(3) != Some(&b':') || !all_digits(h) || !all_digits(m) {
                return None;
            }
            let (h, m) = (i64::from(num2(h)), i64::from(num2(m)));
            if h > 14 || m > 59 {
                return None;
            }
            (c, sign * (h * 3600 + m * 60))
        }
    };
    // Whole seconds only; `.000` (what JavaScript writes) says the same.
    let clock = match clock.split_once('.') {
        Some((c, f)) if !f.is_empty() && f.len() <= 9 && f.bytes().all(|b| b == b'0') => c,
        Some(_) => return None,
        None => clock,
    };
    let mut f = clock.split(':');
    let mut two = |max: u32| -> Option<Option<i64>> {
        let Some(x) = f.next() else {
            return Some(None);
        };
        // Length first: `num2` of a long digit run would overflow, and this
        // text comes from the client (security review 2026-12-22).
        if x.len() != 2 || !all_digits(x.as_bytes()) {
            return None;
        }
        let v = num2(x.as_bytes());
        (v <= max).then(|| Some(i64::from(v)))
    };
    let (h, m, sec) = (two(23)??, two(59)??, two(59)?);
    if f.next().is_some() {
        return None;
    }
    let from = midnight + h * 3600 + m * 60 + sec.unwrap_or(0) - zone;
    Some((from, from + if sec.is_some() { 1 } else { 60 }))
}

impl DateBound {
    fn parse(v: &str) -> Option<Self> {
        let (op, rest) = match v.get(..2) {
            Some("eq") => (DateOp::Eq, v.get(2..)?),
            Some("gt") => (DateOp::Gt, v.get(2..)?),
            Some("lt") => (DateOp::Lt, v.get(2..)?),
            Some("ge") => (DateOp::Ge, v.get(2..)?),
            Some("le") => (DateOp::Le, v.get(2..)?),
            _ => (DateOp::Eq, v),
        };
        Some(Self {
            op,
            span: date_span(rest)?,
            raw: String::from(v),
        })
    }

    /// FHIR R4 search, prefixes: spans are compared, not points.
    fn holds(&self, (from, to): (i64, i64)) -> bool {
        let (lo, hi) = self.span;
        let eq = lo <= from && to <= hi;
        match self.op {
            DateOp::Eq => eq,
            DateOp::Gt => to > hi,
            DateOp::Lt => from < lo,
            DateOp::Ge => to > hi || eq,
            DateOp::Le => from < lo || eq,
        }
    }
}

/// The name `dates` goes by on a type.
fn date_param(rt: Rt) -> Option<&'static str> {
    match rt {
        Rt::Patient => Some("birthdate"),
        Rt::Encounter | Rt::Observation => Some("date"),
        Rt::ServiceRequest => Some("authored"),
        _ => None,
    }
}

/// Every bound holds for `when`.  A row with no date matches no bound.
fn dates_match(p: &Params, when: Option<&str>) -> bool {
    bounds_hold(&p.dates, when)
}

fn bounds_hold(bounds: &[DateBound], when: Option<&str>) -> bool {
    bounds.is_empty()
        || when
            .and_then(date_span)
            .is_some_and(|w| bounds.iter().all(|b| b.holds(w)))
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
const BAD_LIST: &str = "A list of values (a,b) is not supported; ask for one value.";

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
        // `a,b` means "a or b".  Taken as one value it would match nothing,
        // and an empty answer reads as "this patient has none".
        let has_status = matches!(rt, Rt::Encounter | Rt::Observation | Rt::ServiceRequest);
        if k == "status" && has_status {
            if !p.status.is_empty() {
                return Err(ReqError::Bad(BAD_TWICE));
            }
            p.status = v.split(',').take(STATUS_MAX + 1).map(token).collect();
            if p.status.len() > STATUS_MAX || p.status.iter().any(|t| t.code.is_empty()) {
                return Err(ReqError::Bad(BAD_VALUE));
            }
            continue;
        }
        if v.contains(',') {
            return Err(ReqError::Bad(BAD_LIST));
        }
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
            ("_revinclude", _) if Rt::RECORDS.contains(&rt) => {
                if v != "Provenance:target" {
                    return Err(ReqError::Bad(BAD_VALUE));
                }
                p.revinclude = true;
            }
            ("name", Rt::Patient | Rt::Practitioner | Rt::Organization | Rt::Location)
            | ("family", Rt::Patient)
            | ("address", Rt::Organization | Rt::Location) => {
                let v = v.trim();
                if v.is_empty() {
                    return Err(ReqError::Bad(BAD_VALUE));
                }
                let slot = match k.as_str() {
                    "name" => &mut p.name,
                    "family" => &mut p.family,
                    _ => &mut p.address,
                };
                set(slot, v.to_lowercase())?;
            }
            ("gender", Rt::Patient) => set(&mut p.gender, token(&v))?,
            ("class", Rt::Encounter) => set(&mut p.class, token(&v))?,
            ("type", Rt::Encounter) => set(&mut p.kind, token(&v))?,
            ("discharge-disposition", Rt::Encounter) => set(&mut p.disposition, token(&v))?,
            ("location", Rt::Encounter) => {
                let id = v.strip_prefix("Location/").unwrap_or(&v);
                if !id_ok(id) {
                    return Err(ReqError::Bad(BAD_VALUE));
                }
                set(&mut p.location, String::from(id))?;
            }
            (k, _) if Some(k) == date_param(rt) || (k == "death-date" && rt == Rt::Patient) => {
                let b = DateBound::parse(&v).ok_or(ReqError::Bad(BAD_VALUE))?;
                let list = if k == "death-date" {
                    &mut p.died
                } else {
                    &mut p.dates
                };
                if list.len() >= DATES_MAX {
                    return Err(ReqError::Bad(BAD_TWICE));
                }
                list.push(b);
            }
            ("identifier", Rt::Patient | Rt::Encounter | Rt::Practitioner) => {
                let t = token(&v);
                if t.code.is_empty() {
                    return Err(ReqError::Bad(BAD_VALUE));
                }
                set(&mut p.identifier, t)?;
            }
            (
                "patient" | "subject",
                Rt::Encounter | Rt::Observation | Rt::ServiceRequest | Rt::Specimen,
            ) => {
                let id = v.strip_prefix("Patient/").unwrap_or(&v);
                if !id_ok(id) {
                    return Err(ReqError::Bad(BAD_VALUE));
                }
                set(&mut p.patient, String::from(id))?;
            }
            ("category", Rt::Observation | Rt::ServiceRequest) => set(&mut p.category, token(&v))?,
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

/// `system|code` against one pair.  No system in the token = any.
fn token_is(t: &Token, system: &str, code: &str) -> bool {
    t.code == code && t.system.as_deref().is_none_or(|s| s == system)
}

fn status_matches(p: &Params, system: &str, code: &str) -> bool {
    p.status.is_empty() || p.status.iter().any(|t| token_is(t, system, code))
}

fn starts_with(n: Option<&str>, want: &str) -> bool {
    n.is_some_and(|n| n.to_lowercase().starts_with(want))
}

fn identifier_matches(t: &Token, id: &PatientId) -> bool {
    txt(&id.id) == Some(t.code.as_str())
        && t.system
            .as_deref()
            .is_none_or(|s| s == identifier_system(id))
}

fn demographics_match(p: &Params, who: Option<&super::hl7_msg::Patient>) -> bool {
    if p.name.is_none()
        && p.family.is_none()
        && p.gender.is_none()
        && p.dates.is_empty()
        && p.died.is_empty()
    {
        return true;
    }
    // Known by an identifier only: compared as served, with an unknown gender
    // and no name or birth date.
    let nobody = super::hl7_msg::Patient::default();
    let who = who.unwrap_or(&nobody);
    let families = [txt(&who.family), txt(&who.old_family)];
    let family_is = |w: &str| families.iter().any(|f| starts_with(*f, w));
    p.name.as_deref().is_none_or(|w| {
        family_is(w)
            || starts_with(txt(&who.given), w)
            || (families[1].is_some() && starts_with(txt(&who.old_given), w))
    }) && p.family.as_deref().is_none_or(family_is)
        && bounds_hold(&p.died, death_date(who).as_deref())
        && p.gender.as_ref().is_none_or(|t| {
            t.code == gender(txt(&who.sex).unwrap_or(""))
                && t.system.as_deref().is_none_or(|s| s == SYS_GENDER)
        })
        && dates_match(
            p,
            txt(&who.birth).and_then(|t| ts_to_fhir(t, true)).as_deref(),
        )
}

fn collect_patients(s: &Store, p: &Params, out: &mut Vec<Hit>) {
    let mut take = |pid: String, src: &Source, hit: bool, body: &dyn Fn() -> Vec<u8>| {
        if hit {
            out.push(Hit {
                body: body(),
                from: from_whom(p, Rt::Patient, &pid, src, None, &[]),
                id: pid,
                ..Hit::default()
            });
        }
    };
    let mut known: Vec<String> = Vec::new();
    for b in stays(s) {
        let pid = patient_id(b.patient.key());
        if known.contains(&pid) {
            continue;
        }
        known.push(pid.clone());
        let n = usize::from(b.patient.id_count).clamp(1, b.patient.ids.len());
        let ids = b.patient.ids.get(..n).unwrap_or(&[]);
        let hit = id_matches(p, &pid)
            && p.identifier
                .as_ref()
                .is_none_or(|t| ids.iter().any(|i| identifier_matches(t, i)))
            && demographics_match(p, Some(&b.patient));
        take(pid, &b.source, hit, &|| patient_from_bed(b));
    }
    // Patients no stay is kept of but an order or result names.
    let named = s
        .orders()
        .filter_map(|o| o.patient.as_ref().map(|p| (p, &o.source)))
        .chain(
            s.results()
                .filter_map(|r| r.patient.as_ref().map(|p| (p, &r.source))),
        );
    for (id, src) in named {
        let pid = patient_id(id);
        if known.contains(&pid) {
            continue;
        }
        known.push(pid.clone());
        let hit = id_matches(p, &pid)
            && p.identifier
                .as_ref()
                .is_none_or(|t| identifier_matches(t, id))
            && demographics_match(p, None);
        take(pid, src, hit, &|| patient_from_id(id));
    }
}

/// One match: the resource, whose patient it names, and its sort stamp.
#[derive(Default)]
struct Hit {
    /// Logical id.
    id: String,
    body: Vec<u8>,
    /// Logical id of the Patient the resource refers to.
    patient: Option<String>,
    /// Leading digits of the sender's stamp (`YYYYMMDD[HHMMSS]`).  Senders'
    /// stamps mostly carry no zone, so the order is by the stamp AS SENT,
    /// not by instant.
    when: Option<String>,
    /// Its Provenance, when it was asked for and can be given.
    from: Option<alloc::boxed::Box<Hit>>,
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

/// A patient in the census is still there: the stay has no end.  Nor has
/// one that is over but was sent without its end, as far as is known.
fn encounter_dates_match(p: &Params, b: &Bed) -> bool {
    p.dates.is_empty()
        || encounter_start(b)
            .as_deref()
            .and_then(date_span)
            .is_some_and(|(from, _)| {
                let end = encounter_end(b).as_deref().and_then(date_span);
                let to = end.map_or(i64::MAX, |e| e.1.max(from));
                p.dates.iter().all(|d| d.holds((from, to)))
            })
}

fn encounter_matches(p: &Params, b: &Bed) -> bool {
    let v = &b.visit;
    let (class_sys, class) = encounter_class(b);
    id_matches(p, &encounter_id(b))
        && patient_matches(p, Some(b.patient.key()))
        && encounter_dates_match(p, b)
        && status_matches(p, SYS_ENC_STATUS, encounter_status(b))
        && p.class
            .as_ref()
            .is_none_or(|t| token_is(t, class_sys, class))
        && p.kind
            .as_ref()
            .is_none_or(|t| txt(&v.class).is_some_and(|c| token_is(t, SYS_V2_0004, c)))
        && p.identifier
            .as_ref()
            .is_none_or(|t| txt(&v.visit_number).is_some_and(|n| token_is(t, SYS_VISIT, n)))
        && p.location
            .as_ref()
            .is_none_or(|want| place(v).is_some() && location_id(v) == *want)
        && p.disposition
            .as_ref()
            .is_none_or(|t| disposition(b).is_some_and(|c| token_is(t, SYS_DISPOSITION, c)))
}

fn collect(rt: Rt, s: &Store, dev: &[DeviceObs], p: &Params) -> Vec<Hit> {
    let mut out = Vec::new();
    match rt {
        Rt::Patient => {
            collect_patients(s, p, &mut out);
        }
        Rt::Encounter => {
            for b in stays(s) {
                if encounter_matches(p, b) {
                    let id = encounter_id(b);
                    out.push(Hit {
                        from: from_whom(p, rt, &id, &b.source, None, &b.earlier),
                        id,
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
                    && p.category.as_ref().is_none_or(|t| {
                        order_category(r) == Some(t.code.as_str())
                            && t.system.as_deref().is_none_or(|s| s == SYS_SNOMED)
                    })
                    && dates_match(p, authored_on(r).as_deref())
                    && status_matches(p, SYS_REQ_STATUS, order_status(&r.order))
                {
                    let id = row_id('o', r.seq);
                    let by =
                        Some(&r.order.requester).filter(|w| w.role != super::hl7_msg::FROM_OBR);
                    out.push(Hit {
                        from: from_whom(p, rt, &id, &r.source, by, &[]),
                        id,
                        body: service_request_from_row(r),
                        patient: r.patient.as_ref().map(patient_id),
                        when: stamp_key(txt(&r.order.requested)),
                    });
                }
            }
        }
        Rt::Observation => {
            let category_ok = |has: Option<&str>| match &p.category {
                None => true,
                Some(t) => {
                    has == Some(t.code.as_str())
                        && t.system.as_deref().is_none_or(|s| s == SYS_OBS_CATEGORY)
                }
            };
            for r in s.results() {
                if id_matches(p, &row_id('r', r.seq))
                    && patient_matches(p, r.patient.as_ref())
                    && category_ok(result_category(r))
                    && p.code
                        .as_ref()
                        .is_none_or(|t| token_matches_coded(t, &r.obx.id))
                    && dates_match(p, result_time(r).as_deref())
                    && status_matches(
                        p,
                        SYS_OBS_STATUS,
                        obs_status(txt(&r.obx.status).unwrap_or("")),
                    )
                {
                    let id = row_id('r', r.seq);
                    let specimen = r.specimen.filter(|n| s.specimens().any(|x| x.seq == *n));
                    out.push(Hit {
                        from: from_whom(p, rt, &id, &r.source, None, &[]),
                        id,
                        body: observation_from_row(r, specimen),
                        patient: r.patient.as_ref().map(patient_id),
                        when: stamp_key(txt(&r.obx.time)),
                    });
                }
            }
            for d in dev {
                let code_ok = p.code.as_ref().is_none_or(|t| {
                    device_code(d).is_some_and(|c| c == t.code)
                        && t.system.as_deref().is_none_or(|s| s == SYS_MDC)
                });
                if id_matches(p, &device_obs_id(d))
                    && patient_matches(p, None)
                    && category_ok(None)
                    && code_ok
                    && dates_match(p, d.date.as_deref())
                    && status_matches(p, SYS_OBS_STATUS, "unknown")
                {
                    out.push(Hit {
                        from: None,
                        id: device_obs_id(d),
                        body: observation_from_device(d),
                        patient: None,
                        when: stamp_key(d.date.as_deref()),
                    });
                }
            }
        }
        Rt::Practitioner => {
            for who in providers(s) {
                let person = who.who;
                if id_matches(p, &who.id)
                    && p.name.as_deref().is_none_or(|w| {
                        starts_with(txt(&person.family), w) || starts_with(txt(&person.given), w)
                    })
                    && p.identifier.as_ref().is_none_or(|t| {
                        txt(&person.id)
                            .is_some_and(|id| token_is(t, &practitioner_system(person), id))
                    })
                {
                    out.push(Hit {
                        body: practitioner_from(&who),
                        id: who.id,
                        ..Hit::default()
                    });
                }
            }
        }
        Rt::Organization => {
            for (id, src) in organizations(s) {
                if id_matches(p, &id)
                    && p.address.is_none()
                    && p.name
                        .as_deref()
                        .is_none_or(|w| starts_with(txt(&src.facility), w))
                {
                    out.push(Hit {
                        body: organization_from(&id, src),
                        id,
                        ..Hit::default()
                    });
                }
            }
        }
        Rt::Location => {
            for v in stays(s).map(|b| &b.visit) {
                let (id, Some(name)) = (location_id(v), place(v)) else {
                    continue;
                };
                if id_matches(p, &id)
                    && p.address.is_none()
                    && p.name
                        .as_deref()
                        .is_none_or(|w| starts_with(Some(&name), w))
                    && !out.iter().any(|h: &Hit| h.id == id)
                {
                    out.push(Hit {
                        body: location_from(&id, &name),
                        id,
                        ..Hit::default()
                    });
                }
            }
        }
        Rt::Specimen => {
            for r in s.specimens() {
                let id = row_id('s', r.seq);
                if id_matches(p, &id) && patient_matches(p, r.patient.as_ref()) {
                    out.push(Hit {
                        body: specimen_from(r),
                        id,
                        patient: r.patient.as_ref().map(patient_id),
                        ..Hit::default()
                    });
                }
            }
        }
        Rt::Provenance => {
            let all = Params {
                // `v-<id>`: only the record it is about need be built.
                id: match p.id.as_deref().map(|id| id.strip_prefix("v-")) {
                    Some(None) => return out,
                    Some(Some(id)) => Some(String::from(id)),
                    None => None,
                },
                revinclude: true,
                ..Params::default()
            };
            for rt in Rt::RECORDS {
                let hits = collect(rt, s, &[], &all).into_iter();
                out.extend(hits.filter_map(|h| h.from).map(|b| *b));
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

/// The FHIR base URL a client reached the device by, from its `Host` header:
/// a Bundle entry must carry an absolute `fullUrl`.  A header that is not a
/// plain host and port is not used.
#[must_use]
pub fn base_url(host: Option<&[u8]>) -> String {
    let host = host
        .and_then(|h| core::str::from_utf8(h).ok())
        .map(str::trim)
        .filter(|h| {
            (1..=255).contains(&h.len())
                && h.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
        })
        .unwrap_or("device.invalid");
    let mut u = String::from("https://");
    u.push_str(host);
    u.push_str("/fhir");
    u
}

/// `POST /fhir/<Type>/_search[?query]` with form parameters in the body is
/// the search `GET /fhir/<Type>?query&body`: that request target, or `None`
/// for another path.
#[must_use]
pub fn posted_search(path: &[u8], body: &[u8]) -> Option<Vec<u8>> {
    let (p, q) = match path.iter().position(|&b| b == b'?') {
        Some(i) => (path.get(..i)?, path.get(i + 1..)?),
        None => (path, &[][..]),
    };
    let mut t = Vec::from(p.strip_suffix(b"/_search")?);
    t.push(b'?');
    t.extend_from_slice(q);
    t.push(b'&');
    t.extend_from_slice(body.trim_ascii());
    Some(t)
}

// ── What one message changed (2026-12-23) ───────────────────────────────────
//
// For an app on the device (`fhir.open()`): which resources a message
// created, changed or removed.  Ids and types only, never a value.

/// The Patients and Encounters before a message is applied, and the newest
/// order / result row.  Resources are compared by the bytes a client would
/// read, so a repeat that changes nothing is no change.
pub struct Before {
    people: Vec<(Rt, String, u64)>,
    newest_row: u64,
}

fn people(s: &Store) -> Vec<(Rt, String, u64)> {
    let all = Params::default();
    let mut out = Vec::new();
    for rt in [Rt::Patient, Rt::Encounter] {
        for h in collect(rt, s, &[], &all) {
            out.push((rt, h.id, fnv64(&[&h.body])));
        }
    }
    out
}

#[must_use]
pub fn before(s: &Store) -> Before {
    let newest_row = [
        s.orders().next_back().map(|r| r.seq),
        s.results().next_back().map(|r| r.seq),
    ];
    Before {
        people: people(s),
        newest_row: newest_row.into_iter().flatten().max().unwrap_or(0),
    }
}

fn notice(changes: &[(&str, Rt, &str)]) -> Option<Vec<u8>> {
    if changes.is_empty() {
        return None;
    }
    let mut j = J::new();
    j.obj();
    j.key("changes");
    j.arr();
    for (event, rt, id) in changes {
        j.obj();
        j.s("event", event);
        j.s("resourceType", rt.name());
        j.s("id", id);
        j.end_obj();
    }
    j.end_arr();
    j.end_obj();
    Some(j.buf)
}

/// The notice for what happened since `was`; `None` = nothing changed.
/// A row that only left its ring to make room is not reported.
#[must_use]
pub fn changes_since(was: &Before, s: &Store) -> Option<Vec<u8>> {
    let now = people(s);
    let mut out: Vec<(&str, Rt, &str)> = Vec::new();
    for (rt, id, hash) in &now {
        match was.people.iter().find(|(r, i, _)| r == rt && i == id) {
            None => out.push(("created", *rt, id)),
            Some((_, _, h)) if h != hash => out.push(("updated", *rt, id)),
            Some(_) => {}
        }
    }
    for (rt, id, _) in &was.people {
        if !now.iter().any(|(r, i, _)| r == rt && i == id) {
            out.push(("removed", *rt, id));
        }
    }
    let new = |seq: &u64| *seq > was.newest_row;
    let orders = s.orders().map(|r| r.seq).filter(new);
    let results = s.results().map(|r| r.seq).filter(new);
    let rows: Vec<(Rt, String)> = orders
        .map(|n| (Rt::ServiceRequest, row_id('o', n)))
        .chain(results.map(|n| (Rt::Observation, row_id('r', n))))
        .collect();
    out.extend(rows.iter().map(|(rt, id)| ("created", *rt, id.as_str())));
    notice(&out)
}

/// The notice for the `count` newest measurements of one 11073 agent, which
/// has sent `total` so far.  Same ids as [`DeviceObs`] gives.
#[must_use]
pub fn device_changes(agent: u64, total: u32, count: u32) -> Option<Vec<u8>> {
    let ids: Vec<String> = (1..=count)
        .rev()
        .map(|back| device_id(agent, total.wrapping_sub(back)))
        .collect();
    let out: Vec<(&str, Rt, &str)> = ids
        .iter()
        .map(|id| ("created", Rt::Observation, id.as_str()))
        .collect();
    notice(&out)
}

/// Every number in a JSON text as a string of the same characters, for device
/// Python: its 32-bit floats would show 4.10 as 4.1 and round a long value.
#[must_use]
pub fn quote_numbers(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    let (mut in_str, mut esc, mut in_num) = (false, false, false);
    for c in s.chars() {
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        let num = if in_num {
            c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-')
        } else {
            c.is_ascii_digit() || c == '-'
        };
        if num != in_num {
            out.push('"');
            in_num = num;
        }
        if c == '"' {
            in_str = true;
        }
        out.push(c);
    }
    if in_num {
        out.push('"');
    }
    out
}

/// Answer `GET <path>` from what the stores hold.  `base` = [`base_url`].
#[must_use]
pub fn answer(path: &[u8], base: &str, store: &Store, dev: &[DeviceObs]) -> Reply {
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
        Ok(Target::Search(rt, p)) => search(rt, &p, base, store, dev),
    }
}

/// As many matches of `page`, with what they bring along, as fit in
/// `budget` bytes (never none), and the Patients to include.
fn fit_page<'a>(
    p: &Params,
    page: &'a [Hit],
    (base_len, budget): (usize, usize),
    store: &Store,
    dev: &[DeviceObs],
) -> (&'a [Hit], Vec<Hit>) {
    // `fullUrl`, `search` and punctuation around one resource.
    let cost = |h: &Hit| h.body.len() + h.id.len() + base_len + 90;
    let mut patients: Vec<Hit> = Vec::new();
    let mut used = 0;
    for (n, h) in page.iter().enumerate() {
        used += cost(h) + h.from.as_deref().map_or(0, &cost);
        let new = h
            .patient
            .as_ref()
            .filter(|id| p.include_patient && !patients.iter().any(|x| x.id == **id));
        let pat = new.and_then(|id| {
            let want = Params {
                id: Some(id.clone()),
                ..Params::default()
            };
            collect(Rt::Patient, store, dev, &want).into_iter().next()
        });
        used += pat.as_ref().map_or(0, &cost);
        if n > 0 && used > budget {
            return (page.get(..n).unwrap_or(&[]), patients);
        }
        patients.extend(pat);
    }
    (page, patients)
}

fn search(rt: Rt, p: &Params, base: &str, store: &Store, dev: &[DeviceObs]) -> Reply {
    // The links repeat the parameters, percent-encoded: up to three times.
    let url = search_url(rt, p, base, MAX_ENTRIES).len();
    if url > MAX_URL {
        return refuse(ReqError::Bad("The search is too long."));
    }
    let size = (base.len(), PAGE_BYTES - 3 * url);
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
    let slice = |from: usize, to: usize| all.get(from..to.min(total)).unwrap_or(&[]);
    let (page, patients) = fit_page(p, slice(offset, offset + take), size, store, dev);
    let end = offset + page.len();
    // The previous page must reach this one, so it starts no further back
    // than what fits: halve the step until it does.
    let mut back = take.min(offset);
    while back > 1 {
        let want = slice(offset - back, offset);
        if fit_page(p, want, size, store, dev).0.len() == back {
            break;
        }
        back /= 2;
    }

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
        j.s("url", &search_url(rt, p, base, at));
        j.end_obj();
    };
    link(&mut j, "self", offset);
    if offset > 0 && take > 0 {
        link(&mut j, "previous", offset - back);
    }
    if end < total && take > 0 {
        link(&mut j, "next", end);
    }
    j.end_arr();
    // FHIR JSON has no empty arrays: no match = no `entry` at all.
    if !page.is_empty() {
        j.key("entry");
        j.arr();
    }
    let mut sent = 0;
    let mut entry = |j: &mut J, rt: Rt, id: &str, body: &[u8], mode: &str| {
        let mut full = String::from(base);
        for part in ["/", rt.name(), "/", id] {
            full.push_str(part);
        }
        j.obj();
        j.s("fullUrl", &full);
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
        entry(&mut j, rt, &h.id, &h.body, "match");
        sent += 1;
        if let Some(v) = &h.from {
            entry(&mut j, Rt::Provenance, &v.id, &v.body, "include");
            sent += 1;
        }
    }
    for pat in &patients {
        entry(&mut j, Rt::Patient, &pat.id, &pat.body, "include");
        sent += 1;
    }
    if !page.is_empty() {
        j.end_arr();
    }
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

/// The search as a URL with `_offset = at`.
fn search_url(rt: Rt, p: &Params, base: &str, at: usize) -> String {
    let mut u = String::from(base);
    u.push('/');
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
    if let Some(v) = &p.name {
        add(&mut u, "name", v);
    }
    if let Some(t) = &p.gender {
        add(&mut u, "gender", &tok(t));
    }
    for (k, v) in [("family", &p.family), ("address", &p.address)] {
        if let Some(v) = v {
            add(&mut u, k, v);
        }
    }
    for d in &p.dates {
        add(&mut u, date_param(rt).unwrap_or("date"), &d.raw);
    }
    for d in &p.died {
        add(&mut u, "death-date", &d.raw);
    }
    if !p.status.is_empty() {
        let list: Vec<String> = p.status.iter().map(tok).collect();
        add(&mut u, "status", &list.join(","));
    }
    for (k, t) in [
        ("class", &p.class),
        ("type", &p.kind),
        ("discharge-disposition", &p.disposition),
    ] {
        if let Some(t) = t {
            add(&mut u, k, &tok(t));
        }
    }
    if let Some(id) = &p.location {
        add(&mut u, "location", id);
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
    if p.revinclude {
        add(&mut u, "_revinclude", "Provenance:target");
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

/// The `rest.resource` entries of the CapabilityStatement for the nine
/// types, each a JSON object, comma-separated, with NO leading or trailing
/// comma.  Listed only by a build that registered the routes.
#[must_use]
pub fn capability_resources() -> Vec<u8> {
    let params: [(Rt, &[(&str, &str)]); 9] = [
        (
            Rt::Patient,
            &[
                ("_id", "token"),
                ("identifier", "token"),
                ("name", "string"),
                ("family", "string"),
                ("birthdate", "date"),
                ("death-date", "date"),
                ("gender", "token"),
            ],
        ),
        (
            Rt::Encounter,
            &[
                ("_id", "token"),
                ("identifier", "token"),
                ("patient", "reference"),
                ("date", "date"),
                ("status", "token"),
                ("class", "token"),
                ("type", "token"),
                ("location", "reference"),
                ("discharge-disposition", "token"),
            ],
        ),
        (
            Rt::Observation,
            &[
                ("_id", "token"),
                ("patient", "reference"),
                ("category", "token"),
                ("code", "token"),
                ("date", "date"),
                ("status", "token"),
            ],
        ),
        (
            Rt::ServiceRequest,
            &[
                ("_id", "token"),
                ("patient", "reference"),
                ("category", "token"),
                ("code", "token"),
                ("authored", "date"),
                ("status", "token"),
            ],
        ),
        (
            Rt::Practitioner,
            &[
                ("_id", "token"),
                ("identifier", "token"),
                ("name", "string"),
            ],
        ),
        (
            Rt::Organization,
            &[("_id", "token"), ("name", "string"), ("address", "string")],
        ),
        (
            Rt::Location,
            &[("_id", "token"), ("name", "string"), ("address", "string")],
        ),
        (Rt::Specimen, &[("_id", "token"), ("patient", "reference")]),
        (Rt::Provenance, &[("_id", "token")]),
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
        if !Rt::RECORDS.contains(&rt) {
            j.end_obj();
            continue;
        }
        j.key("searchRevInclude");
        j.arr();
        j.val_s("Provenance:target");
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
        _ => return Checked::Rejected("This resource type is not validated here."),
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

    /// What `feed` changes, as an app reads it: "event Type id" lines.
    fn heard(s: &mut Store, mtype: &str, rest: &str) -> Vec<String> {
        let was = before(s);
        feed(s, mtype, rest);
        changes_since(&was, s).map_or_else(Vec::new, |b| lines(&b))
    }

    fn lines(notice: &[u8]) -> Vec<String> {
        let text = core::str::from_utf8(notice).expect("utf8");
        let v = json_lite::parse(text).expect("json");
        let Some(a) = v.get("changes").and_then(Value::as_arr) else {
            panic!("no changes: {text}");
        };
        a.iter()
            .map(|c| {
                let f = |k: &str| c.get(k).and_then(Value::as_str).expect("text");
                format!("{} {} {}", f("event"), f("resourceType"), f("id"))
            })
            .collect()
    }

    #[test]
    fn an_app_hears_what_a_message_changed() {
        let mut s = Store::new();
        let pid = "PID|1||M1^^^HOSP^MR||Zeta^Uniquename|||F\r";
        let admit = format!("{pid}PV1|1|I|ICU^2^B^MAIN||||||||||||||||V77\r");
        let new = heard(&mut s, "ADT^A01", &admit);
        assert_eq!(new.len(), 2, "{new:?}");
        assert!(new[0].starts_with("created Patient p-"));
        assert!(new[1].starts_with("created Encounter e-"));
        // Every id in a notice can be read.
        for l in &new {
            let mut w = l.split(' ').skip(1);
            let path = format!("/fhir/{}/{}", w.next().unwrap(), w.next().unwrap());
            assert_eq!(answer(path.as_bytes(), BASE, &s, &[]).status, Status::Ok);
        }
        assert!(new
            .iter()
            .all(|l| !l.contains("Uniquename") && !l.contains("M1")));

        // The same again changes nothing; a transfer changes the stay only.
        assert!(heard(&mut s, "ADT^A08", &admit)
            .iter()
            .all(|l| !l.contains("Patient")));
        let moved = heard(
            &mut s,
            "ADT^A02",
            &format!("{pid}PV1|1|I|ICU^3^A^MAIN||||||||||||||||V77\r"),
        );
        assert_eq!(moved, [new[1].replace("created", "updated")]);

        // An order and two results: one notice, one entry each.
        let o = heard(&mut s, "ORM^O01", &format!("{pid}ORC|NW|P1\r"));
        assert_eq!(o, ["created ServiceRequest o-1"]);
        let r = heard(
            &mut s,
            "ORU^R01",
            &format!("{pid}OBR|1|P1||T^t\rOBX|1|NM|A^a||1|||||F\rOBX|2|NM|B^b||2|||||F\r"),
        );
        assert_eq!(r, ["created Observation r-2", "created Observation r-3"]);

        // Cancelled admission: the stay goes, the patient still has results
        // but is known by id alone now.
        let gone = heard(&mut s, "ADT^A11", &admit);
        assert!(
            gone.contains(&new[1].replace("created", "removed")),
            "{gone:?}"
        );
        assert!(
            gone.contains(&new[0].replace("created", "updated")),
            "{gone:?}"
        );
    }

    #[test]
    fn a_new_patient_in_a_taken_bed_removes_the_old_stay() {
        let mut s = Store::new();
        let bed = "PV1|1|I|ICU^2^B^MAIN\r";
        heard(&mut s, "ADT^A01", &format!("PID|1||M1^^^H^MR\r{bed}"));
        let l = heard(&mut s, "ADT^A01", &format!("PID|1||M2^^^H^MR\r{bed}"));
        let n = |w: &str| l.iter().filter(|x| x.starts_with(w)).count();
        assert_eq!((n("created"), n("removed")), (2, 2), "{l:?}");
    }

    #[test]
    fn a_full_list_still_reports_the_new_row() {
        let mut s = Store::new();
        for _ in 0..300 {
            feed(&mut s, "ORM^O01", "PID|1||M1^^^H^MR\rORC|NW|P\r");
        }
        let l = heard(&mut s, "ORM^O01", "PID|1||M1^^^H^MR\rORC|NW|P\r");
        assert_eq!(l, ["created ServiceRequest o-301"]);
    }

    #[test]
    fn a_device_notice_names_the_ids_a_reader_gets() {
        let d = dev();
        // Two new, eight in all: numbers 6 and 7, and `dev()` is number 7.
        let l = lines(&device_changes(0xABCD, 8, 2).expect("notice"));
        assert_eq!(l.len(), 2);
        assert_eq!(
            l[1],
            format!("created Observation {}", device_obs_id(&d[0]))
        );
        assert!(device_changes(0xABCD, 8, 0).is_none());
    }

    #[test]
    fn numbers_reach_a_script_as_sent() {
        assert_eq!(
            quote_numbers(r#"{"value":4.10,"n":[-1,2e-3],"s":"a 5 \" 6"}"#),
            r#"{"value":"4.10","n":["-1","2e-3"],"s":"a 5 \" 6"}"#
        );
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

    const BASE: &str = "https://dev:8443/fhir";

    fn get(path: &str, s: &Store) -> (Status, Value, usize) {
        let path = path.strip_prefix("https://dev:8443").unwrap_or(path);
        let r = answer(path.as_bytes(), BASE, s, &dev());
        let text = core::str::from_utf8(&r.body).expect("utf8");
        (
            r.status,
            json_lite::parse(text).expect("valid JSON"),
            r.resources,
        )
    }

    /// Every kept result can be read, page by page, from a full store.
    #[test]
    fn a_full_store_is_read_whole() {
        use super::super::hl7_store::{ORDERS_MAX, RESULTS_MAX};
        let mut s = Store::new();
        let mut take = |mtype: &str, rest: String| {
            let m = format!("MSH|^~\\&|A|F|||20261223||{mtype}|C|P|2.5\r{rest}");
            s.apply(
                super::super::hl7_msg::parse(m.as_bytes())
                    .expect("parse")
                    .expect("typed"),
                1,
            );
        };
        for i in 0..ORDERS_MAX {
            take(
                "ORM^O01",
                format!("PID|1||P{i}^^^H^MR\rORC|NW|O{i}\rOBR|1|O{i}||2345-7^Glucose^LN\r"),
            );
        }
        for i in 0..RESULTS_MAX {
            take("ORU^R01", format!("PID|1||P{}^^^H^MR\rOBR|1|||2345-7^Glucose^LN\rOBX|1|NM|2345-7^Glucose^LN||{i}|mg/dL|||||F\r", i % 256));
        }
        let mut url = String::from("/fhir/Observation?category=laboratory");
        let mut ids = std::collections::BTreeSet::new();
        let t = std::time::Instant::now();
        let mut pages = 0;
        loop {
            let (st, b, _) = get(&url, &s);
            assert_eq!(st, Status::Ok);
            pages += 1;
            for e in entries(&b) {
                let id = e.get("id").and_then(Value::as_str);
                ids.insert(id.expect("id").to_string());
            }
            let next = b
                .get("link")
                .and_then(Value::as_arr)
                .unwrap_or_default()
                .iter()
                .find_map(|l| {
                    (l.get("relation").and_then(Value::as_str) == Some("next")).then(|| {
                        l.get("url")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string()
                    })
                });
            match next {
                Some(n) => url = n,
                None => break,
            }
        }
        eprintln!("full store: {pages} pages in {:?}", t.elapsed());
        assert_eq!(ids.len(), RESULTS_MAX);
    }

    fn entries(v: &Value) -> Vec<&Value> {
        v.get("entry")
            .and_then(Value::as_arr)
            .unwrap_or_default()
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
        // Patient named only by a result: the same unknown forms.
        let (_, b, _) = get("/fhir/Patient?identifier=M300", &s);
        let p = entries(&b)[0];
        assert_eq!(profile_of(p), Some(PROFILE_PATIENT));
        let name = p.get("name").and_then(Value::as_arr).expect("name");
        assert!(name[0].get("family").is_none() && name[0].get("extension").is_some());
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
    fn a_coded_result_value_is_coded_only_when_the_system_is_published() {
        let x = |ty: &str, v: &str| {
            let mut s = Store::new();
            feed(
                &mut s,
                "ORU^R01",
                &format!("PID|1||9\rOBR|1\rOBX|1|{ty}|5778-6^Color^LN||{v}||||||F"),
            );
            let (_, b, _) = get("/fhir/Observation", &s);
            let o = entries(&b)[0];
            let Some(c) = o.get("valueCodeableConcept") else {
                assert!(o.get("valueString").is_some());
                return None;
            };
            let coding = &c.get("coding").and_then(Value::as_arr).expect("coding")[0];
            let part =
                |v: &Value, k: &str| v.get(k).and_then(Value::as_str).expect("text").to_string();
            Some(format!(
                "{}/{}/{}",
                part(coding, "code"),
                part(c, "text"),
                part(coding, "system")
            ))
        };
        assert_eq!(
            x("CWE", "260385009^Negative^SCT").as_deref(),
            Some("260385009/Negative/http://snomed.info/sct")
        );
        assert_eq!(x("CWE", "NEG^Negative^L"), None);
        assert_eq!(x("CWE", "a\\S\\b^see note"), None);
        assert_eq!(x("CWE", "260385009^Negative^SCT^N^Neg^L"), None);
        assert_eq!(x("CWE", "^Negative^SCT"), None);
        assert_eq!(x("ST", "260385009^Negative^SCT"), None);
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
            "/fhir/Observation?code=urn:iso:std:iso:11073:10101%7C150456",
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
        // The ORC with no OBR has no code: said so, never left out.
        assert_eq!(profile_of(rs[1]), Some(PROFILE_SERVICE_REQUEST));
        let coding = rs[1].get("code").and_then(|c| c.get("coding"));
        let coding = coding.and_then(Value::as_arr).expect("coding");
        assert_eq!(
            coding[0].get("system").and_then(Value::as_str),
            Some(SYS_DAR)
        );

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
        for rt in Rt::RECORDS {
            let r = answer(format!("/fhir/{}", rt.name()).as_bytes(), BASE, &s, &dev());
            let text = core::str::from_utf8(&r.body).expect("utf8");
            let b = json_lite::parse(text).expect("json");
            for res in entries(&b) {
                let Some(id) = res.get("id").and_then(Value::as_str) else {
                    panic!("no id");
                };
                let one = answer(
                    format!("/fhir/{}/{id}", rt.name()).as_bytes(),
                    BASE,
                    &s,
                    &dev(),
                );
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
        // Patient x3, Encounter x1, Observation x2, ServiceRequest x2.
        assert_eq!(claimed, 8);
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
            Some("https://dev:8443/fhir/Observation?code=http%3A%2F%2Floinc.org%7C2345-7&_include=Observation%3Apatient&_count=1")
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
    fn date_spans_and_comparators() {
        assert_eq!(date_span("1970-01-01"), Some((0, 86_400)));
        assert_eq!(date_span("2000-02"), Some((949_363_200, 951_868_800)));
        assert_eq!(
            date_span("2026-12-12T09:30:00+01:00").map(|s| s.0),
            Some(1_797_064_200)
        );
        assert_eq!(
            date_span("2026-12-12T08:30:00.000Z"),
            date_span("2026-12-12T09:30:00+01:00")
        );
        for bad in [
            "",
            "26",
            "2026-13",
            "2026-02-30",
            "2026-1-01",
            "2026-12-12T",
            "2026-12-12T09",
            "2026-12-12T09:30",
            "2026-12-12T09:30:00 01:00",
            "2026-12-12T09:30:00.5Z",
            "2026-12-12T25:00Z",
            "2026-12T09:30Z",
            "2026-12-12T09:30:00:00Z",
            "2026-12-12T99999999999:30:00Z",
            "2026-12-12T09:99999999999:00Z",
            "2026-12-12T09:30:99999999999Z",
            "\u{e9}\u{e9}",
        ] {
            assert_eq!(date_span(bad), None, "{bad}");
        }
        let day = date_span("2026-12-12").expect("day");
        for (v, want) in [
            ("2026-12-12", true),
            ("eq2026-12", true),
            ("2026-12-13", false),
            ("gt2026-12-12", false),
            ("ge2026-12-12", true),
            ("gt2026-12-11", true),
            ("lt2026-12-12", false),
            ("le2026-12-12", true),
            ("lt2026-12-13", true),
            // The day reaches past this instant, on both sides.
            ("gt2026-12-12T10:00:00Z", true),
            ("lt2026-12-12T10:00:00Z", true),
        ] {
            assert_eq!(DateBound::parse(v).expect(v).holds(day), want, "{v}");
        }
        for v in ["ne2026", "ap2026-12-12", "sa2026", "ge", "\u{e9}2026"] {
            assert_eq!(DateBound::parse(v), None, "{v}");
        }
    }

    #[test]
    fn the_searches_us_core_requires() {
        let mut s = Store::new();
        let admit = "|".repeat(25);
        feed(
            &mut s,
            "ADT^A01",
            &format!("PID|1||M1^^^HOSP^MR||Doe^Jane||19800229|F\rPV1|1|I|ICU^2^B||||||||||||||||V1{admit}20261211\r"),
        );
        // An update with neither place nor PV1-44, then a transfer.
        for (ev, pv1) in [("A08", "PV1|1|I|\r"), ("A02", "PV1|1|I|ICU^3^A\r")] {
            feed(
                &mut s,
                &format!("ADT^{ev}"),
                &format!("PID|1||M1^^^HOSP^MR||Doe^Jane||19800229|F\r{pv1}"),
            );
        }
        feed(
            &mut s,
            "ORM^O01",
            "PID|1||M1^^^HOSP^MR\rORC|NW|P1|||||||20261212\rOBR|1|P1||2345-7^Gluc^LN||||||||||||||||||||LAB\rORC|NW|P2|||||||x!\rOBR|2|P2||9^Panel^L\r",
        );
        feed(
            &mut s,
            "ORU^R01",
            "PID|1||M1^^^HOSP^MR\rOBR|1|P1||2345-7^Gluc^LN\rOBX|1|NM|2345-7^Gluc^LN||97|mg/dL^^UCUM|||||F|||20261212\rOBX|2|NM|8867-4^HR^LN||72|/min|||||F|||20261212\rOBX|3|NM|2951-2^Na^LN||140||||||F\r",
        );
        for (path, want) in [
            ("/fhir/Patient?name=doe", 1),
            ("/fhir/Patient?name=JAN", 1),
            ("/fhir/Patient?name=ane", 0),
            ("/fhir/Patient?name=Doe&birthdate=1980-02-29", 1),
            ("/fhir/Patient?name=Doe&birthdate=1980-02-28", 0),
            ("/fhir/Patient?name=Doe&gender=female", 1),
            ("/fhir/Patient?name=Doe&gender=male", 0),
            ("/fhir/Encounter?date=ge2026-12-11&date=lt2026-12-12", 1),
            ("/fhir/Encounter?date=lt2026-12-11", 0),
            // Still there: the stay has no end.
            ("/fhir/Encounter?date=gt2027", 1),
            ("/fhir/Observation?category=laboratory&date=2026-12-12", 1),
            ("/fhir/Observation?category=laboratory", 2),
            ("/fhir/Observation?category=laboratory&date=gt2026-12-12", 0),
            (
                "/fhir/ServiceRequest?category=http://snomed.info/sct%7C108252007",
                1,
            ),
            (
                "/fhir/ServiceRequest?category=108252007&authored=2026-12-12",
                1,
            ),
            ("/fhir/ServiceRequest?authored=gt2026-12-12", 0),
        ] {
            let (st, _, n) = get(path, &s);
            assert_eq!((st, n), (Status::Ok, want), "{path}");
        }
        for bad in [
            "/fhir/Patient?name=",
            "/fhir/Patient?birthdate=29.02.1980",
            "/fhir/Patient?date=1980",
            "/fhir/Observation?authored=2026",
            "/fhir/Observation?date=2026&date=2026&date=2026&date=2026&date=2026",
            // A list would match nothing, which reads as "has none".
            "/fhir/Observation?code=2345-7,2951-2",
            "/fhir/Observation?_revinclude=Provenance:agent",
        ] {
            assert_eq!(get(bad, &s).0, Status::BadRequest, "{bad}");
        }

        // A heart rate is not a laboratory result; UCUM only when said.
        let (_, b, _) = get("/fhir/Observation?code=8867-4", &s);
        let hr = entries(&b)[0];
        assert_eq!(profile_of(hr), None);
        assert_eq!(get("/fhir/Observation?category=vital-signs", &s).2, 1);
        let unit = |o: &Value| {
            o.get("valueQuantity")
                .and_then(|q| q.get("system"))
                .and_then(Value::as_str)
                .map(String::from)
        };
        assert_eq!(unit(hr), None);
        let (_, b, _) = get("/fhir/Observation?code=2345-7", &s);
        let glu = entries(&b)[0];
        assert_eq!(unit(glu).as_deref(), Some(SYS_UCUM));
        // The sender's words are `text`, never LOINC's `display`.
        let code = glu.get("code").expect("code");
        assert_eq!(code.get("text").and_then(Value::as_str), Some("Gluc"));
        let coding = code.get("coding").and_then(Value::as_arr).expect("coding");
        assert!(coding[0].get("display").is_none());
    }

    #[test]
    fn bundle_entries_name_themselves_and_posted_searches_match() {
        let s = sample();
        let (_, b, _) = get("/fhir/Observation?_include=Observation:patient", &s);
        for e in b.get("entry").and_then(Value::as_arr).expect("entry") {
            let r = e.get("resource").expect("resource");
            let part = |k: &str| r.get(k).and_then(Value::as_str).expect("text");
            assert_eq!(
                e.get("fullUrl").and_then(Value::as_str),
                Some(format!("{BASE}/{}/{}", part("resourceType"), part("id")).as_str())
            );
        }
        // No match: no `entry`, because FHIR JSON has no empty arrays.
        let (st, b, _) = get("/fhir/Patient?identifier=nobody", &s);
        assert_eq!(st, Status::Ok);
        assert!(b.get("entry").is_none());

        assert_eq!(
            base_url(Some(b"dev.local:8443")),
            "https://dev.local:8443/fhir"
        );
        for bad in [
            None,
            Some(&b"a/b"[..]),
            Some(b"x\"y"),
            Some(b""),
            Some(b"a@b"),
        ] {
            assert_eq!(base_url(bad), "https://device.invalid/fhir");
        }
        let t = posted_search(b"/fhir/Patient/_search?_count=1", b"identifier=M100\r\n");
        assert_eq!(
            t.as_deref(),
            Some(&b"/fhir/Patient?_count=1&identifier=M100"[..])
        );
        assert_eq!(posted_search(b"/fhir/Patient/_search/x", b""), None);
        let r = answer(&t.expect("target"), BASE, &s, &[]);
        assert_eq!((r.status, r.resources), (Status::Ok, 1));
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
    fn capability_fragment_is_json_and_lists_every_type() {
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
        assert_eq!(types, Rt::ALL.map(Rt::name));
    }

    /// Everything the 2026-12-22 fields can carry, from one sender.
    fn full() -> Store {
        let mut s = Store::new();
        let mut from = |mtype: &str, rest: &str| {
            let m = format!(
                "MSH|^~\\&|LIS|LAB^1.2.3^ISO|R|G|20261212093500+0100||{mtype}|C|P|2.5\r{rest}"
            );
            let t = super::super::hl7_msg::parse(m.as_bytes())
                .expect("parse")
                .expect("typed");
            let src = super::super::hl7_msg::source(m.as_bytes(), None);
            s.apply_from(t, 1000, src);
        };
        let pid = "PID|1||M1^^^H^MR||Doe^Jane^^Jr^^^L~Roe^Jane^^^^^M^^^^^^20100501||19800229|F||2106-3~2028-9~X|1 Main St&Main St&1^Apt 2^Bern^BE^3000^CH^H||^PRN^PH^^1^555^0100~^NET^Internet^a@b.example|^WPN^PH^^^^^^^^^+1 555 0199|eng|||||||N|||||||20261213|Y\r";
        from(
            "ADT^A01",
            &format!(
                "{pid}PV1|1|I|ICU^2^B^MAIN||||D1^Att^Ann^^^^^^H|R1^Ref^Rob^^^^^^H{}V1{}20261210\rPV2|||R07.4^Chest pain^I10\rROL|1|AD|AT|D1^Att^Ann^^^^^^H|20261210|20261213\r",
                "|".repeat(11),
                "|".repeat(25)
            ),
        );
        from(
            "ADT^A03",
            &format!(
                "{pid}PV1|1|I|{}V1{}01{}20261213\r",
                "|".repeat(16),
                "|".repeat(17),
                "|".repeat(9)
            ),
        );
        from(
            "OML^O21",
            &format!("PID|1||M1^^^H^MR\rORC|NW|P1||||||||||1234567893^Order^Olga^^^^^^^^^^NPI||^WPN^PH^^^^^^^^^+1 555 0111{}5 Way^^Bern^BE^3000^^O\rTQ1|1||||||20261212|20261214\rOBR|1|P1||2345-7^Gluc^LN{}R73.9^High^I10\r", "|".repeat(10), "|".repeat(27)),
        );
        from(
            "ORU^R01",
            "PID|1||M1^^^H^MR\rOBR|1|P1||2345-7^Gluc^LN\rOBX|1|NM|2345-7^Gluc^LN||97|mg/dL|||||F|||20261212\rSPM|1|PL1^FL1||BLD^Whole blood^HL70487||||LA^Left arm^L|||||||||20261212\r",
        );
        s
    }

    fn at<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
        path.split('.')
            .try_fold(v, |v, k| match k.parse::<usize>() {
                Ok(i) => v.as_arr()?.get(i),
                Err(_) => v.get(k),
            })
    }

    #[test]
    fn an_update_after_discharge_leaves_the_stay_finished() {
        let mut s = Store::new();
        let gap = "|".repeat(16);
        let end = format!("{}01{}20261213", "|".repeat(17), "|".repeat(9));
        for (ev, place, more) in [("A01", "W^1^A", ""), ("A03", "", &end[..]), ("A08", "", "")] {
            let m = format!("MSH|^~\\&|A|B|||2026||ADT^{ev}|C|P|2.5\rPID|1||P1^^^H^MR\rPV1|1|I|{place}{gap}V1{more}\r");
            let t = super::super::hl7_msg::parse(m.as_bytes())
                .expect("parse")
                .expect("typed");
            s.apply(t, 1);
        }
        let (st, b, _) = get("/fhir/Encounter", &s);
        assert_eq!(st, Status::Ok);
        let e = entries(&b).first().map(|v| (*v).clone()).expect("kept");
        let text = |p: &str| at(&e, p).and_then(Value::as_str).map(String::from);
        assert_eq!(text("status").as_deref(), Some("finished"));
        assert_eq!(text("period.end").as_deref(), Some("2026-12-13"));
        assert_eq!(
            text("hospitalization.dischargeDisposition.coding.0.code").as_deref(),
            Some("01")
        );
    }

    #[test]
    fn what_the_sender_states_is_served() {
        let s = full();
        let first = |path: &str| {
            let (st, b, _) = get(path, &s);
            assert_eq!(st, Status::Ok, "{path}");
            entries(&b).first().map(|v| (*v).clone()).expect(path)
        };
        let is = |v: &Value, path: &str, want: &str| {
            assert_eq!(at(v, path).and_then(Value::as_str), Some(want), "{path}");
        };
        let p = first("/fhir/Patient");
        is(&p, "extension.0.extension.0.valueCoding.code", "2028-9");
        is(&p, "extension.0.extension.2.valueString", "Asian, White");
        is(&p, "extension.1.extension.0.valueCoding.code", "2186-5");
        is(&p, "name.0.suffix.0", "Jr");
        is(&p, "name.1.family", "Roe");
        is(&p, "name.1.period.end", "2010-05-01");
        is(&p, "telecom.0.value", "+1 555 0100");
        is(&p, "telecom.1.value", "a@b.example");
        is(&p, "telecom.2.use", "work");
        is(&p, "deceasedDateTime", "2026-12-13");
        is(&p, "address.0.line.0", "1 Main St");
        is(&p, "address.0.postalCode", "3000");
        is(&p, "address.0.country", "CH");
        is(&p, "communication.0.language.coding.0.code", "en");

        let e = first("/fhir/Encounter");
        is(&e, "status", "finished");
        is(&e, "period.start", "2026-12-10");
        is(&e, "period.end", "2026-12-13");
        is(&e, "participant.0.type.0.coding.0.code", "ATND");
        is(&e, "participant.0.period.end", "2026-12-13");
        assert!(at(&e, "participant.1.period").is_none());
        assert!(at(&e, "participant.2").is_none());
        is(&e, "reasonCode.0.text", "Chest pain");
        is(
            &e,
            "hospitalization.dischargeDisposition.coding.0.code",
            "01",
        );

        let r = first("/fhir/ServiceRequest");
        is(&r, "occurrencePeriod.start", "2026-12-12");
        is(&r, "occurrencePeriod.end", "2026-12-14");
        is(&r, "requester.display", "Olga Order");
        is(&r, "reasonCode.0.coding.0.code", "R73.9");
        let sp = first("/fhir/Specimen");
        is(&sp, "identifier.0.value", "FL1");
        is(&sp, "type.coding.0.code", "BLD");
        is(&sp, "collection.collectedDateTime", "2026-12-12");
        let who = first("/fhir/Practitioner?name=order");
        is(&who, "identifier.0.system", SYS_NPI);
        is(&who, "telecom.0.value", "+1 555 0111");
        is(&who, "address.0.city", "Bern");
        is(
            &first("/fhir/Organization?name=lab"),
            "identifier.0.value",
            "urn:oid:1.2.3",
        );
        is(&first("/fhir/Location?name=main"), "name", "MAIN ICU 2 B");
    }

    /// Every reference in every resource names one the device serves.
    #[test]
    fn references_resolve() {
        fn refs(v: &Value, out: &mut Vec<String>) {
            if let Some(a) = v.as_arr() {
                a.iter().for_each(|x| refs(x, out));
            }
            for (k, x) in v.as_obj().unwrap_or_default() {
                match x.as_str() {
                    Some(r) if k == "reference" => out.push(String::from(r)),
                    _ => refs(x, out),
                }
            }
        }
        for s in [sample(), full()] {
            let mut all = Vec::new();
            for rt in Rt::ALL {
                refs(&get(&format!("/fhir/{}", rt.name()), &s).1, &mut all);
            }
            assert!(all.len() > 5);
            for r in all {
                assert_eq!(get(&format!("/fhir/{r}"), &s).0, Status::Ok, "{r}");
            }
        }
    }

    #[test]
    fn provenance_says_who_sent_it_and_never_guesses() {
        let s = full();
        for rt in Rt::RECORDS {
            let path = format!("/fhir/{}?_revinclude=Provenance:target", rt.name());
            let (st, b, _) = get(&path, &s);
            assert_eq!(st, Status::Ok);
            let all = entries(&b);
            let prov: Vec<_> = all
                .iter()
                .filter(|r| r.get("resourceType").and_then(Value::as_str) == Some("Provenance"))
                .collect();
            assert_eq!(prov.len(), 1, "{path}");
            let target = at(prov[0], "target.0.reference").and_then(Value::as_str);
            let own = all[0].get("id").and_then(Value::as_str).expect("id");
            assert_eq!(target, Some(format!("{}/{own}", rt.name()).as_str()));
            assert_eq!(
                prov[0].get("recorded").and_then(Value::as_str),
                Some("2026-12-12T09:35:00+01:00")
            );
            // An order has an author of its own.
            let by = at(prov[0], "agent.0.who.reference").and_then(Value::as_str);
            let person = by.is_some_and(|b| b.starts_with("Practitioner/"));
            assert_eq!(person, rt == Rt::ServiceRequest);
            assert_eq!(at(prov[0], "agent.0.onBehalfOf").is_some(), person);
            let id = prov[0].get("id").and_then(Value::as_str).expect("id");
            assert_eq!(get(&format!("/fhir/Provenance/{id}"), &s).0, Status::Ok);
        }
        // The sender of `sample` is not known: answered, with none.
        let (st, b, _) = get("/fhir/Patient?_revinclude=Provenance:target", &sample());
        assert_eq!((st, entries(&b).len()), (Status::Ok, 3));

        let src = |sent: &str, unix| {
            recorded(&Source {
                sent: Txt::from_raw(sent.as_bytes()).expect("fits"),
                received_unix: unix,
                ..Source::default()
            })
        };
        // Seconds or a zone missing: the time of receipt, if there is one.
        for t in ["202612120930+0100", "20261212093000", "20261212", ""] {
            assert_eq!(src(t, None), None, "{t}");
            assert_eq!(src(t, Some(0)).as_deref(), Some("1970-01-01T00:00:00Z"));
        }
    }

    #[test]
    fn the_optional_searches() {
        let s = full();
        let (_, b, _) = get("/fhir/Location", &s);
        let loc = entries(&b)[0]
            .get("id")
            .and_then(Value::as_str)
            .expect("id")
            .to_string();
        for (path, want) in [
            ("/fhir/Patient?birthdate=1980-02-29&family=doe", 1),
            ("/fhir/Patient?family=roe&gender=female", 1),
            ("/fhir/Patient?family=jane", 0),
            ("/fhir/Patient?death-date=2026-12-13&family=doe", 1),
            ("/fhir/Patient?death-date=lt2026-12-13", 0),
            ("/fhir/Encounter?identifier=V1", 1),
            ("/fhir/Encounter?identifier=V2", 0),
            ("/fhir/Encounter?status=in-progress,finished", 1),
            ("/fhir/Encounter?status=in-progress", 0),
            ("/fhir/Encounter?class=IMP&type=I", 1),
            ("/fhir/Encounter?class=AMB", 0),
            ("/fhir/Encounter?discharge-disposition=01", 1),
            ("/fhir/Encounter?date=gt2026-12-14", 0),
            (&format!("/fhir/Encounter?location={loc}"), 1),
            ("/fhir/Encounter?location=l-0", 0),
            ("/fhir/Observation?status=final", 1),
            ("/fhir/ServiceRequest?status=completed,active", 1),
            ("/fhir/ServiceRequest?status=completed", 0),
            ("/fhir/Practitioner?identifier=1234567893", 1),
            ("/fhir/Location?address=Bern", 0),
        ] {
            let (st, _, n) = get(path, &s);
            assert_eq!((st, n), (Status::Ok, want), "{path}");
        }
        for bad in [
            "/fhir/Encounter?status=",
            "/fhir/Encounter?status=a&status=b",
            "/fhir/Patient?status=active",
            "/fhir/Practitioner?_revinclude=Provenance:target",
            "/fhir/Patient?family=a,b",
        ] {
            assert_eq!(get(bad, &s).0, Status::BadRequest, "{bad}");
        }
        assert!(is_npi("1234567893") && !is_npi("1234567890") && !is_npi("123456789"));
    }

    /// One number under two facilities is two people, and an order's OBR-16
    /// person is not its author.
    #[test]
    fn providers_are_not_mixed_up() {
        let mut s = Store::new();
        for m in [
            "MSH|^~\\&|A|FA|||20261212093500+0100||ADT^A01|1|P|2.5\rPID|1||M1\rPV1|1|I|W^1^A||||100^Smith^Ann\rROL|1|AD|AT|^Jones^Bob|20261201|20261205\r",
            "MSH|^~\\&|A|FB|||20261212093500+0100||ORM^O01|2|P|2.5\rPID|1||M1\rORC|NW|P1||||||||||||555-1000\rOBR|1|P1||1^x||||||||||||100^Jones^Bob\r",
        ] {
            let t = super::super::hl7_msg::parse(m.as_bytes()).expect("parse").expect("typed");
            s.apply_from(t, 1, super::super::hl7_msg::source(m.as_bytes(), None));
        }
        let (_, b, _) = get("/fhir/Practitioner", &s);
        let all = entries(&b);
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|p| p.get("telecom").is_none()));
        let (_, b, _) = get("/fhir/Encounter", &s);
        let e = entries(&b)[0];
        assert!(at(e, "participant.0.period").is_none());
        assert_eq!(
            at(e, "participant.1.individual.display").and_then(Value::as_str),
            Some("Bob Jones")
        );
        let (_, b, _) = get("/fhir/ServiceRequest?_revinclude=Provenance:target", &s);
        let by = at(entries(&b)[1], "agent.0.who.reference")
            .and_then(Value::as_str)
            .expect("who");
        assert!(by.starts_with("Organization/"), "{by}");
    }

    /// A page stops where the TLS buffer would, and its links lead on.
    #[test]
    fn a_page_fits_the_response_buffer() {
        let mut s = Store::new();
        for i in 0..5 {
            let obx: String = (0..50)
                .map(|n| format!("OBX|{n}|ST|2345-7^Gluc^LN||{}||||||F\r", "x".repeat(100)))
                .collect();
            let m = format!("MSH|^~\\&|A|LAB|||20261212093500+0100||ORU^R01|{i}|P|2.5\rPID|1||M{i}\rOBR|1\r{obx}");
            let t = super::super::hl7_msg::parse(m.as_bytes())
                .expect("parse")
                .expect("typed");
            s.apply_from(t, 1, super::super::hl7_msg::source(m.as_bytes(), None));
        }
        let mut url = String::from(
            "/fhir/Observation?_include=Observation:patient&_revinclude=Provenance:target",
        );
        let mut ids = Vec::new();
        loop {
            let path = url.strip_prefix("https://dev:8443").unwrap_or(&url);
            let r = answer(path.as_bytes(), BASE, &s, &[]);
            assert!(r.body.len() < 14_800, "{}", r.body.len());
            let (_, b, _) = get(&url, &s);
            for e in entries(&b) {
                if e.get("resourceType").and_then(Value::as_str) == Some("Observation") {
                    ids.push(String::from(
                        e.get("id").and_then(Value::as_str).expect("id"),
                    ));
                }
            }
            match link(&b, "next") {
                Some(n) => url = String::from(n),
                None => break,
            }
        }
        // Backwards, page by page, nothing is stepped over.
        let mut at = ids.len();
        url = format!("/fhir/Observation?_offset={at}&_include=Observation:patient&_revinclude=Provenance:target");
        while let Some(prev) = link(&get(&url, &s).1, "previous").map(String::from) {
            let (_, b, _) = get(&prev, &s);
            let n = entries(&b)
                .iter()
                .filter(|e| e.get("resourceType").and_then(Value::as_str) == Some("Observation"))
                .count();
            let from: usize = prev
                .split("_offset=")
                .nth(1)
                .and_then(|o| o.split('&').next()?.parse().ok())
                .unwrap_or(0);
            assert!(from < at && from + n >= at, "{from} {n} {at}");
            at = from;
            url = prev;
        }
        assert_eq!(at, 0);
        let long = format!("/fhir/Patient?name={}", "%7C".repeat(500));
        assert_eq!(get(&long, &s).0, Status::BadRequest);
        let n = ids.len();
        ids.sort();
        ids.dedup();
        // 250 results and the device measurement `get` adds.
        assert_eq!((n, ids.len()), (251, 251));
        assert!(capability_resources().len() < 12_000);
    }
}
