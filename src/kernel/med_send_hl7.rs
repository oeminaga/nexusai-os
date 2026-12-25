//! HL7 v2.5.1 `ORU^R01` with the readings a clinician released, and the
//! acknowledgement that comes back (2026-12-23).  Pure leaf: no kernel state,
//! no clock (times are passed in), no I/O; tests inline, mounted by
//! `tests/kernel_unit_tests.rs`.
//!
//! Not `hl7.rs`: that builder has one time for the whole message and no
//! coding system, and Python and the webhook rely on it as it is.
//!
//! A value in the wrong field can end up in a patient's chart as something
//! else, so [`segment`] takes HL7's own field numbers and counts the
//! separators itself (`hl7.rs` once had the name in PID-6 and the status in
//! OBX-9 from separators counted by hand).

extern crate alloc;
use alloc::string::String;
use alloc::vec::Vec;

use super::hl7_msg;
use super::med_remote::hl7_escape;
use super::med_send::{Mode, Reading};
use super::med_send_flow::{Checked, Outcome, Release, Subject, NOT_CHECKED};

/// OBR-4.  Written from memory: on the clinical reviewer's list with the rows
/// of `assets/medical/send_codes.json`.
const PANEL: &str = "85353-1^Vital signs^LN";

/// NTE-3 of a reading without a time of its own (2026-12-23).  OBX-14 then
/// holds the time of receipt, which must not pass for the time of measurement.
const RECEIPT_NOTE: &str =
    "Time of receipt by the monitoring device; the measuring device sent no time.";

/// One escaped field value; text stays UTF-8 (MSH-18 says so).
/// A value that is only `""` came from another sender as HL7's order to
/// delete; sent on, it would erase what the EHR has on file, so it is empty.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    if s != "\"\"" {
        hl7_escape(&mut out, s);
    }
    out
}

/// Nothing a receiver could read: empty, blank, or the delete mark.
fn blank(s: &str) -> bool {
    esc(s).trim().is_empty()
}

/// `YYYYMMDDHHMMSS+0000`: with the offset, no receiver takes it as local time.
fn dtm(unix: u64) -> String {
    crate::kernel::time_civil::hl7_dtm_utc(unix)
        .iter()
        .map(|&b| char::from(b))
        .collect()
}

/// Append one segment.  `fields` are (HL7 field number, content that is
/// already escaped) in rising order; the numbers between them stay empty.
/// `head` ends just before the separator of field `next`.
fn segment(out: &mut String, head: &str, mut next: usize, fields: &[(usize, &str)]) {
    out.push_str(head);
    for &(n, text) in fields {
        while next <= n {
            out.push('|');
            next += 1;
        }
        out.push_str(text);
    }
    out.push('\r');
}

/// Digits and single dots, a digit at both ends.  The OID is unchecked text
/// from another sender; `&ISO` would vouch for it.
fn is_oid(s: &str) -> bool {
    s.split('.')
        .all(|arc| !arc.is_empty() && arc.bytes().all(|b| b.is_ascii_digit()))
}

/// PID-3 (CX): id, assigning authority, type.  What is not known is left
/// empty, never filled with a guess.
fn patient_id(s: &Subject) -> String {
    let mut f = alloc::format!("{}^^^{}", esc(&s.id), esc(&s.authority));
    if is_oid(&s.authority_oid) {
        f.push_str(&alloc::format!("&{}&ISO", s.authority_oid));
    }
    if !s.id_type.is_empty() {
        f.push('^');
        f.push_str(&esc(&s.id_type));
    }
    f
}

/// OBX-2.  HL7's NM is an optional sign and a plain decimal.  The device's
/// digits may read `5e12` (an 11073 exponent out of the ordinary); called a
/// number, a lenient receiver could file it as 5, so it goes as text.
fn value_type(v: &str) -> &'static str {
    let digits = v.strip_prefix(['+', '-']).unwrap_or(v);
    let plain = digits.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && digits.bytes().filter(|&b| b == b'.').count() <= 1
        && digits.bytes().any(|b| b.is_ascii_digit());
    if plain {
        "NM"
    } else {
        "ST"
    }
}

/// OBR-25 and OBX-11.  Final only when a clinician released it; `R` is "not
/// verified" in both tables, 0123 and 0085 (2026-12-24).
fn status(c: Checked) -> &'static str {
    match c {
        Checked::Clinician(_) => "F",
        Checked::Nobody => "R",
    }
}

/// OBX segments of one reading, each with the notes on it.  OBX-4 is the
/// reading's number in this message: it holds the parts of one blood pressure
/// together and two readings of the same kind apart.
fn observations(
    out: &mut String,
    r: &Reading,
    checked: Checked,
    sub_id: usize,
    set_id: &mut usize,
    device: &str,
) {
    let (sub_id, at) = (alloc::format!("{sub_id}"), dtm(r.at_unix));
    for p in &r.parts {
        *set_id += 1;
        segment(
            out,
            "OBX",
            1,
            &[
                (1, &alloc::format!("{set_id}")),
                (2, value_type(&p.value)),
                (3, &alloc::format!("{}^{}^LN", esc(&p.loinc), esc(&p.name))),
                (4, &sub_id),
                // The digits as the device sent them: 36.50 stays 36.50.
                (5, &esc(&p.value)),
                (6, &alloc::format!("{}^^UCUM", esc(&p.ucum))),
                (11, status(checked)),
                (14, &at),
                (18, device),
            ],
        );
        // After every part: an NTE belongs to the OBX before it, and an EHR
        // may file systolic and diastolic apart.
        let received = (!r.stamped).then_some(RECEIPT_NOTE);
        let alone = (checked == Checked::Nobody).then_some(NOT_CHECKED);
        for (i, note) in received.into_iter().chain(alone).enumerate() {
            let n = alloc::format!("{}", i + 1);
            segment(out, "NTE", 1, &[(1, &n), (3, note)]);
        }
    }
}

/// The whole message.  `control` is MSH-10 and the reference in OBR-3; a
/// retry sends the stored bytes, so this is called once per release.
///
/// # Errors
/// A fixed reason without patient data when a result would arrive with no
/// patient, code or value; nothing may be sent then.
pub fn oru_r01(
    r: &Release,
    app: &str,
    facility: &str,
    control: &str,
    now_unix: u64,
) -> Result<Vec<u8>, &'static str> {
    let (s, control) = (&r.subject, esc(control));
    if blank(&s.id) {
        return Err("no patient id");
    }
    if r.readings.is_empty() {
        return Err("no readings");
    }
    for x in &r.readings {
        if x.parts.is_empty() || x.parts.iter().any(|p| blank(&p.value)) {
            return Err("a reading has no value");
        }
        if x.parts.iter().any(|p| blank(&p.loinc)) {
            return Err("a reading has no code");
        }
    }
    let mut out = String::new();
    segment(
        &mut out,
        // MSH-1 is the separator itself.
        "MSH|^~\\&",
        3,
        &[
            (3, "NEXUSAI"),
            (4, "DEVICE"),
            (5, &esc(app)),
            (6, &esc(facility)),
            (7, &dtm(now_unix)),
            (9, "ORU^R01^ORU_R01"),
            (10, &control),
            (
                11,
                match r.mode {
                    Mode::Test => "T",
                    Mode::Production => "P",
                },
            ),
            (12, "2.5.1"),
            (18, "UNICODE UTF-8"),
        ],
    );
    segment(
        &mut out,
        "PID",
        1,
        &[
            (1, "1"),
            (3, &patient_id(s)),
            (5, &alloc::format!("{}^{}", esc(&s.family), esc(&s.given))),
            (7, &esc(&s.birth)),
            (8, &esc(&s.sex)),
        ],
    );
    let visit = s.visit.as_deref().map(esc).unwrap_or_default();
    if !visit.is_empty() {
        // PV1-2 is required; U = unknown (HL7 table 0004), because the
        // release does not know the patient class.
        segment(&mut out, "PV1", 1, &[(1, "1"), (2, "U"), (19, &visit)]);
    }
    let earliest = r.readings.iter().map(|x| x.at_unix).min();
    segment(
        &mut out,
        "OBR",
        1,
        &[
            (1, "1"),
            (3, &control),
            (4, PANEL),
            (7, &earliest.map(dtm).unwrap_or_default()),
            (25, status(r.checked)),
        ],
    );
    let (device, mut set_id) = (esc(&r.label), 0);
    for (i, reading) in r.readings.iter().enumerate() {
        observations(&mut out, reading, r.checked, i + 1, &mut set_id, &device);
    }
    Ok(out.into_bytes())
}

/// What the receiver's answer says about the message `control`.
///
/// `answer` must be the content of one COMPLETE MLLP frame (its end block was
/// seen).  The caller maps an incomplete, late or oversized frame to `Unknown`
/// without calling this: a cut answer cannot be told from a whole one here,
/// because real systems leave out the CR of the last segment.
///
/// `AA` = filed, `AE` / `AR` = refused, and only with our own random ID in
/// MSA-2.  Everything else is `Unknown` - `CA` too, which only says
/// "received" - because a wrong "accepted" loses a result and a wrong
/// "refused" makes someone send it twice.  MSH-9 is not checked: the echoed
/// ID already ties the answer to our message, and a system that fills MSH-9
/// wrongly would always end as "not confirmed".  Text from the answer (MSA-3,
/// ERR) can name the patient and never leaves this function.
#[must_use]
pub fn read_ack(answer: &[u8], control: &str) -> Outcome {
    let (false, Ok(d)) = (control.is_empty(), hl7_msg::delims(answer)) else {
        return Outcome::Unknown;
    };
    let mut msa = answer
        .split(|&b| b == b'\r')
        .map(|s| s.strip_prefix(b"\n").unwrap_or(s).split(|&b| b == d.field))
        .filter_map(|mut f| (f.next() == Some(b"MSA")).then_some(f));
    let (Some(mut f), None) = (msa.next(), msa.next()) else {
        return Outcome::Unknown;
    };
    let (code, id) = (f.next(), f.next());
    if id != Some(control.as_bytes()) {
        return Outcome::Unknown;
    }
    match code {
        Some(b"AA") => Outcome::Accepted,
        Some(b"AE") => Outcome::Refused("AE".into()),
        Some(b"AR") => Outcome::Refused("AR".into()),
        _ => Outcome::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::super::hl7_msg::{self, ResultMsg, Typed};
    use super::super::med_send::Part;
    use super::*;
    use std::string::ToString;
    use std::vec;

    /// 2026-12-23T10:42:00Z.
    const AT: u64 = 1_798_022_520;
    const NOW: u64 = AT + 180;
    const ID: &str = "NX0123456789abcdef";

    fn part(loinc: &str, name: &str, value: &str, ucum: &str) -> Part {
        Part {
            loinc: loinc.into(),
            also: vec!["2708-6".into()],
            mdc: 0x2_0000 + 18949,
            name: name.into(),
            value: value.into(),
            ucum: ucum.into(),
        }
    }

    fn reading(at_unix: u64, parts: Vec<Part>) -> Reading {
        Reading {
            numbers: vec![1],
            name: "reading".into(),
            panel: (parts.len() > 1).then(|| "85354-9".into()),
            parts,
            at_unix,
            stamped: true,
        }
    }

    /// SpO2, then a blood pressure one minute EARLIER, then a temperature.
    fn release() -> Release {
        Release {
            dest: "ehr-main".into(),
            mode: Mode::Test,
            checked: Checked::Clinician(7),
            app: None,
            subject: Subject {
                id: "12345".into(),
                authority: "HOSP".into(),
                authority_oid: "1.2.3".into(),
                id_type: "MR".into(),
                family: "SMITH".into(),
                given: "ANNA".into(),
                birth: "19800101".into(),
                sex: "F".into(),
                visit: Some("V77".into()),
                fhir_id: Some("fhir-only".into()),
            },
            device_id: crate::med_send::DeviceId {
                peer: [1; 32],
                sys_id: [1; 8],
            },
            label: "BP-Cart-2".into(),
            readings: vec![
                reading(AT, vec![part("59408-5", "SpO2", "97.0", "%")]),
                reading(
                    AT - 60,
                    vec![
                        part("8480-6", "systolic", "120", "mm[Hg]"),
                        part("8462-4", "diastolic", "80", "mm[Hg]"),
                        part("8478-0", "mean", "93", "mm[Hg]"),
                    ],
                ),
                reading(
                    AT + 60,
                    vec![part("8310-5", "body temperature", "36.50", "Cel")],
                ),
            ],
        }
    }

    fn wire(r: &Release) -> String {
        String::from_utf8(oru_r01(r, "EHR", "H1", ID, NOW).unwrap()).unwrap()
    }

    /// Segments called `name`, split by `|`; index = HL7 field number (MSH-1
    /// is the separator itself, so an empty piece is put in for it).
    fn segs(msg: &str, name: &str) -> Vec<Vec<String>> {
        msg.split_terminator('\r')
            .map(|s| s.split('|').map(ToString::to_string).collect::<Vec<_>>())
            .filter(|f| f[0] == name)
            .map(|mut f| {
                if name == "MSH" {
                    f.insert(1, String::new());
                }
                f
            })
            .collect()
    }

    fn parsed(msg: &str) -> ResultMsg {
        match hl7_msg::parse(msg.as_bytes()) {
            Ok(Some(Typed::Results(r))) => r,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn message_reads_back() {
        let msg = wire(&release());
        let got = parsed(&msg);
        let p = got.patient.unwrap();
        assert_eq!((p.id_count, p.ids_sent), (1, 1));
        assert_eq!(p.key().id.show(), "12345");
        assert_eq!(p.key().authority.show(), "HOSP");
        assert_eq!(p.key().id_type.show(), "MR");
        assert_eq!((p.family.show(), p.given.show()), ("SMITH", "ANNA"));
        assert_eq!((p.birth.show(), p.sex.show()), ("19800101", "F"));
        // The parser does not keep the visit of a result.
        assert_eq!(segs(&msg, "PV1")[0][19], "V77");
        let [report] = got.reports.as_slice() else {
            panic!("one OBR");
        };
        assert_eq!(report.filler.show(), ID);
        assert_eq!(report.status.show(), "F");
        let rows: Vec<_> = report
            .obx
            .iter()
            .map(|o| {
                assert_eq!(o.id.system.show(), "LN");
                assert_eq!(o.value_type.show(), "NM");
                assert_eq!(o.status.show(), "F");
                assert!(o.units_ucum);
                (
                    o.id.code.show(),
                    o.id.text.show(),
                    o.value.show(),
                    o.units.show(),
                    o.time.show(),
                )
            })
            .collect();
        let bp = "20261223104100+0000";
        assert_eq!(
            rows,
            [
                ("59408-5", "SpO2", "97.0", "%", "20261223104200+0000"),
                ("8480-6", "systolic", "120", "mm[Hg]", bp),
                ("8462-4", "diastolic", "80", "mm[Hg]", bp),
                ("8478-0", "mean", "93", "mm[Hg]", bp),
                (
                    "8310-5",
                    "body temperature",
                    "36.50",
                    "Cel",
                    "20261223104300+0000"
                ),
            ]
        );
    }

    #[test]
    fn fields_are_where_the_spec_puts_them() {
        let mut r = release();
        let msg = wire(&r);
        assert!(msg.ends_with('\r') && !msg.contains('\n'));
        let order: Vec<_> = msg.split_terminator('\r').map(|s| &s[..3]).collect();
        assert_eq!(
            order,
            ["MSH", "PID", "PV1", "OBR", "OBX", "OBX", "OBX", "OBX", "OBX"]
        );

        let msh = &segs(&msg, "MSH")[0];
        assert_eq!(msh.len(), 19);
        assert_eq!(msh[2], "^~\\&");
        assert_eq!(msh[3..7], ["NEXUSAI", "DEVICE", "EHR", "H1"]);
        assert_eq!(msh[7], "20261223104500+0000");
        assert_eq!(msh[9], "ORU^R01^ORU_R01");
        assert_eq!(msh[10], ID);
        assert_eq!(msh[11], "T");
        assert_eq!(msh[12], "2.5.1");
        assert_eq!(msh[18], "UNICODE UTF-8");

        let pid = &segs(&msg, "PID")[0];
        assert_eq!(pid.len(), 9);
        assert_eq!(pid[3], "12345^^^HOSP&1.2.3&ISO^MR");
        assert_eq!(pid[5], "SMITH^ANNA");
        assert_eq!(pid[7], "19800101");
        assert_eq!(pid[8], "F");

        let pv1 = &segs(&msg, "PV1")[0];
        assert_eq!(pv1.len(), 20);
        assert_eq!((pv1[2].as_str(), pv1[19].as_str()), ("U", "V77"));

        let obr = &segs(&msg, "OBR")[0];
        assert_eq!(obr.len(), 26);
        assert_eq!(obr[3], ID);
        assert_eq!(obr[4], "85353-1^Vital signs^LN");
        // The earliest reading, not the first one listed.
        assert_eq!(obr[7], "20261223104100+0000");
        assert_eq!(obr[25], "F");

        let obx = segs(&msg, "OBX");
        for (i, o) in obx.iter().enumerate() {
            assert_eq!(o.len(), 19);
            assert_eq!(o[1], (i + 1).to_string());
            assert_eq!((o[2].as_str(), o[11].as_str()), ("NM", "F"));
            assert_eq!(o[18], "BP-Cart-2");
        }
        assert_eq!(obx[1][3], "8480-6^systolic^LN");
        assert_eq!(obx[1][5], "120");
        assert_eq!(obx[1][6], "mm[Hg]^^UCUM");
        assert_eq!(obx[1][14], "20261223104100+0000");
        assert_eq!(obx[4][14], "20261223104300+0000");

        r.mode = Mode::Production;
        assert_eq!(segs(&wire(&r), "MSH")[0][11], "P");
    }

    #[test]
    fn patient_id_says_only_what_is_known() {
        let mut r = release();
        let pid3 = |r: &Release| segs(&wire(r), "PID")[0][3].clone();
        r.subject.authority_oid.clear();
        assert_eq!(pid3(&r), "12345^^^HOSP^MR");
        r.subject.id_type.clear();
        assert_eq!(pid3(&r), "12345^^^HOSP");
        r.subject.authority.clear();
        r.subject.authority_oid = "1.2.3".into();
        assert_eq!(pid3(&r), "12345^^^&1.2.3&ISO");
    }

    /// The OID is text from another sender (Task 1 review, 2026-12-23).
    #[test]
    fn only_a_real_oid_is_called_iso() {
        let mut r = release();
        for (oid, want) in [
            ("1.2.3", "12345^^^HOSP&1.2.3&ISO^MR"),
            ("\"\"", "12345^^^HOSP^MR"),
            ("HOSP", "12345^^^HOSP^MR"),
            ("1..2", "12345^^^HOSP^MR"),
            (".1.2", "12345^^^HOSP^MR"),
            ("1.2.", "12345^^^HOSP^MR"),
            ("1.2\r", "12345^^^HOSP^MR"),
            ("", "12345^^^HOSP^MR"),
        ] {
            r.subject.authority_oid = oid.into();
            assert_eq!(segs(&wire(&r), "PID")[0][3], want, "{oid:?}");
        }
    }

    #[test]
    fn no_value_starts_a_segment() {
        for c in ['\r', '\n', '\u{85}', '\u{7f}'] {
            let bad = format!("x{c}OBX|9");
            let mut r = release();
            r.subject.id = bad.clone();
            r.subject.authority = bad.clone();
            r.label = bad.clone();
            r.readings[0].parts[0].ucum = bad;
            let msg = wire(&r);
            assert_eq!(msg.matches('\r').count(), 9);
            assert!(!msg.chars().any(|c| c.is_control() && c != '\r'));
            let safe = "x OBX\\F\\9";
            let want = format!("{safe}^^^{safe}&1.2.3&ISO^MR");
            assert_eq!(segs(&msg, "PID")[0][3], want);
            let obx = segs(&msg, "OBX");
            assert_eq!(obx.len(), 5);
            assert_eq!(obx[0][6], format!("{safe}^^UCUM"));
            assert!(obx.iter().all(|o| o[18] == safe));
        }
    }

    /// `""` is HL7's order to delete what the receiver has on file.
    #[test]
    fn a_senders_delete_mark_is_not_passed_on() {
        let mut r = release();
        r.subject.given = "\"\"".into();
        r.subject.sex = "\"\"".into();
        r.subject.visit = Some("\"\"".into());
        let msg = wire(&r);
        assert!(!msg.contains('"'));
        assert_eq!(segs(&msg, "PID")[0][5], "SMITH^");
        assert!(segs(&msg, "PV1").is_empty());
    }

    #[test]
    fn pressure_parts_share_obx4() {
        let mut r = release();
        // Two readings of one kind must stay apart too.
        r.readings.push(r.readings[1].clone());
        let ids: Vec<_> = segs(&wire(&r), "OBX")
            .iter()
            .map(|o| o[4].clone())
            .collect();
        assert_eq!(ids, ["1", "2", "2", "2", "3", "4", "4", "4"]);
    }

    #[test]
    fn a_time_of_receipt_is_marked() {
        const NOTE: &str =
            "Time of receipt by the monitoring device; the measuring device sent no time.";
        let mut r = release();
        assert!(segs(&wire(&r), "NTE").is_empty());
        // An NTE belongs to the OBX before it, so every part of the pressure
        // has one; each OBX counts its own notes from 1.
        r.readings[1].stamped = false;
        let msg = wire(&r);
        let order: Vec<_> = msg.split_terminator('\r').map(|s| &s[..3]).collect();
        assert_eq!(
            order[4..],
            ["OBX", "OBX", "NTE", "OBX", "NTE", "OBX", "NTE", "OBX"]
        );
        assert_eq!(segs(&msg, "NTE"), [["NTE", "1", "", NOTE]; 3]);
        assert_eq!(parsed(&msg).reports[0].obx.len(), 5);
        r.readings[2].stamped = false;
        let msg = wire(&r);
        assert!(msg.ends_with(&format!("|BP-Cart-2\rNTE|1||{NOTE}\r")));
        assert_eq!(segs(&msg, "NTE").len(), 4);
    }

    /// The bytes of a release a clinician confirmed, written by the code of
    /// 2026-12-23, before anything else than a clinician could release: a
    /// send without one must not have changed them (2026-12-24).
    #[test]
    fn a_confirmed_message_is_what_it_was() {
        let mut r = release();
        r.readings[1].stamped = false;
        let msg = wire(&r);
        assert!(!msg.contains('\n'));
        // One segment per line: the repository keeps no CR.
        let was = include_str!("../../tests/fixtures/med_send/confirmed.hl7");
        assert_eq!(msg.replace('\r', "\n"), was);
    }

    const AUTO: &str = "Sent automatically by a monitoring device; not checked by a person.";

    /// `R`: "not verified" in HL7 table 0085 and 0123 (2026-12-24).
    #[test]
    fn unattended_is_never_final() {
        let mut r = release();
        r.checked = Checked::Nobody;
        let msg = wire(&r);
        let order: Vec<_> = msg.split_terminator('\r').map(|s| &s[..3]).collect();
        assert_eq!(order[..4], ["MSH", "PID", "PV1", "OBR"]);
        assert_eq!(order[4..], ["OBX", "NTE"].repeat(5));
        assert_eq!(segs(&msg, "NTE"), vec![["NTE", "1", "", AUTO]; 5]);
        let got = parsed(&msg);
        assert_eq!(got.reports[0].status.show(), "R");
        assert_eq!(got.reports[0].obx.len(), 5);
        assert!(got.reports[0].obx.iter().all(|o| o.status.show() == "R"));
        // Nothing else differs from the confirmed message.
        let mut seen = msg.replace(&format!("NTE|1||{AUTO}\r"), "");
        seen = seen
            .replace("|||||R|||", "|||||F|||")
            .replace("|R\rOBX|1|", "|F\rOBX|1|");
        assert_eq!(seen, wire(&release()));
        // In production too.
        r.mode = Mode::Production;
        assert!(segs(&wire(&r), "OBX").iter().all(|o| o[11] == "R"));
    }

    #[test]
    fn an_unstamped_unattended_reading_says_both() {
        let mut r = release();
        r.checked = Checked::Nobody;
        r.readings[1].stamped = false;
        let msg = wire(&r);
        let all: Vec<_> = msg
            .split_terminator('\r')
            .filter(|s| s.starts_with("OBX") || s.starts_with("NTE"))
            .map(|s| if s.starts_with("OBX") { "OBX" } else { s })
            .collect();
        let (time, auto) = (format!("NTE|1||{RECEIPT_NOTE}"), format!("NTE|1||{AUTO}"));
        let auto2 = format!("NTE|2||{AUTO}");
        let half = ["OBX", time.as_str(), auto2.as_str()];
        let mut want = vec!["OBX", &auto];
        want.extend(half.repeat(3));
        want.extend(["OBX", &auto]);
        assert_eq!(all, want);
        assert_eq!(parsed(&msg).reports[0].obx.len(), 5);
    }

    #[test]
    fn an_incomplete_release_is_refused() {
        let refused = |change: &dyn Fn(&mut Release)| {
            let mut r = release();
            change(&mut r);
            oru_r01(&r, "EHR", "H1", ID, NOW).unwrap_err()
        };
        for empty in ["", " ", "\r", "\"\""] {
            assert_eq!(
                refused(&|r| r.subject.id = empty.into()),
                "no patient id",
                "{empty:?}"
            );
            assert_eq!(
                refused(&|r| r.readings[1].parts[2].value = empty.into()),
                "a reading has no value"
            );
            assert_eq!(
                refused(&|r| r.readings[2].parts[0].loinc = empty.into()),
                "a reading has no code"
            );
        }
        assert_eq!(refused(&|r| r.readings.clear()), "no readings");
        assert_eq!(
            refused(&|r| r.readings[0].parts.clear()),
            "a reading has no value"
        );
    }

    #[test]
    fn no_visit_no_pv1() {
        let mut r = release();
        for none in [None, Some(String::new())] {
            r.subject.visit = none;
            let msg = wire(&r);
            assert!(segs(&msg, "PV1").is_empty());
            assert_eq!(parsed(&msg).reports[0].obx.len(), 5);
        }
    }

    #[test]
    fn text_is_safe_and_whole() {
        let mut r = release();
        r.subject.family = "Müller^Ö|\r".into();
        r.subject.given = "A&B~C\\D\u{9b}\nOBX|9".into();
        r.subject.visit = Some("V|1\r".into());
        r.label = "cart|2\r".into();
        let msg = wire(&r);
        assert_eq!(
            segs(&msg, "PID")[0][5],
            "Müller\\S\\Ö\\F\\ ^A\\T\\B\\R\\C\\E\\D  OBX\\F\\9"
        );
        assert!(!msg.chars().any(|c| c.is_control() && c != '\r'));
        assert_eq!(msg.matches('\r').count(), 9);
        let got = parsed(&msg);
        let p = got.patient.unwrap();
        assert_eq!(p.family.show(), "Müller^Ö| ");
        assert_eq!(p.given.show(), "A&B~C\\D  OBX|9");
        assert_eq!(got.reports[0].obx[4].value.show(), "36.50");
        assert_eq!(segs(&msg, "OBX")[4][5], "36.50");
        // The names of the receiver come from the Admin, by the same rule.
        let m = String::from_utf8(oru_r01(&r, "a|b", "c\r", ID, NOW).unwrap()).unwrap();
        assert_eq!(segs(&m, "MSH")[0][5..7], ["a\\F\\b", "c "]);
    }

    #[test]
    fn only_plain_decimals_are_called_numbers() {
        for (v, want) in [
            ("97", "NM"),
            ("-0.50", "NM"),
            ("+3", "NM"),
            ("5e12", "ST"),
            ("1.2.3", "ST"),
            ("-", "ST"),
            (".", "ST"),
        ] {
            let mut r = release();
            r.readings[0].parts[0].value = v.into();
            let o = &segs(&wire(&r), "OBX")[0];
            assert_eq!((o[2].as_str(), o[5].as_str()), (want, v));
        }
    }

    fn ack(msa: &str) -> String {
        format!("MSH|^~\\&|EHR|H1|NEXUSAI|DEVICE|20261223||ACK^R01^ACK|X1|T|2.5.1\r{msa}")
    }

    #[test]
    fn ack_table() {
        let read = |m: &str| read_ack(m.as_bytes(), ID);
        let msa = |s: &str| read(&ack(s));

        assert_eq!(msa(&format!("MSA|AA|{ID}\r")), Outcome::Accepted);
        assert_eq!(
            msa(&format!("SFT|x\r\nMSA|AA|{ID}|ok\r\nZZZ|1\r\n")),
            Outcome::Accepted
        );
        for code in ["AE", "AR"] {
            // The hospital's text may name the patient: only the code is kept.
            assert_eq!(
                msa(&format!("MSA|{code}|{ID}|SMITH unknown\rERR|SMITH\r")),
                Outcome::Refused(code.into())
            );
        }
        for bad in [
            format!("MSA|CA|{ID}\r"),
            format!("MSA|CE|{ID}\r"),
            format!("MSA|CR|{ID}\r"),
            format!("MSA|aa|{ID}\r"),
            format!("MSA||{ID}\r"),
            "MSA|AA|NX0123456789abcdee\r".into(),
            format!("MSA|AA|{ID}0\r"),
            format!("MSA|AA|{}\r", ID.to_lowercase()),
            "MSA|AE|other\r".into(),
            "MSA|AA|\r".into(),
            "MSA|AA\r".into(),
            "MSA\r".into(),
            String::new(),
            format!("ZSA|AA|{ID}\r"),
            format!("MSA|AA|{ID}\rMSA|AA|{ID}\r"),
            format!("MSA|AA|{ID}\rMSA|AE|{ID}\r"),
            format!("MSA|AE|{ID}\r{}", ack(&format!("MSA|AA|{ID}\r"))),
        ] {
            assert_eq!(msa(&bad), Outcome::Unknown, "{bad:?}");
        }
        assert_eq!(read(""), Outcome::Unknown);
        assert_eq!(read(&format!("MSA|AA|{ID}\r")), Outcome::Unknown);
        assert_eq!(read_ack(&[0xFF, 0, b'\r'], ID), Outcome::Unknown);
        // An empty reference of ours matches nothing.
        assert_eq!(read_ack(ack("MSA|AA|\r").as_bytes(), ""), Outcome::Unknown);

        // The last segment may lack its CR; an ID that is not whole is not ours.
        let whole = ack(&format!("MSA|AA|{ID}"));
        for n in 0..whole.len() {
            assert_eq!(read(&whole[..n]), Outcome::Unknown, "cut at {n}");
        }
        for end in ["", "\r", "\r\n", "|", "|text", "|text\r"] {
            assert_eq!(read(&format!("{whole}{end}")), Outcome::Accepted, "{end:?}");
        }
        assert_eq!(msa(&format!("MSA|AR|{ID}")), Outcome::Refused("AR".into()));

        // MSH-9 does not matter, our own ID in MSA-2 does.
        for kind in ["ACK", "ORU^R01^ORU_R01", "", "x"] {
            let m = whole.replace("ACK^R01^ACK", kind);
            assert_eq!(read(&m), Outcome::Accepted, "{kind:?}");
        }

        // Delimiters are the sender's.
        let other = format!("MSH#*!@$#EHR#H1#NEXUSAI#DEVICE#1##ACK#1#T#2.5.1\rMSA#AA#{ID}#a|b\r");
        assert_eq!(read(&other), Outcome::Accepted);
        assert_eq!(read(&other.replace("MSA#AA#", "MSA|AA|")), Outcome::Unknown);
    }
}
