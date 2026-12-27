# `hl7` — HL7 v2.5.1 ORU^R01 message builder for device-side scripts

- **Source:** `micropython_port/hl7.py`
- **Import:** `import hl7`
- **Native FFI:** `_hl7`
- **Category:** Medical protocols

## Overview

`hl7` is a thin Python shim over the kernel's `_hl7` native FFI module. It
provides a single builder that assembles an HL7 v2.5.1 `ORU^R01`
(observation result) message — `MSH`, `PID`, `OBR`, and one `OBX` segment
per observation — and returns it as pipe-delimited wire bytes. The actual
HL7/MLLP services live in the kernel (`src/kernel/hl7.rs`, feature `hl7-v2`,
pulled in transitively by `mllp` and the `medical-device` bundle); this
module is only the client-side message-construction helper for device
scripts. There are no capability checks or platform gates in this file —
every call goes straight to the native module. Segments are CR-terminated
per the HL7 v2 specification, making the output directly suitable for MLLP
framing via `mllp.wrap` or HTTP POST as `application/hl7-v2`.

## Constants and module variables

None.

## Functions

### `build_oru_r01(sending_app, sending_facility, receiving_app, recv_facility, msg_control_id, patient_id, patient_last, patient_first, dob, placer_id, obs_id, obs_name, observations)`

- **Signature:** `build_oru_r01(sending_app, sending_facility, receiving_app, recv_facility, msg_control_id, patient_id, patient_last, patient_first, dob, placer_id, obs_id, obs_name, observations)` (all parameters positional, all required)
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `sending_app` | `str` or `bytes`/`bytearray` | — (required) | MSH-3 Sending Application (e.g. `"NEXUSAI"`). |
| `sending_facility` | `str` or `bytes`/`bytearray` | — (required) | MSH-4 Sending Facility (e.g. `"WARD-A"`). |
| `receiving_app` | `str` or `bytes`/`bytearray` | — (required) | MSH-5 Receiving Application (e.g. `"EHRS"`). |
| `recv_facility` | `str` or `bytes`/`bytearray` | — (required) | MSH-6 Receiving Facility (e.g. `"HOSPITAL"`). |
| `msg_control_id` | `str` or `bytes`/`bytearray` | — (required) | MSH-10 Message Control ID (unique per message, e.g. `"MSG-0001"`). |
| `patient_id` | `str` or `bytes`/`bytearray` | — (required) | PID-3 patient identifier. |
| `patient_last` | `str` or `bytes`/`bytearray` | — (required) | PID-5 family (last) name. |
| `patient_first` | `str` or `bytes`/`bytearray` | — (required) | PID-5 given (first) name. |
| `dob` | `str` or `bytes`/`bytearray` | — (required) | PID-7 date of birth; HL7 v2.5.1 DTM format, e.g. `"19800101"`. |
| `placer_id` | `str` or `bytes`/`bytearray` | — (required) | OBR-2 placer order number (e.g. `"ORD-0001"`). |
| `obs_id` | `str` or `bytes`/`bytearray` | — (required) | OBR-4/OBX-3.1 observation identifier, e.g. a LOINC-ish code such as `"VITALS"`. |
| `obs_name` | `str` or `bytes`/`bytearray` | — (required) | OBR-4/OBX-3.2 observation text (human-readable name, e.g. `"Vital Signs"`). |
| `observations` | iterable of 5-tuples | — (required) | One tuple per OBX segment: `(value_type, loinc_code, loinc_name, value, units)`. `value_type` is the HL7 value type, e.g. `"NM"` (numeric); `loinc_code`/`loinc_name` fill OBX-3.1/3.2 (e.g. `"8867-4"` / `"Heart rate"`); `value` is the stringified result; `units` is the UCUM-style unit code (e.g. `"/min"`, `"%"`, `"Cel"`). |

- **Returns:** `bytes` — the serialized HL7 v2.5.1 `ORU^R01` message: `MSH|^~\&|...`, `PID`, `OBR`, and one `OBX` per observation, each segment CR-terminated, produced by the native `_hl7.build_oru_r01`. MSH-7, OBR-7 and OBX-14 are the device wall clock in UTC with an explicit `+0000` offset. Returns `None` while the device clock is unset (`time.time_quality() == 'unset'`, UCF TIME-001) — no message is built with a made-up date.
- **Errors:** no explicit error handling in the shim; a malformed `observations` entry (tuple not unpackable into five fields, missing elements) raises from Python's tuple unpacking, and encoding/argument failures surface from the native `_hl7` module.
- **Note:** FFI bridge. All scalar arguments and every field of each observation tuple are converted to UTF-8 `bytes` by the internal `_b()` helper before crossing into native code; the observation list is materialized into a list of byte-tuples for the native call.

## Classes

None.

## Example

```python
import hl7
import mllp

msg = hl7.build_oru_r01(
    "NEXUSAI", "WARD-A", "EHRS", "HOSPITAL", "MSG-0001",
    "P-100", "Doe", "Jane", "19800101",
    "ORD-0001", "VITALS", "Vital Signs",
    [
        ("NM", "8867-4",  "Heart rate",        "72",  "/min"),
        ("NM", "59408-5", "Oxygen saturation", "98",  "%"),
        ("NM", "8310-5",  "Body temperature",  "37.0", "Cel"),
    ],
)
# `msg` is the CR-terminated ORU^R01 wire bytes; frame it for MLLP transport:
framed = mllp.wrap(msg)
```

## Reading messages (2026-12-12)

### `parse(message)`

Reads one HL7 v2 message (bytes, without MLLP framing) with the parser the
MLLP listener uses: the delimiters the message declares, the same caps, no
truncation. No capability is needed.

- **Returns** a dict whose `type` is:
  - `"adt"`: `event`, `event_time`, `class`, `point_of_care`, `room`, `bed`,
    `facility`, `visit_number`, `patient`.
  - `"orders"`: `kind` (`ORM^O01` or `OML^O21`), `patient` (or `None`),
    `orders` (list; each has `control`, `placer`, `filler`, `status`,
    `has_obr`, `service_code`, `service_text`, `service_system`,
    `requested`, `observed`).
  - `"results"`: `patient` (or `None`), `reports` (list; each has `placer`,
    `filler`, `service_*`, `observed`, `status` and `obx`, a list with
    `value_type`, `id_code`, `id_text`, `id_system`, `value`,
    `value_omitted`, `value_len`, `value_more`, `units`, `range`, `flags`,
    `status`, `time`).
  - `"other"`: a message type this device does not read.
- `patient` has `patient_id`, `patient_authority`, `patient_id_type`,
  `family`, `given`, `birth`, `sex`, `ids_sent`, `other_ids`.
- **Raises** `ValueError(reason)` for a message the listener would answer
  AE or AR (for example `segment-missing`).
- A value never contains a control character (the kernel replaces them
  with a space; text that is neither UTF-8 nor Latin-1
  declared in MSH-18 as `8859/1` is `?`, and so is UTF-8 text in a message
  that declares Latin-1).

### `census()`, `orders()`, `results()`

The records the MLLP listener keeps (RAM only), oldest first, as lists of
dicts with the fields above plus `age_s`. An order also has `exam`: what a
modality last reported over DICOM (MPPS) - `in-progress`, `completed`,
`discontinued`, `conflicting` (two clients disagree), or empty when nothing
was reported. These are patient data sent by
other systems: an administrator must first run `medstream enable mllp`;
otherwise, and always for an agent-started script, they raise `OSError`
(EPERM). Each read writes one audit row with the row count. On an image
without `mllp` they raise `OSError` (ENODEV).

### `remote_patients(server, **query)` (2026-12-23)

Asks a hospital's HL7 v2 server for patients (IHE PDQ query, mutual TLS).

- **query:** `id`, `family`, `given`, `birth` (YYYYMMDD), `sex` (`M`, `F`,
  `O`, `U`); `id`, or `family` with `birth`, is needed (2026-12-27).
- If several patients fit it raises `ValueError` and names nobody. The Admin sets
  how many different patients the app may look up in one hour.
- An answer with a patient whose `id`, `birth` or `sex` is not the one asked
  for is refused whole. Names are not compared: check them yourself.
- **Returns** `(patients, more)`: a list with one dict like `parse()["patient"]`,
  or an empty one, and `False`.
- **Needs** a signed app with the capability `records-search` that an Admin
  approved for this server (`medical app allow <app> search server=<name>`,
  `docs/development/app-medical-access.md`). At most 60 calls an hour, together
  with `fhir.remote_*`.
- **Raises** `OSError` (EPERM) without that, when remote reading is off, and
  always at the Python prompt and for whatever the agent started; its second
  argument says what is missing. `OSError` (ENODEV) on an image without
  `medical-remote`, `ValueError(reason)` otherwise.

These are patient data: never print, log or save them. Setting up the server:
`docs/development/medical-remote.md`.

Guide with runnable examples: `docs/development/medical-listeners.md`.
