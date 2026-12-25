# `records` — ask a hospital's records about one patient

- **Source:** `micropython_port/records.py`
- **Import:** `import records`
- **Native FFI:** `_medchan` (through `medchan.py`)
- **Category:** Medical protocols
- **Needs:** an image with the feature `medical-remote`

A signed app asks one question in plain words. The device's own model picks the
kind of record and words the answer. The device makes the look-ups, on one
server only, and checks the sentence against the records. A sentence that does
not fit is dropped, and the device's own sentence takes its place when it has
one.

Tested in QEMU with made-up patients and scripted model replies. Not yet run on
a board or against a hospital's server.

## Before an app may ask

The whole way from signing to taking an approval back is in
[medical access for your app](../development/app-medical-access.md).

1. The app is signed and its manifest names `records-ask`
   (`tools/py_app.py sign <folder> --caps records-ask ...`). Without `audit-write` in the same list the app's
   `print` writes nothing.
2. The server is set up and reading is on: `medical remote add ...`,
   `medical remote on` ([guide](../development/medical-remote.md)).
3. An Admin approves the app for this server at the local console:
   `medical app allow <app> ask server=<name> --by <admin> <password> <code>`.
   Nobody signs in for a question: whoever can use the app can read records.
   `medical app list` shows what is approved, `medical app remove` takes it back.
4. A local model is loaded and no remote model is active.

`medical remote agent on` is not needed. It is for a clinician's own questions
at the console.

## Example

```python
import records

try:
    r = records.ask("Last potassium of Miller, born 1980-01-31?", server="ehr")
except records.NotAllowed as e:
    label.text = str(e)          # the reason and the next step
except records.Unavailable as e:
    label.text = str(e)          # try again later
else:
    label.text = r.answer or "No answer"
    notes.text = "\n".join(r.notes)
```

**Patient data:** show it on the app's own screen. Do not `print` it: the
console is logged. The same holds for the question.

## Functions

### `ask(question, server)`

| Name | Type | Description |
| --- | --- | --- |
| `question` | `str` | One question about one patient, one line, at most 1000 bytes. It holds the patient's id (`patient=<id>` on a FHIR server, `id=<id>` on an HL7 server) or the name and the birth date (`born 1980-01-31`). |
| `server` | `str` | The name of the server, as an Admin entered it. |

- **Returns:** an `Answer`. The call blocks until then; Ctrl-C stops it.
- **Each question stands alone.** "Their potassium" has no patient. A name
  without a birth date is refused before anything is sent, with the reason in
  `notes`. The record must hold the same birth date.
- **One id, written as an id.** "Patient 45" may be an age, so it needs the
  birth date too. Two ids are refused.
- **Nothing is passed over.** A number, or a word with `=` or `:`, that the
  device does not understand is refused before anything is sent: `pid=777`,
  `MRN:777`, "bed 4", "at 08:30". Understood are the one id, the birth date
  (`born 1980-01-31` or `born=1980-01-31`), a day of a value
  ("on 2026-12-20", only in this form), a time span ("the last 3 days")
  and laboratory names such as HbA1c.
- **No initials, no ages, no other people.** Refused as well: a single letter
  ("D. Miller"), an age ("45 years old"), and words that point to somebody else
  ("not", "other", "next to", "family", "doctor").
- **A sex is compared.** "Male", "man", "Mr" and the like must fit the record.
  If they do not, or the record has no sex, no results are read. "He", "his",
  "she" and "her" are compared in the same way, "their" is not.
- **Every name the device recognises must be in the record.** A word it does not
  know counts as a name, and so does a word with a capital letter inside the
  question: ask one sentence in plain words. `notes` says which word it was. A
  name that is also a laboratory or an ordinary word ("Quick", "Head", "Iron")
  is not always recognised and then not compared: the id or the birth date
  decides.
- **Limits:** 60 questions per app and hour, 6 look-ups per question. A question
  that is refused for its words counts too. A restart of the device gives no
  new ones.
- **Raises:** `NotAllowed`, `Unavailable`, `ValueError` for a question or server
  that is no usable text. No exception text holds the question or patient data.

## Classes

### `Answer`

| Attribute | Type | Description |
| --- | --- | --- |
| `answer` | `str` or `None` | One sentence with the time of the record it is about, or `None` when there is none. |
| `by` | `"model"`, `"device"` or `None` | Who worded the sentence. |
| `patient` | `str` or `None` | The patient's record in one line. |
| `records` | `list` of `str` | The records that were read, one line each. |
| `notes` | `list` of `str` | What was read, the limits of the answer, reference ranges and, without an answer, why. |

**The time in the answer.** The device adds it to the model's sentence, from the
record it checked: `The last potassium was 4.10 mmol/L. (record of 2026-12-20
08:00 UTC)`. With several records each has its time. A stay has its admission
day, an order its order day; without one it says `(the record has no time)`. The
device's own sentence names the time in its words. Do not cut it off, and do not
compare the whole text of an answer with a fixed one.

**No answer, only records:** a question that names another time than now ("during
surgery", "at the time of the CT", "when she was worse", "2 weeks ago"), one
about orders or stays that names any time, and one for the highest or lowest
value. The device does not compare values with each other, nor orders and stays
with a time. `notes` says why. A value of a day that is on record is answered
("on 2026-12-20"). The [guide](../development/app-medical-access.md#questions-about-another-time)
has a table.

**Not every word for a time is known.** "Potassium at the last CT" is answered
with the newest value. The time in the answer shows it.

Show `notes` together with the answer. `repr()` shows no content on purpose.

The checks cover figures, words and whose record it is. They do not make the
answer a medical judgement: show the records too, so a person can compare.

### `NotAllowed(Exception)`

The call may not be made: the app is not signed, not approved for this server,
has asked too often, reading is switched off, or the output of the console is
being captured. The text names the reason and the next step.

### `Unavailable(Exception)`

Not possible now: no model is loaded, a remote model is active, a clinician's
agent session is open, another model or voice call is running, or the server
does not answer.

## The app's own chat

From its first answer to its end, an app may talk to the device's own model
only: `_llm.chat` and `_llm.vision_chat` refuse a remote model, and no text or
hash of these chats is logged.

## What is kept

The audit trail and `log io` hold the app's number (`app:<id>`), the server and
counts. They hold no question, name, id or value. When the app ends, the device
clears what the model still held of the questions.
