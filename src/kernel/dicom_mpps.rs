//! DICOM Modality Performed Procedure Step (2026-12-23): what a modality
//! reports about an exam it runs - started, completed, discontinued - read
//! out of an N-CREATE or N-SET data set and tied to a kept HL7 order.  Pure
//! leaf over `hl7_store` / `dicom_mwl`: no clock, no I/O, no lock.  The
//! glue (`dicom_scp`) owns the association and the audit row; tests are
//! inline (mounted by `tests/kernel_unit_tests.rs`).
//!
//! Decisions worth knowing before changing this file:
//!
//! - A REPORT NEVER CHANGES THE ORDER (owner decision 2026-12-23).  The
//!   state stands next to the order in the order views and is not passed on.
//!   A completed exam takes its order off the worklist only when the
//!   operator switched `hide-done-exams` on (owner decision the same day;
//!   off by default, because any client with a trusted certificate can
//!   report, and a wrong report would then hide an open order).
//!   `Store::exam_done` holds the rule; every doubt keeps the order listed.
//! - An exam is tied to an order only when exactly ONE kept order fits:
//!   same patient identifier, same Study Instance UID (or, with none given,
//!   same accession number) and nothing else the modality named says
//!   otherwise.  No fit or several is "no order", never a guess - a state
//!   beside the wrong patient's order is the failure that matters here.  It
//!   is still taken and shown on its own line: an unscheduled exam is
//!   legitimate.
//! - The fit is made once, at N-CREATE, against the values the worklist
//!   hands out (`dicom_mwl::entries`), including the ones it derives.
//! - Kept of the data set: the state, the patient identifier and which
//!   order.  The performed series, the image lists, dose and reasons are
//!   read past, not checked and not kept.
//! - Implicit VR Little Endian (the only syntax the SCP negotiates here).
//!   Every byte is untrusted: checked slicing, no recursion.
//! - `Refusal` and every error text carry no byte of the data set.
//!
//! Written from the DICOM standard's text (PS3.4 Annex F, PS3.7 section 10)
//! as remembered, tested with pynetdicom; NOT run against a modality.

extern crate alloc;
use alloc::string::String;
use alloc::vec::Vec;

use super::dicom_mwl;
use super::hl7_store::{ExamError, ExamState, OrderKey, Store};

/// Longest data set.  The N-SET that completes an exam lists every image it
/// made (about 120 bytes each), so a query's 16 KiB would refuse a CT.
pub const MAX_DATA_SET: usize = 2 * 1024 * 1024;
/// Longest value read: every one of them has at most 64 characters.
const MAX_TEXT: usize = 256;
/// Orders one exam may name.
pub const MAX_REFS: usize = 16;

const TAG_ITEM: u32 = 0xFFFE_E000;
const TAG_ITEM_END: u32 = 0xFFFE_E00D;
const TAG_SEQ_END: u32 = 0xFFFE_E0DD;
const UNDEFINED: u32 = 0xFFFF_FFFF;

const TAG_ACCESSION: u32 = 0x0008_0050;
const TAG_PATIENT_ID: u32 = 0x0010_0020;
const TAG_STUDY_UID: u32 = 0x0020_000D;
const TAG_STEP_ID: u32 = 0x0040_0009;
const TAG_STATUS: u32 = 0x0040_0252;
const TAG_SCHEDULED_SEQ: u32 = 0x0040_0270;
const TAG_PROCEDURE_ID: u32 = 0x0040_1001;

/// Why a report is refused.  Content-free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not a well-formed Implicit VR data set.
    Malformed,
    /// Over [`MAX_DATA_SET`] or [`MAX_REFS`], or no memory.
    TooLarge,
    /// A state that is not one of the three, or not the one allowed here.
    BadState,
    /// N-CREATE without a state or without the scheduled step sequence.
    Missing,
    Exam(ExamError),
}

impl Refusal {
    /// DIMSE status (PS3.7 Annex C).
    #[must_use]
    pub fn status(self) -> u16 {
        match self {
            Self::Malformed | Self::Exam(ExamError::Ended) => 0x0110,
            Self::TooLarge | Self::Exam(ExamError::NoMemory) => 0x0213,
            Self::BadState => 0x0106,
            Self::Missing => 0x0120,
            Self::Exam(ExamError::Exists) => 0x0111,
            Self::Exam(ExamError::Unknown) => 0x0112,
        }
    }

    /// Error ID (0000,0903): PS3.4 F.7.2.2 names one for an ended step.
    #[must_use]
    pub fn error_id(self) -> Option<u16> {
        (self == Self::Exam(ExamError::Ended)).then_some(0xA710)
    }

    /// Static label for the log and the Error Comment.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::Malformed => "data-set-malformed",
            Self::TooLarge => "data-set-too-large",
            Self::BadState => "step-status-invalid",
            Self::Missing => "required-attribute-missing",
            Self::Exam(ExamError::Exists) => "step-already-exists",
            Self::Exam(ExamError::Unknown) => "step-not-known",
            Self::Exam(ExamError::Ended) => "step-may-no-longer-be-updated",
            Self::Exam(ExamError::NoMemory) => "out-of-resources",
        }
    }
}

/// One item of the Scheduled Step Attributes Sequence: the order the exam
/// is for, as the modality had it from the worklist.  Empty = not given.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Ref {
    pub study_uid: String,
    pub accession: String,
    pub step_id: String,
    pub procedure_id: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub state: Option<ExamState>,
    pub patient_id: String,
    /// `None` = the sequence is absent.
    pub refs: Option<Vec<Ref>>,
}

struct Rd<'a>(&'a [u8]);

impl<'a> Rd<'a> {
    fn head(&mut self) -> Result<(u32, u32), Refusal> {
        let (h, rest) = self.0.split_first_chunk::<8>().ok_or(Refusal::Malformed)?;
        self.0 = rest;
        let tag = (u32::from(u16::from_le_bytes([h[0], h[1]])) << 16)
            | u32::from(u16::from_le_bytes([h[2], h[3]]));
        Ok((tag, u32::from_le_bytes([h[4], h[5], h[6], h[7]])))
    }

    fn take(&mut self, n: u32) -> Result<&'a [u8], Refusal> {
        let n = usize::try_from(n).map_err(|_| Refusal::Malformed)?;
        let (h, t) = self.0.split_at_checked(n).ok_or(Refusal::Malformed)?;
        self.0 = t;
        Ok(h)
    }

    /// The value of an element or item, also one of undefined length (then
    /// without its closing delimiter).  In Implicit VR only sequences and
    /// items have none, so counting opened and closed ones is enough.
    fn body(&mut self, len: u32) -> Result<&'a [u8], Refusal> {
        if len != UNDEFINED {
            return self.take(len);
        }
        let start = self.0;
        let mut open = 1usize;
        loop {
            let used = start.len() - self.0.len();
            let (tag, len) = self.head()?;
            if tag == TAG_ITEM_END || tag == TAG_SEQ_END {
                open -= 1;
                if open == 0 {
                    return start.get(..used).ok_or(Refusal::Malformed);
                }
            } else if len == UNDEFINED {
                open += 1;
            } else {
                self.take(len)?;
            }
        }
    }
}

/// Without padding.  Bytes that are not UTF-8 become U+FFFD: a value that
/// agrees with nothing kept, not one that was not given.
fn text(v: &[u8]) -> Result<String, Refusal> {
    if v.len() > MAX_TEXT {
        return Err(Refusal::Malformed);
    }
    let s = String::from_utf8_lossy(v);
    Ok(String::from(s.trim_matches(|c| c == ' ' || c == '\0')))
}

fn read_ref(item: &[u8]) -> Result<Ref, Refusal> {
    let mut out = Ref::default();
    let mut rd = Rd(item);
    while !rd.0.is_empty() {
        let (tag, len) = rd.head()?;
        let v = rd.body(len)?;
        let slot = match tag {
            TAG_STUDY_UID => &mut out.study_uid,
            TAG_ACCESSION => &mut out.accession,
            TAG_STEP_ID => &mut out.step_id,
            TAG_PROCEDURE_ID => &mut out.procedure_id,
            _ => continue,
        };
        *slot = text(v)?;
    }
    Ok(out)
}

/// Read an N-CREATE or N-SET data set.
pub fn parse(data: &[u8]) -> Result<Report, Refusal> {
    if data.len() > MAX_DATA_SET {
        return Err(Refusal::TooLarge);
    }
    let mut out = Report::default();
    let mut rd = Rd(data);
    while !rd.0.is_empty() {
        let (tag, len) = rd.head()?;
        let v = rd.body(len)?;
        match tag {
            TAG_PATIENT_ID => out.patient_id = text(v)?,
            TAG_STATUS => {
                out.state = Some(ExamState::from_dicom(&text(v)?).ok_or(Refusal::BadState)?);
            }
            TAG_SCHEDULED_SEQ => {
                let mut refs = Vec::new();
                let mut items = Rd(v);
                while !items.0.is_empty() {
                    let (tag, len) = items.head()?;
                    if tag != TAG_ITEM {
                        return Err(Refusal::Malformed);
                    }
                    if refs.len() >= MAX_REFS {
                        return Err(Refusal::TooLarge);
                    }
                    refs.push(read_ref(items.body(len)?)?);
                }
                out.refs = Some(refs);
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The kept orders the exam is for: per named order the only one that fits.
#[must_use]
pub fn orders_of(report: &Report, store: &Store) -> Vec<OrderKey> {
    let mut out: Vec<OrderKey> = Vec::new();
    if report.patient_id.is_empty() {
        return out;
    }
    let entries = dicom_mwl::entries(store);
    let agrees = |said: &str, kept: &str| said.is_empty() || kept.is_empty() || said == kept;
    for r in report.refs.iter().flatten() {
        let mut fits = entries.iter().filter(|e| {
            let i = &e.item;
            let same = if r.study_uid.is_empty() {
                !r.accession.is_empty() && r.accession == i.accession
            } else {
                r.study_uid == i.study_uid
            };
            same && report.patient_id == i.patient_id
                && agrees(&r.accession, &i.accession)
                && agrees(&r.step_id, &i.step_id)
                && agrees(&r.procedure_id, &i.procedure_id)
        });
        if let (Some(e), None) = (fits.next(), fits.next()) {
            if !out.contains(&e.key) {
                out.push(e.key.clone());
            }
        }
    }
    out
}

/// N-CREATE: an exam has started.  `owner` = the client certificate; only
/// the same one may update the exam later.
pub fn create(
    store: &mut Store,
    instance: &str,
    owner: &[u8; 32],
    data: &[u8],
    now_ms: u64,
) -> Result<(), Refusal> {
    let report = parse(data)?;
    // A scheduled step item is required even for an unscheduled exam (it
    // then carries the study alone).
    if report.refs.as_ref().is_none_or(Vec::is_empty) {
        return Err(Refusal::Missing);
    }
    match report.state {
        None => return Err(Refusal::Missing),
        // An exam starts in progress; it is ended by N-SET only.
        Some(ExamState::InProgress) => {}
        Some(_) => return Err(Refusal::BadState),
    }
    let orders = orders_of(&report, store);
    store
        .exam_start(instance, owner, &report.patient_id, orders, now_ms)
        .map_err(Refusal::Exam)
}

/// N-SET: the exam goes on, is completed or is discontinued.  A data set
/// without a state (image lists sent while it runs) changes nothing kept.
pub fn set(
    store: &mut Store,
    instance: &str,
    owner: &[u8; 32],
    data: &[u8],
    now_ms: u64,
) -> Result<(), Refusal> {
    let report = parse(data)?;
    store
        .exam_update(instance, owner, report.state, now_ms)
        .map_err(Refusal::Exam)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hl7_msg;
    use crate::hl7_store::EXAMS_MAX;

    const ME: [u8; 32] = [1; 32];
    const OTHER: [u8; 32] = [2; 32];

    fn feed(s: &mut Store, control: &str, body: &str) {
        let m = format!("MSH|^~\\&|RIS|HOSP|N|R|20261223||OMI^O23|{control}|P|2.5.1\r{body}");
        let typed = hl7_msg::parse(m.as_bytes()).expect("parse").expect("type");
        s.apply(typed, 1000);
    }

    /// Two orders of M1 in one study, one of M2.
    fn sample() -> Store {
        let mut s = Store::new();
        for (c, pid, n, study, step) in [
            ("1", "M1", "PL1", "1.2.3", "S1"),
            ("2", "M1", "PL2", "1.2.3", "S2"),
            ("3", "M2", "PL3", "1.2.4", "S3"),
        ] {
            feed(
                &mut s,
                c,
                &format!(
                    "PID|1||{pid}^^^H^MR\rORC|NW|{n}\rOBR|1|{n}||X^Y^L\rIPC|A{n}|R{n}|{study}|{step}|CR\r"
                ),
            );
        }
        s
    }

    fn el(tag: u32, v: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        o.extend_from_slice(&((tag >> 16) as u16).to_le_bytes());
        o.extend_from_slice(&(tag as u16).to_le_bytes());
        o.extend_from_slice(&(v.len() as u32).to_le_bytes());
        o.extend_from_slice(v);
        o
    }

    /// Undefined length, closed by `end`.
    fn open(tag: u32, v: &[u8], end: u32) -> Vec<u8> {
        let mut o = el(tag, &[]);
        o[4..8].copy_from_slice(&UNDEFINED.to_le_bytes());
        o.extend_from_slice(v);
        o.extend(el(end, &[]));
        o
    }

    fn item(study: &str, accession: &str, step: &str) -> Vec<u8> {
        let mut v = el(TAG_ACCESSION, accession.as_bytes());
        v.extend(el(TAG_STUDY_UID, study.as_bytes()));
        v.extend(el(TAG_STEP_ID, step.as_bytes()));
        el(TAG_ITEM, &v)
    }

    fn started(pid: &str, items: &[Vec<u8>]) -> Vec<u8> {
        let mut d = el(TAG_PATIENT_ID, pid.as_bytes());
        d.extend(el(TAG_STATUS, b"IN PROGRESS "));
        d.extend(el(TAG_SCHEDULED_SEQ, &items.concat()));
        d
    }

    /// `exam=` of the row with this placer number.
    fn shown(s: &Store, placer: &str) -> String {
        let row = s
            .orders()
            .find(|r| r.order.placer.show() == placer)
            .expect("row");
        let line = s.order_line(row, 61_000);
        String::from(line.split(" exam=").nth(1).expect("exam="))
    }

    #[test]
    fn an_exam_is_shown_next_to_its_order_and_only_there() {
        let mut s = sample();
        let before = dicom_mwl::items(&s, false);
        create(
            &mut s,
            "9.1",
            &ME,
            &started("M1", &[item("1.2.3", "APL2", "S2")]),
            1000,
        )
        .unwrap();
        assert_eq!(shown(&s, "PL2"), "in-progress exam_age=60s");
        assert_eq!(shown(&s, "PL1"), "-");
        assert_eq!(shown(&s, "PL3"), "-");
        set(&mut s, "9.1", &ME, &el(TAG_STATUS, b"COMPLETED "), 31_000).unwrap();
        assert_eq!(shown(&s, "PL2"), "completed exam_age=30s");
        assert_eq!(
            dicom_mwl::items(&s, false),
            before,
            "the worklist is untouched"
        );
        assert_eq!(s.loose_exams().count(), 0);
    }

    #[test]
    fn the_switch_hides_a_completed_exam_and_nothing_doubtful() {
        let one = |uid: &str| {
            (
                uid.to_string(),
                started("M1", &[item("1.2.3", "APL2", "S2")]),
            )
        };
        let listed = |s: &Store| {
            let all = dicom_mwl::items(s, false).len();
            assert_eq!(all, dicom_mwl::items(&sample(), false).len());
            all - dicom_mwl::items(s, true).len()
        };
        let mut s = sample();
        let (uid, begin) = one("9.1");
        create(&mut s, &uid, &ME, &begin, 1000).unwrap();
        assert_eq!(listed(&s), 0, "still running");
        set(&mut s, &uid, &ME, &el(TAG_STATUS, b"COMPLETED "), 2000).unwrap();
        assert_eq!(listed(&s), 1);
        assert_eq!(
            shown(&s, "PL2"),
            "completed exam_age=59s",
            "the order is kept"
        );
        // A second exam for the order runs: it is back, until that one ends.
        create(&mut s, "9.2", &ME, &begin, 3000).unwrap();
        assert_eq!(listed(&s), 0, "another exam runs");
        set(&mut s, "9.2", &ME, &el(TAG_STATUS, b"DISCONTINUED"), 4000).unwrap();
        assert_eq!(listed(&s), 0, "the last one was discontinued");

        // Another client says otherwise.
        let mut s = sample();
        create(&mut s, "9.1", &ME, &begin, 1000).unwrap();
        create(&mut s, "9.3", &[9; 32], &begin, 1000).unwrap();
        set(
            &mut s,
            "9.3",
            &[9; 32],
            &el(TAG_STATUS, b"COMPLETED "),
            2000,
        )
        .unwrap();
        assert_eq!(listed(&s), 0, "conflicting");

        // The ordering system sent the order again after the report.
        let mut s = sample();
        create(&mut s, "9.1", &ME, &begin, 0).unwrap();
        set(&mut s, "9.1", &ME, &el(TAG_STATUS, b"COMPLETED "), 0).unwrap();
        assert_eq!(listed(&s), 0, "the order is newer than the report");
    }

    #[test]
    fn no_order_is_guessed() {
        let s = sample();
        let tied = |pid: &str, study: &str, acc: &str, step: &str| {
            let r = parse(&started(pid, &[item(study, acc, step)])).unwrap();
            orders_of(&r, &s).len()
        };
        assert_eq!(tied("M2", "1.2.4", "", ""), 1);
        assert_eq!(tied("M2", "", "APL3", ""), 1, "accession alone");
        assert_eq!(tied("M1", "1.2.3", "", ""), 0, "two orders in the study");
        assert_eq!(tied("M1", "1.2.4", "APL3", "S3"), 0, "another patient");
        assert_eq!(tied("", "1.2.4", "APL3", "S3"), 0, "no patient named");
        assert_eq!(tied("M2", "1.2.4", "APL1", ""), 0, "accession disagrees");
        assert_eq!(tied("M2", "1.2.4", "", "S1"), 0, "step disagrees");
        assert_eq!(tied("M2", "", "", "S3"), 0, "a step id alone");
        // One exam for both orders of the study.
        let both = started("M1", &[item("1.2.3", "", "S1"), item("1.2.3", "", "S2")]);
        assert_eq!(orders_of(&parse(&both).unwrap(), &s).len(), 2);
    }

    #[test]
    fn two_hospitals_with_the_same_numbers_stay_apart() {
        let mut s = Store::new();
        for (c, auth, study) in [("1", "HOSPA", "1.2.1"), ("2", "HOSPB", "1.2.2")] {
            feed(
                &mut s,
                c,
                &format!("PID|1||123^^^{auth}^MR\rORC|NW|1\rOBR|1|1||X^Y^L\rIPC|A{c}|R{c}|{study}|S|CR\r"),
            );
        }
        assert_eq!(dicom_mwl::items(&s, false).len(), 2);
        create(
            &mut s,
            "9.1",
            &ME,
            &started("123", &[item("1.2.2", "", "")]),
            1,
        )
        .unwrap();
        let line = |n: usize| s.order_line(s.orders().nth(n).unwrap(), 1);
        assert!(line(0).ends_with(" exam=-"), "{}", line(0));
        assert!(line(1).contains(" exam=in-progress"));
        // Bytes that are not text are a value nothing agrees with.
        let mut odd = item("1.2.2", "??", "");
        let at = odd.iter().position(|b| *b == b'?').unwrap();
        odd[at] = 0xFF;
        let r = parse(&started("123", &[odd])).unwrap();
        assert!(orders_of(&r, &s).is_empty());
        assert_eq!(
            parse(&el(TAG_PATIENT_ID, &[b'1'; 257])),
            Err(Refusal::Malformed)
        );
    }

    #[test]
    fn a_dropped_exam_does_not_bring_an_older_one_back() {
        let mut s = sample();
        let begin = started("M2", &[item("1.2.4", "", "")]);
        create(&mut s, "8.1", &ME, &begin, 1).unwrap();
        create(&mut s, "8.2", &ME, &begin, 1).unwrap();
        set(&mut s, "8.2", &ME, &el(TAG_STATUS, b"COMPLETED "), 1).unwrap();
        let other = started("M7", &[item("5.5", "", "")]);
        for n in 0..EXAMS_MAX - 1 {
            create(&mut s, &format!("9.{n}"), &ME, &other, 1).unwrap();
        }
        assert_eq!(shown(&s, "PL3"), "-", "not in-progress");
        assert!(
            set(&mut s, "8.1", &ME, &[], 1).is_ok(),
            "8.1 can still report"
        );
    }

    #[test]
    fn an_exam_without_an_order_is_kept_and_shown_alone() {
        let mut s = sample();
        create(
            &mut s,
            "9.1",
            &ME,
            &started("M7", &[item("5.5", "", "")]),
            1000,
        )
        .unwrap();
        let lines: Vec<String> = s.loose_exams().map(|e| e.line(2000)).collect();
        assert_eq!(lines, ["exam=in-progress exam_age=1s id=M7 order=none"]);
    }

    #[test]
    fn a_step_follows_the_rules_of_the_service() {
        let mut s = sample();
        let begin = started("M2", &[item("1.2.4", "", "")]);
        let code = |r: Result<(), Refusal>| r.unwrap_err().status();
        assert_eq!(
            code(set(&mut s, "9.1", &ME, &el(TAG_STATUS, b"COMPLETED"), 1)),
            0x0112
        );
        create(&mut s, "9.1", &ME, &begin, 1).unwrap();
        assert_eq!(code(create(&mut s, "9.1", &ME, &begin, 1)), 0x0111);
        // Another client can neither end it nor learn that it is there.
        assert_eq!(
            code(set(&mut s, "9.1", &OTHER, &el(TAG_STATUS, b"COMPLETED"), 1)),
            0x0112
        );
        assert_eq!(
            code(set(&mut s, "9.1", &ME, &el(TAG_STATUS, b"DONE"), 1)),
            0x0106
        );
        set(&mut s, "9.1", &ME, &el(0x0040_0254, b"progress"), 1).unwrap();
        set(&mut s, "9.1", &ME, &el(TAG_STATUS, b"DISCONTINUED"), 1).unwrap();
        let e = set(&mut s, "9.1", &ME, &el(TAG_STATUS, b"COMPLETED "), 1).unwrap_err();
        assert_eq!((e.status(), e.error_id()), (0x0110, Some(0xA710)));
        assert!(shown(&s, "PL3").starts_with("discontinued"));
        // A second attempt at the same order is what counts then.
        create(&mut s, "9.2", &ME, &begin, 1).unwrap();
        assert!(shown(&s, "PL3").starts_with("in-progress"));
        assert!(shown(&s, "PL3").ends_with(" exams=2"));
        s.clear();
        assert_eq!(
            code(set(&mut s, "9.2", &ME, &el(TAG_STATUS, b"COMPLETED "), 1)),
            0x0112
        );
    }

    #[test]
    fn a_start_needs_its_attributes() {
        let mut s = sample();
        let one = [item("1.2.4", "", "")];
        let mut ended = el(TAG_STATUS, b"COMPLETED ");
        ended.extend(el(TAG_SCHEDULED_SEQ, &one.concat()));
        for (d, want) in [
            (Vec::new(), Refusal::Missing),
            (el(TAG_STATUS, b"IN PROGRESS "), Refusal::Missing),
            (el(TAG_SCHEDULED_SEQ, &one.concat()), Refusal::Missing),
            (started("M2", &[]), Refusal::Missing),
            (ended, Refusal::BadState),
            (
                started("M2", &vec![one[0].clone(); MAX_REFS + 1]),
                Refusal::TooLarge,
            ),
        ] {
            assert_eq!(create(&mut s, "9.1", &ME, &d, 1), Err(want));
        }
    }

    #[test]
    fn undefined_lengths_read_the_same_and_a_cut_is_refused() {
        let series = open(
            0x0040_0340,
            &open(
                TAG_ITEM,
                &open(
                    0x0008_1140,
                    &open(TAG_ITEM, &el(0x0008_1155, b"1.2"), TAG_ITEM_END),
                    TAG_SEQ_END,
                ),
                TAG_ITEM_END,
            ),
            TAG_SEQ_END,
        );
        let mut inner = el(TAG_STUDY_UID, b"1.2.4\0");
        // The same tags one level deeper are not the item's own.
        inner.extend(open(
            0x0040_0008,
            &open(TAG_ITEM, &el(TAG_STEP_ID, b"NO"), TAG_ITEM_END),
            TAG_SEQ_END,
        ));
        let mut d = el(TAG_PATIENT_ID, b"M2");
        d.extend(el(TAG_STATUS, b"IN PROGRESS "));
        d.extend(open(
            TAG_SCHEDULED_SEQ,
            &open(TAG_ITEM, &inner, TAG_ITEM_END),
            TAG_SEQ_END,
        ));
        d.extend(series);
        let r = parse(&d).unwrap();
        let refs = r.refs.as_ref().unwrap();
        assert_eq!(
            (
                refs.len(),
                refs[0].study_uid.as_str(),
                refs[0].step_id.as_str()
            ),
            (1, "1.2.4", "")
        );
        // A cut either ends between two top-level elements or is refused.
        let whole = [0, 10, 30];
        for n in 0..d.len() {
            if parse(&d[..n]).is_ok() {
                assert!(
                    whole.contains(&n)
                        || n == d.len() - 0
                        || d[n..].starts_with(&[0x40, 0, 0x40, 3]),
                    "{n}"
                );
            }
        }
        // Deep nesting costs no stack.
        let deep: Vec<u8> = el(0x0040_0340, &[])[..4]
            .iter()
            .chain(&[0xFF; 4])
            .copied()
            .collect::<Vec<u8>>()
            .repeat(200_000);
        assert_eq!(parse(&deep), Err(Refusal::Malformed));
    }

    #[test]
    fn two_clients_that_disagree_are_shown_as_such() {
        let mut s = sample();
        let begin = started("M2", &[item("1.2.4", "", "")]);
        create(&mut s, "9.1", &ME, &begin, 1).unwrap();
        create(&mut s, "9.2", &OTHER, &begin, 1).unwrap();
        assert!(shown(&s, "PL3").starts_with("in-progress"), "they agree");
        set(&mut s, "9.2", &OTHER, &el(TAG_STATUS, b"COMPLETED "), 1).unwrap();
        assert!(shown(&s, "PL3").starts_with("conflicting"));
        set(&mut s, "9.1", &ME, &el(TAG_STATUS, b"COMPLETED "), 1).unwrap();
        assert!(shown(&s, "PL3").starts_with("completed"));
    }

    #[test]
    fn dropping_an_exam_leaves_another_clients_report() {
        let mut s = sample();
        let begin = started("M2", &[item("1.2.4", "", "")]);
        create(&mut s, "1.1", &ME, &begin, 1).unwrap();
        create(&mut s, "2.0", &OTHER, &begin, 1).unwrap();
        let none = started("M7", &[item("5.5", "", "")]);
        for n in 1..EXAMS_MAX {
            create(&mut s, &format!("2.{n}"), &OTHER, &none, 1).unwrap();
        }
        let gone = set(&mut s, "2.0", &OTHER, &[], 1);
        assert_eq!(gone, Err(Refusal::Exam(ExamError::Unknown)));
        assert_eq!(shown(&s, "PL3"), "in-progress exam_age=60s");
        // The table is full: its oldest makes room for this one.
        create(&mut s, "2.900", &OTHER, &begin, 1).unwrap();
        set(&mut s, "2.900", &OTHER, &el(TAG_STATUS, b"COMPLETED "), 1).unwrap();
        assert!(shown(&s, "PL3").starts_with("conflicting"));
    }

    #[test]
    fn the_client_with_the_most_exams_makes_room() {
        const THIRD: [u8; 32] = [3; 32];
        let mut s = sample();
        let begin = started("M7", &[item("5.5", "", "")]);
        let known = |s: &mut Store, uid: &str, who| set(s, uid, who, &[], 1).is_ok();
        create(&mut s, "1.0", &OTHER, &begin, 1).unwrap();
        create(&mut s, "1.1", &OTHER, &begin, 1).unwrap();
        set(&mut s, "1.1", &OTHER, &el(TAG_STATUS, b"COMPLETED "), 1).unwrap();
        for n in 0..EXAMS_MAX - 2 {
            create(&mut s, &format!("9.{n}"), &ME, &begin, 1).unwrap();
        }
        set(&mut s, "9.5", &ME, &el(TAG_STATUS, b"COMPLETED "), 1).unwrap();
        // Full: an ended exam of the busiest client goes, then its oldest,
        // whoever asks.
        create(&mut s, "9.900", &ME, &begin, 1).unwrap();
        create(&mut s, "3.1", &THIRD, &begin, 1).unwrap();
        let left = ["9.5", "9.0", "9.1"].map(|u| known(&mut s, u, &ME));
        assert_eq!(left, [false, false, true]);
        assert!(known(&mut s, "1.0", &OTHER) && known(&mut s, "3.1", &THIRD));
        let ended = set(&mut s, "1.1", &OTHER, &[], 1);
        assert_eq!(ended, Err(Refusal::Exam(ExamError::Ended)), "still kept");
        assert_eq!(s.counters().exams_dropped, 2);
        assert_eq!(s.loose_exams().count(), EXAMS_MAX);
    }
}
