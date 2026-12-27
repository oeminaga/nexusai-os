//! Device Python access to the medical protocol code (2026-12-12): what is
//! behind `_medchan.proto(op, data)`.
//!
//! One native entry point and a small operation table, so the Python shims
//! (`fhir.py`, `hl7.py`, `dicom.py`, `ieee11073.py`) reach the SAME parsers
//! and checkers the listeners use instead of re-implementing them:
//!
//!   1 `FHIR_PROFILE`   the device's `DeviceDefinition` profile (JSON)
//!   2 `FHIR_VALIDATE`  body -> `OperationOutcome` (JSON), as `$validate`
//!   3 `HL7_PARSE`      one HL7 v2 message -> typed records
//!   4 `DICOM_INFO`     a Part 10 file -> file meta + query attributes
//!   5 `PHD_DECODE`     config id (2 bytes BE) + one PRST APDU -> observations
//!   6 `HL7_KEPT`       view (1 byte) -> the listener's kept census/orders/results
//!   7 `PHD_KEPT`       the 11073 manager's kept measurements
//!   8 `DICOM_KEPT`     the DICOM listener's stored objects: path + attributes
//!   9 `REMOTE_FHIR`    server, `read|search|next`, type, then id or `k=v`s
//!                      (0x1F between) -> the server's checked JSON (2026-12-23)
//!  10 `REMOTE_HL7`     server, `k=v`s -> patients found on that server
//!  11 `FHIR_KEPT`      `/fhir/<Type>[/<id>|?query]` -> the kept records as the
//!                      FHIR endpoint gives them, numbers as text (2026-12-23)
//!  12 `APP_ASK`        server, question -> the answer about one patient, what
//!                      it rests on, or why there is none (2026-12-24)
//!
//! 1..5 are pure transforms of bytes the script already holds: no gate.
//! 6, 7, 8 and 11 hand out PATIENT DATA other peers sent, so they take the script
//! rules of the message channels (`med_chan_svc::kept_read_allowed`: never
//! an agent-origin script, `Capability::MedStream`, and the operator's
//! `medstream enable <listener>` switch) and write one audit row with the
//! row count.  9, 10 and 12 to 15 are for signed apps an Admin approved for the
//! server (`med_app_svc::gate`; 9 and 10 since the same day).  Nothing here is logged or teed: values go to the script only.
//!
//! Replies 3..7 use the flat record format of `rec_fmt`.  A parse refusal is
//! a single record `t=error` with a fixed reason; the shims raise `ValueError`
//! with it.  An operation whose listener feature is not in the image
//! answers ENODEV.

use super::med_chan_svc::{EINVAL, ENODEV};
#[allow(unused_imports)]
use super::rec_fmt::{begin, field, field_bytes, field_num};
use alloc::vec::Vec;

pub const OP_FHIR_PROFILE: u32 = 1;
pub const OP_FHIR_VALIDATE: u32 = 2;
pub const OP_HL7_PARSE: u32 = 3;
pub const OP_DICOM_INFO: u32 = 4;
pub const OP_PHD_DECODE: u32 = 5;
pub const OP_HL7_KEPT: u32 = 6;
pub const OP_PHD_KEPT: u32 = 7;
pub const OP_DICOM_KEPT: u32 = 8;

pub const OP_REMOTE_FHIR: u32 = 9;
pub const OP_REMOTE_HL7: u32 = 10;
pub const OP_FHIR_KEPT: u32 = 11;
pub const OP_APP_ASK: u32 = 12;
pub const OP_APP_OFFERED: u32 = 13;
pub const OP_APP_SEND: u32 = 14;
pub const OP_APP_OPEN: u32 = 15;

/// Largest input a script may hand in (a stored DICOM object can be large,
/// but only its head is read; the HL7 listener's own cap is 4 MiB).
pub const MAX_INPUT: usize = 8 * 1024 * 1024;

#[allow(dead_code)]
fn error(reason: &str) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, "error");
    field(&mut out, "reason", reason);
    out
}

pub fn call(op: u32, data: &[u8]) -> Result<Vec<u8>, i32> {
    if data.len() > MAX_INPUT {
        return Err(EINVAL);
    }
    match op {
        OP_FHIR_PROFILE => fhir_profile(),
        OP_FHIR_VALIDATE => fhir_validate(data),
        OP_HL7_PARSE => hl7_parse(data),
        OP_DICOM_INFO => Ok(dicom_info(data)),
        OP_PHD_DECODE => phd_decode(data),
        OP_HL7_KEPT => hl7_kept(data),
        OP_PHD_KEPT => phd_kept(),
        OP_DICOM_KEPT => dicom_kept(),
        OP_REMOTE_FHIR => remote_fhir(data),
        OP_REMOTE_HL7 => remote_hl7(data),
        OP_FHIR_KEPT => fhir_kept(data),
        OP_APP_ASK => app_ask(data),
        OP_APP_OFFERED => app_offered(data),
        OP_APP_SEND => app_send(data),
        OP_APP_OPEN => app_open(),
        _ => Err(EINVAL),
    }
}

// ── A hospital's own server (2026-12-23) ────────────────────────────────────

#[cfg(feature = "medical-remote")]
fn remote_words(data: &[u8]) -> Result<Vec<&str>, i32> {
    if data.len() > 4096 {
        return Err(EINVAL);
    }
    let text = core::str::from_utf8(data).map_err(|_| EINVAL)?;
    Ok(text.split('\u{1f}').collect())
}

#[cfg(feature = "medical-remote")]
fn remote_pairs<'a>(words: &[&'a str]) -> Result<Vec<(&'a str, &'a str)>, i32> {
    words
        .iter()
        .map(|w| w.split_once('=').ok_or(EINVAL))
        .collect()
}

/// The right `search` (owner decision, 2026-12-24), looked at before anything
/// the app wrote: until then any script a person started could read here.
#[cfg(feature = "medical-remote")]
fn may_search(server: &str) -> Result<super::med_app_svc::Pass, Vec<u8>> {
    use super::med_app::Right;
    super::med_app_svc::gate(Right::Search, server).map_err(|no| no_search(no, server))
}

#[cfg(feature = "medical-remote")]
fn no_search(no: super::med_app::No, server: &str) -> Vec<u8> {
    let why = super::med_app_svc::explain(no, super::med_app::Right::Search, server);
    no_answer("not-allowed", &why)
}

/// Empty = no further page.
#[cfg(feature = "medical-remote")]
fn remote_fhir(data: &[u8]) -> Result<Vec<u8>, i32> {
    use super::med_agent_svc::raw_read;
    use super::med_remote::Rt;
    use super::med_remote_svc::{app_fhir, forget_app_searches, Fail, Want};
    let words = remote_words(data)?;
    let [server, what @ ..] = words.as_slice() else {
        return Err(EINVAL);
    };
    // Also when this call is refused: the next page belongs to the search the
    // app made last, not to one for the patient before.
    if !matches!(what, ["next"]) {
        forget_app_searches();
    }
    let pass = match may_search(server) {
        Ok(p) => p,
        Err(refusal) => return Ok(refusal),
    };
    let pairs;
    let want = match what {
        ["next"] => Want::Next,
        ["read", rt, id] => Want::Read(Rt::from_name(rt).ok_or(EINVAL)?, id),
        ["search", rt, params @ ..] => {
            pairs = remote_pairs(params)?;
            Want::Search(Rt::from_name(rt).ok_or(EINVAL)?, &pairs)
        }
        _ => return Err(EINVAL),
    };
    let call = match super::med_app_svc::count(pass) {
        Ok(c) => c,
        Err(no) => return Ok(no_search(no, server)),
    };
    Ok(match raw_read(&call, |call| app_fhir(call, &want)) {
        Ok(a) => super::med_remote::quote_numbers(&a.body).into_bytes(),
        Err(Fail::NoMore) => Vec::new(),
        Err(Fail::App(no)) => no_search(no, server),
        Err(e) => error(&e.message()),
    })
}

#[cfg(feature = "medical-remote")]
fn remote_hl7(data: &[u8]) -> Result<Vec<u8>, i32> {
    use super::med_agent_svc::raw_read;
    use super::med_remote_svc::{app_patients, Fail};
    let words = remote_words(data)?;
    let [server, params @ ..] = words.as_slice() else {
        return Err(EINVAL);
    };
    let pass = match may_search(server) {
        Ok(p) => p,
        Err(refusal) => return Ok(refusal),
    };
    let params = remote_pairs(params)?;
    let call = match super::med_app_svc::count(pass) {
        Ok(c) => c,
        Err(no) => return Ok(no_search(no, server)),
    };
    Ok(match raw_read(&call, |call| app_patients(call, &params)) {
        Ok(found) => {
            let mut out = Vec::new();
            begin(&mut out, "found");
            field_num(&mut out, "more", i64::from(found.more));
            for p in &found.patients {
                hl7_out::patient(&mut out, p);
            }
            out
        }
        Err(Fail::App(no)) => no_search(no, server),
        Err(e) => error(&e.message()),
    })
}

#[cfg(not(feature = "medical-remote"))]
fn remote_fhir(_: &[u8]) -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

#[cfg(not(feature = "medical-remote"))]
fn remote_hl7(_: &[u8]) -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

// ── A signed app's question about a patient (2026-12-24) ────────────────────

#[cfg(feature = "medical-remote")]
fn no_answer(kind: &str, reason: &str) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, "none");
    field(&mut out, "kind", kind);
    field(&mut out, "reason", reason);
    out
}

/// No reason below holds a word of the question or of a record: an app may
/// print an exception.
#[cfg(feature = "medical-remote")]
fn app_ask(data: &[u8]) -> Result<Vec<u8>, i32> {
    use super::med_agent::By;
    use super::med_agent_svc::{ask, Stopped};
    use super::med_app::Right;
    use super::med_app_svc::{count, explain, gate};
    let words = remote_words(data)?;
    let [server, question] = words.as_slice() else {
        return Err(EINVAL);
    };
    let question = question.trim();
    if question.is_empty() || question.chars().any(char::is_control) {
        return Err(EINVAL);
    }
    let call = match gate(Right::Ask, server).and_then(count) {
        Ok(c) => c,
        Err(no) => return Ok(no_answer("not-allowed", &explain(no, Right::Ask, server))),
    };
    let mut uart = crate::drivers::uart::Uart::new();
    let mut cancel = || super::cli::cooperative_busy_check_cancel(&mut uart);
    let a = match ask(&call, question, &mut cancel) {
        Ok(a) => a,
        Err(Stopped::Cancelled) => return Ok(no_answer("cancelled", "")),
        Err(Stopped::Unavailable(why)) => return Ok(no_answer("unavailable", &why)),
    };
    // All of it at once: a vector that grows leaves its old copies in freed
    // memory.  `python.rs` zeroes this one after the script has its own.
    let texts = [&a.answer, &a.patient].into_iter().flatten();
    let room: usize = texts
        .chain(&a.records)
        .chain(&a.notes)
        .map(|l| l.len() + 24)
        .sum();
    let mut out = Vec::with_capacity(room + 64);
    begin(&mut out, "answer");
    if let (Some(by), Some(text)) = (a.by, &a.answer) {
        field(
            &mut out,
            "by",
            match by {
                By::Model => "model",
                By::Device => "device",
            },
        );
        field(&mut out, "text", text);
    }
    if let Some(p) = &a.patient {
        field(&mut out, "patient", p);
    }
    for (kind, lines) in [("record", &a.records), ("note", &a.notes)] {
        for l in lines {
            begin(&mut out, kind);
            field(&mut out, "text", l);
        }
    }
    Ok(out)
}

#[cfg(feature = "medical-send")]
fn no_send(kind: &str, reason: &str) -> Vec<u8> {
    let mut out = Vec::new();
    begin(&mut out, "none");
    field(&mut out, "kind", kind);
    field(&mut out, "reason", reason);
    out
}

/// What could be sent now: values and device labels, no patient.
#[cfg(feature = "medical-send")]
fn app_offered(data: &[u8]) -> Result<Vec<u8>, i32> {
    use super::med_app_svc::{explain, gate_any_send};
    use super::{med_send_flow as flow, med_send_svc as svc, time_civil};
    let words = remote_words(data)?;
    let [server] = words.as_slice() else {
        return Err(EINVAL);
    };
    let pass = match gate_any_send(server) {
        Ok(p) => p,
        Err((no, right)) => return Ok(no_send("not-allowed", &explain(no, right, server))),
    };
    let offers = match svc::offered(&pass) {
        Ok(o) => o,
        Err(f) => return Ok(no_send("not-allowed", &svc::message(f))),
    };
    svc::offered_row(&pass);
    let mut out = Vec::new();
    for o in &offers {
        begin(&mut out, "device");
        field(&mut out, "device", &o.device.short());
        field(&mut out, "label", &o.label);
        for r in &o.readings {
            let Some(n) = r.numbers.first().and_then(|n| i64::try_from(*n).ok()) else {
                continue;
            };
            begin(&mut out, "reading");
            field_num(&mut out, "n", n);
            field(&mut out, "name", &r.name);
            field(&mut out, "value", &flow::value(r));
            field_bytes(&mut out, "at", &time_civil::iso8601_utc(r.at_unix));
            field_num(&mut out, "stamped", i64::from(r.stamped));
        }
        for (why, n) in &o.left {
            begin(&mut out, "left");
            field(&mut out, "reason", flow::why(*why));
            field_num(&mut out, "count", i64::try_from(*n).unwrap_or(i64::MAX));
        }
    }
    Ok(out)
}

/// `why` holds the device's own words only: never a server's text, a name or
/// a value.
#[cfg(feature = "medical-send")]
fn app_send(data: &[u8]) -> Result<Vec<u8>, i32> {
    use super::med_app::Right;
    use super::med_send_flow::{Claim, Outcome};
    use super::med_send_svc::{app_send, AppSent, Pick};
    let words = remote_words(data)?;
    let [server, how, id, family, birth, device, numbers @ ..] = words.as_slice() else {
        return Err(EINVAL);
    };
    let right = match *how {
        "confirm" => Right::Send,
        "unattended" => Right::Unattended,
        _ => return Err(EINVAL),
    };
    let numbers: Result<Vec<u64>, _> = numbers.iter().map(|n| n.parse()).collect();
    let numbers = numbers.map_err(|_| EINVAL)?;
    let claim = Claim { id, family, birth };
    let head = alloc::vec![
        alloc::format!(
            "The app {} wants to send results to {server}.",
            super::med_app_svc::caller_name()
        ),
        "A clinician signs in to see the patient and the values.".into(),
    ];
    let sent = match app_send(
        right,
        server,
        &claim,
        device,
        Pick::Numbers(&numbers),
        head,
        // Only looked at for the agent, which is no app.
        super::med_ask::Came::PlanStep,
    ) {
        AppSent::Done(s, _) => s,
        AppSent::NotAllowed(why) => return Ok(no_send("not-allowed", &why)),
        AppSent::NotOffered(..) => {
            let why = super::med_send_gate::SendFail::NotOffered.as_str();
            return Ok(no_send("not-offered", why));
        }
    };
    let (word, why) = match &sent.outcome {
        Outcome::Accepted => ("accepted", alloc::string::String::new()),
        // The code is `AE`, `AR` or an HTTP status.
        Outcome::Refused(code) => ("refused", alloc::format!("the server refused it ({code})")),
        Outcome::NotSent => ("not-sent", sent.why.clone()),
        Outcome::Unknown => (
            "unknown",
            alloc::format!(
                "no clear answer; a clinician checks the EHR, then medical send retry|discard {}",
                sent.n
            ),
        ),
    };
    let mut out = Vec::new();
    begin(&mut out, "sent");
    field(&mut out, "outcome", word);
    field(&mut out, "reference", &sent.reference);
    field(&mut out, "why", &why);
    if sent.outcome == Outcome::Unknown {
        field_num(&mut out, "n", i64::from(sent.n));
    }
    Ok(out)
}

#[cfg(feature = "medical-send")]
fn app_open() -> Result<Vec<u8>, i32> {
    use super::med_app::Right;
    use super::med_app_svc::{explain, gate_open_count};
    if let Err(no) = gate_open_count() {
        return Ok(no_send("not-allowed", &explain(no, Right::Send, "")));
    }
    let n = super::med_send_svc::unconfirmed();
    let mut out = Vec::new();
    begin(&mut out, "unconfirmed");
    field_num(&mut out, "n", i64::try_from(n).unwrap_or(i64::MAX));
    Ok(out)
}

#[cfg(not(feature = "medical-send"))]
fn app_offered(_: &[u8]) -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

#[cfg(not(feature = "medical-send"))]
fn app_send(_: &[u8]) -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

#[cfg(not(feature = "medical-send"))]
fn app_open() -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

#[cfg(not(feature = "medical-remote"))]
fn app_ask(_: &[u8]) -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

// ── FHIR ────────────────────────────────────────────────────────────────────

#[cfg(feature = "fhir-r4")]
fn fhir_profile() -> Result<Vec<u8>, i32> {
    Ok(super::fhir_profile::PROFILE_JSON.as_bytes().to_vec())
}

#[cfg(feature = "fhir-r4")]
fn fhir_validate(body: &[u8]) -> Result<Vec<u8>, i32> {
    use super::fhir_profile::{validate, Outcome};
    Ok(match validate(body) {
        Outcome::Checked(issues) => super::fhir::build_validation_outcome(&issues),
        Outcome::Rejected(issue) => super::fhir::build_validation_outcome(&[issue]),
    })
}

/// Empty = no such resource.  `medical-remote` only for `quote_numbers`:
/// a device float would round a value.
#[cfg(all(feature = "fhir-r4", feature = "mllp", feature = "medical-remote"))]
fn fhir_kept(target: &[u8]) -> Result<Vec<u8>, i32> {
    use super::fhir_uscore::Status;
    let reply = super::fhir_uscore_svc::for_script(target)?;
    Ok(match reply.status {
        Status::Ok => {
            let text = core::str::from_utf8(&reply.body).map_err(|_| EINVAL)?;
            super::med_remote::quote_numbers(text).into_bytes()
        }
        Status::NotFound => Vec::new(),
        Status::BadRequest => error("request-refused"),
    })
}

#[cfg(not(all(feature = "fhir-r4", feature = "mllp", feature = "medical-remote")))]
fn fhir_kept(_: &[u8]) -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

#[cfg(not(feature = "fhir-r4"))]
fn fhir_profile() -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

#[cfg(not(feature = "fhir-r4"))]
fn fhir_validate(_: &[u8]) -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

// ── HL7 ─────────────────────────────────────────────────────────────────────

#[cfg(feature = "hl7-v2")]
mod hl7_out {
    use super::super::hl7_msg::{Coded, Obx, Order, Patient, PatientId, Visit};
    use super::{begin, field, field_num};
    use alloc::vec::Vec;

    pub fn patient_id(out: &mut Vec<u8>, p: &PatientId) {
        field(out, "patient_id", p.id.show());
        field(out, "patient_authority", p.authority.show());
        field(out, "patient_id_type", p.id_type.show());
    }

    pub fn patient(out: &mut Vec<u8>, p: &Patient) {
        begin(out, "patient");
        patient_id(out, p.key());
        field(out, "family", p.family.show());
        field(out, "given", p.given.show());
        field(out, "birth", p.birth.show());
        field(out, "sex", p.sex.show());
        field_num(out, "ids_sent", i64::from(p.ids_sent));
        for id in p.ids.iter().take(usize::from(p.id_count)).skip(1) {
            begin(out, "patient_other_id");
            patient_id(out, id);
        }
    }

    pub fn visit(out: &mut Vec<u8>, v: &Visit) {
        field(out, "class", v.class.show());
        field(out, "point_of_care", v.poc.show());
        field(out, "room", v.room.show());
        field(out, "bed", v.bed.show());
        field(out, "facility", v.facility.show());
        field(out, "visit_number", v.visit_number.show());
    }

    pub fn coded(out: &mut Vec<u8>, prefix: &str, c: &Coded) {
        let key = |s: &str| alloc::format!("{prefix}_{s}");
        field(out, &key("code"), c.code.show());
        field(out, &key("text"), c.text.show());
        field(out, &key("system"), c.system.show());
    }

    pub fn order(out: &mut Vec<u8>, o: &Order) {
        field(out, "control", o.control.show());
        field(out, "placer", o.placer.show());
        field(out, "filler", o.filler.show());
        field(out, "status", o.status.show());
        field_num(out, "has_obr", i64::from(o.has_obr));
        coded(out, "service", &o.service);
        field(out, "requested", o.requested.show());
        field(out, "observed", o.observed.show());
    }

    pub fn obx(out: &mut Vec<u8>, x: &Obx) {
        field(out, "value_type", x.value_type.show());
        coded(out, "id", &x.id);
        field(out, "value", x.value.show());
        field_num(out, "value_omitted", i64::from(x.value_omitted));
        field_num(out, "value_len", i64::from(x.value_len));
        field_num(out, "value_more", i64::from(x.value_more));
        field(out, "units", x.units.show());
        field(out, "range", x.range.show());
        field(out, "flags", x.flags.show());
        field(out, "status", x.status.show());
        field(out, "time", x.time.show());
    }
}

#[cfg(feature = "hl7-v2")]
fn hl7_parse(msg: &[u8]) -> Result<Vec<u8>, i32> {
    use super::hl7_msg::{parse, Typed};
    let mut out = Vec::new();
    match parse(msg) {
        Err(e) => return Ok(error(e.reason())),
        Ok(None) => begin(&mut out, "other"),
        Ok(Some(Typed::Adt(a))) => {
            begin(&mut out, "adt");
            field(&mut out, "event", a.event.name());
            field(&mut out, "event_time", a.event_time.show());
            hl7_out::visit(&mut out, &a.visit);
            hl7_out::patient(&mut out, &a.patient);
        }
        Ok(Some(Typed::Orders(o))) => {
            begin(&mut out, "orders");
            field(&mut out, "kind", o.kind.name());
            if let Some(p) = &o.patient {
                hl7_out::patient(&mut out, p);
            }
            for ord in &o.orders {
                begin(&mut out, "order");
                hl7_out::order(&mut out, ord);
            }
        }
        Ok(Some(Typed::Results(r))) => {
            begin(&mut out, "results");
            if let Some(p) = &r.patient {
                hl7_out::patient(&mut out, p);
            }
            for rep in &r.reports {
                begin(&mut out, "report");
                field(&mut out, "placer", rep.placer.show());
                field(&mut out, "filler", rep.filler.show());
                hl7_out::coded(&mut out, "service", &rep.service);
                field(&mut out, "observed", rep.observed.show());
                field(&mut out, "status", rep.status.show());
                for x in &rep.obx {
                    begin(&mut out, "obx");
                    hl7_out::obx(&mut out, x);
                }
            }
        }
    }
    Ok(out)
}

#[cfg(not(feature = "hl7-v2"))]
fn hl7_parse(_: &[u8]) -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

#[cfg(feature = "mllp")]
fn hl7_kept(data: &[u8]) -> Result<Vec<u8>, i32> {
    use super::med_chan_svc::{kept_read_allowed, kept_read_audit, Kind};
    let view = *data.first().ok_or(EINVAL)?;
    if view > 2 {
        return Err(EINVAL);
    }
    kept_read_allowed(Kind::Mllp)?;
    let (out, rows) = super::mllpd::records_for_script(view, |out, row| match row {
        super::mllpd::ScriptRow::Bed(b, age_s) => {
            begin(out, "bed");
            hl7_out::visit(out, &b.visit);
            hl7_out::patient_id(out, b.patient.key());
            field(out, "family", b.patient.family.show());
            field(out, "given", b.patient.given.show());
            field(out, "birth", b.patient.birth.show());
            field(out, "sex", b.patient.sex.show());
            field(out, "event", b.last_event.name());
            field(out, "event_time", b.event_time.show());
            field_num(out, "age_s", age_s);
        }
        super::mllpd::ScriptRow::Order(o, age_s, exam) => {
            begin(out, "order");
            field(out, "kind", o.kind.name());
            if let Some(p) = &o.patient {
                hl7_out::patient_id(out, p);
            }
            hl7_out::order(out, &o.order);
            field(out, "exam", exam);
            field_num(out, "age_s", age_s);
        }
        super::mllpd::ScriptRow::Result(r, age_s) => {
            begin(out, "result");
            if let Some(p) = &r.patient {
                hl7_out::patient_id(out, p);
            }
            field(out, "placer", r.placer.show());
            field(out, "filler", r.filler.show());
            hl7_out::coded(out, "service", &r.service);
            hl7_out::obx(out, &r.obx);
            field_num(out, "age_s", age_s);
        }
    });
    kept_read_audit(Kind::Mllp, rows);
    Ok(out)
}

#[cfg(not(feature = "mllp"))]
fn hl7_kept(_: &[u8]) -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

// ── DICOM ───────────────────────────────────────────────────────────────────

/// Names of `dicom_file::Key`, by discriminant.
const DICOM_KEY_NAMES: [&str; super::dicom_file::KEY_COUNT] = [
    "sop_class_uid",
    "sop_instance_uid",
    "study_date",
    "study_time",
    "accession_number",
    "modality",
    "patient_name",
    "patient_id",
    "study_instance_uid",
    "series_instance_uid",
    "study_id",
    "series_number",
    "instance_number",
];

fn dicom_info(file: &[u8]) -> Vec<u8> {
    use super::dicom_file::{parse_file_meta, FileError};
    let reason = |e: FileError| match e {
        FileError::NotPart10 => "not-part10",
        FileError::BadMeta | FileError::MetaTooLong => "bad-file-meta",
        FileError::BadUid => "bad-uid",
        FileError::Truncated => "truncated",
        FileError::Malformed | FileError::TooManyElements => "malformed",
        FileError::KeyTooLong => "attribute-too-long",
        FileError::OutOfMemory => "out-of-memory",
    };
    let meta = match parse_file_meta(file, file.len() as u64) {
        Ok(m) => m,
        Err(e) => return error(reason(e)),
    };
    let mut out = Vec::new();
    begin(&mut out, "dicom");
    dicom_meta_fields(&mut out, &meta);
    // The query attributes are read only from a data set this leaf walks:
    // Implicit VR Little Endian, what the listener stores.
    if let Some(enc) = crate::kernel::dicom_file::encoding_of(&meta.transfer_syntax) {
        match crate::kernel::dicom_file::scan_keys_enc(file, meta.dataset_off as u64, enc) {
            Ok(keys) => {
                dicom_key_fields(&mut out, &keys);
            }
            Err(e) => return error(reason(e)),
        }
    }
    out
}

fn dicom_meta_fields(out: &mut Vec<u8>, meta: &super::dicom_file::FileMeta) {
    field_bytes(out, "transfer_syntax", &meta.transfer_syntax);
    field_bytes(out, "meta_sop_class_uid", &meta.sop_class);
    field_bytes(out, "meta_sop_instance_uid", &meta.sop_instance);
    field_num(out, "dataset_offset", meta.dataset_off as i64);
}

fn dicom_key_fields(out: &mut Vec<u8>, keys: &super::dicom_file::ObjectKeys) {
    for (name, value) in DICOM_KEY_NAMES.iter().zip(keys.vals.iter()) {
        field_bytes(out, name, value);
    }
    field_bytes(out, "specific_character_set", &keys.charset);
}

/// The stored objects (C-STORE): one record per `*.dcm` file with its path
/// and, when the listener's reader can walk it, the attributes `dicom_info`
/// gives.  Patient data other peers sent: the kept-record gate, and one
/// audit row with the count.  Security review 2026-12-12.
#[cfg(feature = "dicom")]
fn dicom_kept() -> Result<Vec<u8>, i32> {
    use super::med_chan_svc::{kept_read_allowed, kept_read_audit, Kind};
    kept_read_allowed(Kind::Dicom)?;
    let mut out = Vec::new();
    let rows = match super::dicom_scp::scan_store_for_script(|path, read| {
        begin(&mut out, "stored");
        field(&mut out, "path", path);
        if let Some((meta, keys)) = read {
            dicom_meta_fields(&mut out, meta);
            dicom_key_fields(&mut out, keys);
        }
    }) {
        Ok(n) => n,
        Err(reason) => return Ok(error(reason)),
    };
    kept_read_audit(Kind::Dicom, rows);
    Ok(out)
}

#[cfg(not(feature = "dicom"))]
fn dicom_kept() -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

// ── IEEE 11073 ──────────────────────────────────────────────────────────────

#[cfg(feature = "ieee-11073")]
fn phd_obs(out: &mut Vec<u8>, o: &super::ieee11073_obs::Obs) {
    use super::ieee11073_obs as obs;
    use core::fmt::Write as _;
    field_num(out, "person", i64::from(o.person));
    field_num(out, "handle", i64::from(o.handle));
    field_num(out, "code", i64::from(o.code));
    field(out, "code_name", obs::code_name(o.code));
    field_num(out, "unit", i64::from(o.unit));
    field(out, "unit_name", obs::unit_name(o.unit));
    let mut text = alloc::string::String::new();
    let _ = obs::fmt_value(o.value, &mut text);
    field(out, "value", &text);
    if let obs::Value::Num { mantissa, exp } = o.value {
        field_num(out, "mantissa", i64::from(mantissa));
        field_num(out, "exponent", i64::from(exp));
    }
    if let Some(t) = o.time {
        let mut s = alloc::string::String::new();
        let _ = write!(
            s,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:02}",
            t.year, t.month, t.day, t.hour, t.minute, t.second, t.hundredths
        );
        field(out, "agent_time", &s);
    }
}

#[cfg(feature = "ieee-11073")]
fn phd_decode(data: &[u8]) -> Result<Vec<u8>, i32> {
    use super::ieee11073 as phd;
    use super::ieee11073_obs as obs;
    // config id (2, BE) || APDU: choice (2) length (2) payload.
    if data.len() < 6 {
        return Err(EINVAL);
    }
    let cfg = u16::from_be_bytes([data[0], data[1]]);
    let choice = u16::from_be_bytes([data[2], data[3]]);
    let len = usize::from(u16::from_be_bytes([data[4], data[5]]));
    let payload = &data[6..];
    if choice != 0xE700 {
        return Ok(error("not-a-prst-apdu"));
    }
    if payload.len() != len {
        return Ok(error("length-mismatch"));
    }
    let Ok(info) = phd::parse_prst_event_report(payload) else {
        return Ok(error("not-an-event-report"));
    };
    let rep = match obs::decode_event_info(info.event_type, obs::event_info(payload), cfg) {
        Ok(r) => r,
        Err(obs::ObsError::Unsupported) => return Ok(error("unsupported-report")),
        Err(obs::ObsError::UnknownConfig) => return Ok(error("unknown-configuration")),
        Err(obs::ObsError::Malformed) => return Ok(error("malformed")),
    };
    let mut out = Vec::new();
    begin(&mut out, "report");
    field(&mut out, "form", rep.form.label());
    field_num(&mut out, "event_type", i64::from(info.event_type));
    field_num(&mut out, "invoke_id", i64::from(info.invoke_id));
    field_num(&mut out, "confirmed", i64::from(info.confirmed));
    field_num(&mut out, "skipped", i64::from(rep.skipped));
    for o in rep.obs() {
        begin(&mut out, "obs");
        phd_obs(&mut out, o);
    }
    Ok(out)
}

#[cfg(feature = "ieee-11073")]
fn phd_kept() -> Result<Vec<u8>, i32> {
    use super::med_chan_svc::{kept_read_allowed, kept_read_audit, Kind};
    use core::fmt::Write as _;
    kept_read_allowed(Kind::Ieee11073)?;
    let mut out = Vec::new();
    let rows = super::ieee11073d::with_measurements(|store, now| {
        let mut rows = 0usize;
        for a in store.agents() {
            let mut sys = alloc::string::String::new();
            for b in a.sys_id {
                let _ = write!(sys, "{b:02x}");
            }
            let mut peer = alloc::string::String::new();
            for b in a.peer {
                let _ = write!(peer, "{b:02x}");
            }
            for r in a.recent() {
                begin(&mut out, "obs");
                field(&mut out, "system_id", &sys);
                field(&mut out, "peer", &peer);
                field_num(&mut out, "config", i64::from(a.dev_config_id));
                phd_obs(&mut out, &r.obs);
                field_num(
                    &mut out,
                    "age_s",
                    i64::try_from(now.saturating_sub(r.rx_ms) / 1000).unwrap_or(i64::MAX),
                );
                rows += 1;
            }
        }
        rows
    });
    kept_read_audit(Kind::Ieee11073, rows);
    Ok(out)
}

#[cfg(not(feature = "ieee-11073"))]
fn phd_decode(_: &[u8]) -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

#[cfg(not(feature = "ieee-11073"))]
fn phd_kept() -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}
