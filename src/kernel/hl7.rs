//! HL7 v2.5.1 ORU^R01 message builder for NexusAI OS webhook delivery.
//!
//! Implements send-only HL7 v2 over HTTP (`Content-Type: application/hl7-v2`).
//! No MLLP transport.  Message type: `ORU^R01` (Observation Result).
//! Segments written: MSH, PID, OBR, OBX (one per observation).

extern crate alloc;
use alloc::vec::Vec;

// ─── Public types ─────────────────────────────────────────────────────────────

/// A single OBX (Observation Result) segment.
pub struct Hl7Observation<'a> {
    /// OBX-1: Set ID, 1-based index.
    pub set_id: u32,
    /// OBX-2: Value type, e.g. `"NM"` (numeric) or `"ST"` (string).
    pub value_type: &'a str,
    /// OBX-3.1: Observation identifier (LOINC code), e.g. `"85354-9"`.
    pub loinc_code: &'a str,
    /// OBX-3.2: Observation identifier text, e.g. `"Systolic blood pressure"`.
    pub loinc_name: &'a str,
    /// OBX-5: Observed value (pre-formatted), e.g. `"120"`.
    pub value: &'a str,
    /// OBX-6: Units, e.g. `"mmHg"`.
    pub units: &'a str,
    /// OBX-11: Observation result status — `"F"` = final, `"P"` = preliminary.
    pub result_status: &'a str,
}

/// Parameters for a complete HL7 v2.5.1 ORU^R01 message.
pub struct Hl7Message<'a> {
    /// MSH-3: Sending application name, e.g. `"NEXUSAI_OS"`.
    pub sending_app: &'a str,
    /// MSH-4: Sending facility name.
    pub sending_facility: &'a str,
    /// MSH-5: Receiving application name, e.g. `"EHR"`.
    pub receiving_app: &'a str,
    /// MSH-6: Receiving facility name.
    pub recv_facility: &'a str,
    /// MSH-10: Message control ID — unique per message, max 20 chars.
    pub msg_control_id: &'a str,
    /// PID-3: Patient identifier.
    pub patient_id: &'a str,
    /// PID-5.1: Patient family (last) name.
    pub patient_last: &'a str,
    /// PID-5.2: Patient given (first) name.
    pub patient_first: &'a str,
    /// PID-7: Date of birth in `YYYYMMDD` format.
    pub dob: &'a str,
    /// OBR-2: Placer order number.
    pub obs_placer_id: &'a str,
    /// OBR-4.1: Universal service identifier (LOINC or local code).
    pub obs_universal_id: &'a str,
    /// OBR-4.2: Universal service identifier text.
    pub obs_universal_nm: &'a str,
    /// OBX segments — one entry per individual measurement.
    pub observations: &'a [Hl7Observation<'a>],
}

// ─── Private helpers ──────────────────────────────────────────────────────────

/// Write an HL7 field value, escaping the five special characters:
/// `|→\F\`, `^→\S\`, `~→\R\`, `\→\E\`, `&→\T\`.
/// A control character becomes a space (2026-12-23): a CR inside a value
/// started a segment of the value's choosing.
fn write_escaped(out: &mut Vec<u8>, v: &str) {
    for c in v.chars() {
        match c {
            '|' => out.extend_from_slice(b"\\F\\"),
            '^' => out.extend_from_slice(b"\\S\\"),
            '~' => out.extend_from_slice(b"\\R\\"),
            '\\' => out.extend_from_slice(b"\\E\\"),
            '&' => out.extend_from_slice(b"\\T\\"),
            c if c.is_control() => out.push(b' '),
            _ => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
}

/// Write `|` followed by an escaped HL7 field value.
fn write_field(out: &mut Vec<u8>, v: &str) {
    out.push(b'|');
    write_escaped(out, v);
}

/// Write a `u32` as decimal ASCII using a 10-byte stack buffer (no heap).
fn write_u32(out: &mut Vec<u8>, v: u32) {
    let mut buf = [0u8; 10];
    let s: &[u8] = if v == 0 {
        buf[0] = b'0';
        &buf[..1]
    } else {
        let mut n = v;
        let mut end = 10usize;
        while n > 0 {
            end -= 1;
            buf[end] = b'0' + (n % 10) as u8;
            n /= 10;
        }
        &buf[end..10]
    };
    out.extend_from_slice(s);
}

/// Error from the clock-reading builders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hl7BuildError {
    /// Kernel wall clock unset (UCF TIME-001).  MSH-7/EVN-2/OBR-7/OBX-14 must
    /// carry the real time; the previous builder divided an audit *event
    /// counter* by 62.5 MHz and stamped every message ~2026-01-01 (gap review
    /// 2026-09-29, platform-boot-time-power-03, medical-protocols-compliance-01)
    /// — a clinical data-integrity defect.  No message is built instead.
    ClockUnset,
}

/// HL7 v2.5.1 DTM `YYYYMMDDHHMMSS+0000` for `now_unix` (explicit UTC offset).
fn write_timestamp(out: &mut Vec<u8>, now_unix: u64) {
    out.extend_from_slice(&crate::kernel::time_civil::hl7_dtm_utc(now_unix));
}

fn clock_now() -> Result<u64, Hl7BuildError> {
    crate::kernel::wallclock::now_unix_secs().ok_or(Hl7BuildError::ClockUnset)
}

// ─── Builder ──────────────────────────────────────────────────────────────────

/// Build an HL7 v2.5.1 `ORU^R01` message.
///
/// Returns pipe-delimited `application/hl7-v2` bytes suitable for HTTP POST.
/// Each segment is terminated with CR (`\r`) per the HL7 v2 specification.
///
/// # Segments produced
/// - `MSH` — Message header
/// - `PID` — Patient identification
/// - `OBR` — Observation request
/// - One `OBX` per entry in `msg.observations`
pub fn build_oru_r01_at(msg: &Hl7Message<'_>, now_unix: u64) -> Vec<u8> {
    let mut out = Vec::new();

    // ── MSH ──────────────────────────────────────────────────────────────────
    // MSH-1 (field sep) = |, MSH-2 (encoding chars) = ^~\&
    out.extend_from_slice(b"MSH|^~\\&|");
    write_escaped(&mut out, msg.sending_app); // MSH-3
    write_field(&mut out, msg.sending_facility); // MSH-4
    write_field(&mut out, msg.receiving_app); // MSH-5
    write_field(&mut out, msg.recv_facility); // MSH-6
    out.push(b'|');
    write_timestamp(&mut out, now_unix); // MSH-7
    out.extend_from_slice(b"||ORU^R01^ORU_R01|"); // MSH-8 (empty) + MSH-9
    write_escaped(&mut out, msg.msg_control_id); // MSH-10
    out.extend_from_slice(b"|P|2.5.1"); // MSH-11 (P=production) + MSH-12
    out.push(b'\r');

    // ── PID ──────────────────────────────────────────────────────────────────
    out.extend_from_slice(b"PID|1||");
    write_escaped(&mut out, msg.patient_id); // PID-3
                                             // 2026-12-12: was `|||`, which put the name at PID-6 (mother's maiden
                                             // name) and the birth date at PID-8 (sex).  PID-4 stays empty.
    out.extend_from_slice(b"||");
    write_escaped(&mut out, msg.patient_last); // PID-5.1
    out.push(b'^');
    write_escaped(&mut out, msg.patient_first); // PID-5.2
    out.extend_from_slice(b"||");
    write_escaped(&mut out, msg.dob); // PID-7
    out.push(b'\r');

    // ── OBR ──────────────────────────────────────────────────────────────────
    out.extend_from_slice(b"OBR|1|");
    write_escaped(&mut out, msg.obs_placer_id); // OBR-2
    out.extend_from_slice(b"||");
    write_escaped(&mut out, msg.obs_universal_id); // OBR-4.1
    out.push(b'^');
    write_escaped(&mut out, msg.obs_universal_nm); // OBR-4.2
    out.extend_from_slice(b"|||");
    write_timestamp(&mut out, now_unix); // OBR-7
                                         // OBR-25 (F=final).  2026-12-12: seven separators put the `F` at OBR-14
                                         // (specimen received date/time); OBR-25 is eighteen fields after OBR-7.
                                         // Found when the typed parser (`hl7_msg`) read the builder's own output;
                                         // `builder_output_round_trips` in that file now holds the two together.
    out.extend_from_slice(b"||||||||||||||||||F");
    out.push(b'\r');

    // ── OBX (one per observation) ─────────────────────────────────────────────
    for obs in msg.observations {
        out.extend_from_slice(b"OBX|");
        write_u32(&mut out, obs.set_id); // OBX-1
        out.push(b'|');
        write_escaped(&mut out, obs.value_type); // OBX-2
        out.push(b'|');
        write_escaped(&mut out, obs.loinc_code); // OBX-3.1
        out.push(b'^');
        write_escaped(&mut out, obs.loinc_name); // OBX-3.2
        out.extend_from_slice(b"||");
        write_escaped(&mut out, obs.value); // OBX-5
        out.push(b'|');
        write_escaped(&mut out, obs.units); // OBX-6
                                            // 2026-12-12: three separators put the status at OBX-9 and the time
                                            // at OBX-12; OBX-11 is five fields after OBX-6 (OBX-7 range, OBX-8
                                            // flags, OBX-9 probability, OBX-10 nature are left empty).
        out.extend_from_slice(b"|||||");
        write_escaped(&mut out, obs.result_status); // OBX-11
        out.extend_from_slice(b"|||");
        write_timestamp(&mut out, now_unix); // OBX-14
        out.push(b'\r');
    }

    out
}

/// Build `ORU^R01` stamped with the kernel wall clock; refuses while unset.
pub fn build_oru_r01(msg: &Hl7Message<'_>) -> Result<Vec<u8>, Hl7BuildError> {
    Ok(build_oru_r01_at(msg, clock_now()?))
}

// ─── ADT message types ────────────────────────────────────────────────────────

/// Parameters shared by ADT (Admit/Discharge/Transfer) messages.
pub struct AdtPatient<'a> {
    /// MSH-3: Sending application name.
    pub sending_app: &'a str,
    /// MSH-4: Sending facility name.
    pub sending_facility: &'a str,
    /// MSH-5: Receiving application name.
    pub receiving_app: &'a str,
    /// MSH-6: Receiving facility name.
    pub recv_facility: &'a str,
    /// MSH-10: Message control ID.
    pub msg_control_id: &'a str,
    /// PID-3: Patient identifier (MRN or similar).
    pub patient_id: &'a str,
    /// PID-5.1: Patient family (last) name.
    pub patient_last: &'a str,
    /// PID-5.2: Patient given (first) name.
    pub patient_first: &'a str,
    /// PID-7: Date of birth in `YYYYMMDD` format.
    pub dob: &'a str,
    /// PID-8: Administrative sex (`"M"`, `"F"`, `"U"`, `"O"`).
    pub sex: &'a str,
    /// PV1-44: Admit date-time in `YYYYMMDDHHMMSS` format (empty = use current time).
    pub admit_date_time: &'a str,
    /// PV1-7: Attending doctor name (family^given), e.g. `"Smith^John"`.
    pub attending_doctor: &'a str,
    /// PV1-3: Assigned ward/location, e.g. `"WARD3^BED12"`.
    pub ward_location: &'a str,
}

/// Write an ADT MSH segment (common to A01/A03).
fn write_adt_msh(out: &mut Vec<u8>, p: &AdtPatient<'_>, event: &str, now_unix: u64) {
    out.extend_from_slice(b"MSH|^~\\&|");
    write_escaped(out, p.sending_app);
    write_field(out, p.sending_facility);
    write_field(out, p.receiving_app);
    write_field(out, p.recv_facility);
    out.push(b'|');
    write_timestamp(out, now_unix); // MSH-7
    out.push(b'|');
    out.push(b'|');
    // MSH-9: ADT^<event>^ADT_A01
    out.extend_from_slice(b"ADT^");
    out.extend_from_slice(event.as_bytes());
    out.extend_from_slice(b"^ADT_A01|");
    write_escaped(out, p.msg_control_id);
    out.extend_from_slice(b"|P|2.5.1");
    out.push(b'\r');
}

/// Write an EVN segment.
fn write_evn(out: &mut Vec<u8>, event: &str, now_unix: u64) {
    out.extend_from_slice(b"EVN|");
    out.extend_from_slice(event.as_bytes());
    out.push(b'|');
    write_timestamp(out, now_unix); // EVN-2 recorded date/time
    out.push(b'\r');
}

/// Write a PID segment (common to A01/A03).
fn write_adt_pid(out: &mut Vec<u8>, p: &AdtPatient<'_>) {
    out.extend_from_slice(b"PID|1||");
    write_escaped(out, p.patient_id); // PID-3
                                      // 2026-12-12: was `|||` (name at PID-6, birth date at PID-8, sex at
                                      // PID-9); same fix as the ORU builder.
    out.extend_from_slice(b"||");
    write_escaped(out, p.patient_last);
    out.push(b'^');
    write_escaped(out, p.patient_first);
    out.extend_from_slice(b"||");
    write_escaped(out, p.dob); // PID-7
    out.push(b'|');
    write_escaped(out, p.sex); // PID-8
    out.push(b'\r');
}

/// Write a PV1 segment (common to A01/A03).
fn write_pv1(out: &mut Vec<u8>, p: &AdtPatient<'_>, patient_class: &str, now_unix: u64) {
    out.extend_from_slice(b"PV1|1|");
    write_escaped(out, patient_class); // PV1-2: I=Inpatient, O=Outpatient, E=Emergency
    out.push(b'|');
    write_escaped(out, p.ward_location); // PV1-3
    out.extend_from_slice(b"||||");
    write_escaped(out, p.attending_doctor); // PV1-7
                                            // 2026-12-12: 37 separators, PV1-7 -> PV1-44 (there were 43, which put
                                            // the admit time at PV1-50).
    out.extend_from_slice(b"|||||||||||||||||||||||||||||||||||||");
    // PV1-44: admit date/time
    if p.admit_date_time.is_empty() {
        write_timestamp(out, now_unix);
    } else {
        write_escaped(out, p.admit_date_time);
    }
    out.push(b'\r');
}

/// Build an HL7 v2.5.1 `ADT^A01` (Admit/Visit Notification) message.
///
/// Segments: MSH, EVN, PID, PV1.
pub fn build_adt_a01_at(p: &AdtPatient<'_>, now_unix: u64) -> Vec<u8> {
    let mut out = Vec::new();
    write_adt_msh(&mut out, p, "A01", now_unix);
    write_evn(&mut out, "A01", now_unix);
    write_adt_pid(&mut out, p);
    write_pv1(&mut out, p, "I", now_unix); // Inpatient
    out
}

/// Build an HL7 v2.5.1 `ADT^A03` (Discharge/End Visit) message.
///
/// Segments: MSH, EVN, PID, PV1.
pub fn build_adt_a03_at(p: &AdtPatient<'_>, now_unix: u64) -> Vec<u8> {
    let mut out = Vec::new();
    write_adt_msh(&mut out, p, "A03", now_unix);
    write_evn(&mut out, "A03", now_unix);
    write_adt_pid(&mut out, p);
    write_pv1(&mut out, p, "I", now_unix);
    out
}

pub fn build_adt_a01(p: &AdtPatient<'_>) -> Result<Vec<u8>, Hl7BuildError> {
    Ok(build_adt_a01_at(p, clock_now()?))
}

pub fn build_adt_a03(p: &AdtPatient<'_>) -> Result<Vec<u8>, Hl7BuildError> {
    Ok(build_adt_a03_at(p, clock_now()?))
}

// ─── Inbound MSH parser (ACK generation only) ────────────────────────────────
//
// This is deliberately NOT a general HL7 engine.  The MLLP listener
// (`mllpd`) needs just enough of the inbound MSH segment to fill
// `mllp::AckParams` for the return ACK (the ACK swaps sender/receiver, so
// the original MSH-3/MSH-4 become the ACK's MSH-5/MSH-6 and MSH-10 is
// echoed into MSA-2).  Everything after MSH — PID, OBR, OBX, i.e. all of
// the PHI-bearing content — is never touched here.
//
// Buffer discipline: extracted fields are copied into fixed-size arrays
// (no heap).  Messages arrive via `mllp::MllpDecoder`, which already caps
// frames at 4 MiB, so the only unbounded-growth risk would be a single
// pathological field; `HL7_MAX_MSH_FIELD` closes that hole.  An oversized
// field is a hard parse error, not a silent truncation — a truncated
// control id would ACK the wrong message, which is worse than a NACK.

/// Maximum bytes retained per extracted MSH field (fixed buffers, no heap).
///
/// 64 bytes comfortably covers HL7's own length guidance (MSH-10 is 20 chars
/// per the v2 spec; sending app/facility names are short identifiers) while
/// leaving headroom for real-world senders that exceed the spec.
pub const HL7_MAX_MSH_FIELD: usize = 64;

/// Errors from [`parse_msh`].  Variants carry NO message content: the input
/// is PHI by definition, and error values may flow into logs / audit events
/// on their way to a NACK, so they must never embed payload bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hl7ParseError {
    /// First segment does not start with `MSH` (or is shorter than the
    /// 4-byte `MSH<fs>` prefix).
    NotMsh,
    /// Field separator byte after `MSH` is not `|`.  We only accept the
    /// de-facto standard separator; negotiating exotic separators is out of
    /// scope for an ACK generator.
    ///
    /// 2026-12-12 (typed parsing): MSH-1 is honoured now — any printable
    /// ASCII punctuation byte is a field separator (`hl7_msg::delim_ok`),
    /// because the typed parser reads the same message with the delimiters
    /// it declares.  This error is left for a byte that cannot separate
    /// fields: a letter, a digit, a space, a control or a non-ASCII byte.
    /// The ACK is still written with `|^~\&` (an ACK declares its own).
    BadFieldSeparator,
    /// Fewer fields than needed to reach MSH-12 (message truncated mid-MSH).
    Truncated,
    /// A field we extract exceeds `HL7_MAX_MSH_FIELD`.
    FieldTooLong,
    /// MSH-12 is missing or is not a plausible HL7 v2.x version id
    /// (must start with `2.` — e.g. `2.3`, `2.5.1`).
    UnsupportedVersion,
}

/// One extracted MSH field: fixed backing store plus a length.
///
/// Bytes are stored unescaped (`\F\`→`|`, `\S\`→`^`, `\R\`→`~`, `\E\`→`\`,
/// `\T\`→`&`) so the value can be re-escaped verbatim by
/// `mllp::build_ack` when it is echoed into the ACK.
#[derive(Debug)]
pub struct MshField {
    buf: [u8; HL7_MAX_MSH_FIELD],
    len: usize,
}

impl MshField {
    const fn new() -> Self {
        MshField {
            buf: [0u8; HL7_MAX_MSH_FIELD],
            len: 0,
        }
    }

    /// Raw (unescaped) field bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    /// Field as UTF-8, if the sender stayed inside ASCII/UTF-8.  Returns
    /// `None` for non-UTF-8 payloads; callers must substitute `""` (never
    /// lossy-decode — invented replacement characters in an echoed ACK field
    /// would corrupt the receiver's control-id match).
    pub fn as_str(&self) -> Option<&str> {
        core::str::from_utf8(&self.buf[..self.len]).ok()
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// The subset of an inbound MSH segment needed to build a return ACK.
#[derive(Debug)]
pub struct ParsedMsh {
    /// MSH-3: sending application (becomes ACK MSH-5).
    pub sending_app: MshField,
    /// MSH-4: sending facility (becomes ACK MSH-6).
    pub sending_facility: MshField,
    /// MSH-9: message type, e.g. `ORU^R01` (informational; logged nowhere).
    pub message_type: MshField,
    /// MSH-10: message control id (echoed into ACK MSA-2).
    pub control_id: MshField,
    /// MSH-11: processing id (`P`/`D`/`T`).
    pub processing_id: MshField,
    /// MSH-12: version id, validated to be HL7 v2.x.
    pub version: MshField,
}

/// Parse the MSH segment of an inbound HL7 v2.x message.
///
/// `msg` is one complete, unwrapped HL7 payload (segments separated by CR,
/// as produced by `mllp::MllpDecoder::take_message`).  Only the first
/// segment is examined; trailing segments are ignored entirely.
///
/// Field indexing follows the HL7 v2 convention: after splitting the MSH
/// segment on `|`, index 0 is the literal `MSH`, index 1 is MSH-2 (the
/// encoding characters, since MSH-1 *is* the separator), so MSH-n sits at
/// split index n-1 for n ≥ 2.
pub fn parse_msh(msg: &[u8]) -> Result<ParsedMsh, Hl7ParseError> {
    // First segment only — everything after the first CR is payload we
    // neither need nor want to look at (PHI minimisation by construction).
    let mut seg_end = msg.len();
    for (i, &b) in msg.iter().enumerate() {
        if b == b'\r' {
            seg_end = i;
            break;
        }
    }
    let seg = &msg[..seg_end];
    if seg.len() < 4 || &seg[..3] != b"MSH" {
        return Err(Hl7ParseError::NotMsh);
    }
    let fs = seg[3];
    if !fs.is_ascii_graphic() || fs.is_ascii_alphanumeric() {
        return Err(Hl7ParseError::BadFieldSeparator);
    }
    // MSH-2 as declared: component separator (1st) and escape character
    // (3rd).  A short MSH-2 falls back to the customary ones here; the typed
    // parser is the one that refuses it for the types it processes.
    let enc = seg[4..].split(|&b| b == fs).next().unwrap_or(&[]);
    let punct = |b: &u8| b.is_ascii_graphic() && !b.is_ascii_alphanumeric();
    let comp = enc.first().copied().filter(punct).unwrap_or(b'^');
    let esc = enc.get(2).copied().filter(punct).unwrap_or(b'\\');
    let d = MshDelims { fs, comp, esc };

    let mut out = ParsedMsh {
        sending_app: MshField::new(),
        sending_facility: MshField::new(),
        message_type: MshField::new(),
        control_id: MshField::new(),
        processing_id: MshField::new(),
        version: MshField::new(),
    };

    // Walk the segment field by field without building a split vector.
    // `idx` counts split parts: 0 = "MSH", 1 = MSH-2, 2 = MSH-3, …
    // MSH-12 lives at index 11; that is the last field we need.
    const LAST_NEEDED: usize = 11;
    let mut idx = 0usize;
    let mut field_start = 0usize;
    loop {
        let mut field_end = seg.len();
        let mut j = field_start;
        while j < seg.len() {
            if seg[j] == fs {
                field_end = j;
                break;
            }
            j += 1;
        }
        match idx {
            2 => copy_unescaped(&seg[field_start..field_end], &mut out.sending_app, d)?,
            3 => copy_unescaped(&seg[field_start..field_end], &mut out.sending_facility, d)?,
            8 => {
                copy_unescaped(&seg[field_start..field_end], &mut out.message_type, d)?;
                // Callers read MSH-9 as `CODE^EVENT` (`med_chan::msh9_is_ack`).
                if comp != b'^' {
                    for b in &mut out.message_type.buf[..out.message_type.len] {
                        if *b == comp {
                            *b = b'^';
                        }
                    }
                }
            }
            9 => copy_unescaped(&seg[field_start..field_end], &mut out.control_id, d)?,
            10 => copy_unescaped(&seg[field_start..field_end], &mut out.processing_id, d)?,
            11 => {
                copy_unescaped(&seg[field_start..field_end], &mut out.version, d)?;
                break; // MSH-12 reached — nothing further is needed.
            }
            _ => {}
        }
        if field_end == seg.len() {
            // Ran out of fields before MSH-12.
            return Err(Hl7ParseError::Truncated);
        }
        idx += 1;
        field_start = field_end + 1;
    }
    if idx < LAST_NEEDED {
        return Err(Hl7ParseError::Truncated);
    }

    // MSH-12 sanity: we speak v2.x ACKs only.  Accept any `2.*` id; an
    // empty or non-2.x version means the peer is not talking the dialect
    // this listener was built for.
    let v = out.version.as_bytes();
    if v.len() < 2 || v[0] != b'2' || v[1] != b'.' {
        return Err(Hl7ParseError::UnsupportedVersion);
    }

    Ok(out)
}

/// The MSH-1 / MSH-2 characters `parse_msh` needs (2026-12-12).
#[derive(Clone, Copy)]
struct MshDelims {
    fs: u8,
    comp: u8,
    esc: u8,
}

/// Copy `src` into `dst`, decoding the five standard HL7 escape sequences
/// (`\F\`→`|`, `\S\`→`^`, `\R\`→`~`, `\E\`→`\`, `\T\`→`&`; each is exactly
/// three bytes: backslash, code letter, backslash).  Unknown escape
/// sequences pass through verbatim — rejecting them would NACK otherwise
/// parseable messages from senders using vendor extensions (e.g. `\X..\`
/// hex runs), and the value is only ever echoed back re-escaped.
///
/// 2026-12-12: the escape character is the one MSH-2 declares, and `\F\` /
/// `\S\` / `\E\` give the field separator, component separator and escape
/// character of THIS message.  With the customary `|^~\&` nothing changes.
fn copy_unescaped(src: &[u8], dst: &mut MshField, d: MshDelims) -> Result<(), Hl7ParseError> {
    let mut i = 0usize;
    while i < src.len() {
        if src[i] == d.esc && i + 2 < src.len() && src[i + 2] == d.esc {
            let decoded = match src[i + 1] {
                b'F' => Some(d.fs),
                b'S' => Some(d.comp),
                b'R' => Some(b'~'),
                b'E' => Some(d.esc),
                b'T' => Some(b'&'),
                _ => None,
            };
            if let Some(b) = decoded {
                push_field_byte(dst, b)?;
                i += 3;
                continue;
            }
        }
        push_field_byte(dst, src[i])?;
        i += 1;
    }
    Ok(())
}

/// Append one byte to a field buffer; hard error (never silent truncation)
/// when the fixed backing store is full — a truncated control id would ACK
/// the wrong message, which is worse than a NACK.
fn push_field_byte(dst: &mut MshField, b: u8) -> Result<(), Hl7ParseError> {
    if dst.len >= HL7_MAX_MSH_FIELD {
        return Err(Hl7ParseError::FieldTooLong);
    }
    dst.buf[dst.len] = b;
    dst.len += 1;
    Ok(())
}

// ─── Tests (host-target only) ─────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_msh_extracts_ack_fields() {
        let msg = b"MSH|^~\\&|EPIC|HOSP-A|NEXUSAI|ICU|20260101000000||ORU^R01^ORU_R01|MSG000042|P|2.5.1\rPID|1||12345\r";
        let msh = parse_msh(msg).expect("parse");
        assert_eq!(msh.sending_app.as_str(), Some("EPIC"));
        assert_eq!(msh.sending_facility.as_str(), Some("HOSP-A"));
        assert_eq!(msh.message_type.as_str(), Some("ORU^R01^ORU_R01"));
        assert_eq!(msh.control_id.as_str(), Some("MSG000042"));
        assert_eq!(msh.processing_id.as_str(), Some("P"));
        assert_eq!(msh.version.as_str(), Some("2.5.1"));
    }

    #[test]
    fn parse_msh_unescapes_fields() {
        // Sending app containing an escaped field separator: "LAB|WEST",
        // and a control id with an escaped component separator.
        let msg = b"MSH|^~\\&|LAB\\F\\WEST|FAC|A|B|20260101||ADT^A01|ID\\S\\7|P|2.3\r";
        let msh = parse_msh(msg).expect("parse");
        assert_eq!(msh.sending_app.as_str(), Some("LAB|WEST"));
        assert_eq!(msh.control_id.as_str(), Some("ID^7"));
    }

    #[test]
    fn parse_msh_rejects_non_msh() {
        assert_eq!(parse_msh(b"PID|1||x\r").unwrap_err(), Hl7ParseError::NotMsh);
        assert_eq!(parse_msh(b"").unwrap_err(), Hl7ParseError::NotMsh);
        assert_eq!(parse_msh(b"MSH").unwrap_err(), Hl7ParseError::NotMsh);
    }

    #[test]
    fn parse_msh_rejects_bad_separator() {
        // 2026-12-12: `*` after MSH is a field separator now (MSH-1 is
        // honoured), so this line is cut short at MSH-2, not mis-separated.
        assert_eq!(
            parse_msh(b"MSH*^~\\&|A|B|C|D|E||ORU^R01|ID|P|2.5\r").unwrap_err(),
            Hl7ParseError::Truncated
        );
        // A byte that cannot separate fields.
        for sep in [b'A', b'7', b' ', 0x01, 0xC3] {
            let mut m = b"MSH".to_vec();
            m.push(sep);
            m.extend_from_slice(b"^~\\&|A|B|C|D|E||ORU^R01|ID|P|2.5\r");
            assert_eq!(parse_msh(&m).unwrap_err(), Hl7ParseError::BadFieldSeparator);
        }
    }

    #[test]
    fn parse_msh_honours_declared_delimiters() {
        // Field `*`, component `:`, escape `@`.
        let msg = b"MSH*:!@%*LAB@F@W*FAC*A*B*20260101**ADT:A01:ADT_A01*ID@S@7*P*2.5\rPID*1\r";
        let msh = parse_msh(msg).expect("parse");
        assert_eq!(msh.sending_app.as_str(), Some("LAB*W"));
        assert_eq!(msh.sending_facility.as_str(), Some("FAC"));
        // MSH-9 is handed on in the customary `CODE^EVENT` form.
        assert_eq!(msh.message_type.as_str(), Some("ADT^A01^ADT_A01"));
        assert_eq!(msh.control_id.as_str(), Some("ID:7"));
        assert_eq!(msh.version.as_str(), Some("2.5"));
    }

    #[test]
    fn parse_msh_rejects_truncated() {
        // Stops at MSH-9 — MSH-10..12 missing.
        assert_eq!(
            parse_msh(b"MSH|^~\\&|A|B|C|D|E||ORU^R01\r").unwrap_err(),
            Hl7ParseError::Truncated
        );
    }

    #[test]
    fn parse_msh_rejects_bad_version() {
        assert_eq!(
            parse_msh(b"MSH|^~\\&|A|B|C|D|E||ORU^R01|ID|P|3.0\r").unwrap_err(),
            Hl7ParseError::UnsupportedVersion
        );
        assert_eq!(
            parse_msh(b"MSH|^~\\&|A|B|C|D|E||ORU^R01|ID|P|\r").unwrap_err(),
            Hl7ParseError::UnsupportedVersion
        );
    }

    #[test]
    fn parse_msh_rejects_oversized_field() {
        let mut msg = Vec::new();
        msg.extend_from_slice(b"MSH|^~\\&|");
        msg.extend_from_slice(&[b'A'; HL7_MAX_MSH_FIELD + 1]);
        msg.extend_from_slice(b"|B|C|D|E||ORU^R01|ID|P|2.5\r");
        assert_eq!(parse_msh(&msg).unwrap_err(), Hl7ParseError::FieldTooLong);
    }

    #[test]
    fn parse_msh_accepts_msh12_without_trailing_cr() {
        // Sender omitted the CR after MSH and sent an MSH-only payload.
        let msg = b"MSH|^~\\&|A|B|C|D|E||ORU^R01|ID|P|2.4";
        let msh = parse_msh(msg).expect("parse");
        assert_eq!(msh.version.as_str(), Some("2.4"));
    }
}
