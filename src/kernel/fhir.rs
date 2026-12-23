//! FHIR R4 payload builders, GraphQL engine, and on-device FHIR server routes.
//!
//! # Security &amp; Compliance
//!
//! ## SOC 2 Type 2
//! | Control    | Requirement                                   | Implementation                                              |
//! |------------|-----------------------------------------------|-------------------------------------------------------------|
//! | CC6.1      | Logical access controls / least-privilege     | All FHIR routes require mTLS client certificate (verified   |
//! |            |                                               | chain enforced by `tls.rs`) plus a per-identity scope bit   |
//! |            |                                               | checked by `session::identity_has_required_scope`.          |
//! | CC6.2      | Authentication before access                  | `require_mtls = true` on every FHIR route; 401 returned and |
//! |            |                                               | logged before the handler is invoked.                       |
//! | CC6.3      | Access removal / scope revocation             | `tls::session_is_revoked` evicts active sessions;          |
//! |            |                                               | scope policy table editable at runtime via CLI.             |
//! | CC7.2      | Anomaly / security event detection            | Every FHIR access — grant and denial — written to the       |
//! |            |                                               | tamper-evident structured audit log (logging.rs).           |
//! | CC8.1      | Change management — authorised access only    | Scope bits are provisioned via signed policy records stored |
//! |            |                                               | in `/etc/zt_cert_scopes.bin` (session.rs).                  |
//! | A1.2       | Availability — denial-of-service protection   | Rate limiter in `https.rs` (300 req/min/conn) + Slowloris   |
//! |            |                                               | guard; enforced before reaching FHIR handlers.              |
//!
//! ## HIPAA §164.312(e)(1)
//! Transmission security: TLS 1.3 ChaCha20-Poly1305 enforced by `tls.rs`.
//!
//! ## IEC 62443-4-2 CR 1.1 / CR 3.1 / CR 6.1
//! Human user identification (mTLS), communication integrity (AEAD), and audit
//! log accessibility all satisfied by the transport and logging layers.
//!
//! # FHIR scope bits (must match provisioned `scope_mask` in cert-scope policy)
//! | Constant                    | Value        | Grants                                   |
//! |-----------------------------|--------------|------------------------------------------|
//! | `SCOPE_FHIR_READ`           | `0x0001_0000` | GET /fhir/metadata, /fhir/DeviceDefinition[/<id>], |
//! |                             |              | /fhir/StructureDefinition/<profile>;       |
//! |                             |              | POST /fhir/DeviceDefinition/$validate (reads a |
//! |                             |              | posted resource, stores nothing)          |
//! | `SCOPE_FHIR_GRAPHQL`        | `0x0004_0000` | GET/POST /fhir/$graphql                  |
//! | `SCOPE_FHIR_WRITE`          | `0x0002_0000` | (reserved — write endpoints not yet added) |
//! | `SCOPE_FHIR_PATIENT_READ`   | `0x0010_0000` | GET /fhir/{Patient,Encounter,Observation,  |
//! |                             |              | ServiceRequest}[/<id>|?search] and their   |
//! |                             |              | `$validate` (`fhir_uscore_svc`, PATIENT DATA) |

extern crate alloc;
use crate::kernel::{audit, crypto, fhir_profile, https, logging, metrics};
use alloc::string::String;
use alloc::vec::Vec;

/// Emit a HIPAA / SOC2 audit event for a FHIR builder invocation.
///
/// `data_hash` is the CRC32 of the JSON OUTPUT (which has already been
/// JSON-escaped by `JsonWriter`) — never the raw input PHI.  Hashing the
/// escaped output gives investigators a reproducible fingerprint of what
/// left the device boundary without admitting raw PHI bytes into the audit
/// chain itself.
#[inline]
fn audit_fhir_build(resource: &'static str, output: &[u8]) {
    audit::AUDIT_LOG.log(audit::AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: audit::AuditAction::DataExport,
        resource,
        result: audit::AuditResult::Success,
        data_hash: crypto::crc32(output),
        prev_entry_hash: [0u8; 32],
    });
}

// ─── FHIR access-control scope bitmasks ──────────────────────────────────────
//
// Bits live in the upper 32 bits of the 64-bit scope mask so they do not
// collide with other kernel service scope bits (allocated in the lower bytes).

/// Read scope: /fhir/metadata and /fhir/DeviceDefinition.
pub const SCOPE_FHIR_READ: u64 = 0x0000_0000_0001_0000;
/// GraphQL scope: GET and POST /fhir/$graphql.
pub const SCOPE_FHIR_GRAPHQL: u64 = 0x0000_0000_0004_0000;
/// Write scope: reserved for future mutation endpoints.
pub const SCOPE_FHIR_WRITE: u64 = 0x0000_0000_0002_0000;
/// Patient data over FHIR (`fhir_uscore_svc`): the census, orders and
/// results the HL7 listener keeps and the 11073 measurements.  Its own bit
/// (20; 19 is `session::SCOPE_DICOM_QUERY`) because `SCOPE_FHIR_READ` was
/// granted to clients for the device's own description only - widening
/// what an already-issued grant reads would hand them patient data nobody
/// decided to give (2026-12-12).
pub const SCOPE_FHIR_PATIENT_READ: u64 = 0x0000_0000_0010_0000;

/// `rest.resource` entries (JSON objects, comma-separated) another module
/// registered routes for.  Set once at boot by `fhir_uscore_svc::register`
/// after its routes are in; the statement must list only routes that exist.
/// A leaked allocation behind an atomic pointer rather than a lock: this
/// file is also built by the host test and fuzz crates, which have no
/// `spin`.
static EXTRA_RESOURCES: core::sync::atomic::AtomicPtr<Vec<u8>> =
    core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

/// Add `rest.resource` entries to the CapabilityStatement (first call wins).
pub fn capability_add_resources(json_objects: Vec<u8>) {
    use core::sync::atomic::Ordering;
    let fresh = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(json_objects));
    if EXTRA_RESOURCES
        .compare_exchange(
            core::ptr::null_mut(),
            fresh,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        // Safety: `fresh` came from `Box::into_raw` just above and was not
        // published (the exchange failed), so this is its only owner.
        drop(unsafe { alloc::boxed::Box::from_raw(fresh) });
    }
}

fn extra_resources() -> &'static [u8] {
    let p = EXTRA_RESOURCES.load(core::sync::atomic::Ordering::Acquire);
    // Safety: non-null only after `capability_add_resources` published a
    // `Box` it never frees or mutates again; it lives for the whole run.
    unsafe { p.as_ref() }.map_or(&[], Vec::as_slice)
}

/// The hospital's OAuth addresses (authorize, token) while the device checks
/// its access tokens, else `None`.
pub type SmartSource = fn() -> Option<(Option<String>, String)>;

/// Set once at boot by `fhir_uscore_svc::register`; the same kind of pointer
/// as [`EXTRA_RESOURCES`], for the same reason.  A function, because the
/// answer changes when an Admin loads a file or uses the switch.
static SMART_SOURCE: core::sync::atomic::AtomicPtr<SmartSource> =
    core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

pub fn set_smart_source(source: &'static SmartSource) {
    SMART_SOURCE.store(
        core::ptr::from_ref(source).cast_mut(),
        core::sync::atomic::Ordering::Release,
    );
}

fn smart_addresses() -> Option<(Option<String>, String)> {
    let p = SMART_SOURCE.load(core::sync::atomic::Ordering::Acquire);
    // Safety: null, or a `&'static` stored by `set_smart_source`; nothing
    // ever writes through the pointer.
    unsafe { p.as_ref() }.and_then(|source| source())
}

// ─── Content format ────────────────────────────────────────────────────────────

// `ContentFormat` (webhook payload MIME taxonomy) moved to `kernel::webhook`
// in 2026-09 when this module became `fhir-r4`-gated: `webhook` compiles in
// every configuration and must not depend on a medical-feature module.

// ─── Private JSON writer ───────────────────────────────────────────────────────

/// Minimal allocating JSON builder for `no_std + alloc`.
///
/// Methods manage commas automatically via an internal `needs_comma` flag.
/// After `obj_start`/`arr_start`, the first value written will have no leading comma.
/// After any value (`field_str`, `obj_end`, `arr_end`, `number_or_quoted`), the
/// next value will receive a leading comma.
struct JsonWriter {
    buf: Vec<u8>,
    needs_comma: bool,
}

impl JsonWriter {
    fn new() -> Self {
        JsonWriter {
            buf: Vec::new(),
            needs_comma: false,
        }
    }

    fn comma_if_needed(&mut self) {
        if self.needs_comma {
            self.buf.push(b',');
        }
    }

    /// Write a JSON-encoded `"..."` string value with full RFC 8259 §7 escaping.
    ///
    /// All bytes in `0x00..=0x1F` MUST be escaped per RFC 8259; raw control
    /// bytes inside a JSON string are illegal and produce malformed output.
    /// We emit the named two-char escapes (`\"`, `\\`, `\b`, `\f`, `\n`, `\r`,
    /// `\t`) where they exist and the six-char `\u00XX` form for every other
    /// C0 control byte.  `0x7F` (DEL) is also escaped — it is technically
    /// legal in a JSON string but interoperates poorly and may confuse
    /// downstream parsers.
    fn write_quoted(&mut self, s: &str) {
        self.buf.push(b'"');
        for &b in s.as_bytes() {
            match b {
                b'"' => self.buf.extend_from_slice(b"\\\""),
                b'\\' => self.buf.extend_from_slice(b"\\\\"),
                b'\n' => self.buf.extend_from_slice(b"\\n"),
                b'\r' => self.buf.extend_from_slice(b"\\r"),
                b'\t' => self.buf.extend_from_slice(b"\\t"),
                0x08 => self.buf.extend_from_slice(b"\\b"),
                0x0C => self.buf.extend_from_slice(b"\\f"),
                0x00..=0x1F => {
                    // \u00XX form for any other C0 control byte
                    self.buf.extend_from_slice(b"\\u00");
                    let hi = b >> 4;
                    let lo = b & 0x0F;
                    self.buf
                        .push(if hi < 10 { b'0' + hi } else { b'a' + hi - 10 });
                    self.buf
                        .push(if lo < 10 { b'0' + lo } else { b'a' + lo - 10 });
                }
                0x7F => self.buf.extend_from_slice(b"\\u007f"),
                _ => self.buf.push(b),
            }
        }
        self.buf.push(b'"');
    }

    /// Start a JSON object `{`.  Preceding comma written if needed.
    fn obj_start(&mut self) {
        self.comma_if_needed();
        self.buf.push(b'{');
        self.needs_comma = false;
    }

    /// End a JSON object `}`.
    fn obj_end(&mut self) {
        self.buf.push(b'}');
        self.needs_comma = true;
    }

    /// Start a JSON array `[`.  Preceding comma written if needed.
    fn arr_start(&mut self) {
        self.comma_if_needed();
        self.buf.push(b'[');
        self.needs_comma = false;
    }

    /// End a JSON array `]`.
    fn arr_end(&mut self) {
        self.buf.push(b']');
        self.needs_comma = true;
    }

    /// Write `"key":"value"` pair.  Preceding comma written if needed.
    fn field_str(&mut self, key: &str, value: &str) {
        self.comma_if_needed();
        self.write_quoted(key);
        self.buf.push(b':');
        self.write_quoted(value);
        self.needs_comma = true;
    }

    /// Write `"key":` and prepare for an immediately-following value
    /// (`obj_start`, `arr_start`, or `raw_val`).  Preceding comma included.
    fn key(&mut self, k: &str) {
        self.comma_if_needed();
        self.write_quoted(k);
        self.buf.push(b':');
        self.needs_comma = false;
    }

    /// Write a numeric JSON value SAFELY.  If `v` is a well-formed JSON number
    /// it is emitted raw (FHIR `valueQuantity.value` etc. MUST be a JSON
    /// number); otherwise `v` is untrusted / malformed and is emitted as a
    /// fully-escaped quoted string via `write_quoted`.  Either way the output
    /// stays valid JSON and the value can NEVER break out of its position to
    /// inject sibling fields or forge resources.  This replaces the former
    /// unquoted `raw_val`, which a sandboxed `_fhir.build_observation` call
    /// could feed `0,"subject":{"reference":"Patient/9999"},"x":"` to forge a
    /// FHIR Observation that was then signed and shipped off-device.
    fn number_or_quoted(&mut self, v: &str) {
        if is_json_number(v) {
            self.buf.extend_from_slice(v.as_bytes());
        } else {
            self.write_quoted(v);
        }
        self.needs_comma = true;
    }

    fn build(self) -> Vec<u8> {
        self.buf
    }
}

/// True iff `s` is a well-formed JSON number per RFC 8259 §6:
///   `[ "-" ] ( "0" / digit1-9 *digit ) [ "." 1*digit ] [ ("e"/"E") [sign] 1*digit ]`
/// No surrounding whitespace, no leading `+`, no trailing junk.  Used to gate
/// `number_or_quoted` so only validated numerics are emitted unquoted; anything
/// else (incl. an injection payload like `0,"subject":…`) fails here and is
/// safely quoted instead.  Mirrored by `fhir_is_json_number_tests` in the host
/// test crate — keep in sync.
fn is_json_number(s: &str) -> bool {
    let b = s.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    if i < n && b[i] == b'-' {
        i += 1;
    }
    // Integer part: a lone "0", or a 1-9 digit followed by any digits.
    if i >= n {
        return false;
    }
    if b[i] == b'0' {
        i += 1;
    } else if b[i].is_ascii_digit() {
        while i < n && b[i].is_ascii_digit() {
            i += 1;
        }
    } else {
        return false;
    }
    // Optional fraction: '.' then >=1 digit.
    if i < n && b[i] == b'.' {
        i += 1;
        let start = i;
        while i < n && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    // Optional exponent: e/E, optional sign, >=1 digit.
    if i < n && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < n && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < n && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == n
}

// ─── Public types ─────────────────────────────────────────────────────────────

/// A FHIR R4 Observation resource (vital sign, lab result, or device measurement).
pub struct FhirObservation<'a> {
    /// Resource identifier, e.g. `"obs-001"`.
    pub id: &'a str,
    /// Subject reference, e.g. `"Patient/12345"`.
    pub patient_ref: &'a str,
    /// Terminology system for the code, e.g. `"http://loinc.org"`.
    pub code_system: &'a str,
    /// LOINC/SNOMED code identifying the measurement, e.g. `"85354-9"`.
    pub code: &'a str,
    /// Human-readable display name for `code`, e.g. `"Blood pressure"`.
    pub display: &'a str,
    /// Numeric value as a pre-formatted decimal string, e.g. `"120.5"`.
    ///
    /// Using `&str` avoids `f32` → string formatting in `no_std`.
    pub value: &'a str,
    /// Unit display string, e.g. `"mmHg"`.
    pub unit: &'a str,
    /// UCUM unit code, e.g. `"mm[Hg]"`.
    pub unit_code: &'a str,
    /// Observation status: `"final"`, `"preliminary"`, or `"amended"`.
    pub status: &'a str,
}

/// A FHIR R4 Bundle that wraps one or more Observations.
pub struct FhirBundle<'a> {
    /// Bundle resource identifier.
    pub id: &'a str,
    /// Observations to embed as `entry.resource` elements.
    pub entries: &'a [FhirObservation<'a>],
}

// ─── Builders ─────────────────────────────────────────────────────────────────
//
// HIPAA §164.312(b) audit-log coverage status:
//   ✅ build_observation        — DataExport / "fhir_build_observation"
//   ✅ build_bundle             — DataExport / "fhir_build_bundle"
//   ✅ gql_build_response       — DataExport / "fhir_graphql_response" (or
//                                 "fhir_graphql_error" on the unknown-resource
//                                 path).  Covers all GraphQL-mediated egress.
//
// TODO(audit): the following resource builders embed identifiers / device
// metadata but do NOT yet emit a builder-level audit event.  They are still
// covered indirectly by the route-handler `logging::log_auth` calls in
// `fhir_*_route` and the FFI sandbox check in `python.rs`, but a builder-level
// `DataExport` event is the proper place per the threat model:
//   - build_patient
//   - build_device
//   - build_device_metric
//   - build_device_definition
//   - build_capability_statement (no PHI; lowest priority)
//
// These can be wired up in a follow-up pass with the same `audit_fhir_build`
// helper used by `build_observation` / `build_bundle`.

/// Build a FHIR R4 Observation JSON payload.
///
/// Output is valid `application/fhir+json` per HL7 FHIR R4 §11.4.
/// The `value` field must be a pre-formatted decimal string (e.g. `"120.5"`).
///
/// HIPAA §164.312(b) / SOC2 CC7.2 — every Observation build is recorded
/// to the tamper-evident audit log as a `DataExport` event.  The hash is
/// taken over the ESCAPED JSON output (never raw PHI input).
pub fn build_observation(obs: &FhirObservation<'_>) -> Vec<u8> {
    let mut w = JsonWriter::new();
    w.obj_start();
    w.field_str("resourceType", "Observation");
    w.field_str("id", obs.id);
    w.field_str("status", obs.status);

    // "code" → coding array
    w.key("code");
    w.obj_start();
    w.key("coding");
    w.arr_start();
    w.obj_start();
    w.field_str("system", obs.code_system);
    w.field_str("code", obs.code);
    w.field_str("display", obs.display);
    w.obj_end();
    w.arr_end();
    w.obj_end();

    // "subject" reference
    w.key("subject");
    w.obj_start();
    w.field_str("reference", obs.patient_ref);
    w.obj_end();

    // "valueQuantity"
    w.key("valueQuantity");
    w.obj_start();
    w.key("value");
    w.number_or_quoted(obs.value);
    w.field_str("unit", obs.unit);
    w.field_str("system", "http://unitsofmeasure.org");
    w.field_str("code", obs.unit_code);
    w.obj_end();

    w.obj_end(); // close root object
    let out = w.build();
    audit_fhir_build("fhir_build_observation", &out);
    out
}

/// Build a FHIR R4 Bundle JSON payload containing one or more Observations.
///
/// Bundle type is `"transaction"`.  Each Observation is wrapped as
/// `{"resource": <Observation>}` in the `entry` array.
///
/// HIPAA §164.312(b) / SOC2 CC7.2 — every Bundle build is recorded to the
/// tamper-evident audit log as a `DataExport` event (in addition to the
/// per-Observation events emitted by `build_observation`).  The bundle-level
/// hash is taken over the ESCAPED JSON output.
pub fn build_bundle(bundle: &FhirBundle<'_>) -> Vec<u8> {
    // Pre-serialise each observation so we can embed already-built bytes.
    let mut obs_jsons: Vec<Vec<u8>> = Vec::new();
    for obs in bundle.entries {
        obs_jsons.push(build_observation(obs));
    }

    let mut w = JsonWriter::new();
    w.obj_start();
    w.field_str("resourceType", "Bundle");
    w.field_str("id", bundle.id);
    w.field_str("type", "transaction");

    w.key("entry");
    w.arr_start();
    for obs_json in &obs_jsons {
        // Each entry: {"resource": <obs_json>}
        w.comma_if_needed();
        w.buf.extend_from_slice(b"{\"resource\":");
        w.buf.extend_from_slice(obs_json);
        w.buf.push(b'}');
        w.needs_comma = true;
    }
    w.arr_end();

    w.obj_end();
    let out = w.build();
    audit_fhir_build("fhir_build_bundle", &out);
    out
}

// ─── FHIR R4 Patient resource ─────────────────────────────────────────────────

/// A FHIR R4 Patient resource (demographics).
pub struct FhirPatient<'a> {
    /// Resource identifier, e.g. `"pat-001"`.
    pub id: &'a str,
    /// Administrative gender: `"male"`, `"female"`, `"other"`, or `"unknown"`.
    pub gender: &'a str,
    /// Birth date in FHIR format, e.g. `"1990-01-15"`.
    pub birth_date: &'a str,
    /// Family (last) name.
    pub family: &'a str,
    /// Given (first) name.
    pub given: &'a str,
    /// Identifier system URI, e.g. `"urn:oid:2.16.840.1.113883.4.1"` (SSN).
    pub identifier_system: &'a str,
    /// Identifier value, e.g. MRN or SSN.
    pub identifier_value: &'a str,
}

/// Build a FHIR R4 Patient JSON payload.
pub fn build_patient(p: &FhirPatient<'_>) -> Vec<u8> {
    let mut w = JsonWriter::new();
    w.obj_start();
    w.field_str("resourceType", "Patient");
    w.field_str("id", p.id);

    // identifier
    w.key("identifier");
    w.arr_start();
    w.obj_start();
    w.key("system");
    w.write_quoted(p.identifier_system);
    w.needs_comma = true;
    w.field_str("value", p.identifier_value);
    w.obj_end();
    w.arr_end();

    // name
    w.key("name");
    w.arr_start();
    w.obj_start();
    w.field_str("family", p.family);
    w.key("given");
    w.arr_start();
    w.comma_if_needed();
    w.write_quoted(p.given);
    w.needs_comma = true;
    w.arr_end();
    w.obj_end();
    w.arr_end();

    w.field_str("gender", p.gender);
    w.field_str("birthDate", p.birth_date);

    w.obj_end();
    w.build()
}

// ─── FHIR R4 Device resource ──────────────────────────────────────────────────

/// A FHIR R4 Device resource (medical device or sensor).
pub struct FhirDevice<'a> {
    /// Resource identifier.
    pub id: &'a str,
    /// Device identifier value (e.g. UDI or serial number).
    pub identifier: &'a str,
    /// Device type code (SNOMED CT or local code).
    pub type_code: &'a str,
    /// Coding system for type, e.g. `"http://snomed.info/sct"`.
    pub type_system: &'a str,
    /// Human-readable type display.
    pub type_display: &'a str,
    /// Subject reference, e.g. `"Patient/pat-001"`.
    pub patient_ref: &'a str,
    /// Friendly device name.
    pub device_name: &'a str,
}

/// Build a FHIR R4 Device JSON payload.
pub fn build_device(d: &FhirDevice<'_>) -> Vec<u8> {
    let mut w = JsonWriter::new();
    w.obj_start();
    w.field_str("resourceType", "Device");
    w.field_str("id", d.id);

    // identifier
    w.key("identifier");
    w.arr_start();
    w.obj_start();
    w.field_str("value", d.identifier);
    w.obj_end();
    w.arr_end();

    // type
    w.key("type");
    w.obj_start();
    w.key("coding");
    w.arr_start();
    w.obj_start();
    w.field_str("system", d.type_system);
    w.field_str("code", d.type_code);
    w.field_str("display", d.type_display);
    w.obj_end();
    w.arr_end();
    w.obj_end();

    // deviceName
    w.key("deviceName");
    w.arr_start();
    w.obj_start();
    w.field_str("name", d.device_name);
    w.field_str("type", "user-friendly-name");
    w.obj_end();
    w.arr_end();

    // patient reference
    w.key("patient");
    w.obj_start();
    w.field_str("reference", d.patient_ref);
    w.obj_end();

    w.obj_end();
    w.build()
}

// ─── FHIR R4 DeviceMetric resource ────────────────────────────────────────────

/// A FHIR R4 DeviceMetric resource (describes a measurement capability).
pub struct FhirDeviceMetric<'a> {
    pub id: &'a str,
    /// Reference to the parent Device, e.g. `"Device/dev-001"`.
    pub device_ref: &'a str,
    /// LOINC/MDC code for the metric.
    pub code: &'a str,
    pub code_system: &'a str,
    pub code_display: &'a str,
    /// UCUM unit code, e.g. `"mm[Hg]"`.
    pub unit_code: &'a str,
    /// Metric category: `"measurement"`, `"setting"`, or `"calculation"`.
    pub category: &'a str,
}

/// Build a FHIR R4 DeviceMetric JSON payload.
pub fn build_device_metric(m: &FhirDeviceMetric<'_>) -> Vec<u8> {
    let mut w = JsonWriter::new();
    w.obj_start();
    w.field_str("resourceType", "DeviceMetric");
    w.field_str("id", m.id);

    w.key("type");
    w.obj_start();
    w.key("coding");
    w.arr_start();
    w.obj_start();
    w.field_str("system", m.code_system);
    w.field_str("code", m.code);
    w.field_str("display", m.code_display);
    w.obj_end();
    w.arr_end();
    w.obj_end();

    w.key("unit");
    w.obj_start();
    w.key("coding");
    w.arr_start();
    w.obj_start();
    w.field_str("system", "http://unitsofmeasure.org");
    w.field_str("code", m.unit_code);
    w.obj_end();
    w.arr_end();
    w.obj_end();

    w.key("source");
    w.obj_start();
    w.field_str("reference", m.device_ref);
    w.obj_end();

    w.field_str("category", m.category);

    w.obj_end();
    w.build()
}

// ─── FHIR R4 DeviceDefinition resource ───────────────────────────────────────

/// A FHIR R4 DeviceDefinition resource (device model/specification).
pub struct FhirDeviceDefinition<'a> {
    pub id: &'a str,
    pub manufacturer: &'a str,
    pub model_number: &'a str,
    pub version: &'a str,
    pub type_system: &'a str,
    pub type_code: &'a str,
    pub type_display: &'a str,
    pub device_name: &'a str,
    pub safety: &'a str,
}

/// Build a FHIR R4 DeviceDefinition JSON payload that claims no profile.
pub fn build_device_definition(d: &FhirDeviceDefinition<'_>) -> Vec<u8> {
    build_device_definition_profiled(d, None)
}

/// Build a FHIR R4 DeviceDefinition, optionally declaring the profile it
/// conforms to in `meta.profile`.  Only declare a profile the resource has
/// been checked against (`fhir_profile::check_device_definition`).
pub fn build_device_definition_profiled(
    d: &FhirDeviceDefinition<'_>,
    profile: Option<&str>,
) -> Vec<u8> {
    let mut w = JsonWriter::new();
    w.obj_start();
    w.field_str("resourceType", "DeviceDefinition");
    w.field_str("id", d.id);

    if let Some(url) = profile {
        w.key("meta");
        w.obj_start();
        w.key("profile");
        w.arr_start();
        w.write_quoted(url);
        w.needs_comma = true;
        w.arr_end();
        w.obj_end();
    }

    w.key("manufacturerString");
    w.write_quoted(d.manufacturer);
    w.needs_comma = true;

    w.field_str("modelNumber", d.model_number);

    // R4 (4.0.1): `version` is `0..* string`.  The `[{"value": ...}]` form
    // emitted here until 2026-12-12 is the R5 backbone element and is not
    // valid R4; the profile validator caught it on the device's own resource.
    w.key("version");
    w.arr_start();
    w.write_quoted(d.version);
    w.needs_comma = true;
    w.arr_end();

    w.key("type");
    w.obj_start();
    w.key("coding");
    w.arr_start();
    w.obj_start();
    w.field_str("system", d.type_system);
    w.field_str("code", d.type_code);
    w.field_str("display", d.type_display);
    w.obj_end();
    w.arr_end();
    w.obj_end();

    w.key("deviceName");
    w.arr_start();
    w.obj_start();
    w.field_str("name", d.device_name);
    w.field_str("type", "model-name");
    w.obj_end();
    w.arr_end();

    w.key("safety");
    w.arr_start();
    w.obj_start();
    // Text, not a coding: the code system named here until 2026-12-22
    // (`.../CodeSystem/device-safety`) does not exist (HL7 validator).
    w.field_str("text", d.safety);
    w.obj_end();
    w.arr_end();

    w.obj_end();
    w.build()
}

/// Build the CapabilityStatement for the on-device FHIR endpoint.
///
/// It states only what the routes below really do.  Until 2026-12-12 it
/// advertised `read` and `search-type` on Observation, Patient, Device and
/// DeviceMetric, none of which has a route: a client that trusted the
/// statement got 404s.  It also carried `format` as a string (it is a
/// list) and, as `kind = instance`, lacked the `implementation` element
/// the base specification requires for an instance statement.
pub fn build_capability_statement() -> Vec<u8> {
    capability_statement(extra_resources(), smart_addresses().as_ref())
}

/// [`build_capability_statement`] over what other modules registered:
/// `extra` = `rest.resource` entries, `smart` = the hospital's OAuth
/// addresses.
#[must_use]
pub fn capability_statement(extra: &[u8], smart: Option<&(Option<String>, String)>) -> Vec<u8> {
    let mut w = JsonWriter::new();
    w.obj_start();
    w.field_str("resourceType", "CapabilityStatement");
    w.field_str("status", "active");
    w.field_str("date", "2026-12-22");
    w.field_str("kind", "instance");

    if !extra.is_empty() {
        // The US Core server claim (owner decision 2026-12-22): made by a
        // build that serves the patient-data types, a self-declaration.
        // What it does not cover is said in `rest.documentation` below.
        w.key("instantiates");
        w.arr_start();
        w.write_quoted("http://hl7.org/fhir/us/core/CapabilityStatement/us-core-server");
        w.needs_comma = true;
        w.arr_end();
    }

    w.key("implementation");
    w.obj_start();
    w.field_str(
        "description",
        "NexusAI OS on-device FHIR endpoint (read-only, mutual TLS)",
    );
    w.obj_end();

    w.field_str("fhirVersion", "4.0.1");

    w.key("format");
    w.arr_start();
    w.write_quoted("application/fhir+json");
    w.needs_comma = true;
    w.arr_end();

    w.key("rest");
    w.arr_start();
    w.obj_start();
    w.field_str("mode", "server");
    if !extra.is_empty() {
        w.field_str(
            "documentation",
            "US Core 6.1.0, declared by the manufacturer and not certified. \
             Read-only. Elements the sending system did not state are left out. \
             A search page may hold fewer entries than _count; follow the next link.",
        );
        w.key("security");
        w.obj_start();
        match smart {
            None => w.field_str(
                "description",
                "Access is by mutual TLS with a client certificate that holds the \
                 patient-read permission. SMART App Launch is not offered.",
            ),
            // 2026-12-23.  The device only checks the hospital's tokens: say
            // whose server the sign-in and the launch are.
            Some((authorize, token)) => {
                w.key("extension");
                w.arr_start();
                w.obj_start();
                w.field_str(
                    "url",
                    "http://fhir-registry.smarthealthit.org/StructureDefinition/oauth-uris",
                );
                w.key("extension");
                w.arr_start();
                let authorize = authorize.as_ref().map(|a| ("authorize", a));
                for (name, uri) in authorize.into_iter().chain([("token", token)]) {
                    w.obj_start();
                    w.field_str("url", name);
                    w.field_str("valueUri", uri);
                    w.obj_end();
                }
                w.arr_end();
                w.obj_end();
                w.arr_end();
                w.key("service");
                w.arr_start();
                w.obj_start();
                w.key("coding");
                w.arr_start();
                w.obj_start();
                w.field_str(
                    "system",
                    "http://terminology.hl7.org/CodeSystem/restful-security-service",
                );
                w.field_str("code", "SMART-on-FHIR");
                w.obj_end();
                w.arr_end();
                w.obj_end();
                w.arr_end();
                w.field_str(
                    "description",
                    "Access is by mutual TLS with a client certificate that holds the \
                     patient-read permission. The clients the hospital names also present an \
                     access token from its authorization server. SMART App Launch itself is a \
                     service of the hospital's server.",
                );
            }
        }
        w.obj_end();
    }

    w.key("resource");
    w.arr_start();

    w.obj_start();
    w.field_str("type", "DeviceDefinition");
    w.key("supportedProfile");
    w.arr_start();
    w.write_quoted(fhir_profile::PROFILE_URL);
    w.needs_comma = true;
    w.arr_end();
    w.key("interaction");
    w.arr_start();
    w.obj_start();
    w.field_str("code", "read");
    w.obj_end();
    w.arr_end();
    w.key("operation");
    w.arr_start();
    w.obj_start();
    w.field_str("name", "validate");
    w.field_str(
        "definition",
        "http://hl7.org/fhir/OperationDefinition/Resource-validate",
    );
    w.obj_end();
    w.arr_end();
    w.obj_end();

    w.obj_start();
    w.field_str("type", "StructureDefinition");
    w.key("interaction");
    w.arr_start();
    w.obj_start();
    w.field_str("code", "read");
    w.obj_end();
    w.arr_end();
    w.obj_end();

    if !extra.is_empty() {
        w.comma_if_needed();
        w.buf.extend_from_slice(extra);
        w.needs_comma = true;
    }

    w.arr_end();

    w.key("operation");
    w.arr_start();
    w.obj_start();
    w.field_str("name", "graphql");
    w.field_str(
        "definition",
        "http://hl7.org/fhir/OperationDefinition/Resource-graphql",
    );
    w.obj_end();
    w.arr_end();

    w.obj_end();
    w.arr_end();

    w.obj_end();
    w.build()
}

/// Build the OperationOutcome that answers `$validate`.
///
/// Every string comes from `fhir_profile` (fixed text): nothing from the
/// posted resource is echoed back.  A clean result is one `information`
/// issue, as the operation's definition asks ("no issues" is not an empty
/// OperationOutcome - `issue` is `1..*`).
pub fn build_validation_outcome(issues: &[fhir_profile::Issue]) -> Vec<u8> {
    let mut w = JsonWriter::new();
    w.obj_start();
    w.field_str("resourceType", "OperationOutcome");
    w.key("issue");
    w.arr_start();
    if issues.is_empty() {
        w.obj_start();
        w.field_str("severity", "information");
        w.field_str("code", "informational");
        w.key("details");
        w.obj_start();
        w.field_str(
            "text",
            "The resource conforms to the NexusAI device definition profile.",
        );
        w.obj_end();
        w.obj_end();
    }
    for issue in issues {
        w.obj_start();
        w.field_str("severity", "error");
        w.field_str("code", issue.code.as_str());
        w.key("details");
        w.obj_start();
        w.field_str("text", issue.text);
        w.obj_end();
        if !issue.expression.is_empty() {
            w.key("expression");
            w.arr_start();
            w.write_quoted(issue.expression);
            w.needs_comma = true;
            w.arr_end();
        }
        w.obj_end();
    }
    w.arr_end();
    w.obj_end();
    w.build()
}

fn sample_device_definition() -> Vec<u8> {
    let dd = FhirDeviceDefinition {
        id: "devdef-nexusai-001",
        manufacturer: "NexusAI",
        model_number: "DigiCyst-Edge-01",
        version: "1.0.0",
        type_system: "http://snomed.info/sct",
        type_code: "86184003",
        type_display: "Electrocardiographic monitor and recorder",
        device_name: "NexusAI DigiCyst Edge Device",
        safety: "electrical-safety",
    };
    // The device declares its own profile; `fhir_profile_tests` proves this
    // exact payload passes the validator, so the claim is checked, not assumed.
    build_device_definition_profiled(&dd, Some(fhir_profile::PROFILE_URL))
}

// ─── On-device GraphQL engine ─────────────────────────────────────────────────
//
// Implements a subset of FHIR R4 GraphQL (https://hl7.org/fhir/graphql.html):
//   • Single top-level resource selection
//   • Optional `query` keyword and optional operation name
//   • Per-field selection (unknown / meta fields silently ignored)
//   • Nested sub-selection sets are traversed but their sub-fields are not filtered
//
// Mutations, variables, fragments, aliases, and directives are NOT implemented.

/// Field table for DeviceDefinition.
/// Each entry: (graphql_field_name_bytes, ready-formatted_JSON_value_bytes).
static DD_FIELD_TABLE: &[(&[u8], &[u8])] = &[
    (b"id",                 b"\"devdef-nexusai-001\""),
    (b"meta",               b"{\"profile\":[\"urn:nexusai:fhir:StructureDefinition:nexusai-device-definition\"]}"),
    (b"manufacturerString", b"\"NexusAI\""),
    (b"modelNumber",        b"\"DigiCyst-Edge-01\""),
    (b"version",            b"[\"1.0.0\"]"),
    (b"deviceName",         b"[{\"name\":\"NexusAI DigiCyst Edge Device\",\"type\":\"model-name\"}]"),
    (b"type",               b"{\"coding\":[{\"system\":\"http://snomed.info/sct\",\"code\":\"86184003\",\"display\":\"Electrocardiographic monitor and recorder\"}]}"),
    (b"safety",             b"[{\"text\":\"electrical-safety\"}]"),
];

/// Skip leading ASCII whitespace.
#[inline]
fn gql_skip_ws(s: &[u8]) -> &[u8] {
    let i = s
        .iter()
        .position(|&b| b != b' ' && b != b'\t' && b != b'\n' && b != b'\r')
        .unwrap_or(s.len());
    &s[i..]
}

/// Consume an ASCII identifier (alphanumeric + `_`) from the front of `s`.
/// Returns `(identifier, remainder)`.
#[inline]
fn gql_read_ident(s: &[u8]) -> (&[u8], &[u8]) {
    let end = s
        .iter()
        .position(|&b| !b.is_ascii_alphanumeric() && b != b'_')
        .unwrap_or(s.len());
    (&s[..end], &s[end..])
}

/// Parse a GraphQL selection document and return `(resource_name, [field_names])`.
///
/// Handles:
///   `{ Resource { f1 f2 } }`
///   `query { Resource { f1 f2 } }`
///   `query OpName { Resource { f1 f2 } }`
///
/// Returns `None` if the query cannot be parsed at all.
/// An empty `fields` vec means the query selected the resource but named no fields,
/// which the caller treats as "all fields".
fn gql_parse_selection<'a>(query: &'a [u8]) -> Option<(&'a [u8], Vec<&'a [u8]>)> {
    let mut s = gql_skip_ws(query);

    // Skip optional `query` or `fragment` keyword and optional operation name.
    if s.starts_with(b"query") || s.starts_with(b"fragment") {
        let (_, rest) = gql_read_ident(s);
        s = gql_skip_ws(rest);
        // If next non-whitespace byte is not `{`, it is the operation name.
        if !s.is_empty() && s[0] != b'{' {
            let (_, rest2) = gql_read_ident(s);
            s = gql_skip_ws(rest2);
        }
    }

    // Expect outer `{`.
    if s.is_empty() || s[0] != b'{' {
        return None;
    }
    s = gql_skip_ws(&s[1..]);

    // Read resource name.
    let (resource, rest) = gql_read_ident(s);
    if resource.is_empty() {
        return None;
    }
    s = gql_skip_ws(rest);

    // Skip optional arguments  `( ... )`.
    if !s.is_empty() && s[0] == b'(' {
        let close = s.iter().position(|&b| b == b')')?;
        s = gql_skip_ws(&s[close + 1..]);
    }

    // If no inner selection set, treat as "all fields".
    if s.is_empty() || s[0] != b'{' {
        return Some((resource, Vec::new()));
    }
    s = &s[1..];

    // Collect top-level field identifiers until the matching `}`.
    let mut fields: Vec<&'a [u8]> = Vec::new();
    loop {
        s = gql_skip_ws(s);
        if s.is_empty() || s[0] == b'}' {
            break;
        }
        let (field, rest) = gql_read_ident(s);
        s = rest;
        // Accept non-empty, non-meta fields.
        if !field.is_empty() && !field.starts_with(b"__") {
            fields.push(field);
        }
        s = gql_skip_ws(s);
        // Skip optional nested sub-selection `{ ... }`.
        if !s.is_empty() && s[0] == b'{' {
            let mut depth: usize = 1;
            let mut i = 1;
            while i < s.len() && depth > 0 {
                match s[i] {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                i += 1;
            }
            s = &s[i..];
        }
        // Skip optional inline arguments.
        if !s.is_empty() && s[0] == b'(' {
            if let Some(close) = s.iter().position(|&b| b == b')') {
                s = &s[close + 1..];
            }
        }
    }

    Some((resource, fields))
}

/// Maximum accepted GraphQL request body / query-string length.
///
/// Hard cap on caller-controlled input to bound the cost of `find_str_field`
/// and `gql_parse_selection`.  Anything larger is dropped at the entry point
/// without parsing — the on-device GraphQL surface is intentionally minimal
/// (no fragments, no variables, no introspection) and 64 KiB is well above
/// any legitimate FHIR R4 query we expect to see.
const MAX_GRAPHQL_BODY: usize = 64 * 1024;

/// Extract the raw GraphQL query text from an HTTP request.
///
/// Degraded final review I-2 (2026-11-27): no storage gate needed — the FHIR
/// routes are read-only (this POST carries a query, never a resource to keep).
///
/// POST: expects JSON body `{"query":"..."}` — reuses `find_str_field`.
/// GET:  expects path `...$graphql?query=<text>` (plain ASCII, not URL-decoded).
///
/// Bodies / query strings exceeding `MAX_GRAPHQL_BODY` are rejected up-front.
fn gql_extract_query_text<'a>(req: &'a https::HttpRequest<'a>) -> Option<&'a [u8]> {
    if req.method == b"POST" {
        // Cap the input length BEFORE handing it to the byte-search parser.
        // A multi-megabyte body with millions of `"query":` near-matches
        // would otherwise dominate the request handler's CPU budget.
        if req.body.len() > MAX_GRAPHQL_BODY {
            return None;
        }
        let s = find_str_field(req.body, "query")?;
        Some(s.as_bytes())
    } else {
        // GET: look for ?query= in the path.
        let path = req.path;
        if path.len() > MAX_GRAPHQL_BODY {
            return None;
        }
        let marker = b"?query=";
        let pos = path.windows(marker.len()).position(|w| w == marker)?;
        let rest = &path[pos + marker.len()..];
        let end = rest.iter().position(|&b| b == b'&').unwrap_or(rest.len());
        Some(&rest[..end])
    }
}

/// Append `bytes` to `out` as the contents of a JSON string (no surrounding
/// quotes), with full RFC 8259 §7 escaping applied to every control byte and
/// every JSON metacharacter.  This is the byte-slice analogue of
/// `JsonWriter::write_quoted` and is safe to use with attacker-supplied input
/// (e.g. GraphQL operation names from an HTTP body).
fn json_escape_bytes_into(out: &mut Vec<u8>, bytes: &[u8]) {
    for &b in bytes {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            0x08 => out.extend_from_slice(b"\\b"),
            0x0C => out.extend_from_slice(b"\\f"),
            0x00..=0x1F => {
                out.extend_from_slice(b"\\u00");
                let hi = b >> 4;
                let lo = b & 0x0F;
                out.push(if hi < 10 { b'0' + hi } else { b'a' + hi - 10 });
                out.push(if lo < 10 { b'0' + lo } else { b'a' + lo - 10 });
            }
            0x7F => out.extend_from_slice(b"\\u007f"),
            _ => out.push(b),
        }
    }
}

/// Build a `{"data":{"ResourceName":{...}}}` GraphQL response.
///
/// Only fields listed in `fields` are included.  If `fields` is empty,
/// all fields in the table are returned.
///
/// `resource` is raw caller-supplied bytes from the GraphQL query.  All paths
/// that emit it into the JSON response route it through `json_escape_bytes_into`
/// so a hostile name containing `"`, `\`, or control bytes cannot break out of
/// its enclosing string and inject arbitrary structure into the response.
fn gql_build_response(resource: &[u8], fields: &[&[u8]]) -> Vec<u8> {
    let include_all = fields.is_empty();

    let field_table: &[(&[u8], &[u8])] = match resource {
        b"DeviceDefinition" | b"deviceDefinition" => DD_FIELD_TABLE,
        _ => {
            // Unknown resource — return a well-formed GraphQL error.
            // The caller-supplied `resource` bytes MUST be JSON-escaped
            // before being embedded inside the error message string.
            let mut out = Vec::new();
            out.extend_from_slice(b"{\"errors\":[{\"message\":\"resource not implemented: ");
            json_escape_bytes_into(&mut out, resource);
            out.extend_from_slice(b"\"}]}");
            audit_fhir_build("fhir_graphql_error", &out);
            return out;
        }
    };

    let mut out: Vec<u8> = Vec::new();
    // `resource` here was matched against a known whitelist above, so it is
    // guaranteed to be one of the literal ASCII byte strings.  Even so, route
    // it through the escape function so any future widening of the match arm
    // does not introduce an injection.
    out.extend_from_slice(b"{\"data\":{\"");
    json_escape_bytes_into(&mut out, resource);
    out.extend_from_slice(b"\":{");

    let mut first = true;
    for (gql_name, json_val) in field_table {
        let include = include_all || fields.iter().any(|f| f == gql_name);
        if include {
            if !first {
                out.push(b',');
            }
            first = false;
            out.push(b'"');
            // `gql_name` comes from the static DD_FIELD_TABLE — known-safe
            // ASCII identifiers — but escape defensively in case the table is
            // extended later.
            json_escape_bytes_into(&mut out, gql_name);
            out.extend_from_slice(b"\":");
            out.extend_from_slice(json_val);
        }
    }

    out.extend_from_slice(b"}}}");
    audit_fhir_build("fhir_graphql_response", &out);
    out
}

// ─── Route handlers ────────────────────────────────────────────────────────────

fn fhir_metadata_route(_req: &https::HttpRequest) -> https::HttpResponse {
    // SOC2 CC6.1 / CC7.2: log every successful authorised data access.
    logging::log_auth(
        metrics::uptime_ticks(),
        "fhir-server",
        "data-access",
        "/fhir/metadata",
        logging::LogOutcome::Success,
        "mtls-scope-verified",
    );
    https::HttpResponse::new(https::HttpStatus::Ok)
        .with_header("Content-Type", String::from("application/fhir+json"))
        .with_body(build_capability_statement())
}

fn fhir_device_definition_route(_req: &https::HttpRequest) -> https::HttpResponse {
    // SOC2 CC6.1 / CC7.2: log every successful authorised data access.
    logging::log_auth(
        metrics::uptime_ticks(),
        "fhir-server",
        "data-access",
        "/fhir/DeviceDefinition",
        logging::LogOutcome::Success,
        "mtls-scope-verified",
    );
    https::HttpResponse::new(https::HttpStatus::Ok)
        .with_header("Content-Type", String::from("application/fhir+json"))
        .with_body(sample_device_definition())
}

fn fhir_profile_route(_req: &https::HttpRequest) -> https::HttpResponse {
    // SOC2 CC6.1 / CC7.2: log every successful authorised data access.
    logging::log_auth(
        metrics::uptime_ticks(),
        "fhir-server",
        "data-access",
        "/fhir/StructureDefinition",
        logging::LogOutcome::Success,
        "mtls-scope-verified",
    );
    https::HttpResponse::new(https::HttpStatus::Ok)
        .with_header("Content-Type", String::from("application/fhir+json"))
        .with_body(fhir_profile::PROFILE_JSON.as_bytes().to_vec())
}

/// `POST /fhir/DeviceDefinition/$validate`: check a posted DeviceDefinition
/// against the device's profile and answer with an OperationOutcome.
///
/// Read-only by construction: the body is parsed, judged and dropped - it is
/// never stored, logged or hashed into the audit chain (only the verdict is
/// logged).  The body is bounded by the HTTPS server's 16 KiB request cap
/// and the JSON depth cap in `json_lite`.  HTTP 200 whenever validation ran,
/// whatever it found (the operation's definition); 400 when the body is not
/// something the operation takes.
fn fhir_validate_route(req: &https::HttpRequest) -> https::HttpResponse {
    let (status, issues, outcome, reason) = match fhir_profile::validate(req.body) {
        fhir_profile::Outcome::Checked(issues) => {
            let reason = if issues.is_empty() {
                "validate-conforms"
            } else {
                "validate-issues"
            };
            (
                https::HttpStatus::Ok,
                issues,
                logging::LogOutcome::Success,
                reason,
            )
        }
        fhir_profile::Outcome::Rejected(issue) => (
            https::HttpStatus::BadRequest,
            alloc::vec![issue],
            logging::LogOutcome::Failure,
            "validate-rejected",
        ),
    };

    // SOC2 CC6.1 / CC7.2: log every access attempt and its verdict class.
    logging::log_auth(
        metrics::uptime_ticks(),
        "fhir-server",
        "validate",
        "/fhir/DeviceDefinition/$validate",
        outcome,
        reason,
    );

    https::HttpResponse::new(status)
        .with_header("Content-Type", String::from("application/fhir+json"))
        .with_body(build_validation_outcome(&issues))
}

fn fhir_graphql_route(req: &https::HttpRequest) -> https::HttpResponse {
    let (body, outcome, reason) = match gql_extract_query_text(req) {
        Some(query_bytes) => match gql_parse_selection(query_bytes) {
            Some((resource, fields)) => (
                gql_build_response(resource, &fields),
                logging::LogOutcome::Success,
                "query-executed",
            ),
            None => (
                b"{\"errors\":[{\"message\":\"could not parse GraphQL query\"}]}".to_vec(),
                logging::LogOutcome::Failure,
                "graphql-parse-error",
            ),
        },
        // No query provided — return all DeviceDefinition fields.
        None => (
            gql_build_response(b"DeviceDefinition", &[]),
            logging::LogOutcome::Success,
            "default-query",
        ),
    };

    // SOC2 CC6.1 / CC7.2: log every GraphQL access attempt (success or error).
    logging::log_auth(
        metrics::uptime_ticks(),
        "fhir-server",
        "graphql-access",
        "/fhir/$graphql",
        outcome,
        reason,
    );

    https::HttpResponse::new(https::HttpStatus::Ok)
        .with_header("Content-Type", String::from("application/json"))
        .with_body(body)
}

/// Register built-in FHIR server routes on the on-device HTTPS server.
///
/// # Access control
/// Every route requires:
/// - A valid mTLS client certificate verified against the device CA trust chain.
/// - A provisioned scope bit in the caller's cert-scope policy record
///   (`/etc/zt_cert_scopes.bin`).  Use `cert scope set <fingerprint> <mask>`
///   to provision.  See `SCOPE_FHIR_READ` / `SCOPE_FHIR_GRAPHQL` above.
///
/// Any request missing a client certificate or lacking the required scope bit
/// is rejected with HTTP 401 / 403 *before* the handler is invoked, and the
/// denial is written to the structured audit log (SOC2 CC6.2 / CC7.2).
pub fn register_https_routes() -> Result<(), &'static str> {
    https::register_route_scoped(
        b"GET",
        b"/fhir/metadata",
        fhir_metadata_route,
        /*require_mtls=*/ true,
        SCOPE_FHIR_READ,
    )?;
    https::register_route_scoped(
        b"GET",
        b"/fhir/DeviceDefinition",
        fhir_device_definition_route,
        /*require_mtls=*/ true,
        SCOPE_FHIR_READ,
    )?;
    // The instance read of the one DeviceDefinition the device holds; the
    // bare type path above predates it and is kept for existing clients.
    https::register_route_scoped(
        b"GET",
        b"/fhir/DeviceDefinition/devdef-nexusai-001",
        fhir_device_definition_route,
        /*require_mtls=*/ true,
        SCOPE_FHIR_READ,
    )?;
    https::register_route_scoped(
        b"GET",
        b"/fhir/StructureDefinition/nexusai-device-definition",
        fhir_profile_route,
        /*require_mtls=*/ true,
        SCOPE_FHIR_READ,
    )?;
    // Read scope, not write: `$validate` stores nothing (see the handler).
    https::register_route_scoped(
        b"POST",
        b"/fhir/DeviceDefinition/$validate",
        fhir_validate_route,
        /*require_mtls=*/ true,
        SCOPE_FHIR_READ,
    )?;
    https::register_route_scoped(
        b"GET",
        b"/fhir/$graphql",
        fhir_graphql_route,
        /*require_mtls=*/ true,
        SCOPE_FHIR_GRAPHQL,
    )?;
    https::register_route_scoped(
        b"POST",
        b"/fhir/$graphql",
        fhir_graphql_route,
        /*require_mtls=*/ true,
        SCOPE_FHIR_GRAPHQL,
    )?;
    Ok(())
}

// ─── Minimal FHIR JSON parser (no serde, no_std) ─────────────────────────────

/// A minimal, zero-copy FHIR JSON field extractor.
///
/// Scans raw UTF-8 JSON bytes for specific string-valued keys.  This is
/// NOT a full JSON parser; it is suitable for extracting well-known scalar
/// fields from validated FHIR payloads received over trusted TLS connections.
///
/// # Security note
///
/// `FhirParser` only handles flat `"key":"value"` pairs — it does not handle
/// nested structure or arrays.  For nested access, use the module-level helpers
/// `find_nested_str` and `find_resource_type`.
pub struct FhirParser<'a> {
    json: &'a [u8],
}

impl<'a> FhirParser<'a> {
    pub fn new(json: &'a [u8]) -> Self {
        FhirParser { json }
    }

    /// Find the string value of a top-level `"key":"value"` pair.
    ///
    /// Returns the raw bytes of the value (without surrounding quotes).
    /// Returns `None` if the key is absent or the value is not a string.
    pub fn find_str(&self, key: &str) -> Option<&'a str> {
        find_str_field(self.json, key)
    }

    /// Return the value of `"resourceType"`.
    pub fn resource_type(&self) -> Option<&'a str> {
        find_str_field(self.json, "resourceType")
    }
}

/// Scan `json` for `"key":"<value>"` and return `<value>` as a `str` slice.
///
/// Handles `\"` escapes inside the value, but does not decode them — the raw
/// escaped content is returned.  Key must not contain special characters.
///
/// # Limitations (Path A — minimum-viable structural guard)
///
/// This is **not** a real JSON parser; it is a sliding-window byte search.
/// To prevent the obvious "match `"key":` inside an unrelated string value"
/// false positive, we require the byte before the matched `"` to be `{`,
/// `,`, or whitespace — i.e. a JSON context where a key may legally begin.
/// That guard rules out matches inside string values (which are surrounded
/// by other string characters or by `:` and a quote), inside numeric or
/// boolean literals, and inside unquoted identifiers.
///
/// # Path B (proper fix, deferred)
///
/// A bounded-state JSON tokenizer that tracks depth and "in-string" state
/// would eliminate every remaining false-positive class — for example a
/// `"key":` literal sitting in a comment-like sequence inside a larger
/// string (FHIR JSON has no comments, but the type system does not enforce
/// that), or matching a top-level key from inside a nested sub-object.
/// Path B is too large for this pass; track as TODO.
pub fn find_str_field<'a>(json: &'a [u8], key: &str) -> Option<&'a str> {
    // Build the search pattern: `"key":`
    let mut pattern: Vec<u8> = Vec::with_capacity(key.len() + 3);
    pattern.push(b'"');
    pattern.extend_from_slice(key.as_bytes());
    pattern.extend_from_slice(b"\":");

    let pat = &pattern[..];
    let n = json.len();
    let pat_len = pat.len();
    if n < pat_len {
        return None;
    }

    // Sliding window search.
    let mut i = 0usize;
    while i + pat_len <= n {
        if json[i..i + pat_len] == *pat {
            // Path A guard: require the byte before the matched opening `"`
            // to be `{`, `,`, or whitespace — the only contexts in which a
            // JSON key may legally begin.  Without this guard, a patient
            // name containing the literal text `"resourceType":"Patient"`
            // would falsely match here.
            if i > 0 {
                let prev = json[i - 1];
                if !(prev == b'{' || prev == b',' || prev.is_ascii_whitespace()) {
                    i += 1;
                    continue;
                }
            }

            // Skip whitespace after ':'
            let mut j = i + pat_len;
            while j < n
                && (json[j] == b' ' || json[j] == b'\t' || json[j] == b'\n' || json[j] == b'\r')
            {
                j += 1;
            }
            if j >= n || json[j] != b'"' {
                return None;
            }
            j += 1; // skip opening quote
            let start = j;
            // Scan to closing unescaped quote.
            while j < n {
                if json[j] == b'\\' {
                    j += 2; // skip escape sequence
                } else if json[j] == b'"' {
                    // Found closing quote.
                    return core::str::from_utf8(&json[start..j]).ok();
                } else {
                    j += 1;
                }
            }
            return None;
        }
        i += 1;
    }
    None
}
