//! Data classification + DLP egress policy (UCF DP-002).
//!
//! Frameworks: SOC2 CC6.7, ISO 27001 A.5.13 + A.8.10, HIPAA §164.312(c)(2) +
//!             §164.312(e)(1), IEC 81001-5-1 §5.4.5, FDA premarket §VI.D.
//!
//! ## Design
//!
//! - Every byte slice that crosses a kernel boundary may be wrapped in a
//!   `TaggedSlice`, which carries the data classification and origin tag.
//! - `egress_check(tag, sink)` is the single choke-point — it returns `Ok(())`
//!   when the sink is allowed for the classification, and `Err(DlpError)` when
//!   the kernel must block the egress.
//! - Policy:
//!     - `Public`         → all sinks allowed
//!     - `Internal`       → all sinks allowed (still subject to RBAC)
//!     - `Phi` / `Restricted` → blocked from `WebhookOut`, `LogPlain`, `Display`;
//!       allowed to `LogHashed`, `AuditLog`, `FsWrite` (`FsWrite` is allowed
//!       because the kernel is responsible for at-rest encryption, see
//!       `medimg.rs` + `key_hierarchy.rs`).
//!
//! ## Foundation only
//!
//! No integration with `python.rs` in this commit; the FFI bridge will route
//! every privileged egress through `egress_check()` in a follow-up commit.

/// Data classification tags.
///
/// Ordering forms a lattice:
/// `Public < Internal < Phi < Unknown < Restricted`.
/// `Classification::join(a, b)` returns the more sensitive of the two —
/// used by tag-propagation paths so a `Public ⊔ Phi` operation produces a
/// `Phi`-classified result rather than silently downgrading.
///
/// `Unknown` is the **fail-closed** classification used by content
/// classifiers when the payload structure does not match any positive
/// "looks-like-PHI" or "looks-like-public" pattern.  It is treated by
/// `egress_check` as at-least-as-sensitive as `Phi` — i.e. the same egress
/// sinks are blocked.  The kernel must NEVER allow `Unknown` to be webhooked
/// or logged plain; doing so would defeat the fail-closed contract and
/// leak PHI that the classifier merely failed to recognise.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Classification {
    /// Public-safe data (e.g. release notes).
    Public,
    /// Internal-only data; no PHI but should not be webhooked plain.
    Internal,
    /// Protected Health Information per HIPAA.
    Phi,
    /// Could not be confidently classified.  Treated as PHI for egress;
    /// callers MUST NOT downgrade to a less-restrictive class.
    Unknown,
    /// Highly restricted material (key material, audit hashes).
    Restricted,
}

impl Classification {
    /// Lattice join: returns the more-sensitive of the two classes.
    /// Used by tag-propagation across copy / concat / slice operations.
    #[inline]
    pub fn join(self, other: Classification) -> Classification {
        if self >= other {
            self
        } else {
            other
        }
    }

    /// Conservative content-classifier for an outbound payload (e.g. webhook
    /// JSON body).  The classifier is **fail-closed**: any payload it cannot
    /// confidently identify as plain telemetry is reported as `Phi` or
    /// `Unknown`, both of which `egress_check` blocks from the dangerous
    /// sinks.  See `Classification::Unknown` for the contract.
    ///
    /// Heuristics, in order:
    ///
    /// 1. Empty / very small payload (< 16 bytes) → `Phi`.
    /// 2. FHIR resource markers (`"resourceType":"Patient|Observation|Bundle|…"`) → `Phi`.
    /// 3. HL7 v2 segment markers (`MSH|`, `PID|`, `OBX|`, `OBR|` at start
    ///    of payload or after `\r` / `\n`) → `Phi`.
    /// 4. DICOM Tag-like patterns (`(0010,0010)`, `(0010,0020)`,
    ///    `(0008,0050)`) → `Phi`.
    /// 5. Common PHI field names (case-insensitive substring match for
    ///    `patient`, `mrn`, `diagnosis`, `medication`, `lab_value`,
    ///    `icd10`, `icd-10`, `snomed`, `loinc`, `npi`, `ssn`, `dob`,
    ///    `date_of_birth`, `medical_record`, `social_security`) → `Phi`.
    /// 6. SSN / MRN runtime patterns (re-uses `scan_for_phi`) → `Phi`.
    /// 7. JSON wrapper but no PHI markers (`{` / `[` at start) → `Unknown`
    ///    (still treated as PHI by `egress_check`).
    /// 8. Printable-ASCII telemetry-looking string (no `:` / `{` / `[`,
    ///    no control bytes other than `\n`) → `NonPhi` alias `Public`.
    /// 9. Default → `Unknown` (fail-closed).
    ///
    /// The classifier is deliberately coarse — it is the **gate**, not the
    /// last line of defence.  Callers must additionally enforce sandbox
    /// `PhiWrite` capability for the destination sink.
    pub fn for_payload(payload: &[u8]) -> Classification {
        // (1) Empty / tiny payload — not enough information to classify.
        if payload.len() < 16 {
            return Classification::Phi;
        }

        // Bound the scan window so a hostile script cannot DOS the egress
        // path with a multi-megabyte payload.  Anything past 64 KiB is
        // already on the "definitely call the full DLP service" side.
        let scan_len = payload.len().min(64 * 1024);
        let bytes = &payload[..scan_len];

        // (2) FHIR resource markers — conservative substring match for
        //     `"resourceType":` followed by an optional space and a quote.
        if has_fhir_resource_type(bytes) {
            return Classification::Phi;
        }

        // (3) HL7 v2 segment markers.
        if has_hl7_segment(bytes) {
            return Classification::Phi;
        }

        // (4) DICOM Tag-like patterns.
        if has_dicom_tag(bytes) {
            return Classification::Phi;
        }

        // (5) Common PHI field names (case-insensitive substring match).
        if has_phi_keyword(bytes) {
            return Classification::Phi;
        }

        // (6) Defer to the runtime SSN / MRN / DICOM-magic scanner — same
        //     coverage `scan_for_phi` provides for declared-Public payloads.
        if scan_for_phi(bytes) == Classification::Phi {
            return Classification::Phi;
        }

        // (7) JSON-shaped envelope with no PHI markers — classifier could
        //     not decide.  Fail closed via `Unknown`.
        let trimmed_start = leading_non_ws(bytes);
        if matches!(trimmed_start, Some(b'{' | b'[')) {
            return Classification::Unknown;
        }

        // (8) Plain telemetry: printable ASCII only, no JSON-looking
        //     punctuation.  Anything else is suspect.
        if looks_like_plain_telemetry(bytes) {
            return Classification::Public;
        }

        // (9) Default: fail closed.
        Classification::Unknown
    }
}

/// A byte slice paired with its classification.
#[derive(Clone, Copy, Debug)]
pub struct TaggedSlice<'a> {
    pub data: &'a [u8],
    pub class: Classification,
    pub origin: &'static str,
}

impl<'a> TaggedSlice<'a> {
    pub const fn new(data: &'a [u8], class: Classification, origin: &'static str) -> Self {
        Self {
            data,
            class,
            origin,
        }
    }
}

/// Kinds of egress sink the kernel can route data to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkKind {
    /// Outbound webhook / HTTP POST.
    WebhookOut,
    /// File system write.
    FsWrite,
    /// Plaintext log line (UART, console, file).
    LogPlain,
    /// Hashed log line (kernel hashes before recording).
    LogHashed,
    /// On-screen display (VGA / framebuffer).
    Display,
    /// HIPAA audit log (kernel hashes payload before storing).
    AuditLog,
}

/// Reasons the DLP policy may block an egress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DlpError {
    /// Sink is denied for the supplied classification.
    SinkDenied,
    /// PHI/Restricted requires explicit allow before webhook egress.
    UnwrappedPhi,
}

/// Single choke-point for outbound flows.  Returns `Ok(())` when the sink is
/// allowed for the slice's classification, otherwise the appropriate
/// `DlpError`.
///
/// The classification used is `tag.class.join(scan_for_phi(tag.data))` —
/// callers who declare `Public` or `Internal` cannot bypass the policy if
/// the byte stream actually contains PHI patterns.  Declared sensitivity
/// can never be downgraded by the scanner; only upgraded.
pub fn egress_check(tag: &TaggedSlice<'_>, sink: SinkKind) -> Result<(), DlpError> {
    use Classification::{Internal, Phi, Public, Restricted, Unknown};
    use SinkKind::{AuditLog, Display, FsWrite, LogHashed, LogPlain, WebhookOut};

    let effective = tag.class.join(scan_for_phi(tag.data));
    match (effective, sink) {
        // Public + Internal: all sinks allowed.
        // PHI / Unknown / Restricted: only the wrapping sinks are allowed.
        // `Unknown` is treated identically to PHI to honour the fail-closed
        // contract documented on `Classification::Unknown`.
        (Phi | Unknown | Restricted, WebhookOut) => Err(DlpError::UnwrappedPhi),
        (Phi | Unknown | Restricted, LogPlain | Display) => Err(DlpError::SinkDenied),
        // PHI / Unknown / Restricted: sinks the kernel hashes / encrypts.
        (Public | Internal, _) | (Phi | Unknown | Restricted, LogHashed | AuditLog | FsWrite) => {
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Content scanner — detect PHI patterns in untagged byte streams.
//
// The scanner returns the highest classification any pattern hits.  Used by
// `egress_check` to upgrade a declared `Public` payload that actually
// contains PHI — closes the security review's "DLP is purely declarative"
// finding.  The patterns are deliberately coarse: low-false-negative for
// well-formed PHI strings, low-false-positive on typical Public payloads
// (no decimal-only numeric runs, etc.).  Production deployments needing
// stricter detection should layer a full DLP service on top.
// ---------------------------------------------------------------------------

/// Highest classification suggested by content patterns in `data`.  Returns
/// `Public` when no pattern matches.
pub fn scan_for_phi(data: &[u8]) -> Classification {
    if data.len() >= 132 && &data[128..132] == b"DICM" {
        // DICOM File Meta Information starts at byte 128 with the magic
        // "DICM" — every DICOM-formatted byte stream therefore contains PHI
        // (patient name / study UID etc).
        return Classification::Phi;
    }
    if has_ssn_pattern(data) || has_mrn_pattern(data) {
        return Classification::Phi;
    }
    Classification::Public
}

/// `XXX-XX-XXXX` SSN pattern — three digits, dash, two digits, dash, four
/// digits.  Bounded scan: caps the inspection at the first 64 KiB so a
/// hostile script cannot DOS the egress path with very large payloads.
fn has_ssn_pattern(data: &[u8]) -> bool {
    let scan_len = data.len().min(64 * 1024);
    let bytes = &data[..scan_len];
    let mut i = 0;
    while i + 11 <= bytes.len() {
        if is_digit(bytes[i])
            && is_digit(bytes[i + 1])
            && is_digit(bytes[i + 2])
            && bytes[i + 3] == b'-'
            && is_digit(bytes[i + 4])
            && is_digit(bytes[i + 5])
            && bytes[i + 6] == b'-'
            && is_digit(bytes[i + 7])
            && is_digit(bytes[i + 8])
            && is_digit(bytes[i + 9])
            && is_digit(bytes[i + 10])
        {
            return true;
        }
        i += 1;
    }
    false
}

/// MRN heuristic: the literal token "MRN" or "mrn" followed within 8 bytes
/// by a run of ≥4 digits.  Catches `MRN: 123456`, `mrn=00112233`, etc.
fn has_mrn_pattern(data: &[u8]) -> bool {
    let scan_len = data.len().min(64 * 1024);
    let bytes = &data[..scan_len];
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let triple = &bytes[i..i + 3];
        if triple.eq_ignore_ascii_case(b"mrn") {
            // Look ahead up to 8 bytes for ≥4 consecutive digits.
            let lookahead_end = bytes.len().min(i + 3 + 12);
            let mut run = 0;
            for &b in &bytes[i + 3..lookahead_end] {
                if is_digit(b) {
                    run += 1;
                    if run >= 4 {
                        return true;
                    }
                } else if !matches!(b, b' ' | b':' | b'=' | b'#') {
                    run = 0;
                }
            }
        }
        i += 1;
    }
    false
}

#[inline]
fn is_digit(b: u8) -> bool {
    b.is_ascii_digit()
}

// ---------------------------------------------------------------------------
// `Classification::for_payload` helpers.
// ---------------------------------------------------------------------------

/// FHIR `"resourceType":"…"` detection.  Matches the literal key
/// `"resourceType"` followed by zero-or-more whitespace, a `:`, more
/// whitespace, and a quoted string starting with an ASCII upper-case letter
/// (every FHIR resource name is `Patient`, `Observation`, `Bundle`, etc).
fn has_fhir_resource_type(bytes: &[u8]) -> bool {
    let needle = b"\"resourceType\"";
    let mut i = 0;
    while i + needle.len() < bytes.len() {
        if bytes[i..i + needle.len()] == *needle {
            // Skip whitespace + colon + whitespace, then expect `"`X… .
            let mut j = i + needle.len();
            while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b':' {
                j += 1;
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t') {
                    j += 1;
                }
                if j + 1 < bytes.len() && bytes[j] == b'"' && bytes[j + 1].is_ascii_uppercase() {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// HL7 v2 segment markers.  Three-letter segment id followed by `|` either
/// at the very start of the buffer or immediately after a `\r` / `\n`.
fn has_hl7_segment(bytes: &[u8]) -> bool {
    const SEGMENTS: &[&[u8; 4]] = &[b"MSH|", b"PID|", b"OBX|", b"OBR|"];
    // Start-of-buffer.
    for seg in SEGMENTS {
        if bytes.len() >= 4 && &bytes[..4] == seg.as_slice() {
            return true;
        }
    }
    // Mid-stream.
    let mut i = 0;
    while i + 5 <= bytes.len() {
        if matches!(bytes[i], b'\r' | b'\n') {
            for seg in SEGMENTS {
                if &bytes[i + 1..i + 5] == seg.as_slice() {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// DICOM Tag patterns of the form `(GGGG,EEEE)` for known PHI tags.
fn has_dicom_tag(bytes: &[u8]) -> bool {
    const TAGS: &[&[u8; 11]] = &[
        b"(0010,0010)", // PatientName
        b"(0010,0020)", // PatientID
        b"(0008,0050)", // AccessionNumber
    ];
    if bytes.len() < 11 {
        return false;
    }
    let mut i = 0;
    while i + 11 <= bytes.len() {
        for tag in TAGS {
            if &bytes[i..i + 11] == tag.as_slice() {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Case-insensitive substring match for a list of common PHI field names.
fn has_phi_keyword(bytes: &[u8]) -> bool {
    const KEYWORDS: &[&[u8]] = &[
        b"patient",
        b"mrn",
        b"diagnosis",
        b"medication",
        b"lab_value",
        b"icd10",
        b"icd-10",
        b"snomed",
        b"loinc",
        b"npi",
        b"ssn",
        b"dob",
        b"date_of_birth",
        b"medical_record",
        b"social_security",
    ];
    for kw in KEYWORDS {
        if contains_ignore_ascii_case(bytes, kw) {
            return true;
        }
    }
    false
}

/// Linear-scan case-insensitive substring search.  ASCII-only — non-ASCII
/// bytes never match.
fn contains_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    let mut i = 0;
    while i + needle.len() <= haystack.len() {
        let mut matched = true;
        for k in 0..needle.len() {
            if !haystack[i + k].eq_ignore_ascii_case(&needle[k]) {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
        i += 1;
    }
    false
}

/// First non-whitespace byte of `bytes`, if any.
fn leading_non_ws(bytes: &[u8]) -> Option<u8> {
    for &b in bytes {
        if !matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            return Some(b);
        }
    }
    None
}

/// Heuristic: payload is plain printable-ASCII telemetry — no `:` / `{` /
/// `[`, no control bytes apart from `\n` / `\r` / `\t`.  Used to avoid
/// false-flagging `deploy_ok`, `build complete in 12.3 seconds`, etc. as
/// PHI.
fn looks_like_plain_telemetry(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    for &b in bytes {
        match b {
            b':' | b'{' | b'[' | b'}' | b']' | b'<' | b'>' => return false,
            b' '..=b'~' | b'\n' | b'\r' | b'\t' => {}
            _ => return false,
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Tests (host-runnable counterparts in tests/kernel_unit_tests.rs).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn phi(data: &[u8]) -> TaggedSlice<'_> {
        TaggedSlice::new(data, Classification::Phi, "test")
    }
    fn restricted(data: &[u8]) -> TaggedSlice<'_> {
        TaggedSlice::new(data, Classification::Restricted, "test")
    }
    fn internal(data: &[u8]) -> TaggedSlice<'_> {
        TaggedSlice::new(data, Classification::Internal, "test")
    }

    #[test]
    fn phi_egress_to_webhook_blocked() {
        assert_eq!(
            egress_check(&phi(b"x"), SinkKind::WebhookOut),
            Err(DlpError::UnwrappedPhi)
        );
    }

    #[test]
    fn phi_egress_to_audit_log_allowed() {
        assert!(egress_check(&phi(b"x"), SinkKind::AuditLog).is_ok());
    }

    #[test]
    fn internal_egress_to_log_allowed() {
        assert!(egress_check(&internal(b"x"), SinkKind::LogPlain).is_ok());
    }

    #[test]
    fn restricted_egress_to_display_blocked() {
        assert_eq!(
            egress_check(&restricted(b"x"), SinkKind::Display),
            Err(DlpError::SinkDenied)
        );
    }

    #[test]
    fn classification_lattice_join_is_max() {
        use Classification::*;
        assert_eq!(Public.join(Phi), Phi);
        assert_eq!(Phi.join(Public), Phi);
        assert_eq!(Internal.join(Phi), Phi);
        assert_eq!(Phi.join(Restricted), Restricted);
        assert_eq!(Public.join(Public), Public);
    }

    #[test]
    fn scanner_detects_ssn_in_declared_public_payload() {
        // Caller declares Public, but the bytes contain an SSN pattern —
        // egress_check must upgrade the effective class and block the sink.
        let payload = b"customer record: 123-45-6789 active";
        let tag = TaggedSlice::new(payload, Classification::Public, "test");
        assert_eq!(
            egress_check(&tag, SinkKind::WebhookOut),
            Err(DlpError::UnwrappedPhi)
        );
        assert_eq!(
            egress_check(&tag, SinkKind::LogPlain),
            Err(DlpError::SinkDenied)
        );
    }

    #[test]
    fn scanner_detects_mrn_marker() {
        let tag = TaggedSlice::new(b"MRN: 012345 admit", Classification::Public, "test");
        assert_eq!(
            egress_check(&tag, SinkKind::WebhookOut),
            Err(DlpError::UnwrappedPhi)
        );
    }

    #[test]
    fn scanner_detects_dicom_magic() {
        let mut payload = vec![0u8; 200];
        payload[128..132].copy_from_slice(b"DICM");
        let tag = TaggedSlice::new(&payload, Classification::Public, "test");
        assert_eq!(
            egress_check(&tag, SinkKind::WebhookOut),
            Err(DlpError::UnwrappedPhi)
        );
    }

    #[test]
    fn scanner_does_not_false_positive_on_plain_text() {
        let tag = TaggedSlice::new(
            b"build complete in 12.3 seconds",
            Classification::Public,
            "test",
        );
        assert!(egress_check(&tag, SinkKind::WebhookOut).is_ok());
    }
}
