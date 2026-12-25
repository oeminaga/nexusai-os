# `mllp` — MLLP framing and HL7 v2 ACK construction for device-side scripts

- **Source:** `micropython_port/mllp.py`
- **Import:** `import mllp`
- **Native FFI:** `_mllp` (wraps `nexusai_mllp_wrap` / `nexusai_mllp_build_ack` in `src/kernel/python.rs`, implemented over `src/kernel/mllp.rs`)
- **Category:** Medical protocols

## Overview

Thin MicroPython shim over the kernel's MLLP (Minimal Lower Layer Protocol)
transport for HL7 v2 messaging — the wire framing used by the kernel's
TLS/mTLS MLLP listener on port 2575 (feature `mllp`, part of the
`medical-device` bundle). It provides two operations: framing an HL7
payload with the MLLP SB/EB/CR envelope, and building an HL7 v2 ACK
(`MSH` + `MSA`) response message. There is no unwrap/decode function
exposed on the device side; reception is handled by the kernel listener.

The module accepts `str`, `bytes`, or `bytearray` for every text argument
and normalizes them to UTF-8 `bytes` before crossing the FFI boundary
(helper `_b`). On any kernel-side failure (oversized payload, non-UTF-8
field, invalid ack code, or a kernel image built without the `mllp`
feature) the FFI returns `None` instead of raising — callers must check
for `None`. This None-on-error contract differs from CPython convention,
where such failures would normally raise.

## Constants and module variables

| Name | Value / Type | Meaning |
|------|--------------|---------|
| `ACK_ACCEPT` | `0` (`int`) | MSA-1 code selecting an **AA** (Application Accept) acknowledgement |
| `ACK_ERROR` | `1` (`int`) | MSA-1 code selecting an **AE** (Application Error) acknowledgement |
| `ACK_REJECT` | `2` (`int`) | MSA-1 code selecting an **AR** (Application Reject) acknowledgement |

Any other `ack_code` value passed to `build_ack` is rejected by the kernel
and results in a `None` return.

## Functions

### `wrap(hl7_payload)`

- **Signature:** `wrap(hl7_payload)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `hl7_payload` | `str`, `bytes`, or `bytearray` | required | Raw HL7 v2 message bytes (VT-delimited segments, e.g. the output of `hl7.build_oru_r01`); strings are encoded as UTF-8 |

- **Returns:** `bytes` — the framed message: `[SB=0x0B] + payload + [EB=0x1C, CR=0x0D]`, ready to send over a TCP connection to port 2575.
- **Errors:** Returns `None` when the kernel rejects the frame — payload larger than the 4 MiB kernel limit (`MLLP_MAX_MESSAGE_BYTES`), allocation failure, or a kernel image built without the `mllp` feature. No exception is raised.
- FFI bridge directly into `kernel::mllp::wrap`; framing only — no TLS or socket handling here.

### `build_ack(sending_app, sending_facility, receiving_app, recv_facility, msg_control_id, orig_control_id, ack_code=ACK_ACCEPT, text="")`

- **Signature:** `build_ack(sending_app, sending_facility, receiving_app, recv_facility, msg_control_id, orig_control_id, ack_code=ACK_ACCEPT, text="")`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `sending_app` | `str`, `bytes`, or `bytearray` | required | MSH-3: sending application name |
  | `sending_facility` | `str`, `bytes`, or `bytearray` | required | MSH-4: sending facility |
  | `receiving_app` | `str`, `bytes`, or `bytearray` | required | MSH-5: receiving application |
  | `recv_facility` | `str`, `bytes`, or `bytearray` | required | MSH-6: receiving facility |
  | `msg_control_id` | `str`, `bytes`, or `bytearray` | required | MSH-10: control ID of this ACK message itself |
  | `orig_control_id` | `str`, `bytes`, or `bytearray` | required | MSA-2: MSH-10 control ID of the message being acknowledged |
  | `ack_code` | `int` | `ACK_ACCEPT` (`0`) | MSA-1 acknowledgement code: `0` → `AA`, `1` → `AE`, `2` → `AR` (see the module constants); any other value is rejected |
  | `text` | `str`, `bytes`, or `bytearray` | `""` | Optional MSA-3 free-text; truncated by the kernel to 80 bytes on a UTF-8 boundary. Per kernel contract this field must not contain PHI. Empty string means the field is omitted. |

- **Returns:** `bytes` — a complete HL7 v2 ACK message (`MSH|^~\&|...|ACK||...|P|2.5.1\r` + `MSA|<code>|<orig_control_id>[|<text>]\r`). The kernel fills MSH-7 with the device wall clock in UTC (`YYYYMMDDHHMMSS+0000`) and HL7-escapes the field values. Returns `None` while the device clock is unset (UCF TIME-001).
- **Errors:** Returns `None` when the kernel rejects the request — a non-`str`/`bytes` field that is not valid UTF-8, an `ack_code` outside 0–2, or a kernel image built without the `mllp` feature. No exception is raised.
- FFI bridge into `kernel::mllp::build_ack` (AckParams); note this returns the raw ACK message, **not** MLLP-framed — pass the result through `wrap()` before putting it on the wire.

## Classes

None.

## Example

Based on the usage in `micropython_port/demo_medical_protocols.py` (`demo_mllp`):

```python
import hl7
import mllp

# Build a raw HL7 ORU^R01 observation message.
raw = hl7.build_oru_r01(
    "NEXUSAI", "WARD-A", "EHRS", "HOSPITAL", "MSG-0002",
    "P-1001", "DOE", "JANE", "1980-01-01",
    "ORD-0002", "VITALS", "Vital Signs",
    [("NM", "8867-4", "Heart rate", "72", "/min")],
)

# MLLP-frame it: SB (0x0B) ... EB (0x1C) CR (0x0D)
framed = mllp.wrap(raw)
if framed is None:
    raise RuntimeError("MLLP wrap rejected by kernel")

# Build an AA acknowledgement for MSG-0002 and frame it for the wire.
ack = mllp.build_ack(
    "EHRS", "HOSPITAL",      # sending app / facility
    "NEXUSAI", "WARD-A",     # receiving app / facility
    "ACK-0002",              # this ACK's own control ID
    "MSG-0002",              # control ID of the message being acked
    mllp.ACK_ACCEPT,         # 0 -> MSA-1 = AA
    "accepted",
)
if ack is not None:
    wire_ack = mllp.wrap(ack)
```

## Message channel (2026-12-06)

QEMU-verified, board-unverified.

`open()` attaches the script to the kernel's MLLP listener (port 2575).
The kernel owns the connection: the listener, TLS 1.3, the mandatory client
certificate, framing and the protocol replies. The script only reads whole
messages and hands whole messages back.

An Admin must enable the listener first, at the local console:

```
medstream enable mllp --by <user> <password> <code>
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
| `send(conn, data)` | Send one HL7 message (unframed; the kernel adds SB/EB/CR) to a connected, authenticated peer. `OSError(11)` (EAGAIN) until the peer has ACKed the previous one or an earlier send has gone out; `OSError(90)` over 64 KiB; `OSError(107)` when the peer left. |
| `peers()` | `[(conn, peer)]` for the peers connected right now. |
| `status()` | `{"dropped": n, "pending": n}`. |
| `close()` | Detach. Also happens when a `python run` script ends. Usable as a context manager. |

### `Message`

| Attribute | Type | Meaning |
|-----------|------|---------|
| `data` | `bytes` | The HL7 message without MLLP framing. |
| `peer` | `str` | SHA-256 fingerprint (64 hex characters) of the client certificate the kernel verified. |
| `conn` | `int` | Handle of the peer's connection, for `send`. It stops working when that peer disconnects. |

### What the sender sees

- With **no script attached** the listener answers exactly as before: `AA`
  for a message whose MSH parses, `AE` otherwise.
- With a script attached, the kernel **holds the ACK**. `AA` is sent at the
  moment `recv()` returns the message, so `AA` means "a script has it".
- If no `recv()` takes the message within 5 seconds, or the script closes or
  ends first, the sender gets `AE` with the text `Receiver busy` and retries.
- A message over 4 MiB gets `AR` with the text `Message too large`, with or
  without a script. A message of that size needs one free block as large in the
  Python heap (32 MiB): if there is none, `recv()` raises `MemoryError`, the
  message is not taken, and a later `recv()` can still take it within the 5 seconds.
- When the script sends a message, the peer's ACK arrives through `recv()`
  like any other message. The kernel does not answer an ACK.

### Example

```python
import mllp

with mllp.open() as ch:
    while True:
        m = ch.recv(timeout=1.0)
        if m is None:
            continue
        print("got", len(m.data), "bytes from", m.peer[:16])
```
