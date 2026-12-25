//! Sending released results to a FHIR server (2026-12-23): the rules.
//!
//! Pure leaf: finds the one patient in a search answer, builds the transaction
//! `Bundle` and reads the reply.  Network, sign-in and the questions are
//! elsewhere.  Everything doubtful is refused: a result in a wrong record is
//! worse than a result not sent, and a reply that is not understood is
//! `Unknown`, never `Accepted`.
//!
//! The project's own reading of FHIR R4; never run against a hospital system.

use super::json_lite::{self, Value};
use super::med_remote::{id_ok, percent, under, LinkFail, Url};
use super::med_send::Part;
use super::med_send_flow::{
    agree, named, Checked, Claim, Listed, NoPatient, Outcome, Release, Subject, NOT_CHECKED,
};
use crate::kernel::time_civil;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write as _;

const SYS_URI: &str = "urn:ietf:rfc:3986";
const SYS_LOINC: &str = "http://loinc.org";
const SYS_MDC: &str = "urn:iso:std:iso:11073:10101";
const SYS_UCUM: &str = "http://unitsofmeasure.org";
const SYS_CATEGORY: &str = "http://terminology.hl7.org/CodeSystem/observation-category";

/// What `capable` found missing.
pub const NO_STATEMENT: &str = "no readable CapabilityStatement";
pub const NOT_R4: &str = "FHIR version 4";
pub const NO_SEARCH: &str = "Patient search";
pub const NO_CREATE: &str = "Observation create";
pub const NO_CONDITIONAL: &str = "Observation conditional create";
pub const NO_TRANSACTION: &str = "transaction";
pub const NO_CREATE_SCOPE: &str = "the sign-in was granted no scope for Observation create";

const RECEIVED: &str =
    "Time of receipt by the monitoring device; the measuring device sent no time.";

/// Why `bundle` refused.  Fixed words: a value or an id never gets into them.
pub const BAD_PATIENT: &str = "no usable patient id";
pub const BAD_UUID: &str = "not one new UUID per reading";
pub const BAD_PART: &str = "a reading or a part of it is missing";
pub const BAD_VALUE: &str = "a value is not a number";
pub const EMPTY_TEXT: &str = "a label, name, code or unit is empty";

// ── Reading JSON ────────────────────────────────────────────────────────────

/// `Value::get` gives the first of two equal keys, another reader the last:
/// a resource with two `id`s would be two patients.
fn keys_differ(v: &Value) -> bool {
    match v {
        Value::Obj(o) => {
            let mut keys: Vec<&str> = o.iter().map(|(k, _)| k.as_str()).collect();
            keys.sort_unstable();
            keys.iter().zip(keys.iter().skip(1)).all(|(a, b)| a != b)
                && o.iter().all(|(_, v)| keys_differ(v))
        }
        Value::Arr(a) => a.iter().all(keys_differ),
        _ => true,
    }
}

/// `json_lite` rounds numbers, so nothing below takes an id or a value from
/// one; identifiers must be JSON strings, as FHIR says.
fn parse(body: &str) -> Option<Value> {
    json_lite::parse(body).ok().filter(keys_differ)
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn list<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key).and_then(Value::as_arr).unwrap_or(&[])
}

/// Absent is empty.  Present in another shape is not: a next page or a merged
/// record could be in it.
fn array<'a>(v: &'a Value, key: &str) -> Result<&'a [Value], NoPatient> {
    match v.get(key) {
        None => Ok(&[]),
        Some(a) => a.as_arr().ok_or(NoPatient::Unreadable),
    }
}

/// What each entry of `link` says it is (`relation` of a Bundle, `type` of a
/// Patient); FHIR requires both.
fn linked<'a>(v: &'a Value, key: &str) -> Result<Vec<&'a str>, NoPatient> {
    array(v, "link")?
        .iter()
        .map(|l| str_of(l, key).ok_or(NoPatient::Unreadable))
        .collect()
}

fn is_kind(v: &Value, kind: &str) -> bool {
    str_of(v, "resourceType") == Some(kind)
}

// ── Patient ─────────────────────────────────────────────────────────────────

/// FHIR's own escape: a bare `,` would ask for one of two patients.
fn search_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | ',' | '|' | '$') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Path and query of the patient search, as `med_remote::search_path` gives
/// them (that one refuses long values; this one has nothing to refuse).
#[must_use]
pub fn patient_path(base: &Url, idsystem: &str, id: &str) -> String {
    let mut out = under(base, "Patient?identifier=");
    percent(
        &mut out,
        &alloc::format!("{}|{}", search_text(idsystem), search_text(id)),
    );
    out.push_str("&_count=20");
    out
}

/// `YYYY-MM-DD` as `YYYYMMDD`; a year or a month alone cannot be compared.
fn whole_date(s: &str) -> Option<String> {
    let mut parts = s.split('-');
    let mut num = |len: usize| {
        let p = parts.next()?;
        (p.len() == len && p.bytes().all(|b| b.is_ascii_digit())).then_some(p)
    };
    let (y, m, d) = (num(4)?, num(2)?, num(2)?);
    if parts.next().is_some() {
        return None;
    }
    let (year, month, day) = (y.parse().ok()?, m.parse().ok()?, d.parse::<u8>().ok()?);
    // `days_from_civil` starts in 1970; patients do not.
    if year == 0 || day == 0 || day > time_civil::days_in_month(year, month) {
        return None;
    }
    Some(alloc::format!("{y}{m}{d}"))
}

/// The name goes to a terminal: an escape in it could redraw the question the
/// clinician answers.
fn shown(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn names(r: &Value) -> (String, String) {
    let mut all: Vec<&Value> = list(r, "name").iter().collect();
    // Stable: the server's order decides between equals.
    all.sort_by_key(|n| match str_of(n, "use") {
        Some("official") => 0,
        Some("usual") => 1,
        None => 2,
        // Old, maiden, nickname, anonymous.
        Some(_) => 3,
    });
    all.into_iter()
        .map(|n| {
            let family = str_of(n, "family").or_else(|| str_of(n, "text"));
            let given: Vec<&str> = list(n, "given").iter().filter_map(Value::as_str).collect();
            (shown(family.unwrap_or("")), shown(&given.join(" ")))
        })
        // An empty official entry must not hide the name in the next one.
        .find(|(family, given)| named(family, given).is_ok())
        .unwrap_or_default()
}

/// Byte for byte, on one and the same entry.  A number the hospital marks as
/// `old` may belong to somebody else by now.
fn identifier<'a>(r: &'a Value, idsystem: &str, id: &str) -> Option<&'a Value> {
    list(r, "identifier").iter().find(|i| {
        !idsystem.is_empty()
            && !id.is_empty()
            && str_of(i, "system") == Some(idsystem)
            && str_of(i, "value") == Some(id)
            && str_of(i, "use") != Some("old")
    })
}

/// The one patient of a search answer.  The server may ignore a parameter and
/// answer with others, so the identifier is looked for on the record itself.
///
/// `Unreadable` says nothing about the patient; `NotFound` is the server's
/// clear answer that nobody, or somebody else, has this identifier.
pub fn read_patient(body: &str, idsystem: &str, id: &str) -> Result<Subject, NoPatient> {
    let v = parse(body).ok_or(NoPatient::Unreadable)?;
    if !is_kind(&v, "Bundle") || str_of(&v, "type") != Some("searchset") {
        return Err(NoPatient::Unreadable);
    }
    let mode = |e: &Value| {
        let m = e.get("search").and_then(|s| str_of(s, "mode"));
        m.map(String::from)
    };
    let mut hits = array(&v, "entry")?.iter().filter(|e| {
        let remark = e
            .get("resource")
            .is_some_and(|r| is_kind(r, "OperationOutcome"));
        !(remark && mode(e).as_deref() == Some("outcome"))
    });
    let first = hits.next();
    let total = v.get("total").map(Value::as_f32);
    if hits.next().is_some()
        || total.flatten().is_some_and(|n| n > 1.0)
        || linked(&v, "relation")?.contains(&"next")
    {
        return Err(NoPatient::Several);
    }
    // The server's own count has to agree with what it sent.
    let count = if first.is_some() { 1.0 } else { 0.0 };
    if total.is_some_and(|n| n != Some(count)) {
        return Err(NoPatient::Unreadable);
    }
    let e = first.ok_or(NoPatient::NotFound)?;
    let r = e.get("resource").ok_or(NoPatient::Unreadable)?;
    if !is_kind(r, "Patient") || mode(e).is_some_and(|m| m != "match") {
        return Err(NoPatient::NotFound);
    }
    array(r, "identifier")?;
    let mine = identifier(r, idsystem, id).ok_or(NoPatient::NotFound)?;
    let fhir_id = str_of(r, "id")
        .filter(|i| id_ok(i))
        .ok_or(NoPatient::Unreadable)?;
    let links = linked(r, "type")?;
    if links
        .iter()
        .any(|t| !matches!(*t, "replaced-by" | "replaces" | "refer" | "seealso"))
    {
        return Err(NoPatient::Unreadable);
    }
    let other_than = |key: &str, usual: bool| {
        // A value that is not a plain true / false is not the harmless one.
        r.get(key).is_some_and(|b| b.as_bool() != Some(usual))
    };
    // `replaced-by`: merged into another record, this one must not be used.
    // `modifierExtension`: FHIR forbids using what is not understood there.
    if other_than("active", true)
        || r.get("modifierExtension").is_some()
        || links.contains(&"replaced-by")
    {
        return Err(NoPatient::Inactive);
    }
    // `_deceasedDateTime` stands alone when the day of death is not known.
    if other_than("deceasedBoolean", false)
        || r.get("deceasedDateTime").is_some()
        || r.get("_deceasedDateTime").is_some()
    {
        return Err(NoPatient::Deceased);
    }
    let birth = str_of(r, "birthDate")
        .and_then(whole_date)
        .ok_or(NoPatient::NoBirth)?;
    let (family, given) = names(r);
    named(&family, &given)?;
    let id_type = mine
        .get("type")
        .and_then(|t| list(t, "coding").first())
        .and_then(|c| str_of(c, "code"));
    Ok(Subject {
        id: id.into(),
        authority: String::new(),
        authority_oid: idsystem.strip_prefix("urn:oid:").unwrap_or("").into(),
        id_type: shown(id_type.unwrap_or("")),
        family,
        given,
        birth,
        // As HL7 writes it, for the comparison with the admission list; "not
        // known" stays empty, it contradicts nothing.
        sex: match str_of(r, "gender") {
            Some("male") => "M",
            Some("female") => "F",
            Some("other") => "O",
            _ => "",
        }
        .into(),
        visit: None,
        fhir_id: Some(fhir_id.into()),
    })
}

/// The patient a send goes to: the server's own record, held against the
/// admission list.  Only `authority=` says that the list and the server count
/// with the same numbers; without it the same number may be somebody else.
pub fn subject(
    body: &str,
    idsystem: &str,
    id: &str,
    authority: Option<&str>,
    list: &[Listed],
) -> Result<Subject, NoPatient> {
    let s = read_patient(body, idsystem, id)?;
    if let Some(a) = authority {
        agree(&s, list, a)?;
    }
    Ok(s)
}

/// `e`, which [`subject`] gave, as an app hears it that named `c`.  An answer
/// that is no list of patients says nothing about a person and stays so.
#[must_use]
pub fn for_claim(e: NoPatient, c: &Claim<'_>, body: &str, idsystem: &str, id: &str) -> NoPatient {
    let bundle = parse(body).filter(|v| is_kind(v, "Bundle"));
    let Some(v) = bundle.filter(|v| str_of(v, "type") == Some("searchset")) else {
        return NoPatient::Unreadable;
    };
    let patients = list(&v, "entry").iter().filter_map(|e| e.get("resource"));
    let records: Vec<(String, String)> = patients
        .filter(|r| is_kind(r, "Patient") && identifier(r, idsystem, id).is_some())
        .map(|r| {
            let birth = str_of(r, "birthDate").and_then(whole_date);
            (names(r).0, birth.unwrap_or_default())
        })
        .collect();
    e.for_claim(c, &records)
}

// ── Sign-in ─────────────────────────────────────────────────────────────────

/// A token that ends during the POST would leave a result refused, or worse
/// not known.  Uptime in ms.
#[must_use]
pub fn token_lasts(until_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_add(60_000) <= until_ms
}

// ── Bundle ──────────────────────────────────────────────────────────────────

/// JSON's number grammar (RFC 8259).  The device's digits are written into
/// the message as they are, so `36.50` stays `36.50`; anything else than a
/// number there would change the structure of the message.
#[must_use]
pub fn json_number(s: &str) -> bool {
    /// The rest after at least one digit.
    fn digits(s: &str) -> Option<&str> {
        let rest = s.trim_start_matches(|c: char| c.is_ascii_digit());
        (rest.len() < s.len()).then_some(rest)
    }
    fn number(s: &str) -> Option<&str> {
        let s = s.strip_prefix('-').unwrap_or(s);
        // A leading zero stands alone.
        let mut s = match s.strip_prefix('0') {
            Some(rest) => rest,
            None => digits(s)?,
        };
        if let Some(frac) = s.strip_prefix('.') {
            s = digits(frac)?;
        }
        if let Some(exp) = s.strip_prefix(['e', 'E']) {
            s = digits(exp.strip_prefix(['+', '-']).unwrap_or(exp))?;
        }
        Some(s)
    }
    number(s) == Some("")
}

fn quoted(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `8-4-4-4-12`, lower case.
fn uuid_text(u: &[u8; 16]) -> String {
    let mut out = String::with_capacity(36);
    for (i, b) in u.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Version 4 UUIDs of `raw`, 16 random bytes each.  A run of one single byte is
/// a random source that failed: it gives none, and `bundle` refuses then.
/// Setting the version bits would hide it.
#[must_use]
pub fn uuids(raw: &[u8]) -> Vec<[u8; 16]> {
    raw.chunks_exact(16)
        .filter(|c| c.iter().any(|b| Some(b) != c.first()))
        .filter_map(|c| <[u8; 16]>::try_from(c).ok())
        .map(|mut u| {
            u[6] = u[6] & 0x0F | 0x40;
            u[8] = u[8] & 0x3F | 0x80;
            u
        })
        .collect()
}

/// What finds a send in the EHR: the identifier of its first Observation.
#[must_use]
pub fn reference(uuids: &[[u8; 16]]) -> String {
    let Some(u) = uuids.first() else {
        return String::new();
    };
    let mut out = alloc::format!("urn:uuid:{}", uuid_text(u));
    if uuids.len() > 1 {
        let _ = write!(out, " (first of {})", uuids.len());
    }
    out
}

/// A transaction goes to the base address itself.
#[must_use]
pub fn transaction_path(base: &Url) -> String {
    match base.path.trim_end_matches('/') {
        "" => "/".into(),
        p => p.into(),
    }
}

/// `"code":{...}`.  The name is our own wording, so it is `text` and not the
/// `display` of a code, which has to be the code system's.
fn code(out: &mut String, codes: &[(&str, &str)], name: &str) {
    out.push_str("\"code\":{\"coding\":[");
    for (i, (system, code)) in codes.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str("{\"system\":");
        quoted(out, system);
        out.push_str(",\"code\":");
        quoted(out, code);
        out.push('}');
    }
    out.push_str("],\"text\":");
    quoted(out, name);
    out.push('}');
}

/// Code and value of one part.
fn measured(out: &mut String, p: &Part) {
    let mdc = p.mdc.to_string();
    let mut codes: Vec<(&str, &str)> = alloc::vec![(SYS_LOINC, p.loinc.as_str())];
    codes.extend(p.also.iter().map(|c| (SYS_LOINC, c.as_str())));
    codes.push((SYS_MDC, &mdc));
    code(out, &codes, &p.name);
    let _ = write!(out, ",\"valueQuantity\":{{\"value\":{},\"unit\":", p.value);
    quoted(out, &p.ucum);
    let _ = write!(out, ",\"system\":\"{SYS_UCUM}\",\"code\":");
    quoted(out, &p.ucum);
    out.push('}');
}

/// One transaction with one Observation per reading.  `device` is the
/// device's identity; the label the clinician saw is `Release::label`.
///
/// A release that cannot be sent whole is refused with a fixed reason.  Two
/// equal UUIDs would make the server keep one reading and report success for
/// both; all-zero ones, from a random source that failed, would be equal
/// across sends and devices, so the version 4 bits are required (2026-12-23).
pub fn bundle(r: &Release, uuids: &[[u8; 16]], device: &str) -> Result<Vec<u8>, &'static str> {
    let patient = r
        .subject
        .fhir_id
        .as_deref()
        .filter(|i| id_ok(i))
        .ok_or(BAD_PATIENT)?;
    let empty = |s: &String| s.trim().is_empty();
    if r.readings.is_empty() {
        return Err(BAD_PART);
    }
    if empty(&r.label) {
        return Err(EMPTY_TEXT);
    }
    for x in &r.readings {
        if x.parts.is_empty() || (x.panel.is_none() && x.parts.len() != 1) {
            return Err(BAD_PART);
        }
        if empty(&x.name) || x.panel.as_ref().is_some_and(empty) {
            return Err(EMPTY_TEXT);
        }
        for p in &x.parts {
            if [&p.name, &p.loinc, &p.ucum].into_iter().any(empty) || p.also.iter().any(empty) {
                return Err(EMPTY_TEXT);
            }
            if !json_number(&p.value) {
                return Err(BAD_VALUE);
            }
        }
    }
    let version_4 = |u: &[u8; 16]| u[6] >> 4 == 4 && u[8] >> 6 == 2;
    let again = |i: usize, u| uuids.iter().skip(i + 1).any(|v| v == u);
    if uuids.len() != r.readings.len()
        || uuids
            .iter()
            .enumerate()
            .any(|(i, u)| !version_4(u) || again(i, u))
    {
        return Err(BAD_UUID);
    }
    // Final only when a clinician released it (2026-12-24).
    let (status, alone) = match r.checked {
        Checked::Clinician(_) => ("final", None),
        Checked::Nobody => ("preliminary", Some(NOT_CHECKED)),
    };
    let mut o = String::from("{\"resourceType\":\"Bundle\",\"type\":\"transaction\",\"entry\":[");
    for (i, (x, u)) in r.readings.iter().zip(uuids).enumerate() {
        if i > 0 {
            o.push(',');
        }
        let urn = alloc::format!("urn:uuid:{}", uuid_text(u));
        let _ = write!(
            o,
            "{{\"fullUrl\":\"{urn}\",\"resource\":{{\"resourceType\":\"Observation\",\
             \"identifier\":[{{\"system\":\"{SYS_URI}\",\"value\":\"{urn}\"}}],\
             \"status\":\"{status}\",\"category\":[{{\"coding\":[{{\"system\":\"{SYS_CATEGORY}\",\
             \"code\":\"vital-signs\",\"display\":\"Vital Signs\"}}]}}],"
        );
        if let Some(panel) = &x.panel {
            code(&mut o, &[(SYS_LOINC, panel)], &x.name);
            o.push_str(",\"component\":[");
            for (i, p) in x.parts.iter().enumerate() {
                o.push_str(if i > 0 { ",{" } else { "{" });
                measured(&mut o, p);
                o.push('}');
            }
            o.push(']');
        } else {
            x.parts.iter().for_each(|p| measured(&mut o, p));
        }
        let _ = write!(
            o,
            ",\"subject\":{{\"reference\":\"Patient/{patient}\"}},\"effectiveDateTime\":\""
        );
        o.extend(time_civil::iso8601_utc(x.at_unix).map(char::from));
        o.push('"');
        // `effectiveDateTime` reads as the time of measurement; without the
        // device's own stamp it is not, and the reader has to know.
        let received = (!x.stamped).then_some(RECEIVED);
        for (i, note) in received.into_iter().chain(alone).enumerate() {
            o.push_str(if i == 0 { ",\"note\":[" } else { "," });
            o.push_str("{\"text\":");
            quoted(&mut o, note);
            o.push('}');
        }
        if received.or(alone).is_some() {
            o.push(']');
        }
        o.push_str(",\"device\":{");
        if !device.is_empty() {
            o.push_str("\"identifier\":{\"value\":");
            quoted(&mut o, device);
            o.push_str("},");
        }
        o.push_str("\"display\":");
        quoted(&mut o, &r.label);
        // A repeated send finds the first one by its identifier.
        o.push_str(
            "}},\"request\":{\"method\":\"POST\",\"url\":\"Observation\",\
             \"ifNoneExist\":\"identifier=",
        );
        percent(&mut o, &alloc::format!("{SYS_URI}|{urn}"));
        o.push_str("\"}}");
    }
    o.push_str("]}");
    Ok(o.into_bytes())
}

// ── Reply ───────────────────────────────────────────────────────────────────

/// What became of a transaction with `sent` entries.  408 and 429 can come
/// from a gateway after the server got the request, so they decide nothing.
/// The server's own words stay out of the outcome: they may name the patient.
#[must_use]
pub fn read_response(status: u16, body: &str, sent: usize) -> Outcome {
    match status {
        200 => {}
        408 | 429 => return Outcome::Unknown,
        400..=499 => return Outcome::Refused(status.to_string()),
        _ => return Outcome::Unknown,
    }
    let Some(v) = parse(body) else {
        return Outcome::Unknown;
    };
    let entries = list(&v, "entry");
    let kept = |e: &Value| {
        let s = e.get("response").and_then(|r| str_of(r, "status"));
        s.and_then(|s| s.split(' ').next())
            .is_some_and(|n| n == "201" || n == "200")
    };
    if is_kind(&v, "Bundle")
        && str_of(&v, "type") == Some("transaction-response")
        && sent > 0
        && entries.len() == sent
        && entries.iter().all(kept)
    {
        Outcome::Accepted
    } else {
        Outcome::Unknown
    }
}

/// What became of the POST.  `got` and `arrived` are what `Link::http` and
/// `Link::may_have_arrived` said about this very request.
#[must_use]
pub fn outcome(got: Result<&str, LinkFail>, arrived: bool, sent: usize) -> Outcome {
    match got {
        Ok(body) => read_response(200, body, sent),
        Err(LinkFail::Http(status)) => read_response(status, "", sent),
        Err(_) if arrived => Outcome::Unknown,
        Err(_) => Outcome::NotSent,
    }
}

/// Can this server take what `bundle` builds?  Names what is missing.  Without
/// conditional create a repeated send would be a second result.
pub fn capable(metadata: &str) -> Result<(), &'static str> {
    let has = |v: &Value, what: &str| {
        list(v, "interaction")
            .iter()
            .any(|i| str_of(i, "code") == Some(what))
    };
    let v = parse(metadata)
        .filter(|v| is_kind(v, "CapabilityStatement"))
        .ok_or(NO_STATEMENT)?;
    let rest = list(&v, "rest")
        .iter()
        .find(|r| str_of(r, "mode") == Some("server"))
        .ok_or(NO_STATEMENT)?;
    // The Bundle is written for R4; R5 has other rules for the same names.
    if !str_of(&v, "fhirVersion").is_some_and(|n| n.starts_with("4.")) {
        return Err(NOT_R4);
    }
    if !list(rest, "resource")
        .iter()
        .any(|r| str_of(r, "type") == Some("Patient") && has(r, "search-type"))
    {
        return Err(NO_SEARCH);
    }
    let obs = list(rest, "resource")
        .iter()
        .find(|r| str_of(r, "type") == Some("Observation"))
        .filter(|r| has(r, "create"))
        .ok_or(NO_CREATE)?;
    if obs.get("conditionalCreate").and_then(Value::as_bool) != Some(true) {
        return Err(NO_CONDITIONAL);
    }
    if !has(rest, "transaction") {
        return Err(NO_TRANSACTION);
    }
    Ok(())
}

/// Do the scopes a sign-in was granted allow creating an Observation?  SMART
/// v1 says `.write`, v2 names the letters of `cruds`; either may be `*`, and
/// v2 may add a search after `?`.
#[must_use]
pub fn may_create(granted: &str) -> bool {
    granted.split_whitespace().any(|s| {
        let s = s.split('?').next().unwrap_or("");
        let Some((kind, what)) = s.strip_prefix("system/").and_then(|s| s.split_once('.')) else {
            return false;
        };
        matches!(kind, "Observation" | "*")
            && (matches!(what, "write" | "*")
                || (what.contains('c') && what.bytes().all(|b| b"cruds".contains(&b))))
    })
}

#[cfg(test)]
mod tests {
    use super::super::med_remote::parse_url;
    use super::super::med_send::{Mode, Part, Reading};
    use super::super::med_send_flow::{Checked, NoPatient, Outcome, Release, Subject};
    use super::*;
    use alloc::format;
    use alloc::string::ToString;
    use alloc::vec;

    const SYS: &str = "urn:oid:1.2.3";

    /// A patient of the asked kind, with more elements put in.
    fn person(more: &str) -> String {
        format!(
            r#"{{"resourceType":"Patient","id":"p-1","identifier":[{{"system":"urn:x","value":"9"}},
            {{"type":{{"coding":[{{"code":"MR"}}]}},"system":"{SYS}","value":"0012345678901"}}],
            "name":[{{"use":"old","family":"Before"}},{{"use":"official","family":"Müller","given":["Anna","Eva"]}}],
            "gender":"female"{more}}}"#
        )
    }

    const BORN: &str = r#","birthDate":"1961-02-28""#;

    fn found(entries: &str, more: &str) -> String {
        format!(r#"{{"resourceType":"Bundle","type":"searchset","entry":[{entries}]{more}}}"#)
    }

    fn one(p: &str) -> String {
        found(&format!(r#"{{"resource":{p}}}"#), r#","total":1"#)
    }

    fn read(body: &str) -> Result<Subject, NoPatient> {
        read_patient(body, SYS, "0012345678901")
    }

    #[test]
    fn patient_search_is_encoded() {
        let base = parse_url("https://ehr.example/r4/").unwrap();
        assert_eq!(
            patient_path(&base, "urn:oid:1.2", "A/1 2"),
            "/r4/Patient?identifier=urn%3Aoid%3A1.2%7CA%2F1%202&_count=20"
        );
        // A comma would ask for two patients, `&` would add a parameter.
        assert_eq!(
            patient_path(&base, "s", "1,2&a=b|é"),
            "/r4/Patient?identifier=s%7C1%5C%2C2%26a%3Db%5C%7C%C3%A9&_count=20"
        );
        let root = parse_url("https://ehr.example").unwrap();
        assert!(patient_path(&root, "s", "1").starts_with("/Patient?"));
    }

    #[test]
    fn patient_is_read() {
        let s = read(&one(&person(BORN))).unwrap();
        assert_eq!(
            s,
            Subject {
                id: "0012345678901".into(),
                authority: String::new(),
                authority_oid: "1.2.3".into(),
                id_type: "MR".into(),
                family: "Müller".into(),
                given: "Anna Eva".into(),
                birth: "19610228".into(),
                sex: "F".into(),
                visit: None,
                fhir_id: Some("p-1".into()),
            }
        );
        // A remark of the server is not a second patient; no total is fine.
        let p = person(BORN);
        let note =
            r#"{"resource":{"resourceType":"OperationOutcome"},"search":{"mode":"outcome"}}"#;
        assert!(read(&found(
            &format!(r#"{note},{{"resource":{p},"search":{{"mode":"match"}}}}"#),
            ""
        ))
        .is_ok());
        assert!(read(&one(&person(
            r#","birthDate":"1961-02-28","active":true,"deceasedBoolean":false"#
        )))
        .is_ok());
    }

    #[test]
    fn patient_must_carry_the_identifier() {
        let p = person(BORN);
        let ok = one(&p);
        for (sys, id) in [
            ("urn:oid:1.2", "0012345678901"),
            (SYS, "0012345678902"),
            (SYS, "12345678901"),
            // Right value, but under the other system.
            (SYS, "9"),
            (SYS, ""),
            ("", ""),
        ] {
            assert_eq!(
                read_patient(&ok, sys, id),
                Err(NoPatient::NotFound),
                "{sys} {id}"
            );
        }
        // A number is not the text that was asked for.
        assert_eq!(
            read_patient(&ok.replace(r#""9""#, "9"), "urn:x", "9"),
            Err(NoPatient::NotFound)
        );
        // A number the hospital took back.
        let old = ok.replace(r#"{"type""#, r#"{"use":"old","type""#);
        assert_eq!(read(&old), Err(NoPatient::NotFound));
        // An id that cannot go into `Patient/<id>`.
        for bad in ["p/1", "", "..", "p 1"] {
            let b = ok.replace(r#""id":"p-1""#, &format!(r#""id":"{bad}""#));
            assert_eq!(read(&b), Err(NoPatient::Unreadable), "{bad}");
        }
    }

    #[test]
    fn only_one_patient_counts() {
        let e = format!(r#"{{"resource":{}}}"#, person(BORN));
        assert_eq!(read(&found("", r#","total":0"#)), Err(NoPatient::NotFound));
        assert_eq!(
            read(r#"{"resourceType":"Bundle","type":"searchset","total":0}"#),
            Err(NoPatient::NotFound)
        );
        let next = r#","link":[{"relation":"self","url":"x"},{"relation":"next","url":"y"}]"#;
        let other = e.replace("p-1", "p-2").replace("0012345678901", "77");
        for (entries, more) in [
            (format!("{e},{e}"), ""),
            (format!("{e},{other}"), ""),
            (e.clone(), r#","total":2"#),
            (e.clone(), next),
            (String::new(), next),
            // Not a patient, and not marked as a remark either.
            (
                format!(r#"{e},{{"resource":{{"resourceType":"Observation"}}}}"#),
                "",
            ),
            (
                format!(r#"{e},{{"resource":{{"resourceType":"OperationOutcome"}}}}"#),
                "",
            ),
            (format!(r#"{e},{{}}"#), ""),
        ] {
            assert_eq!(
                read(&found(&entries, more)),
                Err(NoPatient::Several),
                "{entries} {more}"
            );
        }
        // Read well, but it is not the patient asked for.
        for bad in [
            &found(&e.replace(r#""Patient""#, r#""Person""#), ""),
            &found(
                &e.replace(
                    r#"{"resource""#,
                    r#"{"search":{"mode":"include"},"resource""#,
                ),
                "",
            ),
        ] {
            assert_eq!(read(bad), Err(NoPatient::NotFound), "{bad}");
        }
    }

    #[test]
    fn an_unreadable_answer_is_not_a_missing_patient() {
        let e = format!(r#"{{"resource":{}}}"#, person(BORN));
        let linked = |l: &str| one(&person(&format!(r#"{BORN},"link":{l}"#)));
        assert!(read(&linked(r#"[{"type":"seealso"}]"#)).is_ok());
        for bad in [
            "",
            "{",
            "[]",
            "{}",
            // The patient alone, or another kind of Bundle, is not the answer.
            &person(BORN),
            &found(&e, "").replace("searchset", "history"),
            // Says none, holds one; and the other way round.
            &found(&e, r#","total":0"#),
            &found("", r#","total":1"#),
            &found(&e, r#","total":"1""#),
            &found("{}", ""),
            r#"{"resourceType":"Bundle","type":"searchset","entry":{}}"#,
            // Perhaps a next page, perhaps a merged record.
            &found(&e, r#","link":{"relation":"next","url":"y"}"#),
            &found(&e, r#","link":["next"]"#),
            &found(&e, r#","link":[{"relation":["next"]}]"#),
            &linked(r#"{"type":"replaced-by"}"#),
            &linked(r#""replaced-by""#),
            &linked(r#"["replaced-by"]"#),
            &linked(r#"[{"type":["replaced-by"]}]"#),
            &linked(r#"[{"type":{"code":"replaced-by"}}]"#),
            &linked(r#"[{"type":"Replaced-By"}]"#),
            &linked(r#"[{}]"#),
            &linked("null"),
            // Two readers would see two different patients.
            &found(&e.replace(r#""id":"p-1""#, r#""id":"p-1","id":"p-2""#), ""),
        ] {
            assert_eq!(read(bad), Err(NoPatient::Unreadable), "{bad}");
        }
    }

    #[test]
    fn patient_state_ends_the_flow() {
        for (more, want) in [
            (r#","active":false"#, NoPatient::Inactive),
            (r#","active":"false""#, NoPatient::Inactive),
            (
                r#","link":[{"other":{"reference":"Patient/p-2"},"type":"replaced-by"}]"#,
                NoPatient::Inactive,
            ),
            (r#","modifierExtension":[{"url":"x"}]"#, NoPatient::Inactive),
            (r#","deceasedBoolean":true"#, NoPatient::Deceased),
            (r#","deceasedBoolean":"true""#, NoPatient::Deceased),
            (r#","deceasedDateTime":"2026-01-01""#, NoPatient::Deceased),
            // Dead, day not known.
            (
                r#","_deceasedDateTime":{"extension":[]}"#,
                NoPatient::Deceased,
            ),
        ] {
            assert_eq!(
                read(&one(&person(&format!("{BORN}{more}")))),
                Err(want),
                "{more}"
            );
        }
        for born in [
            "",
            r#","birthDate":"1961""#,
            r#","birthDate":"1961-02""#,
            r#","birthDate":"1961-02-29""#,
            r#","birthDate":"1961-13-01""#,
            r#","birthDate":"1961-02-00""#,
            r#","birthDate":"1961/02/28""#,
            r#","birthDate":"1961-02-28T00:00:00Z""#,
            r#","birthDate":"+961-02-28""#,
            r#","birthDate":19610228"#,
        ] {
            assert_eq!(read(&one(&person(born))), Err(NoPatient::NoBirth), "{born}");
        }
    }

    #[test]
    fn no_name_stops_the_release() {
        let p = person(BORN);
        let at = p.find(r#""name":"#).unwrap();
        let end = p.find(r#""gender""#).unwrap();
        for name in [
            "",
            r#""name":[],"#,
            r#""name":[{"use":"official"}],"#,
            r#""name":[{"family":"","given":[""]}],"#,
            r#""name":[{"family":"\"\"","given":["\"\""]}],"#,
        ] {
            let p = format!("{}{name}{}", &p[..at], &p[end..]);
            assert_eq!(read(&one(&p)), Err(NoPatient::NoName), "{name}");
        }
        let two =
            r#""name":[{"use":"usual","family":"Second"},{"use":"official"},{"family":"Third"}],"#;
        let found = read(&one(&format!("{}{two}{}", &p[..at], &p[end..]))).unwrap();
        assert_eq!(found.family, "Second", "the official entry is empty");
        let p = format!(r#"{}"name":[{{"given":["Anna"]}}],{}"#, &p[..at], &p[end..]);
        assert!(read(&one(&p)).is_ok());
    }

    #[test]
    fn a_name_cannot_steer_the_screen() {
        let p = person(BORN).replace("Müller", r"M\u001b[2J");
        assert_eq!(read(&one(&p)).unwrap().family, "M?[2J");
        let p = person(BORN).replace("female", "unknown");
        assert_eq!(read(&one(&p)).unwrap().sex, "");
    }

    fn part(loinc: &str, mdc: u32, name: &str, value: &str, ucum: &str) -> Part {
        Part {
            loinc: loinc.into(),
            also: vec![],
            mdc,
            name: name.into(),
            value: value.into(),
            ucum: ucum.into(),
        }
    }

    fn release() -> Release {
        let reading = |name: &str, panel: Option<&str>, parts| Reading {
            numbers: vec![1],
            name: name.into(),
            panel: panel.map(Into::into),
            parts,
            at_unix: 1_798_070_399, // 2026-12-23T23:59:59Z
            stamped: true,
        };
        let mut spo2 = part("59408-5", 150_456, "Oxygen saturation", "97.0", "%");
        spo2.also = vec!["2708-6".into()];
        Release {
            dest: "main".into(),
            mode: Mode::Test,
            checked: Checked::Clinician(7),
            app: None,
            subject: Subject {
                family: "SECRETNAME".into(),
                fhir_id: Some("p-1".into()),
                ..Subject::default()
            },
            device_id: crate::med_send::DeviceId {
                peer: [1; 32],
                sys_id: [1; 8],
            },
            label: "Bed \"4\"\u{1}é".into(),
            readings: vec![
                reading(
                    "Temperature",
                    None,
                    vec![part("8310-5", 150_364, "Body temperature", "36.50", "Cel")],
                ),
                reading(
                    "Blood pressure",
                    Some("85354-9"),
                    vec![
                        part("8480-6", 150_021, "Systolic", "120", "mm[Hg]"),
                        part("8462-4", 150_022, "Diastolic", "80", "mm[Hg]"),
                    ],
                ),
                reading("Oxygen saturation", None, vec![spo2]),
            ],
        }
    }

    const IDS: [[u8; 16]; 3] = [
        [
            0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x41, 0x11, 0x81, 0x11, 0x11, 0x11, 0x11, 0x11,
            0x11, 0x1f,
        ],
        [
            0x22, 0x22, 0x22, 0x22, 0x22, 0x22, 0x42, 0x22, 0x82, 0x22, 0x22, 0x22, 0x22, 0x22,
            0x22, 0x2f,
        ],
        [
            0x33, 0x33, 0x33, 0x33, 0x33, 0x33, 0x43, 0x33, 0x83, 0x33, 0x33, 0x33, 0x33, 0x33,
            0x33, 0x3f,
        ],
    ];

    fn at<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
        path.split('.')
            .try_fold(v, |v, k| match k.parse::<usize>() {
                Ok(i) => v.as_arr()?.get(i),
                Err(_) => v.get(k),
            })
    }

    fn txt<'a>(v: &'a Value, path: &str) -> &'a str {
        at(v, path)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{path}"))
    }

    #[test]
    fn bundle_shape() {
        let raw = String::from_utf8(bundle(&release(), &IDS, "0011223344556677").unwrap()).unwrap();
        let v = json_lite::parse(&raw).unwrap();
        assert_eq!(txt(&v, "resourceType"), "Bundle");
        assert_eq!(txt(&v, "type"), "transaction");
        let entries = at(&v, "entry").unwrap().as_arr().unwrap();
        assert_eq!(entries.len(), 3);
        for (e, d) in entries.iter().zip(["1", "2", "3"]) {
            let d4 = d.repeat(4);
            let u = format!("{d4}{d4}-{d4}-4{0}-8{0}-{d4}{d4}{0}f", d.repeat(3));
            assert_eq!(txt(e, "fullUrl"), format!("urn:uuid:{u}"));
            assert_eq!(txt(e, "request.method"), "POST");
            assert_eq!(txt(e, "request.url"), "Observation");
            assert_eq!(
                txt(e, "request.ifNoneExist"),
                format!("identifier=urn%3Aietf%3Arfc%3A3986%7Curn%3Auuid%3A{u}")
            );
            let o = e.get("resource").unwrap();
            assert_eq!(txt(o, "resourceType"), "Observation");
            assert_eq!(txt(o, "identifier.0.system"), "urn:ietf:rfc:3986");
            assert_eq!(txt(o, "identifier.0.value"), format!("urn:uuid:{u}"));
            assert_eq!(txt(o, "status"), "final");
            assert_eq!(txt(o, "category.0.coding.0.code"), "vital-signs");
            assert_eq!(txt(o, "subject.reference"), "Patient/p-1");
            assert_eq!(txt(o, "effectiveDateTime"), "2026-12-23T23:59:59Z");
            assert_eq!(txt(o, "device.display"), "Bed \"4\"\u{1}é");
            assert_eq!(txt(o, "device.identifier.value"), "0011223344556677");
        }
        let t = at(&v, "entry.0.resource").unwrap();
        assert_eq!(txt(t, "code.coding.0.system"), "http://loinc.org");
        assert_eq!(txt(t, "code.coding.0.code"), "8310-5");
        assert_eq!(
            txt(t, "code.coding.1.system"),
            "urn:iso:std:iso:11073:10101"
        );
        assert_eq!(txt(t, "code.coding.1.code"), "150364");
        assert_eq!(txt(t, "valueQuantity.system"), "http://unitsofmeasure.org");
        assert_eq!(txt(t, "valueQuantity.code"), "Cel");
        // The device's digits: as a number, with the zero.
        assert!(raw.contains(r#""value":36.50,"#), "{raw}");
        assert!(raw.contains(r#""value":97.0,"#));
        let bp = at(&v, "entry.1.resource").unwrap();
        assert!(bp.get("valueQuantity").is_none());
        assert_eq!(txt(bp, "code.coding.0.code"), "85354-9");
        assert_eq!(at(bp, "component").unwrap().as_arr().unwrap().len(), 2);
        assert_eq!(txt(bp, "component.0.code.coding.0.code"), "8480-6");
        assert_eq!(txt(bp, "component.1.code.coding.0.code"), "8462-4");
        assert_eq!(txt(bp, "component.1.valueQuantity.code"), "mm[Hg]");
        assert_eq!(txt(&v, "entry.2.resource.code.coding.1.code"), "2708-6");
        // The server has the patient; the name does not travel again.
        assert!(!raw.contains("SECRETNAME"));
    }

    #[test]
    fn a_time_of_receipt_says_so() {
        let stamped = String::from_utf8(bundle(&release(), &IDS, "").unwrap()).unwrap();
        assert!(!stamped.contains(r#""note""#));
        let mut r = release();
        r.readings[1].stamped = false;
        let raw = String::from_utf8(bundle(&r, &IDS, "").unwrap()).unwrap();
        let v = json_lite::parse(&raw).unwrap();
        // Once, on the panel and not on its components.
        assert_eq!(raw.matches(r#""note""#).count(), 1);
        assert_eq!(
            txt(&v, "entry.1.resource.note.0.text"),
            "Time of receipt by the monitoring device; the measuring device sent no time."
        );
        r.readings[0].stamped = false;
        let raw = String::from_utf8(bundle(&r, &IDS, "").unwrap()).unwrap();
        let v = json_lite::parse(&raw).unwrap();
        assert!(at(&v, "entry.0.resource.note").is_some());
        assert!(at(&v, "entry.2.resource.note").is_none());
    }

    /// As `med_send_hl7`: written by the code of 2026-12-23 (2026-12-24).
    #[test]
    fn a_confirmed_bundle_is_what_it_was() {
        let mut r = release();
        r.readings[1].stamped = false;
        let raw = String::from_utf8(bundle(&r, &IDS, "").unwrap()).unwrap();
        let was = include_str!("../../tests/fixtures/med_send/confirmed.json");
        assert_eq!(format!("{raw}\n"), was);
    }

    const AUTO: &str = "Sent automatically by a monitoring device; not checked by a person.";

    #[test]
    fn unattended_is_never_final() {
        let mut r = release();
        r.checked = Checked::Nobody;
        let raw = String::from_utf8(bundle(&r, &IDS, "").unwrap()).unwrap();
        assert!(!raw.contains("final"));
        let v = json_lite::parse(&raw).unwrap();
        let entries = at(&v, "entry").unwrap().as_arr().unwrap();
        assert_eq!(entries.len(), 3);
        for e in entries {
            assert_eq!(txt(e, "resource.status"), "preliminary");
            let notes = at(e, "resource.note").unwrap().as_arr().unwrap();
            assert_eq!(notes.len(), 1);
            assert_eq!(txt(e, "resource.note.0.text"), AUTO);
        }
        // Nothing else differs from the confirmed one.
        let seen = raw
            .replace("preliminary", "final")
            .replace(&format!(r#","note":[{{"text":"{AUTO}"}}]"#), "");
        assert_eq!(seen.into_bytes(), bundle(&release(), &IDS, "").unwrap());
    }

    #[test]
    fn an_unstamped_unattended_reading_says_both() {
        let mut r = release();
        r.checked = Checked::Nobody;
        r.readings[1].stamped = false;
        let raw = String::from_utf8(bundle(&r, &IDS, "").unwrap()).unwrap();
        let v = json_lite::parse(&raw).unwrap();
        let notes = at(&v, "entry.1.resource.note").unwrap().as_arr().unwrap();
        assert_eq!(notes.len(), 2);
        assert_eq!(txt(&v, "entry.1.resource.note.0.text"), RECEIVED);
        assert_eq!(txt(&v, "entry.1.resource.note.1.text"), AUTO);
        assert_eq!(raw.matches(AUTO).count(), 3);
    }

    #[test]
    fn bundle_is_repeatable() {
        let one = bundle(&release(), &IDS, "").unwrap();
        assert_eq!(Ok(one), bundle(&release(), &IDS, ""));
    }

    #[test]
    fn a_bundle_is_whole_or_refused() {
        let not = |why: &str, f: &dyn Fn(&mut Release)| {
            let mut r = release();
            f(&mut r);
            assert_eq!(bundle(&r, &IDS, ""), Err(why));
        };
        not(BAD_PATIENT, &|r| r.subject.fhir_id = None);
        not(BAD_PATIENT, &|r| r.subject.fhir_id = Some("p/1".into()));
        not(BAD_VALUE, &|r| r.readings[2].parts[0].value = "1,5".into());
        not(BAD_PART, &|r| r.readings[2].parts.clear());
        not(BAD_PART, &|r| r.readings[1].panel = None);
        not(BAD_PART, &|r| r.readings[1].parts.clear());
        not(BAD_PART, &|r| r.readings.clear());
        not(EMPTY_TEXT, &|r| r.label.clear());
        not(EMPTY_TEXT, &|r| r.label = " ".into());
        not(EMPTY_TEXT, &|r| r.readings[1].name.clear());
        not(EMPTY_TEXT, &|r| r.readings[1].parts[1].name.clear());
        not(EMPTY_TEXT, &|r| r.readings[1].panel = Some(String::new()));
        not(EMPTY_TEXT, &|r| r.readings[2].parts[0].also[0].clear());
        not(EMPTY_TEXT, &|r| r.readings[2].parts[0].loinc.clear());
        not(EMPTY_TEXT, &|r| r.readings[2].parts[0].ucum.clear());
        not(BAD_UUID, &|r| {
            r.readings.pop();
        });
        let with = |ids: &[[u8; 16]]| bundle(&release(), ids, "");
        assert_eq!(with(&IDS[..2]), Err(BAD_UUID));
        // The server would keep one reading and answer 200 for the other.
        assert_eq!(with(&[IDS[0], IDS[1], IDS[0]]), Err(BAD_UUID));
        // A random source that failed, or bytes nobody made a UUID of.
        assert_eq!(with(&[IDS[0], IDS[1], [0; 16]]), Err(BAD_UUID));
        assert_eq!(with(&[IDS[0], IDS[1], [0xFF; 16]]), Err(BAD_UUID));
        for (at, byte) in [(6, 0x13), (8, 0x03), (8, 0xC3)] {
            let mut u = IDS[2];
            u[at] = byte;
            assert_eq!(with(&[IDS[0], IDS[1], u]), Err(BAD_UUID), "{at} {byte:x}");
        }
        // Without an identity only the label goes out.
        let raw = String::from_utf8(with(&IDS).unwrap()).unwrap();
        assert!(raw.contains(r#""device":{"display":"#));
    }

    #[test]
    fn json_number_grammar() {
        for ok in [
            "0", "-0", "36.50", "97.0", "-1.25", "10", "1e3", "1.5E-2", "2e+10",
        ] {
            assert!(json_number(ok), "{ok}");
        }
        for bad in [
            "", "-", "+1", "01", "-01", ".5", "5.", "1.e3", "1e", "1e+", "1,5", " 1", "1 ", "NaN",
            "inf", "0x1", "1.2.3", "--1", "1\n", "١",
        ] {
            assert!(!json_number(bad), "{bad:?}");
        }
    }

    fn reply(statuses: &[&str]) -> String {
        let e: Vec<String> = statuses
            .iter()
            .map(|s| format!(r#"{{"response":{{"status":"{s}"}}}}"#))
            .collect();
        format!(
            r#"{{"resourceType":"Bundle","type":"transaction-response","entry":[{}]}}"#,
            e.join(",")
        )
    }

    #[test]
    fn response_table() {
        let good = reply(&["201 Created", "200"]);
        assert_eq!(read_response(200, &good, 2), Outcome::Accepted);
        for n in [400, 401, 403, 404, 409, 412, 422, 499] {
            assert_eq!(read_response(n, &good, 2), Outcome::Refused(n.to_string()));
        }
        for n in [
            0, 100, 201, 202, 204, 301, 399, 408, 429, 500, 502, 503, 504, 600,
        ] {
            assert_eq!(read_response(n, &good, 2), Outcome::Unknown, "{n}");
        }
        let one_bad = |s: &str| reply(&["201 Created", s]);
        for (body, sent) in [
            (good.clone(), 1),
            (good.clone(), 3),
            (reply(&[]), 0),
            (one_bad("400 Bad Request"), 2),
            (one_bad("202 Accepted"), 2),
            (one_bad("2010"), 2),
            (one_bad("20"), 2),
            (one_bad(""), 2),
            (good.replace(r#""200""#, "200"), 2),
            (good.replace("transaction-response", "batch-response"), 2),
            (good.replace("Bundle", "Parameters"), 2),
            (good.replace("}]}", "}]"), 2),
            (
                good.replace(r#""status":"200""#, r#""status":"200","status":"500""#),
                2,
            ),
            (String::new(), 2),
            ("<html>".into(), 2),
        ] {
            assert_eq!(
                read_response(200, &body, sent),
                Outcome::Unknown,
                "{body} {sent}"
            );
        }
    }

    #[test]
    fn fewer_or_more_answers_than_results_are_never_accepted() {
        for sent in 1..=4 {
            for answered in 0..=5 {
                let body = reply(&alloc::vec!["201 Created"; answered]);
                let want = if answered == sent {
                    Outcome::Accepted
                } else {
                    Outcome::Unknown
                };
                assert_eq!(outcome(Ok(&body), true, sent), want, "{answered} of {sent}");
            }
        }
    }

    #[test]
    fn a_granted_scope_has_to_allow_create() {
        for yes in [
            "system/Observation.c",
            "system/Patient.rs system/Observation.cs",
            "system/Observation.write",
            "system/Observation.*",
            "system/*.write",
            "system/*.cruds",
            "system/Observation.c?category=vital-signs",
        ] {
            assert!(may_create(yes), "{yes}");
        }
        for no in [
            "",
            "system/Patient.rs",
            "system/Patient.c",
            "system/Observation.rs",
            "system/Observation.read",
            "system/Observation.",
            "system/Observation",
            "system/Observations.c",
            "user/Observation.c",
            "system/Observation.rs?code=c",
        ] {
            assert!(!may_create(no), "{no}");
        }
    }

    #[test]
    fn capable_names_what_is_missing() {
        let good = r#"{"resourceType":"CapabilityStatement","fhirVersion":"4.0.1","rest":[{"mode":"client"},{"mode":"server",
            "interaction":[{"code":"batch"},{"code":"transaction"}],
            "resource":[{"type":"Patient","interaction":[{"code":"search-type"}]},{"type":"Observation","conditionalCreate":true,
            "interaction":[{"code":"read"},{"code":"create"}]}]}]}"#;
        assert_eq!(capable(good), Ok(()));
        let without = |a: &str, b: &str| {
            assert!(good.contains(a));
            capable(&good.replace(a, b))
        };
        assert_eq!(without("4.0.1", "4.3.0"), Ok(()));
        for other in ["3.0.2", "5.0.0", "40.1", "4", ""] {
            assert_eq!(without("4.0.1", other), Err(NOT_R4), "{other}");
        }
        assert_eq!(without(r#""fhirVersion":"4.0.1","#, ""), Err(NOT_R4));
        assert_eq!(without(r#""4.0.1""#, "4.0"), Err(NOT_R4));
        assert_eq!(without("search-type", "read"), Err(NO_SEARCH));
        assert_eq!(without(r#""Patient""#, r#""Person""#), Err(NO_SEARCH));
        assert_eq!(without(r#""create""#, r#""update""#), Err(NO_CREATE));
        assert_eq!(without(r#""Observation""#, r#""Device""#), Err(NO_CREATE));
        assert_eq!(without("true", "false"), Err(NO_CONDITIONAL));
        assert_eq!(
            without(r#""conditionalCreate":true,"#, ""),
            Err(NO_CONDITIONAL)
        );
        assert_eq!(
            without(r#""transaction""#, r#""history-system""#),
            Err(NO_TRANSACTION)
        );
        // What the server does as a client is no help.
        assert_eq!(
            without(r#""mode":"server""#, r#""mode":"client""#),
            Err(NO_STATEMENT)
        );
        for bad in ["", "{}", "[]", r#"{"resourceType":"OperationOutcome"}"#] {
            assert_eq!(capable(bad), Err(NO_STATEMENT));
        }
    }

    fn listed_as(id: &str, authority: &str, birth: &str) -> Listed {
        let m = format!(
            "MSH|^~\\&|A|H|N|D|20261223110000||ADT^A01|1|P|2.5.1\r\
             EVN|A01|20261223110000\rPID|1||{id}^^^{authority}^MR||M^A||{birth}|F\r\
             PV1|1|I|ICU^1^1||||||||||||||||V1\r"
        );
        let crate::hl7_msg::Typed::Adt(a) = crate::hl7_msg::parse(m.as_bytes()).unwrap().unwrap()
        else {
            panic!("no ADT");
        };
        Listed {
            patient: a.patient,
            visit: "V1".into(),
            discharged: false,
        }
    }

    #[test]
    fn found_patient_is_compared_with_the_list() {
        const ID: &str = "0012345678901";
        let body = one(&person(BORN));
        let other = [listed_as(ID, "HOSP", "19610301")];
        let same = [listed_as(ID, "HOSP", "19610228")];
        let get = |authority, list| subject(&body, SYS, ID, authority, list).map(|s| s.fhir_id);
        assert_eq!(get(Some("HOSP"), &same), Ok(Some("p-1".into())));
        assert_eq!(get(Some("HOSP"), &[]), Ok(Some("p-1".into())));
        assert_eq!(get(Some("HOSP"), &other), Err(NoPatient::Disagree));
        // Without `authority=` nobody said whose numbers the list holds.
        assert_eq!(get(None, &other), Ok(Some("p-1".into())));
        let none = subject(&found("", ""), SYS, ID, Some("HOSP"), &same);
        assert_eq!(none, Err(NoPatient::NotFound), "the list finds nobody");
    }

    /// An ID alone tells an app nothing about the person (2026-12-24).
    #[test]
    fn a_state_is_told_only_with_the_right_name_and_day() {
        const ID: &str = "0012345678901";
        let c = |family, birth| Claim {
            id: ID,
            family,
            birth,
        };
        let heard = |body: &str, c: &Claim<'_>| {
            let e = read(body).unwrap_err();
            for_claim(e, c, body, SYS, ID)
        };
        let right = c("müller", "1961-02-28");
        for (more, state) in [
            (r#","deceasedBoolean":true"#, NoPatient::Deceased),
            (r#","active":false"#, NoPatient::Inactive),
            (r#","link":[{"type":"new"}]"#, NoPatient::Unreadable),
        ] {
            let body = one(&person(&format!("{BORN}{more}")));
            assert_eq!(heard(&body, &right), state);
            for wrong in [c("Muller", "1961-02-28"), c("Müller", "1961-02-27")] {
                assert_eq!(heard(&body, &wrong), NoPatient::OtherPerson, "{more}");
            }
        }
        let p = person(BORN);
        let two = found(&format!(r#"{{"resource":{p}}},{{"resource":{p}}}"#), "");
        assert_eq!(heard(&two, &right), NoPatient::Several);
        assert_eq!(heard(&two, &c("X", "1961-02-28")), NoPatient::OtherPerson);
        // The server's own count speaks about a patient it did not send.
        let hidden = found("", r#","total":1"#);
        assert_eq!(heard(&hidden, &right), NoPatient::OtherPerson);
        assert_eq!(heard("{}", &right), NoPatient::Unreadable);
    }

    #[test]
    fn uuids_are_version_4() {
        let raw: Vec<u8> = (0..48).collect();
        let ids = uuids(&raw);
        assert_eq!(ids.len(), 3);
        assert!(bundle(&release(), &ids, "").is_ok());
        assert_eq!(ids[0][..6], raw[..6]);
        assert_eq!((ids[0][6], ids[0][8]), (0x46, 0x88));
        // The version bits must not hide a random source that failed.
        assert!(uuids(&[0; 16]).is_empty() && uuids(&[0xFF; 32]).is_empty());
        assert_eq!(
            reference(&ids[..1]),
            "urn:uuid:00010203-0405-4607-8809-0a0b0c0d0e0f"
        );
        assert_eq!(
            reference(&ids),
            "urn:uuid:00010203-0405-4607-8809-0a0b0c0d0e0f (first of 3)"
        );
    }

    #[test]
    fn transaction_goes_to_the_base() {
        for (url, path) in [
            ("https://ehr.example/fhir/r4", "/fhir/r4"),
            ("https://ehr.example/fhir/r4/", "/fhir/r4"),
            ("https://ehr.example", "/"),
        ] {
            assert_eq!(transaction_path(&parse_url(url).unwrap()), path);
        }
    }

    #[test]
    fn outcome_of_a_post() {
        let good = reply(&["201 Created"]);
        let of = |got: Result<&str, LinkFail>, arrived| outcome(got, arrived, 1);
        assert_eq!(of(Ok(&good), true), Outcome::Accepted);
        assert_eq!(of(Ok("{}"), true), Outcome::Unknown);
        for (n, o) in [
            (401, Outcome::Refused("401".into())),
            (422, Outcome::Refused("422".into())),
            (503, Outcome::Unknown),
            (302, Outcome::Unknown),
        ] {
            assert_eq!(of(Err(LinkFail::Http(n)), true), o);
        }
        for f in [LinkFail::Closed, LinkFail::TimedOut, LinkFail::Answer] {
            assert_eq!(of(Err(f), true), Outcome::Unknown);
        }
        assert_eq!(of(Err(LinkFail::Connect), false), Outcome::NotSent);
    }

    #[test]
    fn a_token_has_to_last() {
        assert!(token_lasts(100_000, 40_000));
        assert!(!token_lasts(100_000, 40_001));
        assert!(!token_lasts(0, u64::MAX));
    }

    /// Files for the HL7 validator (2026-12-23): the whole Bundle and each
    /// Observation.  Does nothing without `MED_SEND_FHIR_DUMP_DIR`.
    #[test]
    fn dump_for_the_validator() {
        let Ok(dir) = std::env::var("MED_SEND_FHIR_DUMP_DIR") else {
            return;
        };
        let mut r = release();
        r.label = "bed-4".into();
        r.readings[0].stamped = false;
        r.readings[1].stamped = false;
        // The form nobody checked as well (2026-12-24).
        for (kind, checked) in [
            ("", Checked::Clinician(7)),
            ("unattended-", Checked::Nobody),
        ] {
            r.checked = checked;
            let raw = String::from_utf8(bundle(&r, &IDS, "").unwrap()).unwrap();
            std::fs::write(format!("{dir}/{kind}bundle.json"), &raw).unwrap();
            let mut n = 0;
            for e in raw.split(r#""resource":"#).skip(1) {
                let one = e.split(r#","request":"#).next().unwrap();
                assert!(json_lite::parse(one).is_ok());
                std::fs::write(format!("{dir}/{kind}observation-{n}.json"), one).unwrap();
                n += 1;
            }
            assert_eq!(n, r.readings.len());
        }
    }
}
