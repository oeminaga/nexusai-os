# `results` — send a device's readings to a hospital's EHR

- **Source:** `micropython_port/results.py`
- **Import:** `import results`
- **Native FFI:** `_medchan` (through `medchan.py`)
- **Category:** Medical protocols
- **Needs:** an image with the feature `medical-send`

A signed app names a patient and the readings of one connected IEEE 11073
device. The device's own panel asks a clinician to sign in, shows patient and
values, and sends after a typed `yes`. With a separate approval the app may send
without anybody looking; the message then says so.

Tested in QEMU with made-up patients and test servers, in test mode only. Not
yet run on a board, with a real 11073 device or against a hospital's EHR.

## Before an app may send

The whole way from signing to taking an approval back is in
[medical access for your app](../development/app-medical-access.md).

1. The app is signed and its manifest names `results-send`, for sending without
   a clinician `results-unattended`
   (`tools/py_app.py sign <folder> --caps results-send ...`).
2. `medical send` is set up: the server, the device's label, the time zone and
   `medical send on` ([guide](../development/medical-send.md)).
3. An Admin approves the app for this server at the local console:
   `medical app allow <app> send server=<name> --by <admin> <password> <code>`,
   or `send-unattended` instead of `send`. A change of the app or of the
   server's entry ends the approval.

## Example

```python
import results

try:
    for d in results.offered("ehr"):
        if d.label == "Oximeter-4":
            out = results.send("ehr", patient="12345", family="Smith",
                               birth="1980-01-31", device=d.device,
                               readings=[r.n for r in d.readings])
            label.text = out.outcome + " " + out.why
except (results.NotAllowed, results.NotOffered) as e:
    label.text = str(e)          # the reason; nothing was sent
```

**Patient data:** never `print`, log or save patient, name, birth date or
values: the console is logged.

## Functions

### `offered(server)`

What could be sent now: readings of the last 15 minutes from devices with a
label.

- **Returns:** a `list` of `Device`.
- **Raises:** `NotAllowed`, `ValueError`.

### `send(server, patient, family, birth, device, readings, unattended=False)`

| Name | Type | Description |
| --- | --- | --- |
| `server` | `str` | The name of the entry in `medical send list`. |
| `patient` | `str` | The patient's id in the hospital's system. |
| `family` | `str` | The family name in the same record. Upper and lower case do not matter, everything else does. |
| `birth` | `str` | The birth date in the same record, `YYYY-MM-DD`. |
| `device` | `str` | `Device.device` |
| `readings` | `list` of `int` | `Reading.n` of the readings to send, all of this device. |
| `unattended` | `bool` | `True`: nobody is asked. Needs the approval `send-unattended`. |

- **Returns:** a `Sent`. The call blocks until then.
- **All three must fit.** When id, name and birth date are not those of one
  record, the answer is "not-sent" with one and the same reason, whichever was
  wrong.
- **The panel** takes the main screen, also from a live picture, and runs on the
  local console too. ESC, any word but `yes`, a wrong sign-in or two minutes
  without an answer end it, and nothing is sent. The app gets none of the keys
  typed there. No screenshot or recording shows it. Afterwards `gui` and `ui`
  windows draw themselves again; an app that draws with `_gui` gets its picture
  back as it was.
- **Unattended:** the message marks the values as not verified (`R` in HL7,
  `preliminary` in FHIR) with the sentence "Sent automatically by a monitoring
  device; not checked by a person." The device cannot know who wears the
  sensor: that link is the app's responsibility.
- **Limits:** 30 sends per app and hour, failed ones included; one patient and
  one device per call. Not from inside the tick of a model or voice call.
- **Raises:** `NotAllowed`, `NotOffered`, `ValueError` for an argument that is
  not usable. No exception text holds patient data.

### `unconfirmed()`

How many sends of this device have no known outcome (`int`).

## Classes

### `Device`

| Attribute | Type | Description |
| --- | --- | --- |
| `device` | `str` | Its id for `send`. |
| `label` | `str` | The name an Admin gave it. |
| `readings` | `list` of `Reading` | What can be sent. |
| `left_out` | `list` of `(str, int)` | Why readings are not offered, and how many. |

### `Reading`

| Attribute | Type | Description |
| --- | --- | --- |
| `n` | `int` | Its number for `send`. |
| `name`, `value` | `str` | What was measured, and the value with its unit. |
| `at` | `str` | Time in UTC, `2026-12-24T10:42:00Z`. |
| `stamped` | `bool` | `True`: the measuring device's own time. `False`: the time of receipt. |

### `Sent`

| Attribute | Type | Description |
| --- | --- | --- |
| `outcome` | `str` | `"accepted"`, `"refused"` (by the server), `"not-sent"` or `"unknown"`. |
| `reference` | `str` | The message's own number, `""` without one. |
| `why` | `str` | The reason in the device's fixed words. |
| `n` | `int` or `None` | With `"unknown"`: the number for `medical send retry` and `discard`. |

**After `"unknown"` do not send again.** The results may have arrived. A
clinician checks the EHR and settles it at the console with
`medical send retry <n>` or `medical send discard <n>`.

## Exceptions

| Name | Meaning |
| --- | --- |
| `NotAllowed` | The call may not be made: no signed app, no approval, approval taken back, switched off, too often. The text holds the next step. |
| `NotOffered` | A reading is too old, already sent, of another device or named twice. Ask `offered` again. |

## A picture is not the panel

Any script can draw something that looks like this panel and ask for a
password. The device cannot prevent that. Approve only apps whose code the
hospital knows.
