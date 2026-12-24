//! Typed parsing of received HL7 v2 messages (2026-12-12).  Pure leaf: no
//! kernel state, no clock, no I/O; mounted by `tests/kernel_unit_tests.rs`.
//!
//! `hl7::parse_msh` stays the gate that decides whether a frame is HL7 at all
//! and fills the ACK.  This module is the next step for the message types the
//! device processes itself:
//!
//!   ADT  A01 A02 A03 A04 A06 A07 A08 A11 A12 A13
//!                                      -> [`Adt`]       (EVN, PID, PV1, PV2, ROL)
//!   ORM^O01, OML^O21, OMG^O19, OMI^O23 -> [`OrderMsg`]  (PID, ORC, OBR)
//!   ORU^R01, ORU^R30, ORU^R31, ORU^R32 -> [`ResultMsg`] (PID, OBR, OBX, SPM)
//!
//! (A06, A07, A12, OMG, OMI and the point-of-care ORU events were added
//! 2026-12-13: each has the segment layout of a type already processed, so
//! they reuse its parser and its store rules unchanged.)
//!
//! Every other message type is [`parse`] `Ok(None)`: the listener answers it
//! exactly as it did before this module existed (MSH parse + AA).
//!
//! Why the rules below are what they are:
//!
//! - Every byte is untrusted (it arrives from a peer whose only credential is
//!   an mTLS certificate).  Nothing is indexed unchecked, every count has a
//!   cap, and every kept field is copied into a fixed-size [`Txt`].
//! - A kept field that does not fit is a REFUSAL, never a truncation: a cut
//!   patient identifier names another patient and a cut `120` reads `12`.
//!   (Fields read for FHIR alone, 2026-12-22, are dropped whole instead.)
//!   The other exception is the OBX-5 value, which may legitimately be a
//!   document (ED/TX/FT): over [`VALUE_MAX`] it is recorded as "not kept"
//!   with its length, and the rest of the result is kept.
//! - The delimiters are the ones the sender declared in MSH-1/MSH-2, not the
//!   customary `|^~\&`.
//! - Text is kept as UTF-8.  A message that declares ISO 8859-1 in MSH-18 is
//!   converted (2026-12-23); no other set is, and none is guessed.
//! - One patient per message.  A second PID would attach the following
//!   results to the first patient, so it is refused.
//! - [`Hl7MsgError`] carries no message bytes (same rule as
//!   `hl7::Hl7ParseError`): it travels into logs, the audit chain and MSA-3.

extern crate alloc;
use alloc::vec::Vec;

// ── Caps (every one is a documented limit; change the docs with them) ───────

// Segment, group and OBX caps are four times larger since 2026-12-23: a long
// report sent as one OBX per line was refused AR at 65 lines.
/// Segments in one message of a processed type (MSH included).
pub const MAX_SEGMENTS: usize = 1024;
/// Fields in one segment this module reads (PID, PV1, EVN, ORC, OBR, OBX).
pub const MAX_FIELDS: usize = 128;
/// Repetitions in a repeating field this module reads (PID-3, PID-5, OBX-8).
pub const MAX_REPS: usize = 16;
/// Patient identifiers kept from PID-3 (the first non-empty ones).
pub const KEEP_IDS: usize = 4;
/// ORC groups in an order message / OBR groups in a result message.
pub const MAX_ORDERS: usize = 64;
/// OBX segments in one result message (all OBR groups together).
pub const MAX_OBX: usize = 256;

/// Identifier (PID-3.1, PV1-19.1, ORC-2/3, OBR-2/3).
pub const ID_MAX: usize = 64;
/// Assigning authority (PID-3.4, namespace id).
pub const AUTH_MAX: usize = 32;
/// Assigning authority as an ISO OID (PID-3.4.2); an OID has at most 64
/// characters.
pub const OID_MAX: usize = 64;
/// One name part (PID-5.1 family, PID-5.2 given).
pub const NAME_MAX: usize = 64;
/// One location part (PV1-3.1 point of care, .2 room, .3 bed, .4 facility).
pub const LOC_MAX: usize = 32;
/// Coded identifier (OBR-4.1, OBX-3.1).
pub const CODE_MAX: usize = 48;
/// Coded text (OBR-4.2, OBX-3.2).
pub const TEXT_MAX: usize = 96;
/// Coding system name (OBR-4.3, OBX-3.3).
pub const SYS_MAX: usize = 24;
/// OBX-5 value; a longer value is "not kept", not refused.
pub const VALUE_MAX: usize = 128;
/// OBX-6 units.
pub const UNITS_MAX: usize = 32;
/// OBX-7 reference range.
pub const RANGE_MAX: usize = 48;
/// OBX-8 abnormal flags, repetitions joined with `,`.
pub const FLAGS_MAX: usize = 24;
/// HL7 date/time (`YYYYMMDDHHMMSS.SSSS+ZZZZ` is 24 bytes).
pub const TS_MAX: usize = 26;
/// A telephone number or e-mail address (XTN).
pub const PHONE_MAX: usize = 64;
/// Care providers kept per visit.
pub const MAX_PEOPLE: usize = 6;
/// The race categories PID-10 is read for (CDC Race and Ethnicity codes,
/// the OMB categories US Core takes).
pub const RACES: [(&str, &str); 5] = [
    ("1002-5", "American Indian or Alaska Native"),
    ("2028-9", "Asian"),
    ("2054-5", "Black or African American"),
    ("2076-8", "Native Hawaiian or Other Pacific Islander"),
    ("2106-3", "White"),
];
/// DICOM modality code / AE title (IPC-5.1, OBR-24, IPC-9).
pub const AE_MAX: usize = 16;
/// Short coded values (PID-8, PV1-2, ORC-1, ORC-5, OBX-2, OBX-11, OBR-25).
pub const CODED_MAX: usize = 8;

// ── Errors ──────────────────────────────────────────────────────────────────

/// Why a message of a processed type was refused.  Content-free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hl7MsgError {
    /// MSH-2 is not four or five distinct punctuation characters, all
    /// different from the field separator.
    BadEncoding,
    /// A segment the message type cannot do without is absent (ADT: PID,
    /// PV1; order: ORC; result: OBR, or an OBX before any OBR).
    MissingSegment,
    /// A field the record cannot do without is empty (PID-3 identifier,
    /// ORC-1 order control, OBX-3 observation identifier).
    MissingField,
    /// A date/time field holds something other than digits, `.`, `+`, `-`.
    BadValue,
    /// A kept field is longer than its cap.
    FieldTooLong,
    /// More than [`MAX_SEGMENTS`] segments.
    TooManySegments,
    /// More than [`MAX_FIELDS`] fields in a segment that is read.
    TooManyFields,
    /// More than [`MAX_REPS`] repetitions in a field that is read.
    TooManyRepetitions,
    /// More than [`MAX_ORDERS`] order/report groups, more than [`MAX_OBX`]
    /// OBX segments, or a second PID.
    TooManyItems,
    /// The heap refused the record list.
    Oom,
}

/// MSA-1 class of a refusal.  `Error` = AE: the message is malformed or the
/// device is short of memory.  `Reject` = AR: the message is well-formed
/// HL7 this device will never take (over a cap), so the sender should not
/// retry it unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Error,
    Reject,
}

impl Hl7MsgError {
    /// MSA-1 class and the FIXED MSA-3 text.  The text is a literal per
    /// variant and never derived from the message (PHI echo channel; see
    /// `mllp::AckParams`).
    #[must_use]
    pub fn ack(self) -> (Refusal, &'static str) {
        match self {
            Self::BadEncoding => (Refusal::Error, "Invalid encoding characters"),
            Self::MissingSegment => (Refusal::Error, "Required segment missing"),
            Self::MissingField => (Refusal::Error, "Required field missing"),
            Self::BadValue => (Refusal::Error, "Invalid field value"),
            Self::Oom => (Refusal::Error, "Receiver busy"),
            Self::FieldTooLong
            | Self::TooManySegments
            | Self::TooManyFields
            | Self::TooManyRepetitions
            | Self::TooManyItems => (Refusal::Reject, "Message exceeds limits"),
        }
    }

    /// Stable, content-free reason for the local log.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::BadEncoding => "bad-encoding-characters",
            Self::MissingSegment => "segment-missing",
            Self::MissingField => "field-missing",
            Self::BadValue => "bad-field-value",
            Self::FieldTooLong => "field-too-long",
            Self::TooManySegments => "too-many-segments",
            Self::TooManyFields => "too-many-fields",
            Self::TooManyRepetitions => "too-many-repetitions",
            Self::TooManyItems => "too-many-items",
            Self::Oom => "out-of-memory",
        }
    }
}

// ── Fixed-size text ─────────────────────────────────────────────────────────

/// One kept field: fixed backing store, escape sequences already decoded,
/// control bytes already replaced by a space (the bytes go to a terminal).
/// Zeroed on drop so a patient name does not linger in a freed record;
/// `black_box` as in `med_chan::zeroize`.  Not a defence against a
/// compromised kernel, and a moved value leaves its old bytes behind.
#[derive(Clone, PartialEq, Eq)]
pub struct Txt<const N: usize> {
    buf: [u8; N],
    len: u16,
}

impl<const N: usize> Txt<N> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.buf.get(..usize::from(self.len)).unwrap_or(&[])
    }

    /// The text when it is UTF-8, else `None` (never lossy-decoded).
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        core::str::from_utf8(self.as_bytes()).ok()
    }

    /// For display: the text, or `?` when the sender left UTF-8 or the
    /// text holds a control character.  `push` already blanks C0 and DEL
    /// byte by byte; the C1 range U+0080..U+009F is two bytes in UTF-8
    /// (C2 80..C2 9F) and 8-bit terminals act on it (CSI is U+009B), so it
    /// is caught here on the decoded text (security review 2026-12-12).
    #[must_use]
    pub fn show(&self) -> &str {
        match self.as_str() {
            Some(s) if !s.chars().any(char::is_control) => s,
            _ => "?",
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes as they are (no escape decoding, no control-byte
    /// replacement): for keys that are compared and never shown.  `None`
    /// when they do not fit.
    #[must_use]
    pub fn from_raw(src: &[u8]) -> Option<Self> {
        let mut t = Self::new();
        t.buf.get_mut(..src.len())?.copy_from_slice(src);
        t.len = u16::try_from(src.len()).ok()?;
        Some(t)
    }

    fn push(&mut self, b: u8) -> Result<(), Hl7MsgError> {
        let i = usize::from(self.len);
        let Some(slot) = self.buf.get_mut(i) else {
            return Err(Hl7MsgError::FieldTooLong);
        };
        // C0 controls and DEL would drive the operator's terminal.
        *slot = if b < 0x20 || b == 0x7F { b' ' } else { b };
        self.len += 1;
        Ok(())
    }

    /// The kept bytes of a message declared ISO 8859-1 (`latin1`), as UTF-8.
    /// Done on the finished field, so what the parser takes and refuses does
    /// not depend on the character set.  In doubt the field stays unreadable
    /// ([`Self::as_str`] is `None`) and keeps its bytes for comparing:
    /// - 80..9F are controls in that set; who sends them means another one
    ///   (mostly Windows-1252).  Such a byte stays raw behind a finished
    ///   character, where UTF-8 allows none;
    /// - bytes that are UTF-8 as well: the label is most likely wrong, and
    ///   either reading could be a wrong name.  Their first lead byte becomes
    ///   a continuation byte, a different one for each;
    /// - text that does not fit once converted.
    fn settle(&mut self, latin1: bool) {
        if !latin1 || self.as_bytes().is_ascii() {
            return;
        }
        if self.as_str().is_some() {
            if let Some(b) = self.buf.iter_mut().find(|b| !b.is_ascii()) {
                *b = 0x80 | (*b & 0x3F);
            }
            return;
        }
        let mut t = Self::new();
        for &b in self.as_bytes() {
            let r = if b < 0xA0 {
                t.push(b)
            } else {
                t.push(0xC0 | (b >> 6))
                    .and_then(|()| t.push(0x80 | (b & 0x3F)))
            };
            if r.is_err() {
                return;
            }
        }
        *self = t;
    }

    fn clear(&mut self) {
        for b in &mut self.buf {
            *b = core::hint::black_box(0);
        }
        self.len = 0;
    }
}

impl<const N: usize> Default for Txt<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Drop for Txt<N> {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Never the content: a `{:?}` of a record must not put PHI in a log or a
/// panic message.
impl<const N: usize> core::fmt::Debug for Txt<N> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Txt<{}>(len={})", N, self.len)
    }
}

// ── Delimiters ──────────────────────────────────────────────────────────────

/// How a message says it is to be read: the delimiters of MSH-1 and MSH-2 and
/// the character set of MSH-18.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Delims {
    pub field: u8,
    pub comp: u8,
    pub rep: u8,
    pub esc: u8,
    pub sub: u8,
    /// MSH-18 names ISO 8859-1 (`8859/1`, HL7 table 0211) as the character
    /// set of the message.  Only what the sender declares counts: an empty
    /// MSH-18 or another set is never guessed at (owner, 2026-12-23).
    pub latin1: bool,
}

impl Delims {
    /// The customary `|^~\&`.
    pub const STANDARD: Self = Self {
        field: b'|',
        comp: b'^',
        rep: b'~',
        esc: b'\\',
        sub: b'&',
        latin1: false,
    };
}

/// A byte that may serve as a delimiter: printable ASCII punctuation.  A
/// letter or digit would split ordinary data, a control byte or CR would
/// split segments.
#[must_use]
pub fn delim_ok(b: u8) -> bool {
    b.is_ascii_graphic() && !b.is_ascii_alphanumeric()
}

/// Read MSH-1, MSH-2 and MSH-18.  MSH-2 is four characters, or five from v2.7 on
/// (the fifth is the truncation character, which this module ignores).
pub fn delims(msg: &[u8]) -> Result<Delims, Hl7MsgError> {
    if msg.get(..3) != Some(b"MSH".as_slice()) {
        return Err(Hl7MsgError::BadEncoding);
    }
    let field = *msg.get(3).ok_or(Hl7MsgError::BadEncoding)?;
    if !delim_ok(field) {
        return Err(Hl7MsgError::BadEncoding);
    }
    let rest = msg.get(4..).unwrap_or(&[]);
    let end = rest
        .iter()
        .position(|&b| b == field || b == b'\r')
        .unwrap_or(rest.len());
    let enc = rest.get(..end).unwrap_or(&[]);
    if enc.len() != 4 && enc.len() != 5 {
        return Err(Hl7MsgError::BadEncoding);
    }
    for (i, &b) in enc.iter().enumerate() {
        if !delim_ok(b) || b == field {
            return Err(Hl7MsgError::BadEncoding);
        }
        if enc.iter().take(i).any(|&p| p == b) {
            return Err(Hl7MsgError::BadEncoding);
        }
    }
    match enc {
        [comp, rep, esc, sub, ..] => {
            // MSH-1 is the separator, so MSH-18 is piece 17.  Its first
            // repetition is the set of the message; further ones are only
            // reached by escape sequences, which stay as they came.
            let msh = segments(msg).next().unwrap_or(&[]);
            let set = nth(nth(msh, field, 17), *rep, 0);
            Ok(Delims {
                field,
                comp: *comp,
                rep: *rep,
                esc: *esc,
                sub: *sub,
                latin1: set.trim_ascii() == b"8859/1",
            })
        }
        _ => Err(Hl7MsgError::BadEncoding),
    }
}

// ── Slicing (zero-copy) ─────────────────────────────────────────────────────

/// The `n`-th (0-based) piece of `s` split on `sep`; empty when absent.
fn nth(s: &[u8], sep: u8, n: usize) -> &[u8] {
    s.split(|&b| b == sep).nth(n).unwrap_or(&[])
}

/// Number of pieces `s` splits into on `sep` (an empty field is one piece).
fn pieces(s: &[u8], sep: u8) -> usize {
    s.iter().filter(|&&b| b == sep).count() + 1
}

/// Segments of a message: split on CR; a LF after the CR (senders that
/// write CRLF) is dropped; empty segments are skipped.
fn segments(msg: &[u8]) -> impl Iterator<Item = &[u8]> {
    msg.split(|&b| b == b'\r')
        .map(|s| match s.split_first() {
            Some((b'\n', rest)) => rest,
            _ => s,
        })
        .filter(|s| !s.is_empty())
}

/// One non-MSH segment.  Field numbers are HL7's: `field(3)` of a PID
/// segment is PID-3.
#[derive(Clone, Copy)]
struct Seg<'a> {
    raw: &'a [u8],
    d: Delims,
}

impl<'a> Seg<'a> {
    fn new(raw: &'a [u8], d: Delims) -> Result<Self, Hl7MsgError> {
        if pieces(raw, d.field) > MAX_FIELDS + 1 {
            return Err(Hl7MsgError::TooManyFields);
        }
        Ok(Self { raw, d })
    }

    fn field(&self, n: usize) -> &'a [u8] {
        nth(self.raw, self.d.field, n)
    }

    /// First repetition of field `n`.
    fn first(&self, n: usize) -> &'a [u8] {
        nth(self.field(n), self.d.rep, 0)
    }

    /// Component `c` (1-based), first subcomponent, of `rep`.
    fn comp(&self, rep: &'a [u8], c: usize) -> &'a [u8] {
        nth(nth(rep, self.d.comp, c.saturating_sub(1)), self.d.sub, 0)
    }

    /// Repetitions of field `n`, capped.
    fn reps(&self, n: usize) -> Result<impl Iterator<Item = &'a [u8]>, Hl7MsgError> {
        let f = self.field(n);
        if pieces(f, self.d.rep) > MAX_REPS {
            return Err(Hl7MsgError::TooManyRepetitions);
        }
        let rep = self.d.rep;
        Ok(f.split(move |&b| b == rep))
    }

    fn text<const N: usize>(&self, src: &[u8]) -> Result<Txt<N>, Hl7MsgError> {
        let mut t = Txt::new();
        decode(src, self.d, &mut t)?;
        t.settle(self.d.latin1);
        Ok(t)
    }

    /// As [`Seg::text`] for the fields added 2026-12-22: over the cap = not
    /// sent, so no message that was taken before is refused for them.
    fn keep<const N: usize>(&self, src: &[u8]) -> Txt<N> {
        self.text(src).unwrap_or_default()
    }

    /// Field `n` says something that its first component, read as `empty` or
    /// not, does not show.  Further components behind a value only describe it.
    fn lost(&self, n: usize, empty: bool) -> bool {
        let says = |b: &[u8]| {
            let d = [self.d.rep, self.d.comp, self.d.sub];
            b.iter().any(|c| !d.contains(c))
        };
        let first = self.first(n);
        let more = self.field(n).get(first.len()..).is_some_and(says);
        let v = self.comp(first, 1);
        // Behind nothing, or behind a `""`, any other part is all there is:
        // `""^Yes` is not "not sent" (review, 2026-12-23).
        let part = |b: &[u8]| !b.is_empty() && b != b"\"\"";
        more || if part(v) {
            empty
        } else {
            first
                .split(|c| [self.d.comp, self.d.sub].contains(c))
                .any(part)
        }
    }

    /// Component `c` of `rep` as a date/time, or nothing.
    fn keep_time(&self, rep: &'a [u8], c: usize) -> Txt<TS_MAX> {
        let src = self.comp(rep, c);
        let ok = src
            .iter()
            .all(|&b| b.is_ascii_digit() || b == b'.' || b == b'+' || b == b'-');
        if ok {
            self.keep(src)
        } else {
            Txt::new()
        }
    }

    /// CE/CWE in `rep`, its parts divided by `sep`.
    fn keep_coded(&self, rep: &[u8], sep: u8) -> Coded {
        let part = |n: usize| nth(nth(rep, sep, n), self.d.sub, 0);
        Coded {
            code: self.keep(part(0)),
            text: self.keep(part(1)),
            system: self.keep(part(2)),
        }
    }

    /// Repetitions of field `n`; those past [`MAX_REPS`] are not looked at.
    fn some_reps(&self, n: usize) -> impl Iterator<Item = &'a [u8]> {
        let rep = self.d.rep;
        self.field(n).split(move |&b| b == rep).take(MAX_REPS)
    }

    /// XAD.
    fn keep_address(&self, rep: &'a [u8]) -> Address {
        Address {
            line: self.keep(self.comp(rep, 1)),
            line2: self.keep(self.comp(rep, 2)),
            city: self.keep(self.comp(rep, 3)),
            state: self.keep(self.comp(rep, 4)),
            zip: self.keep(self.comp(rep, 5)),
            country: self.keep(self.comp(rep, 6)),
            kind: self.keep(self.comp(rep, 7)),
        }
    }

    /// XTN; `default` is the use of the field it came in.
    fn keep_phone(&self, rep: &'a [u8], default: PhoneUse) -> Phone {
        let c = |n: usize| self.comp(rep, n);
        let mut value: Txt<PHONE_MAX> = Txt::new();
        let email = !c(4).is_empty() && (c(2) == b"NET" || c(3) == b"Internet");
        if email {
            value = self.keep(c(4));
        } else if !c(1).is_empty() {
            value = self.keep(c(1));
        } else if !c(12).is_empty() {
            value = self.keep(c(12));
        } else if !c(7).is_empty() {
            let mut whole = Vec::new();
            if !c(5).is_empty() {
                whole.push(b'+');
            }
            for part in [c(5), c(6), c(7)] {
                if !part.is_empty() {
                    if whole.len() > 1 {
                        whole.push(b' ');
                    }
                    whole.extend_from_slice(part);
                }
            }
            value = self.keep(&whole);
        }
        let usage = match (c(2), c(3)) {
            (_, b"CP") | (b"PRS", _) => PhoneUse::Mobile,
            (b"PRN", _) => PhoneUse::Home,
            (b"WPN", _) => PhoneUse::Work,
            _ => default,
        };
        Phone {
            value,
            email,
            usage,
        }
    }

    /// XCN in role `role` (v3 ParticipationType code).
    fn keep_person(&self, rep: &'a [u8], role: &'static str) -> Person {
        Person {
            role,
            id: self.keep(self.comp(rep, 1)),
            family: self.keep(self.comp(rep, 2)),
            given: self.keep(self.comp(rep, 3)),
            authority: self.keep(self.comp(rep, 9)),
            id_type: self.keep(self.comp(rep, 13)),
            from: Txt::new(),
            to: Txt::new(),
        }
    }

    /// Date/time: first component, digits and `.+-` only.
    fn time(&self, n: usize) -> Result<Txt<TS_MAX>, Hl7MsgError> {
        let src = self.comp(self.first(n), 1);
        if src.len() > TS_MAX {
            return Err(Hl7MsgError::FieldTooLong);
        }
        if !src
            .iter()
            .all(|&b| b.is_ascii_digit() || b == b'.' || b == b'+' || b == b'-')
        {
            return Err(Hl7MsgError::BadValue);
        }
        self.text(src)
    }
}

/// Longest escape body looked for (`\X` plus hex digits, `\.br\`, …).  A
/// lone escape character with no partner inside this window is data.
const ESC_BODY_MAX: usize = 64;

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Copy `src` into `dst`, decoding HL7 escape sequences against the
/// message's own delimiters: `\F\ \S\ \T\ \R\ \E\` give the field,
/// component, subcomponent, repetition and escape characters, `\Xhh..\`
/// gives the bytes, `\.br\` a space.  Anything else between two escape
/// characters is kept as it came (the `hl7::copy_unescaped` rule): dropping
/// an unknown sequence would silently change a value such as `C:\dir\file`.
/// The character set is not looked at here: see [`Txt::settle`].
fn decode<const N: usize>(src: &[u8], d: Delims, dst: &mut Txt<N>) -> Result<(), Hl7MsgError> {
    let mut i = 0usize;
    while let Some(&b) = src.get(i) {
        if b == d.esc {
            let tail = src.get(i + 1..).unwrap_or(&[]);
            let window = tail.get(..ESC_BODY_MAX.min(tail.len())).unwrap_or(&[]);
            if let Some(j) = window.iter().position(|&c| c == d.esc) {
                let body = window.get(..j).unwrap_or(&[]);
                let known = match body {
                    b"F" => dst.push(d.field).map(|()| true)?,
                    b"S" => dst.push(d.comp).map(|()| true)?,
                    b"T" => dst.push(d.sub).map(|()| true)?,
                    b"R" => dst.push(d.rep).map(|()| true)?,
                    b"E" => dst.push(d.esc).map(|()| true)?,
                    b".br" => dst.push(b' ').map(|()| true)?,
                    [b'X', hex @ ..]
                        if !hex.is_empty()
                            && hex.len() % 2 == 0
                            && hex.iter().all(|&h| hex_val(h).is_some()) =>
                    {
                        for pair in hex.chunks_exact(2) {
                            if let [hi, lo] = pair {
                                let v =
                                    (hex_val(*hi).unwrap_or(0) << 4) | hex_val(*lo).unwrap_or(0);
                                dst.push(v)?;
                            }
                        }
                        true
                    }
                    _ => false,
                };
                if known {
                    i += j + 2;
                    continue;
                }
            }
        }
        dst.push(b)?;
        i += 1;
    }
    Ok(())
}

// ── Records ─────────────────────────────────────────────────────────────────

/// One PID-3 repetition.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatientId {
    /// CX.1.
    pub id: Txt<ID_MAX>,
    /// CX.4, namespace id.
    pub authority: Txt<AUTH_MAX>,
    /// CX.4.2 when CX.4.3 says it is an ISO OID, else empty (2026-12-23).
    /// Unchecked text from the sender: whoever compares or sends it must
    /// check for digits and dots first.  Not part of the patient's key:
    /// `same_as` and the order key compare the namespace only, while `==`
    /// includes the OID.
    pub authority_oid: Txt<OID_MAX>,
    /// CX.5 (`MR`, `PI`, …).
    pub id_type: Txt<CODED_MAX>,
}

/// XAD.  Sizes are this file's caps, not HL7's; see [`Seg::keep`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Address {
    /// XAD.1.1 / XAD.2.
    pub line: Txt<TEXT_MAX>,
    pub line2: Txt<NAME_MAX>,
    pub city: Txt<NAME_MAX>,
    pub state: Txt<LOC_MAX>,
    pub zip: Txt<AE_MAX>,
    pub country: Txt<AE_MAX>,
    /// XAD.7 (HL7 table 0190).
    pub kind: Txt<CODED_MAX>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhoneUse {
    #[default]
    Unstated,
    Home,
    Work,
    Mobile,
}

/// XTN: a number, or an e-mail address.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Phone {
    pub value: Txt<PHONE_MAX>,
    pub email: bool,
    pub usage: PhoneUse,
}

/// XCN: a care provider and what they are to this visit or order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Person {
    /// v3 ParticipationType code; empty for an ordering provider.
    pub role: &'static str,
    pub id: Txt<ID_MAX>,
    /// XCN.9.1 and XCN.13.
    pub authority: Txt<AUTH_MAX>,
    pub id_type: Txt<CODED_MAX>,
    pub family: Txt<NAME_MAX>,
    pub given: Txt<NAME_MAX>,
    /// ROL-5 / ROL-6.
    pub from: Txt<TS_MAX>,
    pub to: Txt<TS_MAX>,
}

/// Who sent a message and when, for the FHIR Provenance (2026-12-22).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Source {
    /// MSH-4.1, and MSH-4.2 when MSH-4.3 says it is an ISO OID.
    pub facility: Txt<ID_MAX>,
    pub oid: Txt<ID_MAX>,
    /// MSH-7.
    pub sent: Txt<TS_MAX>,
    /// The device's own clock at receipt; `None` = the clock was not set.
    pub received_unix: Option<u64>,
}

/// SPM, else OBR-15.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Specimen {
    /// SPM-2: the filler's number, else the placer's.
    pub id: Txt<ID_MAX>,
    /// SPM-4 / OBR-15.1.
    pub kind: Coded,
    /// SPM-8 / OBR-15.4.
    pub site: Coded,
    /// SPM-17.1.
    pub collected: Txt<TS_MAX>,
    /// SPM-24.
    pub condition: Coded,
    /// Read from an SPM segment, which outranks OBR-15.
    pub spm: bool,
}

/// PID.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Patient {
    /// The first [`KEEP_IDS`] non-empty PID-3 identifiers; `ids[0]` is the
    /// one the device keys the patient by.
    pub ids: [PatientId; KEEP_IDS],
    /// How many of `ids` are filled (at least 1).
    pub id_count: u8,
    /// How many repetitions PID-3 carried.
    pub ids_sent: u8,
    /// PID-5.1 / PID-5.2 of the first name repetition.
    pub family: Txt<NAME_MAX>,
    pub given: Txt<NAME_MAX>,
    /// PID-7.
    pub birth: Txt<TS_MAX>,
    /// PID-8.
    pub sex: Txt<CODED_MAX>,
    /// PID-5.4 / PID-5.7 of the first name.
    pub suffix: Txt<AE_MAX>,
    pub name_type: Txt<CODED_MAX>,
    /// The PID-5 repetition of type `M` (maiden) and its XPN.13 end.
    pub old_family: Txt<NAME_MAX>,
    pub old_given: Txt<NAME_MAX>,
    pub old_until: Txt<TS_MAX>,
    /// PID-11: the first address a patient lives or gets mail at.
    pub address: Address,
    /// PID-13 (first two) and PID-14 (first).
    pub phones: [Phone; 3],
    /// PID-10: bit `i` = [`RACES`]`[i]`.
    pub races: u8,
    /// PID-22: hispanic or latino, when the sender said yes or no.
    pub hispanic: Option<bool>,
    /// PID-15.1.
    pub language: Txt<CODED_MAX>,
    /// PID-29 / PID-30.
    pub died: Txt<TS_MAX>,
    pub dead: Txt<CODED_MAX>,
    /// PID-7 / PID-8 / PID-29 or PID-30 held something that is not in the
    /// fields above (too long, not a date, in another place).  Whoever files
    /// results by this record must not take that for "not sent" (2026-12-23).
    pub birth_unread: bool,
    pub sex_unread: bool,
    pub death_unread: bool,
    /// PID-3 identifiers that found no place in `ids`; empty repetitions,
    /// which `ids_sent` counts too, are not among them.
    pub ids_dropped: u8,
}

impl Patient {
    /// The identifier the device keys the patient by.
    #[must_use]
    pub fn key(&self) -> &PatientId {
        &self.ids[0]
    }

    /// Same first identifier and assigning authority.
    #[must_use]
    pub fn same_as(&self, other: &PatientId) -> bool {
        self.key().id == other.id && self.key().authority == other.authority
    }
}

/// PV1.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Visit {
    /// PV1-2.
    pub class: Txt<CODED_MAX>,
    /// PV1-3.1 / .2 / .3 / .4.
    pub poc: Txt<LOC_MAX>,
    pub room: Txt<LOC_MAX>,
    pub bed: Txt<LOC_MAX>,
    pub facility: Txt<LOC_MAX>,
    /// PV1-19.1.
    pub visit_number: Txt<ID_MAX>,
    /// PV1-44, empty when absent or not a timestamp.
    pub admitted: Txt<TS_MAX>,
    /// PV1-45 / PV1-36.
    pub discharged: Txt<TS_MAX>,
    pub disposition: Coded,
    /// PV2-3.
    pub reason: Coded,
    /// PV1-7/8/9/17 and ROL, at most [`MAX_PEOPLE`].
    pub people: Vec<Person>,
}

impl Visit {
    /// PV1-3 names a place (any of point of care, room, bed).
    #[must_use]
    pub fn has_location(&self) -> bool {
        !(self.poc.is_empty() && self.room.is_empty() && self.bed.is_empty())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdtEvent {
    /// Admit.
    A01,
    /// Transfer.
    A02,
    /// Discharge.
    A03,
    /// Register.
    A04,
    /// Change an outpatient to an inpatient.
    A06,
    /// Change an inpatient to an outpatient.
    A07,
    /// Update patient information.
    A08,
    /// Cancel admit.
    A11,
    /// Cancel transfer (PV1-3 is where the patient is again).
    A12,
    /// Cancel discharge.
    A13,
}

impl AdtEvent {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::A01 => "A01",
            Self::A02 => "A02",
            Self::A03 => "A03",
            Self::A04 => "A04",
            Self::A06 => "A06",
            Self::A07 => "A07",
            Self::A08 => "A08",
            Self::A11 => "A11",
            Self::A12 => "A12",
            Self::A13 => "A13",
        }
    }

    fn from_code(b: &[u8]) -> Option<Self> {
        Some(match b {
            b"A01" => Self::A01,
            b"A02" => Self::A02,
            b"A03" => Self::A03,
            b"A04" => Self::A04,
            b"A06" => Self::A06,
            b"A07" => Self::A07,
            b"A08" => Self::A08,
            b"A11" => Self::A11,
            b"A12" => Self::A12,
            b"A13" => Self::A13,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adt {
    pub event: AdtEvent,
    /// EVN-2 (empty when the sender left EVN out).
    pub event_time: Txt<TS_MAX>,
    pub patient: Patient,
    pub visit: Visit,
}

/// A coded element: OBR-4 or OBX-3.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coded {
    pub code: Txt<CODE_MAX>,
    pub text: Txt<TEXT_MAX>,
    pub system: Txt<SYS_MAX>,
}

impl Coded {
    /// Neither a code nor a text.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.code.is_empty() && self.text.is_empty()
    }
}

/// One ORC with the OBR that follows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Order {
    /// ORC-1 (`NW`, `CA`, `SC`, …).
    pub control: Txt<CODED_MAX>,
    /// ORC-2.1, else OBR-2.1.
    pub placer: Txt<ID_MAX>,
    /// ORC-3.1, else OBR-3.1.
    pub filler: Txt<ID_MAX>,
    /// ORC-5.
    pub status: Txt<CODED_MAX>,
    /// ORC-9 (when the order was entered), empty when absent or not a
    /// timestamp.
    pub authored: Txt<TS_MAX>,
    /// An OBR followed this ORC.
    pub has_obr: bool,
    /// OBR-4.
    pub service: Coded,
    /// OBR-6.
    pub requested: Txt<TS_MAX>,
    /// OBR-7.
    pub observed: Txt<TS_MAX>,
    /// Scheduling fields for the DICOM worklist (2026-12-13).  Positions
    /// follow the IHE Radiology scheduled-workflow use of ORM^O01 (OBR-18,
    /// -19, -20, -24, ZDS-1) and OMI^O23 (IPC, TQ1) AS REMEMBERED - they
    /// were not checked against the IHE text or a real order filler.
    ///
    /// When it is scheduled: TQ1-7, else OBR-36, else ORC-7.4 / OBR-27.4.
    pub scheduled: Txt<TS_MAX>,
    /// IPC-1.1, else OBR-18.
    pub accession: Txt<ID_MAX>,
    /// IPC-2.1, else OBR-19.
    pub procedure_id: Txt<ID_MAX>,
    /// IPC-3.1, else ZDS-1.1 (a DICOM UID; not checked here).
    pub study_uid: Txt<ID_MAX>,
    /// IPC-4.1, else OBR-20.
    pub step_id: Txt<ID_MAX>,
    /// IPC-5.1, else OBR-24.
    pub modality: Txt<AE_MAX>,
    /// IPC-9.
    pub station_ae: Txt<AE_MAX>,
    /// ORC-12, else OBR-16; ORC-14; ORC-24.
    pub requester: Person,
    pub requester_phone: Phone,
    pub requester_address: Address,
    /// OBR-31.
    pub reason: Coded,
    /// TQ1-7/8, else ORC-7.4/.5 or OBR-27.4/.5: both ends, or neither.
    pub from: Txt<TS_MAX>,
    pub to: Txt<TS_MAX>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderKind {
    /// ORM^O01.
    Orm,
    /// OML^O21.
    Oml,
    /// OMG^O19 (general clinical order).
    Omg,
    /// OMI^O23 (imaging order).
    Omi,
}

impl OrderKind {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Orm => "ORM^O01",
            Self::Oml => "OML^O21",
            Self::Omg => "OMG^O19",
            Self::Omi => "OMI^O23",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderMsg {
    pub kind: OrderKind,
    pub patient: Option<Patient>,
    pub orders: Vec<Order>,
}

/// One OBX.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Obx {
    /// OBX-2.
    pub value_type: Txt<CODED_MAX>,
    /// OBX-3.
    pub id: Coded,
    /// OBX-5, first repetition, components joined with `^`.  Empty when
    /// `value_omitted`.
    pub value: Txt<VALUE_MAX>,
    /// The value was longer than [`VALUE_MAX`] and is NOT kept.
    pub value_omitted: bool,
    /// Bytes of the first OBX-5 repetition as sent.
    pub value_len: u32,
    /// OBX-5 carried further repetitions (not kept).
    pub value_more: bool,
    /// OBX-6.1.
    pub units: Txt<UNITS_MAX>,
    /// OBX-6.3 names UCUM as the system of `units`.
    pub units_ucum: bool,
    /// OBX-7.
    pub range: Txt<RANGE_MAX>,
    /// OBX-8, repetitions joined with `,`.
    pub flags: Txt<FLAGS_MAX>,
    /// OBX-11.
    pub status: Txt<CODED_MAX>,
    /// OBX-14.
    pub time: Txt<TS_MAX>,
}

/// One OBR with its OBX segments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// OBR-2.1 / OBR-3.1.
    pub placer: Txt<ID_MAX>,
    pub filler: Txt<ID_MAX>,
    /// OBR-4.
    pub service: Coded,
    /// OBR-7.
    pub observed: Txt<TS_MAX>,
    /// OBR-25.
    pub status: Txt<CODED_MAX>,
    pub obx: Vec<Obx>,
    pub specimen: Option<Specimen>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultMsg {
    pub patient: Option<Patient>,
    pub reports: Vec<Report>,
}

// One short-lived value per message on the cooperative thread; boxing the
// ADT arm would put a heap allocation on the network path for nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Typed {
    Adt(Adt),
    Orders(OrderMsg),
    Results(ResultMsg),
}

impl Typed {
    /// Content-free label for the local log.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Adt(_) => "adt",
            Self::Orders(_) => "order",
            Self::Results(_) => "result",
        }
    }
}

// ── Classification ──────────────────────────────────────────────────────────

/// What MSH-9 names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Adt(AdtEvent),
    Order(OrderKind),
    Result,
    /// Any other message type or trigger event: not processed here.
    Other,
}

fn kind_of(msh: &[u8], field: u8, comp: u8) -> Kind {
    // MSH-1 is the separator itself, so MSH-9 is the 9th piece (index 8).
    let msh9 = nth(msh, field, 8);
    let code = nth(msh9, comp, 0);
    let event = nth(msh9, comp, 1);
    match (code, event) {
        (b"ADT", e) => AdtEvent::from_code(e).map_or(Kind::Other, Kind::Adt),
        (b"ORM", b"O01") => Kind::Order(OrderKind::Orm),
        (b"OML", b"O21") => Kind::Order(OrderKind::Oml),
        (b"OMG", b"O19") => Kind::Order(OrderKind::Omg),
        (b"OMI", b"O23") => Kind::Order(OrderKind::Omi),
        // R30/R31/R32 are the point-of-care results; same PID/OBR/OBX
        // layout as R01 for what is kept here.
        (b"ORU", b"R01" | b"R30" | b"R31" | b"R32") => Kind::Result,
        _ => Kind::Other,
    }
}

// ── Parsing ─────────────────────────────────────────────────────────────────

fn parse_patient(s: &Seg<'_>) -> Result<Patient, Hl7MsgError> {
    let mut p = Patient::default();
    let mut sent = 0usize;
    let mut kept = 0usize;
    for rep in s.reps(3)? {
        sent += 1;
        let id = s.comp(rep, 1);
        if id.is_empty() {
            continue;
        }
        if let Some(slot) = p.ids.get_mut(kept) {
            slot.id = s.text(id)?;
            slot.authority = s.text(s.comp(rep, 4))?;
            let hd = nth(rep, s.d.comp, 3);
            if nth(hd, s.d.sub, 2) == b"ISO" {
                // `keep`: an over-long OID never refuses the message.
                slot.authority_oid = s.keep(nth(hd, s.d.sub, 1));
            }
            slot.id_type = s.text(s.comp(rep, 5))?;
            kept += 1;
        } else {
            p.ids_dropped = p.ids_dropped.saturating_add(1);
        }
    }
    if kept == 0 {
        return Err(Hl7MsgError::MissingField);
    }
    p.id_count = u8::try_from(kept).unwrap_or(u8::MAX);
    p.ids_sent = u8::try_from(sent).unwrap_or(u8::MAX);
    if let Some(name) = s.reps(5)?.next() {
        p.family = s.text(s.comp(name, 1))?;
        p.given = s.text(s.comp(name, 2))?;
    }
    p.birth = s.time(7)?;
    p.sex = s.text(s.comp(s.first(8), 1))?;
    parse_demographics(s, &mut p);
    p.birth_unread = s.lost(7, p.birth.is_empty());
    p.sex_unread = s.lost(8, p.sex.is_empty());
    p.death_unread = s.lost(29, p.died.is_empty()) || s.lost(30, p.dead.is_empty());
    Ok(p)
}

/// The PID fields read for FHIR alone.  Lenient: see [`Seg::keep`].
fn parse_demographics(s: &Seg<'_>, p: &mut Patient) {
    let name = s.first(5);
    p.suffix = s.keep(s.comp(name, 4));
    p.name_type = s.keep(s.comp(name, 7));
    if let Some(old) = s.some_reps(5).skip(1).find(|r| s.comp(r, 7) == b"M") {
        p.old_family = s.keep(s.comp(old, 1));
        p.old_given = s.keep(s.comp(old, 2));
        p.old_until = s.keep_time(old, 13);
    }
    // Not where the patient lives: bad address, birth places, registry home.
    let lives = |r: &&[u8]| {
        !r.is_empty() && !matches!(s.comp(r, 7), b"BA" | b"N" | b"BDL" | b"BR" | b"F" | b"RH")
    };
    if let Some(a) = s.some_reps(11).find(lives) {
        p.address = s.keep_address(a);
    }
    let home = s
        .some_reps(13)
        .take(2)
        .map(|r| s.keep_phone(r, PhoneUse::Home));
    let work = s
        .some_reps(14)
        .take(1)
        .map(|r| s.keep_phone(r, PhoneUse::Work));
    let sent = home.chain(work).filter(|t| !t.value.is_empty());
    for (slot, t) in p.phones.iter_mut().zip(sent) {
        *slot = t;
    }
    for r in s.some_reps(10) {
        let code = s.comp(r, 1);
        if let Some(i) = RACES.iter().position(|(c, _)| c.as_bytes() == code) {
            p.races |= 1 << i;
        }
    }
    p.hispanic = match s.comp(s.first(22), 1) {
        b"H" | b"2135-2" => Some(true),
        b"N" | b"NH" | b"2186-5" => Some(false),
        _ => None,
    };
    p.language = s.keep(s.comp(s.first(15), 1));
    p.died = s.keep_time(s.first(29), 1);
    p.dead = s.keep(s.comp(s.first(30), 1));
}

/// [`Person::role`] of a requester OBR-16 named and ORC-12 did not.
pub const FROM_OBR: &str = "OBR-16";

/// ROL: the person joins the visit, or gives a PV1 provider a period.
fn add_role(s: &Seg<'_>, v: &mut Visit) {
    let role = match s.comp(s.first(3), 1) {
        b"AT" => "ATND",
        b"AD" => "ADM",
        b"CP" => "CON",
        b"RP" => "REF",
        _ => return,
    };
    // ROL-2: a deleted role is not one.
    if s.comp(s.first(2), 1) == b"DE" {
        return;
    }
    let mut who = s.keep_person(s.first(4), role);
    who.from = s.keep_time(s.first(5), 1);
    who.to = s.keep_time(s.first(6), 1);
    match v
        .people
        .iter_mut()
        .find(|p| p.role == role && same_person(p, &who))
    {
        Some(p) => {
            p.from = who.from;
            p.to = who.to;
        }
        None => keep_person(v, who),
    }
}

/// The same number from the same authority, or no numbers and the same name.
fn same_person(a: &Person, b: &Person) -> bool {
    let name = a.family == b.family && a.given == b.given;
    a.id == b.id && a.authority == b.authority && (name || !a.id.is_empty() && b.family.is_empty())
}

/// Past [`MAX_PEOPLE`], or with no heap, the person is not kept.
fn keep_person(v: &mut Visit, who: Person) {
    if !(who.id.is_empty() && who.family.is_empty()) {
        let _ = push_capped(&mut v.people, who, MAX_PEOPLE);
    }
}

/// MSH-4 and MSH-7 of a message [`parse`] took.
#[must_use]
pub fn source(msg: &[u8], received_unix: Option<u64>) -> Source {
    let mut out = Source {
        received_unix,
        ..Source::default()
    };
    let msh = segments(msg).next().unwrap_or(&[]);
    if let Some(s) = delims(msg).ok().and_then(|d| Seg::new(msh, d).ok()) {
        // MSH-1 is the separator, so MSH-n is piece n-1.
        out.facility = s.keep(s.comp(s.first(3), 1));
        if s.comp(s.first(3), 3) == b"ISO" {
            out.oid = s.keep(s.comp(s.first(3), 2));
        }
        out.sent = s.keep_time(s.first(6), 1);
    }
    out
}

fn parse_visit(s: &Seg<'_>) -> Result<Visit, Hl7MsgError> {
    let loc = s.first(3);
    let mut v = Visit {
        class: s.text(s.comp(s.first(2), 1))?,
        poc: s.text(s.comp(loc, 1))?,
        room: s.text(s.comp(loc, 2))?,
        bed: s.text(s.comp(loc, 3))?,
        facility: s.text(s.comp(loc, 4))?,
        visit_number: s.text(s.comp(s.first(19), 1))?,
        // Not a reason to refuse a message that was taken before the field
        // was read (2026-12-22).
        admitted: s.time(44).unwrap_or_default(),
        discharged: s.keep_time(s.first(45), 1),
        disposition: s.keep_coded(s.first(36), s.d.comp),
        reason: Coded::default(),
        people: Vec::new(),
    };
    for (n, role) in [(7, "ATND"), (8, "REF"), (9, "CON"), (17, "ADM")] {
        keep_person(&mut v, s.keep_person(s.first(n), role));
    }
    Ok(v)
}

fn parse_coded(s: &Seg<'_>, n: usize) -> Result<Coded, Hl7MsgError> {
    let f = s.first(n);
    Ok(Coded {
        code: s.text(s.comp(f, 1))?,
        text: s.text(s.comp(f, 2))?,
        system: s.text(s.comp(f, 3))?,
    })
}

fn parse_obx(s: &Seg<'_>) -> Result<Obx, Hl7MsgError> {
    let id = parse_coded(s, 3)?;
    if id.code.is_empty() && id.text.is_empty() {
        return Err(Hl7MsgError::MissingField);
    }
    let raw = s.field(5);
    let first = nth(raw, s.d.rep, 0);
    let mut value: Txt<VALUE_MAX> = Txt::new();
    let mut omitted = false;
    for (i, c) in first.split(|&b| b == s.d.comp).enumerate() {
        let r = if i > 0 { value.push(b'^') } else { Ok(()) };
        if r.and_then(|()| decode(c, s.d, &mut value)).is_err() {
            omitted = true;
            break;
        }
    }
    if omitted {
        value.clear();
    }
    value.settle(s.d.latin1);
    let mut flags: Txt<FLAGS_MAX> = Txt::new();
    for (i, rep) in s.reps(8)?.enumerate() {
        if i > 0 {
            flags.push(b',')?;
        }
        decode(s.comp(rep, 1), s.d, &mut flags)?;
    }
    flags.settle(s.d.latin1);
    Ok(Obx {
        value_type: s.text(s.comp(s.first(2), 1))?,
        id,
        value,
        value_omitted: omitted,
        value_len: u32::try_from(first.len()).unwrap_or(u32::MAX),
        value_more: first.len() < raw.len(),
        units: s.text(s.comp(s.first(6), 1))?,
        units_ucum: s.comp(s.first(6), 3).eq_ignore_ascii_case(b"UCUM"),
        range: s.text(s.first(7))?,
        flags,
        status: s.text(s.comp(s.first(11), 1))?,
        time: s.time(14)?,
    })
}

fn push_capped<T>(v: &mut Vec<T>, item: T, cap: usize) -> Result<(), Hl7MsgError> {
    if v.len() >= cap {
        return Err(Hl7MsgError::TooManyItems);
    }
    v.try_reserve(1).map_err(|_| Hl7MsgError::Oom)?;
    v.push(item);
    Ok(())
}

fn parse_adt(event: AdtEvent, body: &[&[u8]], d: Delims) -> Result<Adt, Hl7MsgError> {
    let mut patient: Option<Patient> = None;
    let mut visit: Option<Visit> = None;
    let mut event_time: Option<Txt<TS_MAX>> = None;
    // The segments of `added` never refuse the message: one that cannot be
    // read is passed over, as all of them were before 2026-12-22.
    let added = |tag: &'static [u8]| {
        body.iter()
            .filter(move |r| r.get(..3) == Some(tag))
            .filter_map(move |r| Seg::new(r, d).ok())
    };
    for raw in body {
        match raw.get(..3) {
            Some(b"EVN") if event_time.is_none() => {
                event_time = Some(Seg::new(raw, d)?.time(2)?);
            }
            Some(b"PID") => {
                if patient.is_some() {
                    return Err(Hl7MsgError::TooManyItems);
                }
                patient = Some(parse_patient(&Seg::new(raw, d)?)?);
            }
            Some(b"PV1") if visit.is_none() => {
                visit = Some(parse_visit(&Seg::new(raw, d)?)?);
            }
            _ => {}
        }
    }
    if let Some(v) = &mut visit {
        if let Some(s) = added(b"PV2").next() {
            v.reason = s.keep_coded(s.first(3), d.comp);
        }
        for s in added(b"ROL") {
            add_role(&s, v);
        }
    }
    Ok(Adt {
        event,
        event_time: event_time.unwrap_or_default(),
        patient: patient.ok_or(Hl7MsgError::MissingSegment)?,
        visit: visit.ok_or(Hl7MsgError::MissingSegment)?,
    })
}

/// Keep `v` when it says something (the later, more specific segment wins).
fn set<const N: usize>(slot: &mut Txt<N>, v: Txt<N>) {
    if !v.is_empty() {
        *slot = v;
    }
}

/// Keep `v` only where nothing is known yet.
fn fill<const N: usize>(slot: &mut Txt<N>, v: Txt<N>) {
    if slot.is_empty() {
        *slot = v;
    }
}

/// Component 4 (start date/time) of the quantity/timing field `n`.
fn tq_start(s: &Seg<'_>, n: usize) -> Result<Txt<TS_MAX>, Hl7MsgError> {
    let src = s.comp(s.first(n), 4);
    if src.len() > TS_MAX {
        return Err(Hl7MsgError::FieldTooLong);
    }
    if !src
        .iter()
        .all(|&b| b.is_ascii_digit() || b == b'.' || b == b'+' || b == b'-')
    {
        return Err(Hl7MsgError::BadValue);
    }
    s.text(src)
}

/// Keep the span only when both ends were given.
fn keep_span(o: &mut Order, from: Txt<TS_MAX>, to: Txt<TS_MAX>) {
    if !(from.is_empty() || to.is_empty()) {
        o.from = from;
        o.to = to;
    }
}

fn parse_orders(kind: OrderKind, body: &[&[u8]], d: Delims) -> Result<OrderMsg, Hl7MsgError> {
    let mut patient: Option<Patient> = None;
    let mut orders: Vec<Order> = Vec::new();
    for raw in body {
        match raw.get(..3) {
            Some(b"PID") => {
                if patient.is_some() {
                    return Err(Hl7MsgError::TooManyItems);
                }
                patient = Some(parse_patient(&Seg::new(raw, d)?)?);
            }
            Some(b"ORC") => {
                let s = Seg::new(raw, d)?;
                let control: Txt<CODED_MAX> = s.text(s.comp(s.first(1), 1))?;
                if control.is_empty() {
                    return Err(Hl7MsgError::MissingField);
                }
                let mut o = Order {
                    requester: s.keep_person(s.first(12), ""),
                    requester_phone: s.keep_phone(s.first(14), PhoneUse::Work),
                    requester_address: s.keep_address(s.first(24)),
                    control,
                    placer: s.text(s.comp(s.first(2), 1))?,
                    filler: s.text(s.comp(s.first(3), 1))?,
                    status: s.text(s.comp(s.first(5), 1))?,
                    authored: s.time(9).unwrap_or_default(),
                    scheduled: tq_start(&s, 7)?,
                    ..Order::default()
                };
                let tq = s.first(7);
                keep_span(&mut o, s.keep_time(tq, 4), s.keep_time(tq, 5));
                push_capped(&mut orders, o, MAX_ORDERS)?;
            }
            Some(b"OBR") => {
                // The OBR of the ORC before it.  An OBR with no ORC, or a
                // second OBR under one ORC, has no order to belong to here.
                let Some(o) = orders.last_mut().filter(|o| !o.has_obr) else {
                    continue;
                };
                let s = Seg::new(raw, d)?;
                if o.placer.is_empty() {
                    o.placer = s.text(s.comp(s.first(2), 1))?;
                }
                if o.filler.is_empty() {
                    o.filler = s.text(s.comp(s.first(3), 1))?;
                }
                o.service = parse_coded(&s, 4)?;
                o.requested = s.time(6)?;
                o.observed = s.time(7)?;
                o.has_obr = true;
                if o.requester.id.is_empty() && o.requester.family.is_empty() {
                    // Another field's person: ORC-14/24 are not theirs.
                    o.requester = s.keep_person(s.first(16), FROM_OBR);
                    o.requester_phone = Phone::default();
                    o.requester_address = Address::default();
                }
                o.reason = s.keep_coded(s.first(31), d.comp);
                if o.from.is_empty() {
                    let tq = s.first(27);
                    keep_span(o, s.keep_time(tq, 4), s.keep_time(tq, 5));
                }
                fill(&mut o.accession, s.text(s.comp(s.first(18), 1))?);
                fill(&mut o.procedure_id, s.text(s.comp(s.first(19), 1))?);
                fill(&mut o.step_id, s.text(s.comp(s.first(20), 1))?);
                fill(&mut o.modality, s.text(s.comp(s.first(24), 1))?);
                let at = s.time(36)?;
                if at.is_empty() {
                    fill(&mut o.scheduled, tq_start(&s, 27)?);
                } else {
                    o.scheduled = at;
                }
            }
            // The segments below belong to the order before them.
            Some(b"TQ1") => {
                if let Some(o) = orders.last_mut() {
                    let s = Seg::new(raw, d)?;
                    let at = s.time(7)?;
                    if !at.is_empty() {
                        o.scheduled = at;
                    }
                    keep_span(o, s.keep_time(s.first(7), 1), s.keep_time(s.first(8), 1));
                }
            }
            Some(b"IPC") => {
                if let Some(o) = orders.last_mut() {
                    let s = Seg::new(raw, d)?;
                    set(&mut o.accession, s.text(s.comp(s.first(1), 1))?);
                    set(&mut o.procedure_id, s.text(s.comp(s.first(2), 1))?);
                    set(&mut o.study_uid, s.text(s.comp(s.first(3), 1))?);
                    set(&mut o.step_id, s.text(s.comp(s.first(4), 1))?);
                    set(&mut o.modality, s.text(s.comp(s.first(5), 1))?);
                    set(&mut o.station_ae, s.text(s.comp(s.first(9), 1))?);
                }
            }
            Some(b"ZDS") => {
                if let Some(o) = orders.last_mut() {
                    let s = Seg::new(raw, d)?;
                    fill(&mut o.study_uid, s.text(s.comp(s.first(1), 1))?);
                }
            }
            _ => {}
        }
    }
    if orders.is_empty() {
        return Err(Hl7MsgError::MissingSegment);
    }
    Ok(OrderMsg {
        kind,
        patient,
        orders,
    })
}

fn parse_results(body: &[&[u8]], d: Delims) -> Result<ResultMsg, Hl7MsgError> {
    let mut patient: Option<Patient> = None;
    let mut reports: Vec<Report> = Vec::new();
    let mut obx_total = 0usize;
    for raw in body {
        match raw.get(..3) {
            Some(b"PID") => {
                if patient.is_some() {
                    return Err(Hl7MsgError::TooManyItems);
                }
                patient = Some(parse_patient(&Seg::new(raw, d)?)?);
            }
            Some(b"OBR") => {
                let s = Seg::new(raw, d)?;
                let sps = s.first(15);
                let kind = s.keep_coded(nth(sps, d.comp, 0), d.sub);
                let r = Report {
                    specimen: (!kind.is_empty()).then(|| Specimen {
                        kind,
                        site: s.keep_coded(nth(sps, d.comp, 3), d.sub),
                        ..Specimen::default()
                    }),
                    placer: s.text(s.comp(s.first(2), 1))?,
                    filler: s.text(s.comp(s.first(3), 1))?,
                    service: parse_coded(&s, 4)?,
                    observed: s.time(7)?,
                    status: s.text(s.comp(s.first(25), 1))?,
                    obx: Vec::new(),
                };
                push_capped(&mut reports, r, MAX_ORDERS)?;
            }
            Some(b"OBX") => {
                // An OBX with no OBR before it has no report to belong to.
                let Some(r) = reports.last_mut() else {
                    return Err(Hl7MsgError::MissingSegment);
                };
                if obx_total >= MAX_OBX {
                    return Err(Hl7MsgError::TooManyItems);
                }
                let o = parse_obx(&Seg::new(raw, d)?)?;
                push_capped(&mut r.obx, o, MAX_OBX)?;
                obx_total += 1;
            }
            Some(b"SPM") => {
                // After the OBX segments of its OBR; the first one counts.
                let sent = Seg::new(raw, d).map(|s| {
                    let ids = s.first(2);
                    let part = |n: usize| nth(nth(ids, d.comp, n), d.sub, 0);
                    let own = if part(1).is_empty() { part(0) } else { part(1) };
                    Specimen {
                        id: s.keep(own),
                        kind: s.keep_coded(s.first(4), d.comp),
                        site: s.keep_coded(s.first(8), d.comp),
                        collected: s.keep_time(s.first(17), 1),
                        condition: s.keep_coded(s.first(24), d.comp),
                        spm: true,
                    }
                });
                let free = reports
                    .last_mut()
                    .filter(|r| r.specimen.as_ref().is_none_or(|x| !x.spm));
                if let (Some(r), Ok(x)) = (free, sent) {
                    if !x.kind.is_empty() {
                        r.specimen = Some(x);
                    }
                }
            }
            _ => {}
        }
    }
    if reports.is_empty() {
        return Err(Hl7MsgError::MissingSegment);
    }
    Ok(ResultMsg { patient, reports })
}

/// What MSH-9 names, read with the message's own delimiters.  A message
/// whose MSH-2 is unusable is classified with the customary `^` so that a
/// processed type is refused (`BadEncoding`) rather than waved through.
pub fn classify(msg: &[u8]) -> Result<Kind, Hl7MsgError> {
    let msh = segments(msg).next().unwrap_or(&[]);
    match delims(msg) {
        Ok(d) => Ok(kind_of(msh, d.field, d.comp)),
        Err(e) => {
            let field = msg.get(3).copied().unwrap_or(b'|');
            match kind_of(msh, field, b'^') {
                Kind::Other => Ok(Kind::Other),
                _ => Err(e),
            }
        }
    }
}

/// Parse one unwrapped HL7 message that `hl7::parse_msh` already accepted.
///
/// `Ok(None)`: not a processed type — the caller does what it always did.
/// `Ok(Some(_))`: the typed record.  `Err(_)`: a processed type that is
/// refused; [`Hl7MsgError::ack`] gives the MSA-1 class and MSA-3 text.
pub fn parse(msg: &[u8]) -> Result<Option<Typed>, Hl7MsgError> {
    let kind = classify(msg)?;
    if kind == Kind::Other {
        return Ok(None);
    }
    let d = delims(msg)?;
    let mut body: Vec<&[u8]> = Vec::new();
    for (i, seg) in segments(msg).enumerate() {
        if i >= MAX_SEGMENTS {
            return Err(Hl7MsgError::TooManySegments);
        }
        if i == 0 {
            continue; // MSH
        }
        body.try_reserve(1).map_err(|_| Hl7MsgError::Oom)?;
        body.push(seg);
    }
    Ok(Some(match kind {
        Kind::Adt(e) => Typed::Adt(parse_adt(e, &body, d)?),
        Kind::Order(k) => Typed::Orders(parse_orders(k, &body, d)?),
        Kind::Result => Typed::Results(parse_results(&body, d)?),
        Kind::Other => return Ok(None),
    }))
}

// ── Answer to a patient query (2026-12-23) ──────────────────────────────────

/// Patients taken from one RSP^K22.
pub const MAX_FOUND: usize = 16;

#[derive(Debug, Default)]
pub struct Found {
    pub patients: Vec<Patient>,
    /// The server holds more than it sent, or more than was kept.
    pub more: bool,
}

/// Read the answer to a QBP^Q22 sent with control id and query tag `asked`
/// (`med_remote::pdq_query`) and the query's `params`.  An answer to another
/// query, a refusal, a "not found" that carries patients and a patient who is
/// not the one asked for (a server that ignored a query field) are all
/// errors: a wrong patient list is worse than none.
pub fn parse_rsp_k22(
    msg: &[u8],
    asked: &[u8],
    params: &[(&str, &str)],
) -> Result<Found, Hl7MsgError> {
    let d = delims(msg)?;
    let mut segs = segments(msg);
    let msh9 = nth(segs.next().unwrap_or(&[]), d.field, 8);
    if nth(msh9, d.comp, 0) != b"RSP" || nth(msh9, d.comp, 1) != b"K22" {
        return Err(Hl7MsgError::BadValue);
    }
    let mut found = Found::default();
    let (mut acked, mut status) = (false, None);
    for (i, seg) in segs.enumerate() {
        if i >= MAX_SEGMENTS {
            return Err(Hl7MsgError::TooManySegments);
        }
        let f = |n: usize| nth(seg, d.field, n);
        match f(0) {
            b"MSA" => {
                if f(1) != b"AA" || f(2) != asked {
                    return Err(Hl7MsgError::BadValue);
                }
                acked = true;
            }
            b"QAK" => {
                if f(1) != asked {
                    return Err(Hl7MsgError::BadValue);
                }
                status = Some(f(2) == b"OK");
                if !matches!(f(2), b"OK" | b"NF") {
                    return Err(Hl7MsgError::BadValue);
                }
                // QAK-6, hits remaining.
                found.more |= f(6).iter().any(|b| (b'1'..=b'9').contains(b));
            }
            b"DSC" => found.more |= !f(1).is_empty(),
            b"PID" => {
                if !acked || status != Some(true) {
                    return Err(Hl7MsgError::BadValue);
                }
                let s = Seg::new(seg, d)?;
                if !is_asked_for(&s, params)? {
                    return Err(Hl7MsgError::BadValue);
                }
                if found.patients.len() >= MAX_FOUND {
                    found.more = true;
                    continue;
                }
                let p = parse_patient(&s)?;
                found
                    .patients
                    .try_reserve(1)
                    .map_err(|_| Hl7MsgError::Oom)?;
                found.patients.push(p);
            }
            _ => {}
        }
    }
    if !acked || status.is_none() {
        return Err(Hl7MsgError::MissingSegment);
    }
    Ok(found)
}

/// Does this PID fit the query's id, birth date and sex?  All of PID-3 is
/// looked at, not only the ids that are kept.  Names are not compared: a
/// server may match them by sound or in another case.
fn is_asked_for(s: &Seg<'_>, params: &[(&str, &str)]) -> Result<bool, Hl7MsgError> {
    for &(k, want) in params {
        let ok = match k {
            "id" => s.reps(3)?.any(|r| {
                let id: Txt<128> = s.keep(s.comp(r, 1));
                id.show().trim().eq_ignore_ascii_case(want.trim())
            }),
            // Not sent is not different; a date may be sent in part.
            "birth" => {
                let have = s.comp(s.first(7), 1);
                let n = have.len().min(want.len());
                have.get(..n) == want.as_bytes().get(..n)
            }
            "sex" => {
                let have = s.comp(s.first(8), 1);
                have.is_empty() || have.eq_ignore_ascii_case(want.as_bytes())
            }
            _ => true,
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod rsp_tests {
    use super::*;

    fn rsp(body: &str) -> Vec<u8> {
        format!("MSH|^~\\&|MPI|H|NEXUSAI|DEVICE|20261223||RSP^K22^RSP_K21|S1|P|2.5\r{body}")
            .into_bytes()
    }

    const HEAD: &str = "MSA|AA|C1\rQAK|C1|OK||3|2|1\rQPD|IHE PDQ Query|C1|\r";

    /// 2026-12-23: what was sent and not kept is said, and still no message
    /// is refused for it.
    #[test]
    fn what_was_not_kept_is_said() {
        let read = |pid: &str| {
            let m = rsp(&format!("{HEAD}{pid}\r"));
            parse_rsp_k22(&m, b"C1", &[]).unwrap().patients.remove(0)
        };
        let with = |f7: &str, f8: &str, f29: &str, f30: &str| {
            let gap = "|".repeat(21);
            let p = read(&format!("PID|1||P1||A^B||{f7}|{f8}{gap}{f29}|{f30}"));
            (p.birth_unread, p.sex_unread, p.death_unread)
        };
        for (f7, f8, f29, f30) in [
            ("", "", "", ""),
            ("19800101", "F", "20261201", "Y"),
            ("19800101^D", "F^Female^HL70001", "", "N^No"),
            // `""` is no date for PID-7, which refuses it as before.
            ("", "\"\"", "\"\"", "\"\""),
            ("", "", "\"\"^", "\"\"^\"\""),
            ("~", "^", "^~", "&"),
        ] {
            assert_eq!(with(f7, f8, f29, f30), (false, false, false), "{f30:?}");
        }
        assert_eq!(with("^19800101", "", "", ""), (true, false, false));
        assert_eq!(with("19800101~19810101", "", "", ""), (true, false, false));
        assert_eq!(with("", "^Female", "", ""), (false, true, false));
        for (f29, f30) in [
            ("yesterday", ""),
            ("202612011200000000000000000", ""),
            ("^20261201", ""),
            ("", "DECEASED-YES"),
            ("", "^Yes"),
            ("", "\"\"^Yes"),
            ("\"\"^20261201", ""),
            ("", "N~Y"),
        ] {
            let got = with("", "", f29, f30);
            assert_eq!(got, (false, false, true), "{f29:?} {f30:?}");
        }
        let p = read("PID|1||A~~B~C~^^^X~D");
        assert_eq!((p.id_count, p.ids_sent, p.ids_dropped), (4, 6, 0));
        let p = read("PID|1||A~B~C~D~~E~F");
        assert_eq!((p.id_count, p.ids_sent, p.ids_dropped), (4, 7, 2));
    }

    #[test]
    fn found_patients_are_read_and_more_is_said() {
        let m = rsp(&format!(
            "{HEAD}PID|1||P1^^^H^MR||SMITH^ANN||19800101|F\rPID|2||P2^^^H^MR||SMITH^BO\r"
        ));
        let f = parse_rsp_k22(&m, b"C1", &[]).unwrap();
        assert_eq!(f.patients.len(), 2);
        assert_eq!(f.patients[0].given.show(), "ANN");
        assert!(f.more);
        let none = parse_rsp_k22(&rsp("MSA|AA|C1\rQAK|C1|NF\r"), b"C1", &[]).unwrap();
        assert!(none.patients.is_empty() && !none.more);
        let mut many = String::from(HEAD);
        for i in 0..20 {
            many.push_str(&format!("PID|{i}||P{i}\r"));
        }
        assert_eq!(
            parse_rsp_k22(&rsp(&many), b"C1", &[])
                .unwrap()
                .patients
                .len(),
            MAX_FOUND
        );
    }

    #[test]
    fn another_querys_answer_and_refusals_give_no_patient() {
        let pid = "PID|1||P1\r";
        for body in [
            format!("MSA|AA|C2\rQAK|C1|OK\r{pid}"),
            format!("MSA|AA|C1\rQAK|C2|OK\r{pid}"),
            format!("MSA|AE|C1\rQAK|C1|AE\r{pid}"),
            format!("MSA|AA|C1\rQAK|C1|NF\r{pid}"),
            format!("{pid}MSA|AA|C1\rQAK|C1|OK\r"),
            format!("MSA|AA|C1\r{pid}"),
            String::from("MSA|AA|C1\r"),
            String::from("QAK|C1|OK\r"),
            format!("{HEAD}PID|1||\r"),
        ] {
            assert!(parse_rsp_k22(&rsp(&body), b"C1", &[]).is_err(), "{body}");
        }
        let adt = String::from_utf8(rsp(HEAD))
            .unwrap()
            .replace("RSP^K22", "ADT^A01");
        assert!(parse_rsp_k22(adt.as_bytes(), b"C1", &[]).is_err());
    }

    #[test]
    fn a_patient_who_was_not_asked_for_refuses_the_answer() {
        let ids: Vec<String> = (0..12).map(|i| format!("X{i}^^^H")).collect();
        let m = rsp(&format!(
            "{HEAD}PID|1||{}~P1^^^H||SMITH^ANN||198001010830|F\rPID|2||P1||SMITH\r",
            ids.join("~")
        ));
        let ask = |p: &[(&str, &str)]| parse_rsp_k22(&m, b"C1", p).map(|f| f.patients.len());
        for p in [
            ("id", "P1"),
            ("id", "p1"),
            ("birth", "19800101"),
            ("sex", "F"),
        ] {
            assert_eq!(ask(&[p]).ok(), Some(2), "{p:?}");
        }
        assert_eq!(ask(&[("family", "OTHER")]).ok(), Some(2));
        for p in [
            ("id", "P2"),
            ("id", "X0"),
            ("birth", "19800102"),
            ("sex", "M"),
        ] {
            assert!(ask(&[p]).is_err(), "{p:?}");
        }
    }
}

// ── Tests (host-target only; mounted by tests/kernel_unit_tests.rs) ─────────

#[cfg(test)]
mod tests {
    use super::*;

    const MSH_ADT: &str =
        "MSH|^~\\&|ADT1|HOSP|NEXUS|ICU|20261212101500||ADT^A01^ADT_A01|M1|P|2.5.1\r";

    fn msg(mtype: &str, rest: &str) -> Vec<u8> {
        let mut m = MSH_ADT.replace("ADT^A01^ADT_A01", mtype).into_bytes();
        m.extend_from_slice(rest.as_bytes());
        m
    }

    fn adt(event: &str, rest: &str) -> Vec<u8> {
        msg(&format!("ADT^{event}"), rest)
    }

    fn typed(msg: &[u8]) -> Typed {
        parse(msg).expect("parse").expect("processed type")
    }

    /// The message as ISO 8859-1 bytes, with `set` in MSH-18.
    fn latin(set: &str, name: &str) -> Vec<u8> {
        let head = MSH_ADT.trim_end();
        format!("{head}||||||{set}\rPID|1||P1^^^H^MR||{name}||19800101|F\rPV1|1|I|W^1^A\r")
            .chars()
            .map(|c| u8::try_from(u32::from(c)).unwrap())
            .collect()
    }

    fn family(m: &[u8]) -> Txt<NAME_MAX> {
        match typed(m) {
            Typed::Adt(a) => a.patient.family.clone(),
            _ => panic!("ADT"),
        }
    }

    #[test]
    fn a_declared_latin1_message_is_kept_as_utf8() {
        for set in ["8859/1", " 8859/1 ", "8859/1~UNICODE UTF-8"] {
            let f = family(&latin(set, "M\u{fc}ller-\u{d8}\u{df}\u{a0}\u{ff}^Eva"));
            let want = "M\u{fc}ller-\u{d8}\u{df}\u{a0}\u{ff}";
            assert_eq!(f.as_str(), Some(want), "{set}");
        }
        // The escaped form is a character of the same set.
        assert_eq!(
            family(&latin("8859/1", "M\\XFC\\ller")).as_str(),
            Some("M\u{fc}ller")
        );
        // ASCII, delimiters and escapes are what they were.
        assert_eq!(family(&latin("8859/1", "A\\T\\B^C")).as_str(), Some("A&B"));
    }

    #[test]
    fn a_character_set_is_never_guessed() {
        for set in [
            "",
            "ASCII",
            "8859/15",
            "8859/2",
            "UNICODE UTF-8",
            "~8859/1",
            "8859/1x",
        ] {
            let f = family(&latin(set, "M\u{fc}ller"));
            assert_eq!((f.as_str(), f.show()), (None, "?"), "{set}");
        }
        // No MSH-18 at all.
        let f = family(&adt("A01", "PID|1||P1||M\u{fc}ller\rPV1|1|I|W^1^A\r"));
        assert_eq!(f.as_str(), Some("M\u{fc}ller"), "UTF-8 as before");
        // UTF-8 under the wrong label: neither reading is taken, and two
        // names stay two names.
        let twice = [
            "\u{c3}\u{bc}",
            "\u{c2}\u{bc}",
            "\u{c3}\u{9f}",
            "\u{e2}\u{82}\u{ac}",
        ];
        let read = twice.map(|t| family(&latin("8859/1", &format!("M{t}ller"))));
        for (i, f) in read.iter().enumerate() {
            assert_eq!((f.as_str(), f.show()), (None, "?"), "{i}");
            assert!(read[..i].iter().all(|g| g != f), "{i}");
        }
    }

    /// Windows-1252 under an ISO 8859-1 label: the field is unreadable as a
    /// whole, wherever the byte stands.
    #[test]
    fn a_control_of_the_set_leaves_the_field_unreadable() {
        for b in 0x80..=0x9F_u8 {
            for name in ["\u{fc}#", "#\u{fc}", "a#b", "#", "\u{fc}\u{df}#\u{fc}"] {
                let m: Vec<u8> = latin("8859/1", name)
                    .into_iter()
                    .map(|c| if c == b'#' { b } else { c })
                    .collect();
                let f = family(&m);
                assert_eq!((f.as_str(), f.show()), (None, "?"), "{b:02X} {name}");
            }
        }
        assert_eq!(family(&latin("8859/1", "a\\X80\\")).as_str(), None);
    }

    #[test]
    fn the_cap_counts_what_is_kept() {
        let fits = "\u{fc}".repeat(NAME_MAX / 2);
        assert_eq!(
            family(&latin("8859/1", &fits)).as_str(),
            Some(fits.as_str())
        );
        // Too long only as UTF-8: unreadable, and the message is still taken.
        let f = family(&latin("8859/1", &format!("{fits}a")));
        assert_eq!((f.as_str(), f.show()), (None, "?"));
        let twice = "\u{c3}\u{bc}".repeat(NAME_MAX / 2);
        assert_eq!(family(&latin("8859/1", &twice)).as_str(), None);
        let r = parse(&latin("8859/1", &"a".repeat(NAME_MAX + 1)));
        assert!(matches!(r, Err(Hl7MsgError::FieldTooLong)));
    }

    /// The label changes how text reads, never whether a result is taken.
    #[test]
    fn a_latin1_result_is_taken_like_any_other() {
        let head = MSH_ADT.trim_end().replace("ADT^A01^ADT_A01", "ORU^R01");
        let read = |value: &str, flags: &str| {
            let m: Vec<u8> = format!(
                "{head}||||||8859/1\rPID|1||P1^^^H^MR||M\u{fc}ller||19800101|F\r\
                 OBR|1|O1||GLU^Gr\u{f6}\u{df}e\rOBX|1|ST|GLU^Gr\u{f6}\u{df}e||{value}|\u{b5}g/l||{flags}|||F\r"
            )
            .chars()
            .map(|c| c as u8)
            .collect();
            let Typed::Results(r) = typed(&m) else {
                panic!("ORU")
            };
            r.reports[0].obx[0].clone()
        };
        let o = read("tr\u{fc}b^\u{fc}", "H~\u{fc}");
        assert_eq!(o.value.as_str(), Some("tr\u{fc}b^\u{fc}"));
        assert_eq!(o.units.as_str(), Some("\u{b5}g/l"));
        assert_eq!(o.flags.as_str(), Some("H,\u{fc}"));
        assert_eq!(o.id.text.as_str(), Some("Gr\u{f6}\u{df}e"));
        // Fits as sent, not once converted.
        let long = "\u{fc}".repeat(FLAGS_MAX);
        let o = read(&"\u{fc}".repeat(VALUE_MAX), &long);
        assert_eq!((o.value.show(), o.value_omitted), ("?", false));
        assert_eq!(o.flags.show(), "?");
        assert!(read(&"\u{fc}".repeat(VALUE_MAX + 1), "").value_omitted);
    }

    #[test]
    fn a_latin1_answer_to_a_query_is_read() {
        let m: Vec<u8> = "MSH|^~\\&|MPI|H|N|D|20261223||RSP^K22|S1|P|2.5||||||8859/1\r\
             MSA|AA|C1\rQAK|C1|OK\rPID|1||\u{c4}1^^^H||M\u{fc}ller^J\u{fc}rgen||19800101|M\r"
            .chars()
            .map(|c| c as u8)
            .collect();
        let found = parse_rsp_k22(&m, b"C1", &[("@PID.3.1", "\u{c4}1")]).unwrap();
        let p = &found.patients[0];
        let got = (p.family.as_str(), p.given.as_str());
        assert_eq!(got, (Some("M\u{fc}ller"), Some("J\u{fc}rgen")));
    }

    #[test]
    fn show_never_hands_a_control_character_to_the_console() {
        // C0 and DEL are blanked on the way in.
        let mut t: Txt<16> = Txt::new();
        for b in *b"a\x1b[2Jb\x7f" {
            t.push(b).unwrap();
        }
        assert_eq!(t.show(), "a [2Jb ");
        // C1 (here CSI, U+009B = C2 9B) is valid UTF-8: caught at display.
        let mut c1: Txt<16> = Txt::new();
        for b in [b'x', 0xC2, 0x9B, b'2', b'J'] {
            c1.push(b).unwrap();
        }
        assert!(c1.as_str().is_some());
        assert_eq!(c1.show(), "?");
        // Ordinary non-ASCII text is shown.
        let mut n: Txt<16> = Txt::new();
        for b in "Müller".bytes() {
            n.push(b).unwrap();
        }
        assert_eq!(n.show(), "Müller");
    }

    #[test]
    fn added_order_and_point_of_care_result_types_use_the_same_parsers() {
        for (mtype, kind) in [
            ("OMG^O19^OMG_O19", OrderKind::Omg),
            ("OMI^O23", OrderKind::Omi),
        ] {
            let Typed::Orders(o) = typed(&msg(
                mtype,
                "PID|1||P9\rORC|NW|PL7\rOBR|1|PL7||71020^Chest X-ray^C4\r",
            )) else {
                panic!("{mtype}: not orders")
            };
            assert_eq!(o.kind, kind);
            assert_eq!(o.orders[0].service.code.as_str(), Some("71020"));
        }
        for event in ["R30", "R31", "R32"] {
            let Typed::Results(r) = typed(&msg(
                &format!("ORU^{event}"),
                "PID|1||P9\rOBR|1|||GLU^Glucose\rOBX|1|NM|2345-7^Glucose^LN||5.4|mmol/L\r",
            )) else {
                panic!("{event}: not results")
            };
            assert_eq!(r.reports[0].obx[0].value.as_str(), Some("5.4"));
        }
        // Other ORU events and other order messages stay unprocessed.
        for other in ["ORU^R40", "OMP^O09", "ADT^A05"] {
            assert_eq!(parse(&msg(other, "PID|1||P9\r")), Ok(None), "{other}");
        }
    }

    #[test]
    fn adt_a01_fills_patient_visit_and_event() {
        let m = adt(
            "A01^ADT_A01",
            "EVN|A01|20261212101455\r\
             PID|1||MRN123^^^HOSP&1.2.3&ISO^MR~999-11^^^SSA^SS||Doe^Jane^Q||19800102|F\r\
             PV1|1|I|ICU^R12^B3^MAIN||||||||||||||||V0001^^^HOSP\r",
        );
        let Typed::Adt(a) = typed(&m) else {
            panic!("not adt")
        };
        assert_eq!(a.event, AdtEvent::A01);
        assert_eq!(a.event_time.as_str(), Some("20261212101455"));
        assert_eq!(a.patient.id_count, 2);
        assert_eq!(a.patient.ids_sent, 2);
        assert_eq!(a.patient.key().id.as_str(), Some("MRN123"));
        assert_eq!(a.patient.key().authority.as_str(), Some("HOSP"));
        assert_eq!(a.patient.key().id_type.as_str(), Some("MR"));
        assert_eq!(a.patient.ids[1].id.as_str(), Some("999-11"));
        assert_eq!(a.patient.family.as_str(), Some("Doe"));
        assert_eq!(a.patient.given.as_str(), Some("Jane"));
        assert_eq!(a.patient.birth.as_str(), Some("19800102"));
        assert_eq!(a.patient.sex.as_str(), Some("F"));
        assert_eq!(a.visit.class.as_str(), Some("I"));
        assert_eq!(a.visit.poc.as_str(), Some("ICU"));
        assert_eq!(a.visit.room.as_str(), Some("R12"));
        assert_eq!(a.visit.bed.as_str(), Some("B3"));
        assert_eq!(a.visit.facility.as_str(), Some("MAIN"));
        assert_eq!(a.visit.visit_number.as_str(), Some("V0001"));
    }

    #[test]
    fn every_listed_adt_event_is_processed_and_others_are_not() {
        for e in [
            "A01", "A02", "A03", "A04", "A06", "A07", "A08", "A11", "A12", "A13",
        ] {
            let m = adt(e, "PID|1||X1\rPV1|1|I\r");
            let Typed::Adt(a) = typed(&m) else {
                panic!("not adt")
            };
            assert_eq!(a.event.name(), e);
            assert!(a.event_time.is_empty(), "EVN is optional");
        }
        // A05 (pre-admit) and a non-ADT type: untouched, even with no PID.
        assert_eq!(parse(&adt("A05", "")), Ok(None));
        assert_eq!(
            parse(&adt("A01", "")).unwrap_err(),
            Hl7MsgError::MissingSegment
        );
        let other = MSH_ADT.replace("ADT^A01^ADT_A01", "SIU^S12");
        assert_eq!(parse(other.as_bytes()), Ok(None));
        let ack = MSH_ADT.replace("ADT^A01^ADT_A01", "ACK");
        assert_eq!(parse(ack.as_bytes()), Ok(None));
    }

    /// 2026-12-23: the OID of the assigning authority is kept beside the
    /// namespace; it is never a reason to refuse a message.
    #[test]
    fn authority_oid_is_kept() {
        fn key(cx4: &str) -> PatientId {
            let m = adt("A01^ADT_A01", &format!("PID|1||12^^^{cx4}^MR\rPV1|1|I\r"));
            let Typed::Adt(a) = typed(&m) else {
                panic!("not adt")
            };
            a.patient.key().clone()
        }
        let k = key("HOSP&1.2.3.4&ISO");
        assert_eq!(k.authority.as_str(), Some("HOSP"));
        assert_eq!(k.authority_oid.as_str(), Some("1.2.3.4"));
        let k = key("&1.2.3.4&ISO");
        assert_eq!(k.authority.as_str(), Some(""));
        assert_eq!(k.authority_oid.as_str(), Some("1.2.3.4"));
        assert!(key("HOSP&host.example&DNS").authority_oid.is_empty());
        let long = "1.".repeat(33);
        let k = key(&format!("HOSP&{long}&ISO"));
        assert!(k.authority_oid.is_empty());
        assert_eq!(k.authority.as_str(), Some("HOSP"));
        let full = "1.".repeat(32);
        let k = key(&format!("HOSP&{full}&ISO"));
        assert_eq!(k.authority_oid.as_str(), Some(full.as_str()));
        let k = key("HOSP&1.2\\X2E\\3&ISO");
        assert_eq!(k.authority_oid.as_str(), Some("1.2.3"));
        // Field `*`, component `:`, repetition `!`, subcomponent `%`; the
        // second identifier has no OID.
        let m = b"MSH*:!@%*LAB*H*N*D*20261212**ADT:A04*M2*P*2.5\r\
                  PID*1**ID7:::AUTH%1.2%ISO:MR!ID8:::OTHER:MR\r\
                  PV1*1*O\r";
        let Typed::Adt(a) = typed(m) else {
            panic!("not adt")
        };
        assert_eq!(a.patient.ids[0].authority_oid.as_str(), Some("1.2"));
        assert_eq!(a.patient.ids[1].authority.as_str(), Some("OTHER"));
        assert!(a.patient.ids[1].authority_oid.is_empty());
    }

    #[test]
    fn declared_delimiters_are_honoured() {
        // Field `*`, component `:`, repetition `!`, escape `@`, sub `%`.
        let m = b"MSH*:!@%*LAB*H*N*D*20261212**ADT:A04*M2*P*2.5\r\
                  PID*1**ID7:::AUTH%9:MR!ID8**O@S@Brien:Pat|^~\r\
                  PV1*1*O*CLINIC:R1:B1\r";
        let Typed::Adt(a) = typed(m) else {
            panic!("not adt")
        };
        assert_eq!(a.event, AdtEvent::A04);
        assert_eq!(a.patient.key().id.as_str(), Some("ID7"));
        assert_eq!(a.patient.key().authority.as_str(), Some("AUTH"));
        assert_eq!(a.patient.ids[1].id.as_str(), Some("ID8"));
        // `@S@` is the component character of THIS message; the customary
        // delimiters are plain data here.
        assert_eq!(a.patient.family.as_str(), Some("O:Brien"));
        assert_eq!(a.patient.given.as_str(), Some("Pat|^~"));
        assert_eq!(a.visit.bed.as_str(), Some("B1"));
    }

    #[test]
    fn escape_sequences_decode_and_unknown_ones_stay() {
        let m = adt(
            "A08",
            "PID|1||A\\F\\B\\S\\C\\T\\D\\R\\E\\E\\F||M\\X4142\\N^C:\\dir\\file\\.br\\x\r\
             PV1|1|I\r",
        );
        let Typed::Adt(a) = typed(&m) else {
            panic!("not adt")
        };
        assert_eq!(a.patient.key().id.as_str(), Some("A|B^C&D~E\\F"));
        assert_eq!(a.patient.family.as_str(), Some("MABN"));
        assert_eq!(a.patient.given.as_str(), Some("C:\\dir\\file x"));
    }

    #[test]
    fn control_bytes_never_reach_a_kept_field() {
        let m = adt("A01", "PID|1||ID\\X1B\\[2J||Doe\tX\rPV1|1|I\r");
        let Typed::Adt(a) = typed(&m) else {
            panic!("not adt")
        };
        assert_eq!(a.patient.key().id.as_str(), Some("ID [2J"));
        assert_eq!(a.patient.family.as_str(), Some("Doe X"));
    }

    #[test]
    fn bad_encoding_characters_refuse_a_processed_type_only() {
        // Three encoding characters, and a repeated one.
        for enc in ["^~\\", "^^\\&", "^~\\&#x", "a~\\&"] {
            let m = MSH_ADT.replace("^~\\&", enc);
            let mut m = m.into_bytes();
            m.extend_from_slice(b"PID|1||X\rPV1|1|I\r");
            assert_eq!(parse(&m).unwrap_err(), Hl7MsgError::BadEncoding, "{enc}");
            let other = String::from_utf8(m).unwrap().replace("ADT^A01", "MDM^T02");
            assert_eq!(parse(other.as_bytes()), Ok(None), "{enc}");
        }
        // Five characters (v2.7 truncation character) are fine.
        let m = MSH_ADT.replace("^~\\&", "^~\\&#");
        let mut m = m.into_bytes();
        m.extend_from_slice(b"PID|1||X\rPV1|1|I\r");
        assert!(parse(&m).is_ok());
    }

    #[test]
    fn required_segments_and_fields() {
        assert_eq!(
            parse(&adt("A01", "PID|1||X\r")).unwrap_err(),
            Hl7MsgError::MissingSegment
        );
        assert_eq!(
            parse(&adt("A01", "PV1|1|I\r")).unwrap_err(),
            Hl7MsgError::MissingSegment
        );
        // PID-3 empty, or only empty repetitions.
        for pid in ["PID|1||\r", "PID|1||~^^^AUTH\r", "PID|1\r"] {
            let m = adt("A01", &format!("{pid}PV1|1|I\r"));
            assert_eq!(parse(&m).unwrap_err(), Hl7MsgError::MissingField, "{pid}");
        }
        // A date that is not a date.
        let m = adt("A01", "EVN|A01|yesterday\rPID|1||X\rPV1|1|I\r");
        assert_eq!(parse(&m).unwrap_err(), Hl7MsgError::BadValue);
    }

    #[test]
    fn caps_refuse_instead_of_truncating() {
        // Identifier one byte over.
        let long = "I".repeat(ID_MAX + 1);
        let m = adt("A01", &format!("PID|1||{long}\rPV1|1|I\r"));
        assert_eq!(parse(&m).unwrap_err(), Hl7MsgError::FieldTooLong);
        let fits = "I".repeat(ID_MAX);
        let m = adt("A01", &format!("PID|1||{fits}\rPV1|1|I\r"));
        assert!(parse(&m).is_ok());
        // Repetitions.
        let reps = vec!["R"; MAX_REPS + 1].join("~");
        let m = adt("A01", &format!("PID|1||{reps}\rPV1|1|I\r"));
        assert_eq!(parse(&m).unwrap_err(), Hl7MsgError::TooManyRepetitions);
        let reps = vec!["R"; MAX_REPS].join("~");
        let m = adt("A01", &format!("PID|1||{reps}\rPV1|1|I\r"));
        let Typed::Adt(a) = typed(&m) else {
            panic!("not adt")
        };
        assert_eq!(usize::from(a.patient.id_count), KEEP_IDS);
        assert_eq!(usize::from(a.patient.ids_sent), MAX_REPS);
        // Fields in a segment that is read.
        let pid = format!("PID{}", "|".repeat(MAX_FIELDS + 1));
        let m = adt("A01", &format!("{pid}\rPV1|1|I\r"));
        assert_eq!(parse(&m).unwrap_err(), Hl7MsgError::TooManyFields);
        // Segments.
        let pad = "NTE|1\r".repeat(MAX_SEGMENTS);
        let m = adt("A01", &format!("PID|1||X\rPV1|1|I\r{pad}"));
        assert_eq!(parse(&m).unwrap_err(), Hl7MsgError::TooManySegments);
        let pad = "NTE|1\r".repeat(MAX_SEGMENTS - 3);
        let m = adt("A01", &format!("PID|1||X\rPV1|1|I\r{pad}"));
        assert!(parse(&m).is_ok());
        // A second patient.
        let m = adt("A01", "PID|1||X\rPV1|1|I\rPID|2||Y\r");
        assert_eq!(parse(&m).unwrap_err(), Hl7MsgError::TooManyItems);
    }

    #[test]
    fn order_messages() {
        let m = msg(
            "ORM^O01",
            "PID|1||P9\r\
             ORC|NW|PL1^LAB|FL1||SC\r\
             OBR|1|||24331-1^Lipid panel^LN||20261212080000|20261212090000\r\
             ORC|CA|PL2\r\
             ORC|NW\r\
             OBR|1|PL3|FL3|718-7^Hemoglobin^LN\r",
        );
        let Typed::Orders(o) = typed(&m) else {
            panic!("not orders")
        };
        assert_eq!(o.kind, OrderKind::Orm);
        assert_eq!(o.patient.as_ref().unwrap().key().id.as_str(), Some("P9"));
        assert_eq!(o.orders.len(), 3);
        let a = &o.orders[0];
        assert_eq!(a.control.as_str(), Some("NW"));
        assert_eq!(a.placer.as_str(), Some("PL1"));
        assert_eq!(a.filler.as_str(), Some("FL1"));
        assert_eq!(a.status.as_str(), Some("SC"));
        assert!(a.has_obr);
        assert_eq!(a.service.code.as_str(), Some("24331-1"));
        assert_eq!(a.service.text.as_str(), Some("Lipid panel"));
        assert_eq!(a.service.system.as_str(), Some("LN"));
        assert_eq!(a.requested.as_str(), Some("20261212080000"));
        assert_eq!(a.observed.as_str(), Some("20261212090000"));
        assert!(!o.orders[1].has_obr);
        assert_eq!(o.orders[1].control.as_str(), Some("CA"));
        // Placer/filler fall back to the OBR when the ORC left them empty.
        assert_eq!(o.orders[2].placer.as_str(), Some("PL3"));
        assert_eq!(o.orders[2].filler.as_str(), Some("FL3"));

        let Typed::Orders(o) = typed(&msg("OML^O21^OML_O21", "ORC|NW|P1\r")) else {
            panic!("not orders")
        };
        assert_eq!(o.kind, OrderKind::Oml);
        assert!(o.patient.is_none());

        assert_eq!(
            parse(&msg("ORM^O01", "PID|1||P9\r")).unwrap_err(),
            Hl7MsgError::MissingSegment
        );
        assert_eq!(
            parse(&msg("ORM^O01", "ORC||P1\r")).unwrap_err(),
            Hl7MsgError::MissingField
        );
        let many = "ORC|NW\r".repeat(MAX_ORDERS + 1);
        assert_eq!(
            parse(&msg("ORM^O01", &many)).unwrap_err(),
            Hl7MsgError::TooManyItems
        );
    }

    #[test]
    fn result_messages() {
        let m = msg(
            "ORU^R01^ORU_R01",
            "PID|1||PAT-123|||Doe^Jane||19800101\r\
             OBR|1|ORD-1|FIL-1|85354-9^Blood pressure panel^LN|||20260101000000||||||||||||||||||F\r\
             OBX|1|NM|8867-4^Heart rate^LN||72|/min^per minute|60-100|H~A|||F|||20260101000001\r\
             OBX|2|SN|8480-6^Systolic||<^120|mm[Hg]\r\
             OBX|3|ST|^free text only||a~b\r",
        );
        let Typed::Results(r) = typed(&m) else {
            panic!("not results")
        };
        assert_eq!(
            r.patient.as_ref().unwrap().key().id.as_str(),
            Some("PAT-123")
        );
        assert_eq!(r.reports.len(), 1);
        let rep = &r.reports[0];
        assert_eq!(rep.placer.as_str(), Some("ORD-1"));
        assert_eq!(rep.filler.as_str(), Some("FIL-1"));
        assert_eq!(rep.service.code.as_str(), Some("85354-9"));
        assert_eq!(rep.observed.as_str(), Some("20260101000000"));
        assert_eq!(rep.status.as_str(), Some("F"));
        assert_eq!(rep.obx.len(), 3);
        let x = &rep.obx[0];
        assert_eq!(x.value_type.as_str(), Some("NM"));
        assert_eq!(x.id.code.as_str(), Some("8867-4"));
        assert_eq!(x.id.text.as_str(), Some("Heart rate"));
        assert_eq!(x.id.system.as_str(), Some("LN"));
        assert_eq!(x.value.as_str(), Some("72"));
        assert!(!x.value_omitted && !x.value_more);
        assert_eq!(x.units.as_str(), Some("/min"));
        assert_eq!(x.range.as_str(), Some("60-100"));
        assert_eq!(x.flags.as_str(), Some("H,A"));
        assert_eq!(x.status.as_str(), Some("F"));
        assert_eq!(x.time.as_str(), Some("20260101000001"));
        assert_eq!(rep.obx[1].value.as_str(), Some("<^120"));
        assert_eq!(rep.obx[2].value.as_str(), Some("a"));
        assert!(rep.obx[2].value_more);
    }

    #[test]
    fn result_refusals_and_the_long_value() {
        let head = "OBR|1|||X^panel\r";
        // No OBR at all; an OBX before any OBR; an OBX with no identifier.
        assert_eq!(
            parse(&msg("ORU^R01", "PID|1||P\r")).unwrap_err(),
            Hl7MsgError::MissingSegment
        );
        assert_eq!(
            parse(&msg("ORU^R01", "OBX|1|NM|A^b||1\rOBR|1\r")).unwrap_err(),
            Hl7MsgError::MissingSegment
        );
        assert_eq!(
            parse(&msg("ORU^R01", &format!("{head}OBX|1|NM|||1\r"))).unwrap_err(),
            Hl7MsgError::MissingField
        );
        // OBX cap counts across OBR groups.
        let obx = "OBX|1|NM|A^b||1\r";
        let m = format!("{head}{}{head}{obx}", obx.repeat(MAX_OBX));
        assert_eq!(
            parse(&msg("ORU^R01", &m)).unwrap_err(),
            Hl7MsgError::TooManyItems
        );
        let m = format!("{head}{}", obx.repeat(MAX_OBX));
        assert!(parse(&msg("ORU^R01", &m)).is_ok());
        let m = head.repeat(MAX_ORDERS + 1);
        assert_eq!(
            parse(&msg("ORU^R01", &m)).unwrap_err(),
            Hl7MsgError::TooManyItems
        );
        // A value over the cap is not kept; the result is.
        let big = "Z".repeat(VALUE_MAX + 1);
        let m = format!("{head}OBX|1|TX|A^note||{big}|u\r");
        let Typed::Results(r) = typed(&msg("ORU^R01", &m)) else {
            panic!("not results")
        };
        let x = &r.reports[0].obx[0];
        assert!(x.value_omitted);
        assert!(x.value.is_empty());
        assert_eq!(x.value_len as usize, VALUE_MAX + 1);
        assert_eq!(x.units.as_str(), Some("u"));
        // Exactly at the cap is kept.
        let fits = "Z".repeat(VALUE_MAX);
        let m = format!("{head}OBX|1|TX|A^note||{fits}\r");
        let Typed::Results(r) = typed(&msg("ORU^R01", &m)) else {
            panic!("not results")
        };
        assert!(!r.reports[0].obx[0].value_omitted);
    }

    #[test]
    fn crlf_and_missing_final_cr_are_tolerated() {
        let m = adt("A01", "PID|1||X\r\nPV1|1|I|W^1^2");
        let Typed::Adt(a) = typed(&m) else {
            panic!("not adt")
        };
        assert_eq!(a.visit.bed.as_str(), Some("2"));
    }

    /// The messages the QEMU gates send must stay AA: the fuzz seed that
    /// `make test-medical-e2e` posts, and the shape `make test-medstream`
    /// posts with no reader attached.
    #[test]
    fn gate_messages_are_accepted() {
        let seed = include_bytes!("../../fuzz/corpus/hl7_parser/seed_oru_r01.bin");
        let Typed::Results(r) = typed(seed) else {
            panic!("not results")
        };
        assert_eq!(r.reports.len(), 1);
        assert_eq!(r.reports[0].obx.len(), 1);
        assert_eq!(r.reports[0].obx[0].value.as_str(), Some("72"));
        let m = b"MSH|^~\\&|HOST|LAB|NEXUS|DEV|20261206120000||ORU^R01|C1|P|2.5\rPID|1||ZZMARKERPHI\rOBR|1|||T^test\r";
        assert!(matches!(parse(m), Ok(Some(Typed::Results(_)))));
    }

    /// The device's own ORU^R01 builder and this parser must agree on where
    /// a field lives (2026-12-12: the builder wrote the status at OBX-9 and
    /// the time at OBX-12, OBR-25 at OBR-14).  Runs in the host test crate,
    /// which mounts `hl7.rs` beside this file as `kernel_hl7`.
    #[test]
    fn builder_output_round_trips() {
        use crate::kernel_hl7 as hl7;
        const T0: u64 = 1_936_779_630; // 2031-05-17T10:20:30Z
        let obs = [
            hl7::Hl7Observation {
                set_id: 1,
                value_type: "NM",
                loinc_code: "8867-4",
                loinc_name: "Heart rate",
                value: "72",
                units: "/min",
                result_status: "F",
            },
            hl7::Hl7Observation {
                set_id: 2,
                value_type: "ST",
                loinc_code: "X|1",
                loinc_name: "a^b&c",
                value: "x~y\\z",
                units: "",
                result_status: "P",
            },
        ];
        let built = hl7::build_oru_r01_at(
            &hl7::Hl7Message {
                sending_app: "NEXUSAI_OS",
                sending_facility: "ICU",
                receiving_app: "EHR",
                recv_facility: "HOSP",
                msg_control_id: "MSG-1",
                patient_id: "P12345",
                patient_last: "Doe",
                patient_first: "Jane",
                dob: "19800102",
                obs_placer_id: "ORD-9",
                obs_universal_id: "85354-9",
                obs_universal_nm: "Blood pressure",
                observations: &obs,
            },
            T0,
        );
        let Typed::Results(r) = typed(&built) else {
            panic!("not results")
        };
        let p = r.patient.as_ref().unwrap();
        assert_eq!(p.key().id.as_str(), Some("P12345"));
        assert_eq!(p.family.as_str(), Some("Doe"));
        assert_eq!(p.given.as_str(), Some("Jane"));
        assert_eq!(p.birth.as_str(), Some("19800102"));
        let rep = &r.reports[0];
        assert_eq!(rep.placer.as_str(), Some("ORD-9"));
        assert_eq!(rep.service.code.as_str(), Some("85354-9"));
        assert_eq!(rep.service.text.as_str(), Some("Blood pressure"));
        assert_eq!(rep.observed.as_str(), Some("20310517102030+0000"));
        assert_eq!(rep.status.as_str(), Some("F"));
        assert_eq!(rep.obx.len(), 2);
        let x = &rep.obx[0];
        assert_eq!(x.value_type.as_str(), Some("NM"));
        assert_eq!(x.id.code.as_str(), Some("8867-4"));
        assert_eq!(x.id.text.as_str(), Some("Heart rate"));
        assert_eq!(x.value.as_str(), Some("72"));
        assert_eq!(x.units.as_str(), Some("/min"));
        assert_eq!(x.status.as_str(), Some("F"));
        assert_eq!(x.time.as_str(), Some("20310517102030+0000"));
        assert!(x.range.is_empty() && x.flags.is_empty());
        // Delimiters in the data survive the builder's escaping.
        let y = &rep.obx[1];
        assert_eq!(y.id.code.as_str(), Some("X|1"));
        assert_eq!(y.id.text.as_str(), Some("a^b&c"));
        assert_eq!(y.value.as_str(), Some("x~y\\z"));
        assert_eq!(y.status.as_str(), Some("P"));
    }

    /// Same for the ADT builders: PID-5/7/8 and PV1-2/44 where HL7 puts
    /// them.  (PV1-3 is one escaped string in the builder, so it arrives
    /// as a point of care with a literal `^` — the builder's choice.)
    #[test]
    fn adt_builder_output_round_trips() {
        use crate::kernel_hl7 as hl7;
        let p = hl7::AdtPatient {
            sending_app: "NEXUSAI_OS",
            sending_facility: "ICU",
            receiving_app: "EHR",
            recv_facility: "HOSP",
            msg_control_id: "MSG-2",
            patient_id: "P12345",
            patient_last: "Doe",
            patient_first: "Jane",
            dob: "19800102",
            sex: "F",
            admit_date_time: "20260203040506",
            attending_doctor: "Smith",
            ward_location: "WARD3",
        };
        for (built, event) in [
            (hl7::build_adt_a01_at(&p, 1_936_779_630), AdtEvent::A01),
            (hl7::build_adt_a03_at(&p, 1_936_779_630), AdtEvent::A03),
        ] {
            let Typed::Adt(a) = typed(&built) else {
                panic!("not adt")
            };
            assert_eq!(a.event, event);
            assert_eq!(a.event_time.as_str(), Some("20310517102030+0000"));
            assert_eq!(a.patient.key().id.as_str(), Some("P12345"));
            assert_eq!(a.patient.family.as_str(), Some("Doe"));
            assert_eq!(a.patient.given.as_str(), Some("Jane"));
            assert_eq!(a.patient.birth.as_str(), Some("19800102"));
            assert_eq!(a.patient.sex.as_str(), Some("F"));
            assert_eq!(a.visit.class.as_str(), Some("I"));
            assert_eq!(a.visit.poc.as_str(), Some("WARD3"));
            let s = String::from_utf8(built).unwrap();
            let pv1 = s.split('\r').find(|x| x.starts_with("PV1")).unwrap();
            let f: Vec<&str> = pv1.split('|').collect();
            assert_eq!((f[7], f[44], f.len()), ("Smith", "20260203040506", 45));
        }
    }

    #[test]
    fn refusal_table_is_fixed_text() {
        use Hl7MsgError::*;
        let all = [
            BadEncoding,
            MissingSegment,
            MissingField,
            BadValue,
            FieldTooLong,
            TooManySegments,
            TooManyFields,
            TooManyRepetitions,
            TooManyItems,
            Oom,
        ];
        for e in all {
            let (class, text) = e.ack();
            let want = matches!(
                e,
                FieldTooLong | TooManySegments | TooManyFields | TooManyRepetitions | TooManyItems
            );
            assert_eq!(class == Refusal::Reject, want, "{e:?}");
            assert!(!text.is_empty() && text.is_ascii());
            assert!(!e.reason().contains(' '));
        }
        assert_eq!(MissingSegment.ack().1, "Required segment missing");
        assert_eq!(TooManyItems.ack().1, "Message exceeds limits");
    }

    #[test]
    fn debug_of_a_record_holds_no_content() {
        let m = adt("A01", "PID|1||SECRETID||Secretname\rPV1|1|I\r");
        let s = format!("{:?}", typed(&m));
        assert!(!s.contains("SECRET") && !s.contains("Secret"), "{s}");
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        // A small deterministic walk: truncations and byte flips of a valid
        // message, plus delimiter soup.  The assertion is "returns".
        let base = msg(
            "ORU^R01",
            "PID|1||P^^^A&B~Q||N^G||19800101|F\rOBR|1|a|b|c^d^e|||2026\rOBX|1|NM|a^b^c||1^2~3|u|r|H~L|||F|||2026\r",
        );
        for cut in 0..=base.len() {
            let _ = parse(&base[..cut]);
        }
        let mut x = 0x9E37_79B9u32;
        for _ in 0..4000 {
            let mut m = base.clone();
            for _ in 0..3 {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                let i = (x as usize) % m.len();
                m[i] = (x >> 8) as u8;
            }
            let _ = parse(&m);
            let _ = classify(&m);
        }
        let _ = parse(b"MSH");
        let _ = parse(b"");
        let _ = parse(b"MSH|^~\\&|||||||ORU^R01|||\r\\\\\\\\\\X\\X1\\OBX\rOBR\rOBX|\\");
    }
}
