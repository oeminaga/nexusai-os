# `dicom` — DICOM PDU builders (A-ASSOCIATE-RQ / C-ECHO-RQ)

- **Source:** `micropython_port/dicom.py`
- **Import:** `import dicom`
- **Native FFI:** `_dicom` (registered natively in `micropython_port/nexusai_mp.c`; backs into the kernel DICOM service `src/kernel/dicom.rs` / `dicom_scp.rs`)
- **Category:** Medical protocols

## Overview

Thin Python façade over the `_dicom` native module that builds raw DICOM Upper-Layer
protocol PDUs — an A-ASSOCIATE-RQ (association request) and a C-ECHO-RQ (verification)
— as `bytes` ready to be sent over a TCP socket (wrapped in TLS in production). It
bridges to the kernel's DICOM stack (`src/kernel/dicom.rs`), which pads AE titles to the
16-byte DICOM limit and encodes Presentation Context items. This module is a
message-construction helper only: it does **not** open sockets, run the association
state machine, or speak to the kernel DICOM SCP (`dicom_scp.rs`, feature `dicom`).
No feature-gate or capability check is performed inside this module; the underlying
kernel build helpers must be present (the `medical-device` / `dicom` feature bundle).

## Constants and module variables

| Name | Value / Type | Meaning |
|------|--------------|---------|
| `TS_IMPLICIT_VR_LE` | `"1.2.840.10008.1.2"` (`str`) | DICOM Implicit VR Little Endian default transfer syntax UID |
| `TS_EXPLICIT_VR_LE` | `"1.2.840.10008.1.2.1"` (`str`) | DICOM Explicit VR Little Endian transfer syntax UID |
| `SOP_VERIFICATION` | `"1.2.840.10008.1.1"` (`str`) | Verification SOP Class UID (DICOM ping / C-ECHO) |
| `STORE_DIR` | `"/rec/dicom"` (`str`) | Folder where the listener stores received objects |

## Functions

### `build_associate_rq(calling_ae, called_ae, sop_class_uid=SOP_VERIFICATION, transfer_syntax_uid=TS_EXPLICIT_VR_LE, max_pdu_length=16384)`

- **Signature:** `build_associate_rq(calling_ae, called_ae, sop_class_uid="1.2.840.10008.1.1", transfer_syntax_uid="1.2.840.10008.1.2.1", max_pdu_length=16384)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `calling_ae` | `str` / `bytes` / `bytearray` | (required) | Calling AE title (local). Kernel pads/truncates to the DICOM 16-byte AE-title limit. |
  | `called_ae` | `str` / `bytes` / `bytearray` | (required) | Called AE title (remote SCP). Same 16-byte padding. |
  | `sop_class_uid` | `str` / `bytes` / `bytearray` | `SOP_VERIFICATION` | Abstract Syntax UID to propose (default: Verification SOP Class). |
  | `transfer_syntax_uid` | `str` / `bytes` / `bytearray` | `TS_EXPLICIT_VR_LE` | Transfer Syntax UID for the proposed presentation context. |
  | `max_pdu_length` | `int` | `16384` | Maximum PDU length to advertise in the association request (bytes). |

- **Returns:** `bytes` — the encoded A-ASSOCIATE-RQ PDU. Byte 0 is the PDU type (`0x01`).
- **Errors:** `None` if the native/kernel builder fails. All string arguments are UTF-8-encoded via the internal `_b()` coercion (`str`/`bytes`/`bytearray` accepted; any other type is stringified first).
- Note: FFI bridge to `_dicom.build_associate_rq`; string inputs are converted to bytes before crossing the FFI boundary.

### `build_cecho_rq(message_id=1)`

- **Signature:** `build_cecho_rq(message_id=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `message_id` | `int` | `1` | DICOM Message ID to embed in the C-ECHO-RQ dataset (unsigned int at the FFI). |

- **Returns:** `bytes` — the encoded C-ECHO-RQ command (DIMSE message wrapped per the negotiated transfer syntax context).
- **Errors:** `None` if the native/kernel builder fails.
- Note: FFI bridge to `_dicom.build_cecho_rq`.

### `build_verification_exchange(calling_ae, called_ae, message_id=1)`

- **Signature:** `build_verification_exchange(calling_ae, called_ae, message_id=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `calling_ae` | `str` / `bytes` / `bytearray` | (required) | Calling AE title; passed through to `build_associate_rq`. |
  | `called_ae` | `str` / `bytes` / `bytearray` | (required) | Called AE title; passed through to `build_associate_rq`. |
  | `message_id` | `int` | `1` | Message ID for the C-ECHO-RQ; passed through to `build_cecho_rq`. |

- **Returns:** `dict` with keys `"associate_rq"` and `"cecho_rq"`, both `bytes` — a ready-to-send DICOM verification (C-ECHO) exchange against the Verification SOP Class with Explicit VR Little Endian.
- **Errors:** Inherits the `None`-on-failure behavior of the two builders (a failed inner call yields a `None` value in the dict).
- Note: Pure-Python convenience composition of the two builders above; no additional FFI.

## Classes

None.

## Example

Based on `micropython_port/demo_medical_protocols.py` (`demo_dicom()`):

```python
import dicom

CALLING_AE = "NEXUSAI"
CALLED_AE  = "PACS_SCP"

# Build a full verification exchange (association + C-ECHO).
exchange = dicom.build_verification_exchange(CALLING_AE, CALLED_AE, message_id=1)

assoc = exchange["associate_rq"]
cecho = exchange["cecho_rq"]
print("PDU type byte: 0x%02x (expect 0x01)" % assoc[0])

# Or build the PDUs individually:
assoc = dicom.build_associate_rq(
    CALLING_AE, CALLED_AE,
    sop_class_uid=dicom.SOP_VERIFICATION,
    transfer_syntax_uid=dicom.TS_EXPLICIT_VR_LE,
    max_pdu_length=16384,
)
cecho = dicom.build_cecho_rq(1)

# assoc / cecho are raw bytes: send over a TCP socket (TLS-wrapped in
# production) to a DICOM SCP, e.g. the kernel's own SCP on port 11112.
```

## Message channel (2026-12-06)

QEMU-verified, board-unverified.

`open()` attaches the script to the kernel's DICOM SCP listener (port 11112).
The kernel owns the connection: the listener, TLS 1.3, the mandatory client
certificate, framing and the protocol replies. The script only reads whole
messages; this channel is receive-only.

An Admin must enable the listener first, at the local console:

```
medstream enable dicom --by <user> <password> <code>
medstream status
```

### `open()`

- **Returns:** a `Channel`.
- **Errors:** `OSError(1)` (EPERM) when the listener is not enabled or the
  script was started by the agent; `OSError(16)` (EBUSY) when another script
  already holds the channel; `OSError(19)` (ENODEV) when the listener is not
  running (image built without the feature, or network down).

### `Channel`

| Method | Meaning |
|--------|---------|
| `recv(timeout=None)` | Next `Message`, or `None` after `timeout` seconds. `None` waits until a message arrives (Ctrl-C interrupts); `0` polls once. |
| `send(conn, data)` | Always refused with `OSError(1)`: the SCP has nothing of its own to send. |
| `peers()` | `[(conn, peer)]` for the peers connected right now. Always empty for DICOM |
| `status()` | `{"dropped": n, "pending": n}`. |
| `close()` | Detach. Also happens when a `python run` script ends. Usable as a context manager. |

### `Message`

| Attribute | Type | Meaning |
|-----------|------|---------|
| `data` | `bytes` | A stored-object notice as one line of JSON: `path`, `sop_class`, `sop_instance`, `size`. Never the data set. |
| `peer` | `str` | SHA-256 fingerprint (64 hex characters) of the client certificate the kernel verified. |
| `conn` | `int` | Handle of the peer's connection, for `send`. It stops working when that peer disconnects. |

### What the script receives

Each successful C-STORE produces one notice saying where the kernel stored
the object (`/rec/dicom/<sop_instance_uid>.dcm`; a UID longer than 28
characters is stored as `u-<24 hex of its sha256>.dcm`, so use the notice's
`path`). The script reads the file
through the normal file API, under the file-system ACL. If the script does
not read fast enough, further notices are dropped and counted in
`status()["dropped"]`; the C-STORE response is unaffected.

### Example

```python
import dicom, json

with dicom.open() as ch:
    m = ch.recv(timeout=60)
    if m is not None:
        note = json.loads(m.data)
        print("stored", note["path"], note["size"], "bytes")
```

## Stored objects (2026-12-12)

### `info(data)`

File meta and query attributes of a DICOM Part 10 file (bytes; the first
64 KiB are enough), read by the listener's bounded reader. Keys:
`transfer_syntax`, `meta_sop_class_uid`, `meta_sop_instance_uid`,
`dataset_offset` and, for Implicit VR Little Endian, `patient_name`,
`patient_id`, `study_date`, `study_time`, `accession_number`, `modality`,
`study_instance_uid`, `series_instance_uid`, `sop_class_uid`,
`sop_instance_uid`, `study_id`, `series_number`, `instance_number`,
`specific_character_set`. Raises `ValueError(reason)` for a file it cannot
read (`not-part10`, `bad-file-meta`, `truncated`, `malformed`, ...).

### `stored()`

Sorted paths of the objects the listener stored in `/rec/dicom`. Needs the
permission described under `find()`.

### `find(**keys)`

`find(patient_id="A1")`, `find(patient_name="DOE^*", modality="OT")`:
searches the stored files, exact or with `*` and `?`, and returns
`[(path, info)]`, sorted by path. The kernel reads the files; it is not a
network C-FIND and has no date ranges or UID lists. An object the
listener's reader cannot walk (not Part 10, another transfer syntax) is
listed by `stored()` and never matched by `find()`.

The stored objects are patient data other systems sent. `stored()`,
`find()` and every file call of a script under `/rec/dicom` (open, list,
stat, copy, rename) need the MedStream capability and the operator's
`medstream enable dicom`; a script the agent started is always refused.
A refusal is `OSError` and is audited. `stored()` and `find()` write one
audit row with the number of objects, opening a file one row per file;
no row holds a value.

### `load_image(path)`

`medimage.MedicalImage.from_dicom` on the file.

**Returns `None` on every device today.** The image natives need a signed-in
user and the right `phi-read`, and the device has no way yet to sign a user in
for a script, signed app or not. `stored()`, `find()` and reading the file
itself work.

Once that exists, `None` also means that the picture was refused: a form the device does not
decode, or a compressed picture that is cut short or damaged. Such a picture
is never shown in part (JPEG Baseline since 2026-12-29). The file stays in
`/rec/dicom` as it was received. What is decoded: [`medimage`](medimage.md).

Guide with runnable examples: `docs/development/medical-listeners.md`.
