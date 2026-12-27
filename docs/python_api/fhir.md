# `fhir` — FHIR R4 resource builders for device-side scripts

- **Source:** `micropython_port/fhir.py`
- **Import:** `import fhir`
- **Native FFI:** `_fhir`
- **Category:** Medical protocols

## Overview

`fhir` is a thin Python shim over the kernel's `_fhir` native FFI module. It
provides builders that assemble FHIR R4 JSON resources — an `Observation` and
a `Bundle` wrapping pre-serialized entry payloads — and hand them back as
bytes ready for transmission. The actual FHIR R4 HTTPS server (read-only
routes on port 8443) lives in the kernel (`src/kernel/fhir.rs`, feature
`fhir-r4`); this module is only the client-side resource-construction helper
for device scripts. There are no capability checks or platform gates in this
file for the builders — those calls go straight to the native module.

## Constants and module variables

None.

## Functions

### `build_observation(obs_id, patient_ref, code, display, value, unit, code_system="http://loinc.org", unit_code=None, status="final")`

- **Signature:** `build_observation(obs_id, patient_ref, code, display, value, unit, code_system="http://loinc.org", unit_code=None, status="final")`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `obs_id` | `str` or `bytes`/`bytearray` | — (required) | Logical id of the Observation resource. |
| `patient_ref` | `str` or `bytes`/`bytearray` | — (required) | Reference to the subject Patient, e.g. `"Patient/123"`. |
| `code` | `str` or `bytes`/`bytearray` | — (required) | Observation code (e.g. a LOINC code). |
| `display` | `str` or `bytes`/`bytearray` | — (required) | Human-readable display text for the code. |
| `value` | `str` or `bytes`/`bytearray` | — (required) | Stringified valueQuantity value (e.g. `"98.6"`). |
| `unit` | `str` or `bytes`/`bytearray` | — (required) | Human-readable unit text (e.g. `"degF"`). |
| `code_system` | `str` or `bytes`/`bytearray` | `"http://loinc.org"` | Code system URI for the observation code. |
| `unit_code` | `str` or `bytes`/`bytearray` or `None` | `None` → falls back to `unit` | UCUM-style unit code; defaults to the `unit` text when not given. |
| `status` | `str` or `bytes`/`bytearray` | `"final"` | Observation status code (FHIR ObservationStatus, e.g. `"final"`, `"preliminary"`). |

- **Returns:** `bytes` — the serialized FHIR R4 Observation JSON document, produced by the native `_fhir.build_observation`.
- **Errors:** no explicit error handling in the shim; encoding failures or invalid arguments surface from the native `_fhir` module or the internal `_b` helper.
- **Note:** FFI bridge. All nine arguments are converted to UTF-8 `bytes` by the internal `_b()` helper before crossing into native code; `unit_code=None` is resolved to the `unit` string before the call.

### `build_bundle(bundle_id, entries)`

- **Signature:** `build_bundle(bundle_id, entries)`
- **Parameters:**

| Name | Type | Default | Description |
| --- | --- | --- |
| `bundle_id` | `str` or `bytes`/`bytearray` | — (required) | Logical id of the Bundle resource. |
| `entries` | iterable of `str`/`bytes`/`bytearray` | — (required) | Pre-serialized resource payloads (typically the output of `build_observation`); each is converted to `bytes` and wrapped as one `entry` with `fullUrl`/`resource` in the resulting bundle. |

- **Returns:** `bytes` — the serialized FHIR R4 Bundle JSON document (type inferred by the native side), produced by `_fhir.build_bundle`.
- **Errors:** no explicit error handling in the shim; failures surface from the native `_fhir` module.
- **Note:** FFI bridge. Every element of `entries` is run through `_b()`; pass a list — the shim materializes it into a list of `bytes` before the native call.

## Classes

None.

## Example

```python
import fhir

obs = fhir.build_observation(
    "obs-1", "Patient/123", "8867-4", "Heart rate",
    "72", "beats/minute", status="final",
)
bundle = fhir.build_bundle("bundle-1", [obs])
# `bundle` is bytes containing the FHIR R4 Bundle JSON; send it over the
# kernel's FHIR HTTPS client path or store it in the filesystem.
```

## The device's profile and its checker (2026-12-12)

These call the checker behind `POST /fhir/DeviceDefinition/$validate`
(`kernel::fhir_profile` through `_medchan.proto`). They need no capability
and store nothing. On an image without `fhir-r4` they raise `OSError`
(ENODEV).

### `profile()`

Returns the StructureDefinition (dict) of the profile the device's own
DeviceDefinition follows.

### `validate(resource)`

- **resource:** a DeviceDefinition as dict, str or bytes, or a Parameters
  resource wrapping one.
- **Returns:** the OperationOutcome (dict). A conforming resource has one
  `information` issue; each problem is an `error` issue with a fixed text
  and the element path in `expression`.

### `conforms(resource)`

`True` when `validate()` reports no `error` or `fatal` issue.

## Records the device keeps (2026-12-23)

What the HL7 and 11073 listeners keep, as FHIR resources. An administrator
must have run `medstream enable mllp` and/or `medstream enable ieee11073`;
each covers its own records. Otherwise, and always for an agent-started
script, these raise `OSError` (EPERM).

### `open()`

A `Changes` reader; one at a time (`OSError` EBUSY). Works with `with`.

- **`recv(timeout=None)`:** what one message changed, as a list of dicts with
  `event` (`created`, `updated`, `removed`), `resourceType` and `id`; `None`
  after `timeout` seconds. `timeout=0` polls once.
- **`status()`:** dict with `dropped` and `pending`. `dropped` above 0 means
  notices were lost: read the records again.
- **`close()`**

### `kept(resource_type, resource_id=None, query="")`

One resource (dict), or `None` when there is none with that id. Without an
id, a searchset Bundle: `kept("Observation", query="code=8867-4")`, with the
search parameters of the FHIR endpoint; a refused query is a `ValueError`.
Every number is a string, as in `remote_read()`. `OSError` ENODEV on an image
without `medical-remote`.

## A hospital's FHIR server (2026-12-23)

Read-only, and since 2026-12-24 for signed apps only. An administrator enters
the server, switches remote reading on (`docs/development/medical-remote.md`) and
approves the app for this server: `medical app allow <app> search
server=<name>`. The app's manifest needs the capability `records-search`
(`docs/development/app-medical-access.md`). Without that, and always at the
Python prompt and for whatever the agent started, these raise `OSError` (EPERM);
the second argument says what is missing. At most 60 calls an hour, every page is
one. These are raw patient records: never print, log or save them, and nothing
checks what the app makes of them. `records.ask()` gives checked answers. Every other
failure is `ValueError(reason)`: no connection, a certificate that does not
match, an HTTP error, or an answer about another patient. On an image without
`medical-remote` they raise `OSError` (ENODEV).

Every number in these answers is a string with the characters the server
sent, such as `"4.10"`: a device float keeps only about seven digits. Use
`float()` to compute with one.

### `remote_read(server, resource_type, resource_id)`

One `Patient`, `Encounter`, `Observation` or `ServiceRequest` as a dict.

### `remote_search(server, resource_type, params)`

- **params:** dict of search parameters, for example
  `{"patient": "p1", "code": "8867-4", "_count": "50"}`. A list repeats a
  date: `{"patient": "p1", "date": ["ge2026-01-01", "le2026-01-31"]}`.
  Everything but `Patient` needs `patient` or `_id`; a parameter the device
  does not know is refused before anything is sent.
- **One patient at a time (2026-12-27):** a `Patient` search needs `_id`,
  `identifier`, or `family` with a full `birthdate`. If several patients fit it
  raises `ValueError` and names nobody; it has no next page. Other records are
  given only for a patient this run has found, with such a search or with
  `remote_read(server, "Patient", id)`.
- **Different patients per hour:** the Admin sets the number with the approval
  (`patients=<n>`, 20 when left out). One more raises `OSError` (EPERM).
- **Returns:** one page, the server's searchset Bundle (dict).

### `remote_next(server)`

The next page of the last search this app made on that server in this run, or
`None`. Also `None` after a search that failed: ask again.

Guide with runnable examples: `docs/development/medical-listeners.md`.
