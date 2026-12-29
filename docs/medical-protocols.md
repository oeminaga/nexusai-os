# NexusAI OS — Medical Protocol Integration Guide

NexusAI OS implements several interoperable layers for medical-device connectivity,
all in `no_std + alloc` Rust with no external network dependencies beyond the
existing TLS 1.3 stack.

| Module | Standard | Use case |
|--------|----------|----------|
| `kernel::fhir` | FHIR R4 (HL7) | REST payloads to EHR / cloud |
| `kernel::smart_auth` | SMART on FHIR / RFC 7523 | OAuth 2.0 bearer token (ML-DSA-65 JWT by default; ES256 only in a classical migration build) |
| `kernel::hl7` | HL7 v2.5.1 | Legacy ADT events, lab results |
| `kernel::mllp` | IHE ITI TF-2 §C.2 | TCP framing for HL7 v2 |
| `kernel::ieee11073` | ISO/IEEE 11073-20601 | Bedside / wearable PHD devices |
| `kernel::dicom` | DICOM PS3.7/PS3.8 | Request builders (DIMSE) |
| `kernel::dicom_scp` | DICOM PS3.4 | Listener: receives images, answers queries, returns images (C-GET), worklist (§7) |
| `kernel::med_remote` | SMART Backend Services, IHE PDQ | Reads from a hospital's FHIR and HL7 servers (§10) |
| `kernel::med_send*` | FHIR R4, HL7 v2.5.1 `ORU^R01` | A clinician sends 11073 readings to an EHR (§10.1, experimental) |

---

## 1. FHIR R4 (`kernel::fhir`)

FHIR R4 is the JSON-over-HTTPS standard used by Epic, Azure Health Data
Services, Google Cloud Healthcare, and US/EU regulatory mandates (21st Century
Cures, EHDS).

### 1.1 Observation (vital sign / lab result)

```rust
use crate::kernel::fhir::{FhirObservation, build_observation, ContentFormat};

let obs = FhirObservation {
    id:            "obs-001",
    status:        "final",
    code_system:   "http://loinc.org",
    code_value:    "8867-4",          // Heart rate LOINC
    code_display:  "Heart rate",
    subject_ref:   "Patient/pt-001",
    effective_dt:  "2026-05-01T12:00:00Z",
    value_quantity: 72.0,
    unit:          "beats/min",
    unit_code:     "/min",
};

let json: Vec<u8> = build_observation(&obs);
// POST json to https://fhir.example.com/fhir/Observation
// with Content-Type: application/fhir+json
```

### 1.2 Transaction Bundle

```rust
use crate::kernel::fhir::{FhirBundle, build_bundle};

let observations = [obs1, obs2, obs3]; // slice of FhirObservation
let bundle = FhirBundle {
    id:           "bundle-001",
    observations: &observations,
};
let json: Vec<u8> = build_bundle(&bundle);
// POST to https://fhir.example.com/fhir  (FHIR batch/transaction endpoint)
```

### 1.3 Patient resource

```rust
use crate::kernel::fhir::{FhirPatient, build_patient};

let patient = FhirPatient {
    id:               "pt-001",
    gender:           "male",
    birth_date:       "1985-03-15",
    family:           "Doe",
    given:            "John",
    identifier_system: "http://hospital.example.com/mrn",
    identifier_value: "MRN-0042",
};
let json: Vec<u8> = build_patient(&patient);
```

### 1.4 Device and DeviceMetric

```rust
use crate::kernel::fhir::{FhirDevice, FhirDeviceMetric, build_device, build_device_metric};

let device = FhirDevice {
    id:           "dev-001",
    identifier:   "SN-NEXUS-001",
    type_code:    "86184003",
    type_system:  "http://snomed.info/sct",
    type_display: "Electrocardiographic monitor and recorder",
    patient_ref:  "Patient/pt-001",
    device_name:  "NexusAI ECG Monitor",
};
let json: Vec<u8> = build_device(&device);

let metric = FhirDeviceMetric {
    id:           "metric-001",
    device_ref:   "Device/dev-001",
    code:         "59905-2",
    code_system:  "http://loinc.org",
    code_display: "Heart rate",
    unit_code:    "/min",
    category:     "measurement",    // "measurement" | "setting" | "calculation"
};
let metric_json: Vec<u8> = build_device_metric(&metric);
```

### 1.5 Parsing inbound FHIR JSON

```rust
use crate::kernel::fhir::{FhirParser, find_str_field};

let parser = FhirParser::new(&response_bytes);
let rtype  = parser.resource_type();           // Some("Patient")
let status = parser.find_str("status");        // Some("active")

// Free function for one-shot lookups:
let id = find_str_field(&response_bytes, "id"); // Some("pt-001")
```

---

### 1.6 The on-device FHIR endpoint, its profile and `$validate`

Medical builds serve a small read-only FHIR surface on HTTPS port 8443.
Every route needs a mutual-TLS client certificate and the FHIR read scope
(GraphQL has its own scope).

| Route | Answer |
|---|---|
| `GET /fhir/metadata` | CapabilityStatement. It lists only the routes in this table. |
| `GET /fhir/DeviceDefinition` and `GET /fhir/DeviceDefinition/devdef-nexusai-001` | The device's own DeviceDefinition. `meta.profile` names the profile below. |
| `GET /fhir/StructureDefinition/nexusai-device-definition` | The profile, as a FHIR R4 StructureDefinition. |
| `POST /fhir/DeviceDefinition/$validate` | An OperationOutcome for the posted resource. |
| `GET` or `POST /fhir/$graphql` | Field selection on the DeviceDefinition. |

**The profile.** It is the project's own constraint on the R4
DeviceDefinition, kept as data in
`assets/fhir/nexusai-device-definition.profile.json`. It requires `id`,
the manufacturer as text (`manufacturerString`; a reference is not
allowed), `modelNumber`, at least one `deviceName`, at least one `version`,
and a `type` with at least one coding that has a `system` and a `code`.
Its canonical identifier is the URN
`urn:nexusai:fhir:StructureDefinition:nexusai-device-definition` (the
project has no domain to host a resolvable URL under). Its status is
`draft`. It derives from no implementation guide, and no external
validator has been run against it. (The patient resources added on
2026-12-12 are a separate surface shaped to US Core: see "Patient data
over FHIR" in `docs/development/medical-listeners.md`. They are off
until an administrator runs `medstream enable fhir` at the console.)

**`$validate`.** Post either a DeviceDefinition or a `Parameters` resource
with a `resource` parameter. A `profile` parameter is accepted only when
it names the profile above; `mode` is ignored, because the endpoint stores
nothing.

- HTTP 200 whenever validation ran. A conforming resource gets one
  `information` issue; otherwise each problem is an `error` issue with a
  FHIR issue code (`required`, `value`, `structure`, `code-invalid`) and an
  `expression` such as `DeviceDefinition.version`.
- HTTP 400 when the body is not UTF-8 JSON, is not an object, or is
  another resource type.
- Limits: the request (headers and body) is at most 16 KiB, JSON nesting
  at most 16 levels, at most 16 issues reported.
- The posted resource is parsed, judged and dropped. It is never stored
  or logged, and no issue text repeats anything from it.

What the checker covers, so it is not overclaimed: the elements the
profile constrains, and the JSON shape of the data types they use
(CodeableConcept, Coding, the `DeviceNameType` codes). Other top-level
elements are checked by name against the R4 DeviceDefinition element
list; their content is not examined. There are no terminology lookups and
no base-specification invariants, and no other resource type or profile
can be validated. The code is the pure module
`src/kernel/fhir_profile.rs`; host tests prove that the bytes the device
serves pass it, and that every element the profile data marks required
is enforced.

Two defects the validator exposed were fixed on 2026-12-12: the device
emitted `version` in the R5 shape (`[{"value": ...}]`; R4 is a list of
strings), and the CapabilityStatement advertised read and search on
Observation, Patient, Device and DeviceMetric, none of which has a route.

---

## 2. SMART on FHIR — Backend Services (`kernel::smart_auth`)

SMART Backend Services (HL7 SMART v2 + RFC 7523) is the OAuth 2.0 profile
for autonomous device clients.  No browser or user interaction is required.

The device proves its identity by signing a short-lived JWT with its provisioned
P-256 private key.  The FHIR server validates the JWT against the device's
registered public key and issues a Bearer token.

**Signature algorithm.** `build_jwt_assertion` signs with ML-DSA-65
(`"alg":"ML-DSA-65"`, the 32-byte key is the ML-DSA seed) in a default build.
It signs ES256 with a P-256 key, as the text and the JWKS example below
describe, only in a build made with `NEXUSAI_ALLOW_CLASSICAL=1`. A token
server must accept the algorithm the build uses; most SMART servers today
expect ES256 or RS384. Host-tested only; not run against a SMART server.

The remote FHIR client (§10) does not use this builder. It signs ES384 with a
key id, which SMART servers must accept, in every build.

### 2.1 Full authorization flow

```rust
use crate::kernel::smart_auth::{
    SmartJwtClaims, SmartTokenRequest,
    build_jwt_assertion, build_token_request_body,
    parse_access_token, parse_expires_in, bearer_header,
};

// ── Step 1: build a JWT assertion ────────────────────────────────────────────
// `device_p256_key` is the 32-byte scalar stored in provisioned secure storage.
let claims = SmartJwtClaims {
    iss: "nexusai-device-001",          // client_id registered at FHIR server
    sub: "nexusai-device-001",          // must equal iss for backend services
    aud: "https://fhir.example.com/token",
    jti: "nonce-f3a8b2c1",             // unique per request; use monotonic counter
    exp: unix_now() + 300,             // 5-minute window (spec maximum)
};
let jwt: Vec<u8> = build_jwt_assertion(&claims, &device_p256_key)
    .expect("signing failed");

// ── Step 2: build the token endpoint POST body ───────────────────────────────
let req = SmartTokenRequest { scope: "system/Observation.write system/Patient.read" };
let body: Vec<u8> = build_token_request_body(&jwt, &req);

// ── Step 3: POST over the existing TLS 1.3 stack ─────────────────────────────
// Content-Type: application/x-www-form-urlencoded
// Body: body

// ── Step 4: parse the response ───────────────────────────────────────────────
let token:      &str = parse_access_token(&response).expect("no access_token");
let expires_in: u32  = parse_expires_in(&response).unwrap_or(300);

// ── Step 5: attach to every FHIR request ─────────────────────────────────────
let auth_header: Vec<u8> = bearer_header(token.as_bytes());
// HTTP header line: b"Authorization: " + auth_header + b"\r\n"
```

### 2.2 JWKS registration (out-of-band)

Before first use, register the device's P-256 **public** key with the FHIR
server as a JWKS document.  The public key is derived from the same 32-byte
scalar used for signing:

```rust
use p256::ecdsa::SigningKey;
use p256::elliptic_curve::sec1::ToEncodedPoint;

let sk = SigningKey::from_bytes(&device_p256_key.into()).unwrap();
let pk = sk.verifying_key();
let point = pk.to_encoded_point(false); // uncompressed: 0x04 || x || y
let x_b64 = base64url_encode(point.x().unwrap());
let y_b64 = base64url_encode(point.y().unwrap());
// Submit as JWKS: {"keys":[{"kty":"EC","crv":"P-256","x":"<x_b64>","y":"<y_b64>","use":"sig"}]}
```

### 2.3 Token cache pattern

```rust
struct TokenCache {
    token:      Vec<u8>,
    expires_at: u64,   // Unix epoch
}

impl TokenCache {
    fn is_valid(&self, now: u64) -> bool {
        // Refresh 60 s before expiry to avoid clock skew rejections.
        now + 60 < self.expires_at
    }
}
```

### 2.4 Supported scopes (SMART v2)

| Scope | Access |
|-------|--------|
| `system/Observation.write` | POST vital signs |
| `system/Observation.read` | GET observations |
| `system/Patient.read` | Read patient demographics |
| `system/Device.write` | Register / update device record |
| `system/DeviceMetric.write` | Register metric channels |

---

## 3. Crypto primitives (`kernel::crypto_backend`)

The P-256 and Ed25519 key material used by SMART is shared with the TLS and
SSH subsystems.

### 3.1 P-256 ECDSA verify

```rust
use crate::kernel::crypto_backend::ecdsa_p256_verify;

// public_key: 32-byte x-coordinate (even-Y assumed, SEC1 0x02 prefix applied)
// message:    32-byte SHA-256 prehash
// signature:  64-byte r‖s (big-endian, zero-padded)
let valid: bool = ecdsa_p256_verify(&public_key, &sha256_digest, &signature);
```

> **Note:** The function assumes even-Y parity (0x02 SEC1 prefix).  Keys with
> odd-Y parity must be stored with the full 33-byte compressed form and handled
> through the `p256` crate directly.

### 3.2 Ed25519 signing

```rust
use crate::kernel::crypto_backend::ed25519_sign;

// private_key_seed: 32-byte seed (same format as a .pem file's raw seed)
let sig: Option<[u8; 64]> = ed25519_sign(&private_key_seed, message_bytes);
```

Ed25519 is used for SSH host key authentication.  For SMART on FHIR use P-256
(`ES256`) — it is the algorithm required by the HL7 SMART Backend Services
specification.

---

## 4. HL7 v2.5.1 (`kernel::hl7`)

HL7 v2 is still the dominant message format in hospital ADT, lab, and pharmacy
systems.  NexusAI OS builds outbound messages (this section) and, with the
`mllp` feature, runs an inbound TLS listener on port 2575 that reads ADT,
order and result messages into a small in-RAM store (§5.5 onwards).

Status of everything in §4 and §5: the builders, the typed parser and the
store are **host-tested** (`cargo test --locked --target host-tuple --test
kernel_unit_tests hl7`) and the parser is in the `hl7_parser` fuzz target.
In QEMU (`make test-medical-e2e` and `make test-medstream`, both passing on
2026-12-12) the listener took an `ORU^R01` through the typed path and
answered `AA`, and the script channel behaved as before. The site recording
(`make record-medical-listeners`, same day, a lab-no-mfa build) drove one
`ADT^A01`, one `ORM^O01`, a repeated `ORU^R01`, the `AE` for an `ORU^R01`
without OBR and the `census`, `orders` and `results` views in QEMU. `clear`
(which the recording run also drives, without drawing it) works; the other
ADT events and the `AR` refusals have **not been run on a kernel**; nothing here has run on a board. A repeat is recognised only from
the same client certificate (MSH-3, MSH-4 and MSH-10 alone can be written by
any sender).

### 4.1 ORU^R01 — Unsolicited Observation Result (lab/vital sign)

```rust
use crate::kernel::hl7::{build_oru_r01, Hl7Message, Hl7Observation};

let obs = [Hl7Observation {
    set_id:        1,
    value_type:    "NM",           // OBX-2
    loinc_code:    "8867-4",       // OBX-3.1
    loinc_name:    "Heart rate",   // OBX-3.2
    value:         "72",           // OBX-5
    units:         "/min",         // OBX-6
    result_status: "F",            // OBX-11: F=final, P=preliminary
}];

let msg = Hl7Message {
    sending_app:      "NEXUSAI",       // MSH-3
    sending_facility: "WARD-3B",       // MSH-4
    receiving_app:    "EHR",           // MSH-5
    recv_facility:    "HOSPITAL",      // MSH-6
    msg_control_id:   "MSG-0001",      // MSH-10
    patient_id:       "MRN-0042",      // PID-3
    patient_last:     "Doe",           // PID-5.1
    patient_first:    "John",          // PID-5.2
    dob:              "19850315",      // PID-7
    obs_placer_id:    "ORD-0001",      // OBR-2
    obs_universal_id: "85354-9",       // OBR-4.1
    obs_universal_nm: "Vital signs",   // OBR-4.2
    observations:     &obs,
};

// Err(Hl7BuildError::ClockUnset) while the device clock is unset: no message
// is built with a made-up date.  `build_oru_r01_at(&msg, unix_secs)` takes
// the time as a parameter.
let pipe_msg: Vec<u8> = build_oru_r01(&msg)?;
```

What is written, with the device wall clock in UTC (`YYYYMMDDHHMMSS+0000`):

```
MSH|^~\&|NEXUSAI|WARD-3B|EHR|HOSPITAL|<time>||ORU^R01^ORU_R01|MSG-0001|P|2.5.1
PID|1||MRN-0042||Doe^John||19850315
OBR|1|ORD-0001||85354-9^Vital signs|||<time>||||||||||||||||||F
OBX|1|NM|8867-4^Heart rate||72|/min|||||F|||<time>
```

| Field | Content |
|---|---|
| PID-3 / PID-5 / PID-7 | patient identifier / `family^given` / birth date |
| OBR-2 / OBR-4 / OBR-7 / OBR-25 | placer order number / service / observation time / result status `F` |
| OBX-2 / OBX-3 / OBX-5 / OBX-6 | value type / `code^text` / value / units |
| OBX-11 / OBX-14 | result status / observation time |

Field values are escaped (`|` `^` `~` `\` `&` become `\F\ \S\ \R\ \E\ \T\`).

> **Wire change, 2026-12-12.**  Until this date the builders wrote several
> fields at the wrong position: OBX result status at OBX-9 and the time at
> OBX-12, the OBR status at OBR-14, the patient name at PID-6 and the birth
> date at PID-8 (ADT: sex at PID-9, admit time at PV1-50).  They are now at
> the HL7 positions shown above.  A receiver that was configured to read the
> old positions must be changed back to the standard ones.  A host test
> builds a message and reads it back with the device's own parser
> (`builder_output_round_trips`), so the two cannot drift apart again.

### 4.2 ADT^A01 — Patient Admit / ADT^A03 — Patient Discharge

```rust
use crate::kernel::hl7::{build_adt_a01, build_adt_a03, AdtPatient};

let patient = AdtPatient {
    sending_app:      "NEXUSAI",
    sending_facility: "WARD-3B",
    receiving_app:    "EHR",
    recv_facility:    "HOSPITAL",
    msg_control_id:   "ADT-0001",
    patient_id:       "MRN-0042",        // PID-3
    patient_last:     "Doe",             // PID-5.1
    patient_first:    "John",            // PID-5.2
    dob:              "19850315",        // PID-7
    sex:              "M",               // PID-8
    admit_date_time:  "20260501110000",  // PV1-44 (empty = device clock)
    attending_doctor: "Smith",           // PV1-7
    ward_location:    "WARD-3B",         // PV1-3
};

let admit_msg:     Vec<u8> = build_adt_a01(&patient)?;   // MSH EVN PID PV1
let discharge_msg: Vec<u8> = build_adt_a03(&patient)?;   // same structure, A03
```

PV1-2 (patient class) is always `I`.  `ward_location` and `attending_doctor`
are each written as ONE escaped value: a `^` in them goes out as `\S\`, so
`"WARD3^BED12"` is a point of care named `WARD3^BED12`, not a ward and a bed.
The builders cannot write room and bed as separate PV1-3 components.

---

## 5. MLLP transport and the HL7 listener (`kernel::mllp`, `kernel::mllpd`)

MLLP (Minimal Lower Layer Protocol) wraps HL7 v2 messages in a simple
framing: `0x0B <message> 0x1C 0x0D`.

### 5.1 Wrapping for send

```rust
use crate::kernel::mllp::mllp_wrap;

let hl7_bytes = build_oru_r01(&msg)?;
let framed: Vec<u8> = mllp_wrap(&hl7_bytes)?;   // Err: Oversize (> 4 MiB) or Oom
```

This builder's output is not sent anywhere by the kernel.  The kernel opens
outbound MLLP connections only for the patient query (§10) and for results a
clinician releases, which have a builder of their own (§10.1).  A device
script can send on a connection a peer opened (§5.9).

### 5.2 Unwrapping a received frame

```rust
use crate::kernel::mllp::{mllp_unwrap, MllpError};

match mllp_unwrap(&rx_buf) {
    Ok((message, consumed)) => {
        // `message` is the HL7 content (no framing bytes);
        // `consumed` is the number of bytes to drain from the buffer.
    }
    Err(MllpError::Incomplete) => { /* need more bytes */ }
    Err(MllpError::MissingSB | MllpError::MalformedTerminator) => { /* not MLLP */ }
    Err(MllpError::MessageTooLarge) => { /* > 4 MiB */ }
    Err(_) => {}
}
```

### 5.3 Streaming decoder for partial reads

```rust
use crate::kernel::mllp::MllpDecoder;

let mut decoder = MllpDecoder::new();
decoder.feed(&new_bytes)?;                 // Err(Oom): close the connection
while let Some(msg) = decoder.take_message() {
    // one complete HL7 message
}
```

### 5.4 ACK response

```rust
use crate::kernel::mllp::{build_ack, mllp_wrap, AckCode, AckParams};

let ack = build_ack(&AckParams {
    sending_app:      "NEXUSAI",
    sending_facility: "WARD-3B",
    receiving_app:    "EHR",        // MSH-3 of the received message
    recv_facility:    "HOSPITAL",   // MSH-4 of the received message
    msg_control_id:   "ACK-0001",   // MSH-10 of the ACK
    orig_control_id:  "MSG-0001",   // MSA-2 = MSH-10 of the received message
    ack_code:         AckCode::ApplicationAccept,   // AA / AE / AR
    text:             Some("Message accepted"),     // MSA-3: a fixed text only,
                                                    // never anything from the message
})?;                                // Err(ClockUnset) while the clock is unset
let framed = mllp_wrap(&ack)?;
```

### 5.5 The listener: what it accepts

`kernel::mllpd` listens on TCP 2575.  TLS 1.3 only, and the client must
present a certificate the device trusts (mTLS); there is no plaintext mode.
Frames are capped at 4 MiB.  Every message is answered with one ACK
(original mode, one message at a time per connection).

For every message the MSH segment is parsed first (MSH-3, -4, -9, -10, -11,
-12; version must be `2.x`).  The delimiters are the ones the sender declares
in MSH-1 and MSH-2; MSH-1 may be any printable ASCII punctuation character.
A frame whose MSH cannot be parsed is answered `AE` "Message parse error".

These message types are then read in full (typed processing, pure code in
`kernel::hl7_msg`):

| MSH-9 | Read | Result |
|---|---|---|
| `ADT` `A01` `A02` `A03` `A04` `A06` `A07` `A08` `A11` `A12` `A13` | EVN-2; PID-3 (identifier, assigning authority, identifier type), PID-5 (family, given), PID-7, PID-8; PV1-2, PV1-3 (point of care, room, bed, facility), PV1-19 | census update |
| `ORM^O01`, `OML^O21`, `OMG^O19`, `OMI^O23` | PID if present; per ORC: ORC-1, -2, -3, -5; the OBR after it: OBR-4, OBR-6, OBR-7 (OBR-2/-3 fill an empty placer/filler number); for the DICOM worklist (§7.4a) also the scheduling fields OBR-18/19/20/24/36, ORC-7.4 or OBR-27.4 or TQ1-7, IPC and ZDS-1 when sent | one order row per ORC |
| `ORU^R01`, `ORU^R30`, `ORU^R31`, `ORU^R32` | PID if present; per OBR: OBR-2, -3, -4, -7, -25; per OBX: OBX-2, -3, -5, -6, -7, -8, -11, -14 | one result row per OBX |

Every other message type or trigger event (including other ADT events) is
answered `AA` "Message type not processed" after the MSH parse and nothing is
kept.

A06, A07, A12, `OMG^O19`, `OMI^O23` and the point-of-care ORU events were
added on 2026-12-13. Each reuses the parser and store rules of a type that
was already processed. All types run in QEMU in `make test-medical-e2e`.

Required content.  ADT: a PID and a PV1 segment (EVN is optional).  Order: at
least one ORC with ORC-1.  Result: at least one OBR, no OBX before the first
OBR, and OBX-3 with a code or a text.  A PID, when present, must carry a
PID-3 identifier.  Date/time fields may hold only digits, `.`, `+` and `-`.

HL7 escape sequences are decoded against the message's own delimiters
(`\F\ \S\ \T\ \R\ \E\`, `\Xhh..\`, `\.br\` as a space); any other sequence is
kept as sent.  Control bytes in a kept field are replaced by a space.

Limits per message:

| Limit | Value |
|---|---|
| Segments | 1024 |
| Fields in a segment that is read | 128 |
| Repetitions in PID-3, PID-5, OBX-8 | 16 |
| Patient identifiers kept from PID-3 | first 4 |
| PID segments | 1 |
| ORC groups (order) / OBR groups (result) | 64 |
| OBX segments | 256 |
| Identifier | 64 bytes |
| Assigning authority | 32 bytes |
| Name part (family, given) | 64 bytes |
| Location part | 32 bytes |
| Code / coded text / coding system | 48 / 96 / 24 bytes |
| Units / reference range / abnormal flags | 32 / 48 / 24 bytes |
| Date/time | 26 bytes |
| Short codes (sex, class, order control, status, value type) | 8 bytes |
| OBX-5 value | 128 bytes |

A field over its limit is never cut short; the message is refused.  The one
exception is the OBX-5 value: over 128 bytes it is recorded as "not kept"
with its length and the rest of the result is kept.  Only the first OBX-5
repetition is kept.

### 5.6 Acknowledgements

MSA-3 is always one of these fixed texts, never text taken from the message.

| MSA-1 | MSA-3 | When |
|---|---|---|
| `AA` | Message accepted | a processed type, parsed; also a repeated message (§5.8) |
| `AA` | Message type not processed | the type is not one of §5.5; nothing is kept, and the message is counted (`not_processed=` in `medical hl7 status`) |
| `AE` | Message parse error | the MSH segment cannot be parsed |
| `AE` | Invalid encoding characters | processed type; MSH-2 is not 4 or 5 distinct punctuation characters |
| `AE` | Required segment missing | processed type; see required content |
| `AE` | Required field missing | processed type; see required content |
| `AE` | Invalid field value | processed type; a date/time field is not a date/time |
| `AE` | Receiver busy | out of memory; or a script is attached and did not take the message in 5 s |
| `AR` | Message exceeds limits | processed type; over a limit in §5.5, or a second PID |
| `AR` | Message too large | the message is over 4 MiB, with or without a script attached |

`AE` on a processed type means the message is malformed; `AR` means the same
bytes will never be accepted.  While the device clock is unset no ACK can be
built: the connection is closed without an answer and nothing is kept.

### 5.7 What is kept (census, orders, results)

Kept in RAM only (`kernel::hl7_store`):

| List | Size | Updated by | When full |
|---|---|---|---|
| Census | 256 locations | ADT | the location updated longest ago is dropped |
| Orders | 256 rows (one per ORC) | ORM^O01, OML^O21, OMG^O19, OMI^O23 | the oldest row is dropped |
| Results | 1024 rows (one per OBX) | ORU^R01, ORU^R30/R31/R32 | the oldest row is dropped |

Census rules.  The patient is identified by the first PID-3 identifier and
its assigning authority.  A03 (discharge) and A11 (cancel admit) remove the
patient.  A01, A02, A04, A06, A07, A08, A12 and A13 with a PV1-3 location put the patient at
that location and nowhere else, replacing whoever the census had there.  The
same events without a location update a patient who is already in the census
(the place is kept); for a patient who is not, the message is counted as
`unplaced` and not kept.

Records stay until a reboot, a discharge or cancel-admit (census), being
dropped for room, or `medical hl7 clear`.  There is no expiry by time; each
row shows its age.  Records are zeroed when dropped.  Drops are counted and
the counts are shown in `medical hl7 status`.

Received values are text from another system.  They are not shown on a
monitor screen, are not published on the vitals bus, are never limit-checked
and never raise an alarm.  Nothing is forwarded to another system.  A remote
client can read the kept records in two ways, both off until an administrator
runs `medstream enable fhir` at the local console and both needing a
certificate scope: the FHIR patient routes ("Patient data over FHIR" in
`docs/development/medical-listeners.md`) and the DICOM worklist (§7.4a).

Never recorded: no content of PID, PV1, ORC, OBR or OBX is written to the
filesystem, the audit chain, the interaction log, the console log, an ACK or
an error text.  The logs carry the message class (`adt`, `order`, `result`),
the refusal class and counts.

### 5.8 Repeated messages

A sender that did not get its ACK sends the message again.  A processed
message from the same client certificate whose MSH-3, MSH-4 and MSH-10 equal
those of one of the last 32 stored messages is answered `AA` again and is not stored again; it is
counted (`duplicates=` in `medical hl7 status`).  A message with an empty
MSH-10 is never treated as a repeat.  The 32 keys are held in RAM, never
logged, and are forgotten by `medical hl7 clear`.

A sender that reuses a control id for a different message within its next 32
messages gets `AA` and that message is not stored.

### 5.9 When a device script is attached

After `medstream enable mllp`, a device Python script can take the messages
itself with `mllp.open()`.  While a script is attached, the listener does
none of §5.5–§5.8 for well-formed messages: nothing is read beyond MSH and
nothing is kept.  The script gets the whole message, and the `AA` is sent
when the script takes it (`AE` "Receiver busy" after 5 s, `AR` "Message too
large" over 1 MiB).  With no script attached the listener behaves as in
§5.5–§5.8.

`fhir.open()` (same switch) takes no message: it tells a script which FHIR
resources a kept message created, changed or removed, by type and id
(`docs/development/medical-listeners.md`).

### 5.10 Console

| Command | What it does |
|---|---|
| `medical hl7 status` | module state and one line of counts (no patient data) |
| `medical hl7 census [n] --by <user> <password> <code>` | newest `n` census rows (default 20) |
| `medical hl7 orders [n] --by <user> <password> <code>` | newest `n` order rows |
| `medical hl7 results [n] --by <user> <password> <code>` | newest `n` result rows |
| `medical hl7 clear --by <user> <password> <code>` | forgets all three lists and the repeat keys |
| `medical hl7 sample` | prints an example ORU^R01 frame |

The three list commands and `clear` show or remove patient data, so they run
on the local console only (not over SSH), are refused for a line the agent
issued, and need a device-user sign-in: role Admin or Clinician to read,
Admin to clear.  The rows are printed to the console but not written to the
console log.  The audit chain records who looked at which list and how many
rows, never a row.  A line with `--by` is not kept in the command history.

### 5.11 Exchange sequence

```
Hospital ADT/LIS            Device (NexusAI, port 2575)
      │──── TLS 1.3 + client certificate ─▶│
      │──── mllp_wrap(ORU^R01) ───────────▶│  parsed, kept in RAM
      │◀─── mllp_wrap(ACK AA) ─────────────│
      │──── mllp_wrap(ADT^A01) ───────────▶│  census updated
      │◀─── mllp_wrap(ACK AA) ─────────────│
      │──── close ────────────────────────▶│
```

---

## 6. ISO/IEEE 11073-20601 PHD (`kernel::ieee11073`)

ISO/IEEE 11073-20601 is the application protocol of personal health devices
(pulse oximeters, blood-pressure monitors, thermometers, weighing scales,
glucose meters). NexusAI OS is the **manager**: agents (devices) associate
with it and send event reports.

Status, stated plainly:

- The wire format was corrected on 2026-12-12 to the 20601 MDER layout. It
  was checked against the open-source Antidote reference headers and the
  standard's annex examples as remembered. It has **not** been run against a
  real agent or a Continua/PCHA test suite.
- Everything in this section is **host-tested** (`cargo test --target
  host-tuple --test kernel_unit_tests ieee11073`). The QEMU gates
  (`make test-medical-e2e`, `make test-medstream`) passed on 2026-12-12 with
  the corrected wire: association, a confirmed compact report, release, an
  unknown configuration and its configuration report. Standard fixed and
  variable reports and the `measurements` console verb have never been run
  on a kernel. Nothing here has run on a board.
- The only transport is TLS 1.3 with a mandatory client certificate on TCP
  port 11073 (section 6.7). There is no Bluetooth HDP, Bluetooth LE, ZigBee
  or plain-TCP transport, and no USB PHDC data path (section 6.9).

| File | Role |
|------|------|
| `src/kernel/ieee11073.rs` | APDU builders and parsers, constants |
| `src/kernel/ieee11073_obs.rs` | Observation decode, bounded store of recent measurements |
| `src/kernel/ieee11073d.rs` | The listener (manager state machine) |
| `src/kernel/ieee11073_cli.rs` | `medical ieee11073 measurements` |
| `src/kernel/usb_phdc.rs` | USB PHDC recognition and framing (no data path) |

### 6.1 Association handshake

The agent sends the AARQ; the manager answers with the AARE. The builders
exist for both sides (the agent-side ones are used by tests and by device
Python).

```rust
use crate::kernel::ieee11073::{
    DeviceSpecialization, build_aarq, build_aare, build_aare_rejected,
    aare_accepted, parse_aarq, decode_apdu,
    AARE_ACCEPTED, AARE_REJECTED_NO_COMMON_PROTOCOL,
};

// ── Agent side: association request ──────────────────────────────────────────
let system_id = *b"\x00\x11\x22\x33\x44\x55\x66\x77"; // the agent's EUI-64
let aarq: Vec<u8> = build_aarq(
    &system_id,
    DeviceSpecialization::PulseOximeter, // checked, NOT sent (see below)
    0,                                   // dev-config-id; 0 = NX_CONFIG_COMPACT
);

// ── Manager side: validate and answer ────────────────────────────────────────
let d = decode_apdu(&aarq).unwrap();
let info = parse_aarq(d.payload).unwrap(); // system_id, dev_config_id, ...
let manager_id = [0u8; 8];                 // the listener uses an EUI-64 from the NIC MAC
let aare: Vec<u8> = build_aare(AARE_ACCEPTED, &manager_id);
let refused: Vec<u8> = build_aare_rejected(AARE_REJECTED_NO_COMMON_PROTOCOL);

// ── Agent side: read the result ──────────────────────────────────────────────
let accepted: bool = aare_accepted(decode_apdu(&aare).unwrap().payload);
```

AARQ layout (54 bytes with no options):

```text
E2 00 | length (2)
  assoc-version 80 00 00 00
  data-proto-list: count (2) | length (2)
    entry: data-proto-id 50 79 (20601) | info length (2)
      protocol-version (4)      80 00 00 00
      encoding-rules (2)        80 00   (MDER; required)
      nomenclature-version (4)  80 00 00 00
      functional-units (4)
      system-type (4)           00 80 00 00 (agent; required)
      system-id                 00 08 + 8 bytes
      dev-config-id (2)
      data-req-mode-flags (2) | init-agent-count (1) | init-manager-count (1)
      option-list: count (2) | length (2)
```

A 20601 association request does not carry the device specialization (it is
an attribute of the agent's MDS object), so `build_aarq` validates the
argument and does not send it.

AARE: `E3 00 | length | result (2) | selected-data-proto`. For an accepting
result the selected-data-proto is `50 79 | 00 26 |` the manager's 38-byte
association information (system-type `80 00 00 00`, dev-config-id 0), a
44-byte payload. For a rejection it is `00 00 | 00 00`.

| Result | Value | When the manager sends it |
|--------|-------|---------------------------|
| accepted | 0 | dev-config-id is one the manager knows (section 6.6) |
| rejected-permanent | 1 | AARQ structurally invalid |
| accepted-unknown-config | 3 | any other dev-config-id; the agent sends its configuration report next |
| rejected-no-common-protocol | 4 | no 20601 entry in the data-proto-list |
| rejected-no-common-parameter | 5 | the agent does not offer MDER |
| rejected-unsupported-assoc-version | 8 | assoc-version is not version 1 |

`aare_accepted` is true for results 0 and 3.

### 6.2 Sending measurements

```rust
use crate::kernel::ieee11073::{Measurement, build_prst_measurements};

let measurements = [
    Measurement::spo2_percent(98),         // SpO₂ 98 %
    Measurement::pulse_rate(72),           // 72 bpm
    Measurement::temperature_celsius(370), // 37.0 °C (tenths)
];

let invoke_id: u16 = 1;
let apdu: Vec<u8> = build_prst_measurements(invoke_id, &measurements);
```

`build_prst_measurements` emits the **NexusAI compact scan report**. It is
not the standard fixed-format scan report, so it uses a private event type,
`NX_NOTI_SCAN_REPORT_COMPACT` = `0xF001`, and an agent that reports this way
declares dev-config-id `NX_CONFIG_COMPACT` = `0x4E58`. Codes must fit 16
bits.

```text
E7 00 | length (2) | octet-string length (2)
  DataApdu: invoke-id (2) | choice (2) | length (2)
    obj-handle (2) | event-time (4) | event-type (2) | event-info length (2)
    event-info (compact): data-req-id (2) | scan-report-no (2) |
                          count (2) | entry-length = 10 (2)
      per entry: handle (2) | code (2) | unit (2) | value i16 (2) | precision (2)
```

DataApdu choices: `0x0100` unconfirmed event report, `0x0101` confirmed
event report, `0x0201` the manager's response to a confirmed report.

Event types:

| Code | Name | Manager |
|------|------|---------|
| `0x0D1C` | MDC_NOTI_CONFIG | answered (section 6.6), not stored |
| `0x0D1D` | MDC_NOTI_SCAN_REPORT_FIXED | decoded for the five standard configurations |
| `0x0D1E` | MDC_NOTI_SCAN_REPORT_VAR | decoded for any configuration |
| `0x0D1F` | MDC_NOTI_SCAN_REPORT_MP_FIXED | as fixed, with person id |
| `0x0D20` | MDC_NOTI_SCAN_REPORT_MP_VAR | as variable, with person id |
| `0xF001` | NX_NOTI_SCAN_REPORT_COMPACT (private) | decoded |

Until 2026-12-12 the compact report was sent as `0x0D1C` and the choices
were `0x0101` / `0x0102`; agents written against the old values must be
updated.

### 6.3 All Measurement constructors

| Constructor | Unit | Argument |
|-------------|------|----------|
| `temperature_celsius(tenths)` | °C | 373 = 37.3 °C |
| `spo2_percent(pct)` | % | 98 = 98 % |
| `pulse_rate(bpm)` | /min | 72 = 72 bpm |
| `bp_systolic(mmhg)` | mmHg | 120 = 120 mmHg |
| `bp_diastolic(mmhg)` | mmHg | 80 = 80 mmHg |
| `bp_mean(mmhg)` | mmHg | 93 = 93 mmHg |
| `weight_kg_tenths(tenths)` | kg | 725 = 72.5 kg |
| `glucose_mmol_hundredths(v)` | mmol/L | 560 = 5.60 mmol/L |
| `heart_rate(bpm)` | /min | 60 = 60 bpm |

Nomenclature codes used (ISO/IEEE 11073-10101):

| Constant | Value | Checked against |
|----------|-------|-----------------|
| `MDC_TEMP_BODY` | 19292 | reference header |
| `MDC_MASS_BODY_ACTUAL` | 57664 | reference header |
| `MDC_DIM_PERCENT` / `_BEAT_PER_MIN` / `_MMHG` / `_DEGC` / `_KILO_G` | 544 / 2720 / 3872 / 6048 / 1731 | reference header |
| `MDC_DIM_MILLI_MOLE_PER_L` / `MDC_DIM_MILLI_G_PER_DL` | 4722 / 2130 | reference header |
| `MDC_PULS_OXIM_SAT_O2` | 19384 | **unverified** (from memory) |
| `MDC_PULS_OXIM_PULS_RATE` | 18458 | **unverified** |
| `MDC_PRESS_BLD_NONINV` (+ `_SYS` / `_DIA` / `_MEAN`) | 18948 (18949 / 18950 / 18951) | **unverified** |
| `MDC_PULS_RATE_NON_INV` | 18474 | **unverified** |
| `MDC_CONC_GLU_CAPILLARY_WHL` | 29112 | **unverified** |
| `MDC_ECG_HEART_RATE`, `MDC_RESP_RATE`, `MDC_FLOW_AWAY_EXP_PEAK`, `MDC_HF_ACT_STEPS_DAY`, `MDC_RATIO_MASS_BODY_LEN_SQ`, `MDC_DIM_KG_PER_M_SQ`, `MDC_DIM_L_PER_MIN` | see source | **not re-checked** |

"Unverified" means the value has not been compared with the standard text or
the reference header. `MDC_HF_ACT_STEPS_DAY` (68073) does not fit the compact
report's 16-bit code field.

### 6.4 Decoding received APDUs

```rust
use crate::kernel::ieee11073::{decode_apdu, parse_prst_event_report, ApduChoice};
use crate::kernel::ieee11073_obs as obs;

match decode_apdu(&rx_buf) {
    Ok(apdu) => match apdu.choice {
        ApduChoice::Aarq  => { /* agent requesting association: parse_aarq */ }
        ApduChoice::Aare  => { /* association response */ }
        ApduChoice::Rlrq  => { /* release request */ }
        ApduChoice::Rlre  => { /* release response */ }
        ApduChoice::Prst  => {
            // Header metadata only: ids, handles, counts - never a value.
            let info = parse_prst_event_report(apdu.payload)?;
            // Values (PHI): decoded separately.
            let report = obs::decode_event_info(
                info.event_type,
                obs::event_info(apdu.payload),
                dev_config_id, // from the agent's AARQ
            );
        }
        ApduChoice::Abrt  => { /* abort */ }
    }
    Err(e) => { /* Ieee11073Error::TooShort | LengthMismatch | UnknownApdu */ }
}
```

`obs::decode_event_info` is all-or-nothing and returns at most 24
observations per report (the rest are counted as skipped). Each observation
has the object handle, quantity code, unit code, an optional agent timestamp
(BCD absolute time) and a value: a decimal number (`mantissa × 10^exp`, from
FLOAT or SFLOAT, never converted to binary floating point) or one of NaN,
NRes, +INFINITY, −INFINITY, reserved.

- **Variable-format reports** decode for any configuration. Attributes read:
  basic (SFLOAT) and simple (FLOAT) numeric values, the full numeric observed
  value, compound basic/simple values (up to 4 components), absolute
  timestamp, unit code, type id, physio id list. Unknown attributes are
  skipped. If neither the report nor a standard configuration gives the
  quantity or unit, the code is 0 (shown as unknown).
- **Fixed-format reports** decode only for the standard configurations:

  | dev-config-id | Specialization | Objects |
  |---------------|----------------|---------|
  | 400 | pulse oximeter (10404) | SpO₂, pulse rate |
  | 700 | blood pressure (10407) | systolic / diastolic / mean (compound), pulse rate |
  | 800 | thermometer (10408) | body temperature |
  | 1500 | weighing scale (10415) | body mass |
  | 1700 | glucose meter (10417) | glucose |

  The attribute layouts of these five configurations were written from
  memory of the 104xx documents and are **unverified**.
- Extended configurations (dev-config-id 0x4000 to 0x7FFF), since
  2026-12-13: when the kernel can decode the agent's configuration report
  whole (every numeric object has a type and an attribute-value-map made
  only of the value and time-stamp attributes the kernel reads, at most 16
  numeric objects), the layout is kept for that connection and its
  fixed-format reports are decoded with it. Otherwise they are not decoded.
  Host-tested from the standard's text; no real agent's extended
  configuration has been seen.

### 6.5 Session release

```rust
use crate::kernel::ieee11073::{build_rlrq, build_rlre};

let rlrq: Vec<u8> = build_rlrq(0); // reason 0 = normal
// Write to transport; wait for RLRE.
let rlre: Vec<u8> = build_rlre(0);
```

`E4 00 00 02 | reason (2)` (RLRQ), `E5 00 ...` (RLRE), `E6 00 ...` (ABRT).

### 6.6 Device specialisation and configuration codes

`DeviceSpecialization` holds the nomenclature profile codes
(MDC_DEV_SPEC_PROFILE_*: 4096 + the last two digits of the IEEE 11073-104xx
document number). Until 2026-12-12 the enum held numbers that are not in the
standard (for example 10417 for the pulse oximeter).

| Variant | Specialisation | IEEE document | Profile code | Checked |
|---------|----------------|---------------|--------------|---------|
| `PulseOximeter` | Pulse oximeter | 11073-10404 | 4100 | reference header |
| `BloodPressure` | Blood pressure | 11073-10407 | 4103 | reference header |
| `Thermometer` | Thermometer | 11073-10408 | 4104 | reference header |
| `WeightScale` | Weighing scale | 11073-10415 | 4111 | reference header |
| `GlucoseMeter` | Glucose meter | 11073-10417 | 4113 | reference header |
| `Generic` | Generic / multi-specialization | — | 4096 | **unverified** |
| `Cardiovascular` | Basic ECG | 11073-10406 | 4102 | **unverified** (by the rule) |
| `PeakFlow` | Peak flow | 11073-10421 | 4117 | **unverified** (by the rule) |
| `StepCounter` | Cardiovascular fitness and activity | 11073-10441 | 4137 | **unverified** (by the rule) |

Configurations the manager knows without a configuration report: 400, 700,
800, 1500, 1700 and `NX_CONFIG_COMPACT` (`0x4E58`). An agent with any other
dev-config-id receives accepted-unknown-config (3). Its confirmed
configuration report (`0x0D1C`) is answered with a response whose
event-reply-info is a ConfigReportRsp, `config-report-id (2) | config-result
(2)`: accepted-config (0) when the reported id is one of the known
configurations, or (since 2026-12-13) an extended one (0x4000 to 0x7FFF)
whose object list the kernel can decode whole (section 6.4); otherwise
unsupported-config (1). A decoded extended layout is kept for that
connection only. The association stays up, and variable-format reports from
such an agent are still decoded and kept.

### 6.7 The listener and its transport

`ieee11073d` listens on TCP port 11073 (not an IANA assignment). The socket
speaks TLS 1.3 only and requires a verified client certificate before any
application data is processed; the system-id in the AARQ is a self-asserted
label, never an access decision. This TLS/TCP binding is specific to NexusAI
OS: 20601 defines its transports as Bluetooth HDP, USB PHDC and others, none
of which exist here.

Inside the TLS stream the APDUs are concatenated with no extra framing:
`choice (2) | length (2) | payload`. Several APDUs may share one TLS record
and one APDU may span records. Limits: 4 connections, 2 per source address,
one APDU at most 65,539 bytes, idle timeout.

Behaviour: confirmed event reports get the response (`0x0201`), unconfirmed
ones get none; RLRQ gets RLRE and a close; a PRST that does not parse, an
APDU before association, a second AARQ or an inbound AARE gets ABRT. The
manager starts no operations of its own (no GET/SET).

Device Python can read the raw PRST APDUs with `ieee11073.open()` after an
operator enables it (`medstream enable ieee11073`); see
`docs/python_api/ieee11073.md`.

### 6.8 Kept measurements and the console verb

The manager keeps the decoded observations of the report forms in 6.4:

- in RAM only — nothing is written to the filesystem and nothing is forwarded
  by itself to FHIR, HL7 or the vitals bus (a clinician can release recent
  readings to an EHR, §10.1);
- the newest 32 observations per agent, for at most 8 agents; an agent is
  the verified client-certificate identity plus the system-id; a ninth agent
  replaces the one heard from longest ago;
- for at most 24 hours of uptime, and never across a reboot.

```text
medical ieee11073 measurements --by <user> <password> <code>
medical ieee11073 measurements clear --by <user> <password> <code>
```

Local console only; refused for agent-origin lines. Reading needs an Admin
or Clinician sign-in, `clear` needs Admin. Lines that contain a value are
not copied to the persisted console log. The audit row records who read or
cleared the records, never a value. Measurement values do not appear in the
audit chain, the interaction log or error text.

`medical ieee11073 status` shows listener state and counters.

### 6.9 USB PHDC

`src/kernel/usb_phdc.rs` is a host-tested leaf with **no data path**:

- It recognises a USB Personal Healthcare Device Class function (interface
  class `0x0F`) from a configuration descriptor: the class function
  descriptor (`0x20`, data code `0x02` = 11073-20601, metadata-preamble
  capability), the 11073 function extension (parsed as descriptor type
  `0x30`) with up to 8 specialization codes, bulk OUT and bulk IN endpoints,
  an optional interrupt IN endpoint, per-endpoint QoS descriptors (`0x21`)
  and a count of metadata descriptors (`0x22`).
- It frames and deframes 20601 APDUs for the bulk pipes, including the
  optional metadata message preamble (`PhdcQoSSignature`).

Nothing calls it. The xHCI driver has no bulk OUT endpoint support, bulk IN
exists only for the camera stream, and no class driver other than HID and
video can claim an interface. The descriptor type `0x30`, the preamble and
the class requests were written from memory of the PHDC 1.0 specification
and have not been checked against a device.

---

## 7. DICOM (`kernel::dicom`, `kernel::dicom_file`, `kernel::dicom_scp`)

DICOM is the standard for medical imaging (X-ray, CT, MRI, ultrasound).
Three modules carry it:

| Module | What it is |
|---|---|
| `kernel::dicom` | PDU and DIMSE command builders and parsers (pure, host-tested). Includes request builders for an outbound client; the kernel has no outbound DICOM client that uses them. |
| `kernel::dicom_file` | Stored-file format (Part 10 header), bounded data-set walker, image decoder, C-FIND query parsing and matching (pure, host-tested). |
| `kernel::dicom_scp` | The listener: TLS 1.3 with a mandatory client certificate on port 11112 (feature `dicom`). |

Sections 7.1 to 7.6 describe the listener. Section 7.7 lists the request
builders, which the listener does not use. Section 7.8 says what has been
tested and how.

### 7.1 What the listener accepts

Access control is the verified mTLS client certificate. AE titles are not
checked; the called AE title is echoed. A client that may store may query
everything stored on the device: there is no per-client view of the store.

Presentation contexts. Verification, the two FIND classes and the GET class
only with Implicit VR Little Endian (`1.2.840.10008.1.2`). A storage context
is accepted with the first of these that the client offers:

| Transfer syntax | UID | Decoded on the device |
|---|---|---|
| Implicit VR Little Endian | `1.2.840.10008.1.2` | yes (§7.3) |
| Explicit VR Little Endian | `1.2.840.10008.1.2.1` | yes |
| JPEG Baseline (Process 1) | `1.2.840.10008.1.2.4.50` | yes |
| Lossless JPEG (Process 14, and first-order) | `1.2.840.10008.1.2.4.57`, `.70` | yes |
| RLE Lossless | `1.2.840.10008.1.2.5` | yes |
| JPEG-LS lossless and near-lossless (since 2026-12-23) | `1.2.840.10008.1.2.4.80`, `.81` | no: stored, found and returned only |
| JPEG 2000 lossless and lossy (since 2026-12-23) | `1.2.840.10008.1.2.4.90`, `.91` | no: stored, found and returned only |

| SOP class | UID | Service |
|---|---|---|
| Verification | `1.2.840.10008.1.1` | C-ECHO |
| 81 storage classes (`dicom::STORAGE_CLASSES`). 34 for images: Secondary Capture, CR, digital X-ray, mammography, intra-oral, CT, MR, ultrasound, angiography, fluoroscopy, tomosynthesis, nuclear medicine, PET, endoscopy, microscopy, photography, ophthalmology, whole-slide. 22 for structured reports and encapsulated PDF / CDA, 16 for waveforms, 9 for radiotherapy (481.1 to 481.9); these are kept, not interpreted | `1.2.840.10008.5.1.4.1.1.*` | C-STORE (Secondary Capture alone before 2026-12-23) |
| Study Root Query/Retrieve Information Model - FIND | `1.2.840.10008.5.1.4.1.2.2.1` | C-FIND (since 2026-12-12) |
| Study Root Query/Retrieve Information Model - GET | `1.2.840.10008.5.1.4.1.2.2.3` | C-GET (since 2026-12-23, §7.4b) |
| Modality Worklist Information Model - FIND | `1.2.840.10008.5.1.4.31` | C-FIND from the kept HL7 orders (since 2026-12-13; only in builds with both `dicom` and `mllp`, §7.4a) |

Any other abstract syntax is rejected with result 3
(abstract-syntax-not-supported); an accepted SOP class offered without
a transfer syntax listed above is rejected with result 4
(transfer-syntaxes-not-supported). The association is still accepted when
every context is rejected, so the client sees the verdicts. The
A-ASSOCIATE-AC user information carries the maximum PDU length (64 KiB),
the Implementation Class UID
`2.25.271000234653178327197430402419125903131` and the Implementation
Version Name `NEXUSAI_1`.

Limits: 64 KiB PDU, 16 KiB command set, 128 presentation contexts per
association, two connections per source address, idle timeout. A data set is
written to disk as it arrives; 1/16 of the volume always stays free.

### 7.2 C-STORE: the stored file

A received object is written as a DICOM Part 10 file (since 2026-12-12;
before that the raw data set alone was written):

- 128 zero bytes, `DICM`;
- group 0002 in Explicit VR Little Endian: (0002,0000) group length,
  (0002,0001) version, (0002,0002) SOP class and (0002,0003) SOP instance
  from the C-STORE command set, (0002,0010) transfer syntax (the one accepted for
  that presentation context), (0002,0012) Implementation Class UID, (0002,0013)
  Implementation Version Name;
- the data set, byte for byte as received.

File name, in `/rec/dicom/` on the EFS2 volume:

| SOP Instance UID | File |
|---|---|
| 28 characters or fewer | `<uid>.dcm` |
| longer | `u-<first 24 hex digits of SHA-256(uid)>.dcm` |

EFS2 path components hold at most 32 bytes, which is why long UIDs are
hashed. The hash is of the UID text, never of data-set bytes.

C-STORE-RSP status:

| Status | When |
|---|---|
| `0x0000` | Stored, or the same bytes are already stored under this UID (nothing is rewritten). |
| `0x0111` | Different bytes under a UID that is already stored. A stored object is never overwritten. |
| `0xA900` | The command names another SOP class than its presentation context, the data set's own (0008,0016) / (0008,0018) differ from the command set (identity check), or the file-system write failed. |
| `0xA700` | Persistent storage is off, or there is no room for the data set. |
| `0x0110` | No data set, no SOP Instance UID, or the file header could not be built. |

A data set that names no SOP class or instance, or that cannot be walked,
is still stored; it is not findable by C-FIND.

Data-set bytes are never logged, hashed into audit rows or put into error
text. Audit rows carry the SOP Instance UID only.

### 7.3 Image decode (`dicom_file::decode_image`)

`decode_image` reads a stored Part 10 file. `medimg::DicomImage::from_file_data`
(and so `_medimg.dicom_parse` / `medimage.MedicalImage.from_dicom`) uses it
for every Part 10 file whose transfer syntax is Implicit VR Little Endian,
Explicit VR Little Endian or JPEG Baseline (8-bit, one frame, MONOCHROME1/2
or YBR_FULL / YBR_FULL_422, no restart markers; host-tested with a
stand-in decoder only);
other files still go through the older scan in `medimg.rs`.

Since 2026-12-13 `decode_image` also reads lossless JPEG (Process 14, both
transfer syntaxes) and RLE Lossless, for the same images it reads
uncompressed: one frame, MONOCHROME1/2 at 8 or 16 bits allocated, RGB at
8 bits. Lossless JPEG: 2 to 16 bit precision, one or three components in
one interleaved scan, no subsampling. The decoders are checked on the host
against files written by GDCM (`tests/fixtures/dicom/`); those files use
predictor 1 only, so predictors 2 to 7, the point transform and restart
intervals are unverified. Not run in QEMU or on a board.

Decoded: one frame, native (uncompressed) pixel data or one of the
compressed forms above, unsigned samples,
Rows and Columns from 1 to 4096, and

| Photometric Interpretation | Samples | Bits Allocated |
|---|---|---|
| MONOCHROME2 | 1 | 8 or 16 |
| MONOCHROME1 | 1 | 8 or 16 (inverted within Bits Stored, so larger is brighter) |
| RGB | 3 | 8 (interleaved or planar) |

`DecodedImage::to_gray8()` gives one byte per pixel for the grayscale
pipeline: 8-bit grayscale is scaled from Bits Stored to 0..255, 16-bit is
stretched linearly from the image's own minimum to its maximum (a display
mapping, not the stored values), RGB becomes BT.601 luma.

Everything else is refused with a stable code:

| Code | Meaning |
|---|---|
| DC01 | Not a Part 10 file (no preamble, no `DICM`, or no usable group 0002). |
| DC02 | Transfer syntax is not Implicit VR LE, Explicit VR LE, JPEG Baseline, lossless JPEG (Process 14) or RLE Lossless (JPEG-LS and JPEG 2000 are stored but not decoded; also refused: the other JPEG processes, deflate, big endian). |
| DC03 | The data set structure is damaged. |
| DC04 | A required image attribute is missing or has the wrong length. |
| DC05 | Samples per Pixel / Photometric Interpretation / Planar Configuration is not one of the rows above (PALETTE COLOR and YBR are refused). |
| DC06 | Bit depth is not 8 or 16 allocated (RGB: 8 only), samples are not low-aligned, or samples are signed. |
| DC07 | More than one frame. |
| DC08 | Rows or Columns is 0 or above 4096. |
| DC09 | Pixel data is missing, encapsulated, or not exactly rows x columns x samples x bytes long. |
| DC10 | Allocation failed. |
| DC11 | More than 4096 elements before pixel data. |
| DC12 | The compressed frame (JPEG Baseline, lossless JPEG or RLE) did not decode, is cut short, or its size is not Rows x Columns. |

The walker is bounded: at most 4096 elements and sequence depth 8.

### 7.4 C-FIND answered by the listener (Study Root)

Authorization: a query reads back patient and study attributes of objects
that any client stored, so the client certificate needs the `DICOM_QUERY`
scope (bit 19, `session::SCOPE_DICOM_QUERY`), granted in the trust bundle or
the signed scope table like the FHIR scopes. Without it the listener answers
0124H (Refused: Not authorized). C-ECHO and C-STORE need no scope. A client
that holds the scope can query everything stored, not only its own objects.
`make test-medical-e2e` covers both sides: the test environment has a
second client certificate without the scope, whose query is refused.

Queries run over the Part 10 files in `/rec/dicom`. There is no index: a
file is findable exactly while it exists. Files written before 2026-12-12
(raw data sets) are not findable.

Levels: `STUDY`, `SERIES`, `IMAGE` in (0008,0052). One response per study
(Study Instance UID), series (study + series UID) or image (SOP Instance
UID); the values come from the first matching object.

Keys:

| Tag | Attribute | Level | Matching |
|---|---|---|---|
| (0008,0020) | Study Date | STUDY | single date, range `a-b`, `a-`, `-b` |
| (0008,0030) | Study Time | STUDY | returned only; a value is refused (`0xC002`) |
| (0008,0050) | Accession Number | STUDY | exact, `*` `?` |
| (0010,0010) | Patient's Name | STUDY | exact, `*` `?` |
| (0010,0020) | Patient ID | STUDY | exact, `*` `?` |
| (0020,000D) | Study Instance UID | STUDY | exact, list |
| (0020,0010) | Study ID | STUDY | exact, `*` `?` |
| (0008,0060) | Modality | SERIES | exact, `*` `?` |
| (0020,000E) | Series Instance UID | SERIES | exact, list |
| (0020,0011) | Series Number | SERIES | integer |
| (0008,0016) | SOP Class UID | IMAGE | exact, list |
| (0008,0018) | SOP Instance UID | IMAGE | exact, list |
| (0020,0013) | Instance Number | IMAGE | integer |

An empty value matches everything and asks for the attribute to be
returned. Matching is on bytes: case-sensitive, no character-set
conversion. Each pending response (`0xFF00`) carries the requested keys,
(0008,0052), (0008,0054) Retrieve AE Title (the called AE title) and the
stored object's own (0008,0005) when it has one. The final response is
`0x0000`.

Refusals (final response):

| Status | When |
|---|---|
| `0xA900` | (0008,0052) missing or not STUDY / SERIES / IMAGE (PATIENT is refused), or a key below the query level carries a value. |
| `0xC001` | A key that is not in the table carries a value, or is a sequence. Such a key is ignored only when empty; ignoring a value would return more patients than were asked for. |
| `0xC002` | A matching form that is not supported for that key (for example a time value or a malformed date or range). |
| `0xC000` | The identifier cannot be parsed, is over 16 KiB, has more than 64 elements or repeats a key. |
| `0xA700` | More than 4096 files in the store, or memory ran out. |
| `0xFE00` | The client sent C-CANCEL-RQ. Matches already sent stay valid. |

Matches are sent in groups of 32 while the search runs, so there is no limit
on their number (64 before 2026-12-23). A query that fails part way ends with
a failure status after the matches already sent, never with `0x0000`.

One query runs per association at a time. While it is being answered the
only accepted message is C-CANCEL-RQ; any other command or an
A-RELEASE-RQ before the final response closes the connection.

Audit: one `dicom_query` row per query with its verdict. The identifier,
key values and what matched are never logged.

### 7.4a Modality Worklist C-FIND (since 2026-12-13)

The listener answers a Modality Worklist C-FIND (Implicit VR Little Endian)
from the HL7 orders the MLLP listener keeps in memory (`kernel::dicom_mwl`).
It is a remote read of kept patient data, so it needs more than a stored-
object query:

- the client certificate needs the `DICOM_QUERY` scope and the
  `FHIR_PATIENT_READ` scope; without both the answer is 0124H;
- an administrator must have run `medstream enable fhir` at the local
  console; with the switch off the answer is 0124H with the comment
  `remote-reads-switched-off` and a Denied audit row.

Every answered query writes one `MED_STREAM` audit row `dicom/worklist` with
the number of entries sent, never a name, an identifier or a query value.
The list holds one entry per open order; cancelled, held and completed
orders are left out. What is in an entry, the matching rules and the limits
are in `docs/development/medical-listeners.md`, "DICOM worklist".

Checked by host tests and, since 2026-12-23, in QEMU with pynetdicom
(`make test-dicom-toolkit`: one HL7 order in, one entry out). Not run
against a modality, not on a board. The HL7 field
positions follow the IHE scheduled-workflow profile as the project read it
and are unverified against a real order filler.

### 7.4b C-GET (Study Root, since 2026-12-23)

The client asks for a study, a series or images by their UIDs and receives
the stored objects as C-STORE requests on the same association.

- Retrieval sends patient images out, so it needs the `DICOM_QUERY` and
  `FHIR_PATIENT_READ` scopes and its own switch, off by default:
  `medstream enable dicom-get` by an administrator at the local console.
  Anything missing is 0124H. Allowing remote FHIR reads (`fhir`) does not
  allow retrieval.
- The client must offer a storage context for each class and transfer syntax
  it wants, with the SCP role for that class (role selection, item 0x54). An
  object is sent only in the transfer syntax it was stored in; the device
  never converts. One that fits no context counts as failed.
- The identifier needs the unique keys of its level: the Study Instance UID;
  for SERIES also the Series Instance UID; for IMAGE also the SOP Instance
  UID. A UID list is allowed. A missing key is `0xA900`.
- The data set is sent byte for byte as it was received.

| Final status | When |
|---|---|
| `0x0000` | All matching objects were sent, or none matched. |
| `0xB000` | Some could not be sent; the identifier lists their UIDs. |
| `0xA702` | None could be sent. |
| `0xA900`, `0xC00x` | The identifier was refused, as for C-FIND. |
| `0xFE00` | The client sent C-CANCEL-RQ. |

One `MED_STREAM` audit row `dicom/retrieve` with the number of objects is
written before the first one leaves, and one data-read row per object.

Scopes and the switch are checked again before every part. Turning the switch
off between two objects ends the retrieval with 0124H; in the middle of an
object, or when the file being sent is removed or replaced, the association
is aborted so the client never takes a partial object for a whole one.

### 7.4c Exam reports, MPPS (since 2026-12-23)

The listener takes Modality Performed Procedure Step N-CREATE and N-SET
(Implicit VR Little Endian, `kernel::dicom_mpps`) and shows the reported state
next to the HL7 order in `medical hl7 orders` and in Python
`hl7.orders()`. It never changes the order and forwards nothing. A
completed exam takes its order off the worklist only while an Admin has
`medstream enable hide-done-exams` on (off by default). The verified client certificate is the grant, as for C-STORE; only
the certificate that started an exam can update it. Reports are kept in
memory only, 256 for all clients together; when that is full the client
holding the most makes room, an ended exam first, then its oldest. The rule that ties an exam to an order, the status codes and
the limits are in `docs/development/medical-listeners.md`, "Exam reports
from a modality (MPPS)".

Checked by host tests and in QEMU with pynetdicom; not run against a
modality, not on a board.

### 7.5 File-system access and delays

EFS2 has no lock, and the listener is polled from every service-pump
origin, including the inference per-layer callback and client wait loops.
File-system work therefore runs only on passes from the main loop, the GUI
event loop or the Python VM hook (`svc::listener_fs_legal()`):

- a complete C-STORE object that arrived on another origin waits in RAM and
  its C-STORE-RSP is held until it is written;
- a C-FIND does not advance on those passes (four stored files are read per
  legal pass).

The idle timer is held meanwhile. A long inference therefore delays a store
or a query for its duration; the client's own DIMSE timeout decides how
long it waits. Nothing is answered early and nothing is dropped.

### 7.6 Not built

- C-MOVE: needs an outbound association to a third party (destination
  allow-list, outbound client identity). Not designed.
- Storage commitment. MPPS N-GET and notifications.
- Patient Root model, relational queries, sequence matching, time matching.
- Storage of video, presentation states, segmentations and the
  second-generation radiotherapy classes. Reading reports, waveforms and
  radiotherapy objects in the kernel: they are kept for an app to read.
- Big endian, deflate, and the JPEG processes not named in §7.1.
- Decoding JPEG-LS and JPEG 2000 on the device; converting an object to
  another transfer syntax.
- An outbound DICOM client in the kernel (see 7.7).

### 7.7 Request builders in `kernel::dicom` (not used by the listener)

`kernel::dicom` also builds the requests a client would send. Nothing in
the kernel sends them: there is no outbound DICOM association. They are
host-tested as encoders; the Python `_dicom` natives expose the
association and C-ECHO request builders.

```rust
use crate::kernel::dicom::{
    build_associate_rq, build_cecho_rq, build_cfind_patient_identifier, build_cfind_rq,
    build_cstore_rq, build_pdata, build_release_rq, decode_pdu, is_associate_accepted,
    AssociateRqParams, PresContextProposal, SOP_SECONDARY_CAPTURE, SOP_STUDY_ROOT_FIND,
    TS_IMPLICIT_VR_LE,
};

let rq = build_associate_rq(&AssociateRqParams {
    calling_ae: "NEXUSAI",
    called_ae: "PACS_SCP",
    pres_contexts: &[PresContextProposal {
        id: 1, // odd
        abstract_syntax: SOP_SECONDARY_CAPTURE,
        transfer_syntaxes: &[TS_IMPLICIT_VR_LE],
    }],
    max_pdu_length: 16 * 1024,
})?;
let accepted = is_associate_accepted(&rx_buf)?; // Err(AssociationRejected) on an RJ

// build_pdata(context id, is_command, is_last, payload)
let echo = build_pdata(1, true, true, &build_cecho_rq(1))?;

let store_cmd = build_cstore_rq(2, SOP_SECONDARY_CAPTURE, "1.2.826.0.1.3680043.9.1", 0);
let store = build_pdata(1, true, true, &store_cmd)?;
let data = build_pdata(1, false, true, &dataset_bytes)?;

let find_cmd = build_cfind_rq(3, SOP_STUDY_ROOT_FIND);
// build_cfind_patient_identifier(patient_id, patient_name, modality) builds a
// PATIENT-level identifier.  The NexusAI listener refuses PATIENT level
// (0xA900); this builder is for other servers.
let ident = build_cfind_patient_identifier("MRN-0042", "", None);

let (pdu_type, body, consumed) = decode_pdu(&rx_buf)?; // Err(TooShort) = need more bytes
let release = build_release_rq();
```

The listener side uses `parse_associate_rq`, `negotiate_pres_context`,
`build_associate_ac_ident`, `parse_dimse_command`, `build_cecho_rsp`,
`build_cstore_rsp`, `build_cfind_rsp` and `build_pdata_stream` from the
same module.

### 7.8 Test status

- Host-tested (`cargo test --target host-tuple --test dicom_file_tests`,
  `--test kernel_unit_tests dicom`): the Part 10 header, file naming, the
  data-set walker, image decode and every DC code, query parsing, matching,
  result collection and limits, the PDU and DIMSE builders and parsers, and
  damaged-input sweeps. Fuzz target `dicom_file` (compiles; no fuzzing run
  recorded yet).
- QEMU (`make test-medical-e2e`): the DICOM suite in
  `tools/medical_test_env/clients.py` drives C-ECHO, C-STORE and C-FIND
  against the listener over mTLS; see `tools/medical_test_env/README.md`
  for the checks. The run passed on 2026-12-12, so the C-STORE and
  C-FIND paths of `dicom_scp.rs` (reassembly, write, directory walk,
  responses) have executed on a QEMU kernel. The stored file's Part 10
  header is not read back there (host tests only). Nothing here has run on
  a board.
- QEMU with an independent toolkit (`make test-dicom-toolkit`, pynetdicom
  3.0.4, 2026-12-23): 120 storage contexts in one association; CT, MR,
  ultrasound and Secondary Capture test files stored in the transfer
  syntaxes of §7.1; a query with 130 matches; C-CANCEL; C-GET compared byte
  for byte; the worklist; the refusals. pynetdicom is one toolkit, not a
  modality and not a conformance test.
- Host tests only, never run on a kernel: the lossless JPEG and RLE
  decoders (§7.3).
- Not tested anywhere: a query, store or retrieval delayed by a running
  inference, dcm4che, fo-dicom, any real modality or PACS.
- Board: untested.

---

## 8. Feature flags (`Cargo.toml`)

Enable individual protocol support as needed:

```toml
[features]
fhir-r4       = []   # FHIR R4 JSON builders + parser (+ read-only HTTPS routes on 8443)
hl7-v2        = []   # HL7 v2.5.1 ORU^R01, ADT^A01/A03
ieee-11073    = []   # ISO/IEEE 11073-20601 PHD codec (+ TLS manager listener on 11073)
dicom         = []   # DICOM PS3.7/8 DIMSE PDUs (+ TLS SCP listener on 11112)
mllp          = []   # MLLP TCP framing for HL7 v2 (+ TLS listener on 2575)
smart-on-fhir = ["fhir-r4"]   # SMART Backend Services client; access tokens on the FHIR patient routes
medical-remote = ["smart-on-fhir", "mllp"]   # read-only look-ups on a hospital's FHIR / HL7 servers (§10)
medical-send = ["medical-remote", "ieee-11073"]   # a clinician sends results to an EHR (§10.1); in no bundle
medical-device = ["fhir-r4", "hl7-v2", "ieee-11073", "dicom", "mllp", "smart-on-fhir", "medical-remote"]
```

The three listeners (`mllpd`, `dicom_scp`, `ieee11073d`) are TLS 1.3-only
with mandatory mTLS and start at boot when their feature is enabled; see
HANDBOOK.md "Medical device protocol listeners" for ports, scope limits,
firewall rules, and client-cert pinning.

Build with the full bundle:

```sh
cargo build --features medical-device
```

---

## 9. End-to-end integration example

A pulse oximeter session that sends data to an EHR via FHIR + SMART:

```rust
use crate::kernel::{ieee11073::*, fhir::*, smart_auth::*, mllp::*};

// ── 1. Authenticate with the FHIR server ─────────────────────────────────────
let claims = SmartJwtClaims {
    iss: CLIENT_ID, sub: CLIENT_ID,
    aud: TOKEN_ENDPOINT, jti: &new_nonce(),
    exp: unix_now() + 300,
};
let jwt    = build_jwt_assertion(&claims, &DEVICE_P256_KEY).unwrap();
let body   = build_token_request_body(&jwt, &SmartTokenRequest {
    scope: "system/Observation.write system/Patient.read",
});
let token_resp = https_post(TOKEN_ENDPOINT, b"application/x-www-form-urlencoded", &body);
let token      = parse_access_token(&token_resp).unwrap();

// ── 2. 11073 association (the oximeter is the agent and sends the AARQ over
//       the TLS listener on port 11073; there is no Bluetooth transport) ─────
let aarq_rx = phd_read();
let info = parse_aarq(decode_apdu(&aarq_rx).unwrap().payload).unwrap();
phd_write(&build_aare(AARE_ACCEPTED, &MANAGER_SYSTEM_ID));

// ── 3. Collect measurements ───────────────────────────────────────────────────
let rx  = phd_read();
let pdu = decode_apdu(&rx).unwrap();
let ev  = parse_prst_event_report(pdu.payload).unwrap();
let rep = ieee11073_obs::decode_event_info(
    ev.event_type, ieee11073_obs::event_info(pdu.payload), info.dev_config_id);
// rep.obs() → SpO2, pulse rate ...

// ── 4. POST as FHIR Observation ──────────────────────────────────────────────
let obs = FhirObservation {
    id: "obs-spo2-001", status: "final",
    code_system: "http://loinc.org", code_value: "59408-5",
    code_display: "Oxygen saturation in Arterial blood by Pulse oximetry",
    subject_ref: "Patient/pt-001",
    effective_dt: &iso8601_now(),
    value_quantity: 98.0, unit: "%", unit_code: "%",
};
let fhir_json = build_observation(&obs);
https_post_with_auth(
    "https://fhir.example.com/fhir/Observation",
    b"application/fhir+json",
    &fhir_json,
    &bearer_header(token.as_bytes()),
);

// ── 5. Build the same result as an HL7 v2 message ────────────────────────────
// This only builds and frames the message; nothing here sends it.  Steps 1
// and 4 and `tcp_write` / `tcp_read` are placeholders, not kernel functions.
// Sending results from the device is `medical send` (§10.1).
let oru = build_oru_r01(&Hl7Message { /* ... */ observations: &[obs_hl7], /* ... */ })?;
let framed = mllp_wrap(&oru);
```

---

## 10. Reading from a hospital's servers (`kernel::med_remote`)

Everything above about FHIR, HL7 v2 and DICOM as listeners lets other systems
talk to the device. Since 2026-12-23 the device can also ask (feature
`medical-remote`, part of `medical-device`):

| Server | What is asked | Sign-in |
|---|---|---|
| FHIR R4 | read, search and next page of `Patient`, `Encounter`, `Observation`, `ServiceRequest` | SMART Backend Services, ES384 key made on the device |
| HL7 v2 | patient lookup, IHE PDQ (QBP^Q22 / RSP^K22) | mutual TLS |

- Off by default. An administrator enters each server at the local console
  with the SHA-256 of its certificate or its CA.
- The agent looks up in a time-limited session that a Clinician opens, after an
  Admin allowed it (`medical remote agent on`), or with an approval of its own.
  A signed app needs an approval too to ask in plain words
  (`docs/development/app-medical-access.md`). On-device model only, and only
  people named in the question.
- Read-only: `medical remote` can build a GET, the token request and the one
  HL7 query, nothing else. Sending results is a separate function (§10.1).
- TLS 1.3 only. The post-quantum key exchange is offered first; classical
  certificates and key exchange are accepted on these connections alone.
- An answer that contains another patient is refused whole.
- Console `medical remote`; Python `fhir.remote_read`, `remote_search`,
  `remote_next` and `hl7.remote_patients`, for a signed app that an Admin
  approved for the server (right `search`, 2026-12-24).
- Not built: SMART App Launch, an outbound DICOM client, a client certificate
  issued by the hospital's CA, TLS 1.2.
- Tested on the host and in QEMU (`make test-medical-remote`) against test
  servers from this repository. Never run against a hospital system or on a
  board. Board images have it only with `make flash MEDICAL_REMOTE=1`; test sheet
  `docs/evidence/board/2026-12-24-medical-remote-agent-g1.md`.

Setup and use: `docs/development/medical-remote.md`.

### 10.1 Sending results to an EHR (`medical send`)

Experimental (feature `medical-send`): off by default and not in the
ready-made images. Never run against a real EHR or a board; the guide says how
far it is tested.

With `medical send results`, a Clinician at the local console picks one IEEE 11073 device and readings
received in the last 15 minutes, checks the patient and the values, and types
`yes`. The readings go to a FHIR R4 server as one transaction of
`Observation` resources (conditional create, SMART Backend Services sign-in),
or as an HL7 v2.5.1 `ORU^R01` over MLLP. A FHIR server is asked for the
patient itself; an HL7 destination uses the admission list or a patient query
server, which production mode requires.

The answer is accepted, refused or not known; there is no automatic retry. A
send that is not known is announced again at the idle console until a retry is
accepted or a clinician discards it. It is held in RAM only: a restart loses it,
and the EHR is then the place to check. Sending has its own saved servers,
keys and switch. The commands refuse the agent, scripts and remote callers; a
signed app or the agent sends only with an Admin's approval
(`docs/development/app-medical-access.md`). Saved
settings that cannot be read switch sending off; `medical send reset` empties
them. TLS rules are those of `medical remote` above.

Setup, limits and use: `docs/development/medical-send.md`.

---

## 11. Security notes

- **Key storage:** Device P-256 and Ed25519 private key material is managed by
  `kernel::encrypted_store`.  Never log or transmit raw key bytes.
- **JWT nonces (`jti`):** Must be unique within the token's validity window.
  Use a monotonic counter persisted across reboots, or a 128-bit random value
  from the hardware RNG.
- **Token expiry:** Cache the Bearer token and refresh before `expires_in`
  seconds elapse (subtract 60 s for clock-skew margin — see §2.3).
- **PHI:** All FHIR resources may contain Protected Health Information (PHI).
  They must be transmitted over TLS 1.3 only.  The existing NexusAI OS TLS
  stack satisfies this requirement.
- **MLLP:** Raw MLLP framing provides no encryption of its own.  The inbound
  listener (`kernel::mllpd`, port 2575) is TLS 1.3-only with mandatory mTLS;
  outbound `mllp_wrap` callers must likewise run over TLS in HIPAA mode
  (`mllp::require_tls_in_hipaa()`).
- **DICOM:** Standard DICOM TCP (port 104) is unencrypted.  The inbound SCP
  (`kernel::dicom_scp`) listens only on port 11112 (IANA `dicom`; this listener is TLS-only — IANA's `dicom-tls` port is 2762) with
  TLS 1.3 + mandatory mTLS.
