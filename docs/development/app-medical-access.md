# Medical access for your app and the agent

An app on the device can ask a hospital's records about a patient, and send a
connected device's readings to the hospital's electronic health record (EHR).
Both start with a permission: you sign the app, and an Admin of the site
approves it for one server. The device's own agent can get the same permission.

| What | In Python | Approval |
| --- | --- | --- |
| Ask about a patient | `records.ask()` | `ask` |
| Send readings, a clinician confirms | `results.send()` | `send` |
| Send readings, nobody is asked | `results.send(..., unattended=True)` | `send-unattended` |

The functions are described in [records](../python_api/records.md) and
[results](../python_api/results.md). A small complete app is
[`examples/nxtools/ward-round`](../../examples/nxtools/ward-round/main.py).

**Tested** in QEMU (the emulator) with test servers from this repository,
made-up patients, scripted model replies and sends in test mode only. **Not
tested:** a board, a real EHR, a real IEEE 11073 device, a real model behind
`records.ask`, and production mode. Do not rely on it for patient care.

## What you need

- An image that can do it. Asking needs the feature `medical-remote`: on a
  board, `make flash MEDICAL_REMOTE=1`. Sending needs `medical-send`, which is
  in no board image; for QEMU, `make build DEV_FEATURE=medical-device,medical-send`.
- The servers, entered by an Admin: [`medical remote`](medical-remote.md) for
  asking, [`medical send`](medical-send.md) for sending. Permission to read is
  not permission to send.
- For asking, a local model that is loaded, and no active remote model.
- A signing key the device trusts (step 2).

## 1. Write the app

An app is a folder with a `main.py`. Its name has 1 to 24 characters: small
letters, digits, `_` and `-`. The name `agent` is taken.

```python
import records

r = records.ask("Last potassium of Miller, patient=p1, born 1980-01-31?",
                server="ehr")
lines = [r.answer or "No answer"] + r.records + r.notes
```

- **Show `notes` and `records` beside the answer.** `notes` says what was read,
  what may be missing, and why there is no answer. The device checks figures,
  words and whose record it is. A person still has to compare.
- **Show the whole answer.** It ends with the time of its record (see
  [Questions about another time](#questions-about-another-time)).
- **Do not print patient data.** The console is logged. Show it in the app's
  own window.
- **Do not send again after `"unknown"`.** The results may have arrived. A
  clinician looks in the EHR and settles it at the console.

### Questions that are refused

Every question names one patient: by id (`patient=<id>` on a FHIR server,
`id=<id>` on an HL7 server), or by name and birth date (`born 1980-01-31`).
"Their potassium" names nobody.

The device refuses what it does not understand instead of passing over it, and
names the word. Then nothing is read:

- ages, initials, bed numbers, clock times, values;
- "not X", relatives and other people, "the previous patient", "in her room";
- a birth without a date ("born today", "the birth date"). "What is the birth
  date of patient=p1?" works;
- a bare span ("72 hours"). "In the last 72 hours" is understood;
- "the previous one", "the most recent one", "and the latest one". "The most
  recent potassium" works.

A word it does not know counts as a name and has to be in the record. If it is
not there, no results are read ("the reason for admission"). "He", "her", "Mr"
and the like are compared with the sex on record. If they do not fit, or the
record has no sex, no results are read. "Their" is not compared.

One limit remains. A name that is also a laboratory or an ordinary word
("Quick", "Head", "Iron") is not always recognised, and then not compared.
Name, id and birth date together are the safest question.

### Questions about another time

Every answer carries the time of its record:

```
The last potassium was 4.10 mmol/L. (record of 2026-12-20 08:00 UTC)
```

Without a time in the record it says `(the record has no time)`. A stay has its
admission day, an order its order day. When the device words the answer itself,
the time stands in its sentence.

| Question | What you get |
| --- | --- |
| "last", "latest", "newest", "recent potassium"; "when was the potassium measured" | The newest value read |
| "potassium on 2026-12-20" | The value of that day, if there is one |
| "when was patient=p1 admitted", "which orders" | The stay or order on record |
| "potassium during surgery", "at the last visit", "in the past", "yesterday", "2 weeks ago", "in the last 72 hours", "in May" | `records` and a note, no `answer` |
| "at the time of the CT", "when she was worse", "at discharge" | `records` and a note, no `answer` |
| Orders or stays with any time: "orders on 2026-12-20", "recent orders", "where was patient=p1 last time" | `records` and a note, no `answer` |
| "highest", "lowest", "maximum", "minimum" | `records` and a note, no `answer` |

- **The device does not compare values.** The highest or lowest one is for a
  person to find in `records`.
- **It does not compare orders and stays with a time.** The days stand in
  `records`.
- **It does not know every word for a time.** "Potassium at the last CT", "with
  fever" or "at home" is answered with the newest value. Only the time in the
  answer shows that. Do not cut it off.

## 2. Sign it

The signature covers every `.py` and `.mpy` file of the folder, at most 64
files and 2 MiB. It needs an Ed25519 and an ML-DSA-65 key, and OpenSSL 3.5 or
newer. For a lab, make both:

```bash
python3 tools/sign_sandbox_manifest.py keygen --priv-out ed.pem --pub-out sandbox.pub.raw
python3 tools/sign_ota_manifest.py keygen --algorithm ml-dsa-65 --out pq.pem
```

The second command also writes the public half, `pq.pub`. The device needs both
public halves, stored as `/nexusai-ops/keys/sandbox.pub.raw` and
`/nexusai-ops/keys/sandbox_mldsa65.pub`, and reads them at boot. Step 3 of
[Rattle apps](rattle-apps.md) has the commands. Then sign:

```bash
python3 tools/py_app.py sign examples/nxtools/ward-round --key ed.pem --pq-key pq.pem \
  --script-id 40 --version 1 --caps fs-read,audit-write,records-ask,results-send \
  --out ward-round.py.nsmf
```

| Right in `--caps` | What the app may do |
| --- | --- |
| `records-ask` | `records.ask()` |
| `results-send` | `results.send()`; a clinician confirms |
| `results-unattended` | `results.send(..., unattended=True)`. Does not include `results-send` |
| `fs-read` | Read files; also needed to import the app's own helper files |
| `audit-write` | Print. Without it the app prints nothing, not even an error |

A signed app has the rights in this list and no others. The script id (32 to
63) must be unique on the device: Wasm apps and drivers use the same numbers.

### What the signature does not cover

- **Data files**, and code that reaches the app another way: `rag.load`, or
  text the app gives to `exec`. An app that runs such text is as trustworthy
  as the text.
- **What the app does with an answer.** An app that stores answers itself
  (`_memory.set`, files) is responsible for them.
- **What it shows.** A script can draw a window that looks like the device's
  sign-in panel and ask for a password. The device cannot prevent that (risk
  `R-047`). Approve only apps whose code the hospital knows.

## 3. Push it

```bash
python3 tools/nxdev.py --host <address> app push-py ward-round examples/nxtools/ward-round \
  --manifest ward-round.py.nsmf
```

The push does not delete files. A code file left from an older version makes
the signature fail. The push names such files with the `rm` line for each and
ends with exit code 3: remove them on the device.

## 4. Approve it

An Admin types this at the device's own console, once per right and server:

```
medical app allow ward-round ask server=ehr --by <admin> <password> <code>
medical app allow ward-round send server=ehr-main --by <admin> <password> <code>
medical app list
```

**`ask` needs no sign-in.** Anyone who can use the approved app can read
patient records with it. With `medical app allow agent ask`, anyone at the
device's local console can. Approve it only where that is acceptable.

`send` always needs a clinician's sign-in. `send-unattended` needs nobody; the
command first says what that means and waits for a typed `yes`.

These approvals are for `records` and `results`. The look-ups
`fhir.remote_search` and `hl7.remote_patients` are separate: while `medical
remote` is on, an unsigned script that a person starts can use them.

An approval belongs to this version of the code and this entry of the server.
Change either one, and the Admin approves again. Nobody can approve from a
script, over SSH or as the agent.

## 5. Run it

`app run ward-round`. A signed app starts in a fresh Python, so variables of
the Python prompt are gone, and a background app is stopped. If the code does
not fit the manifest, the app does not start and the console says why. Without
a manifest it runs as any other app, and medical calls are refused.

**Asking** is limited to 60 questions an hour; a question that is refused for
its words counts too. While a clinician's own session
is open, an app is refused. After its first answer an app can no longer use a
remote model. `records.ask` itself prints nothing on the console, neither the
question nor the answer; only the app decides where they appear.

**Sending** is limited to 30 tries an hour. Id, family name and birth date must
all fit one patient record; if not, nothing is sent and the reason is the same
whichever was wrong. Then the panel "Release results" opens on the display and
on the local serial console. A clinician signs in, sees patient and values in
both places, and types `yes`. Anything else sends nothing. The app gets none of
the keys. If a clinician has a release of their own open at the console
(`medical send results`), an app's send ends it, and the clinician starts again.

**Unattended sending** asks nobody. The message marks the values as not
verified (`R` in HL7, `preliminary` in FHIR) with the note "Sent automatically
by a monitoring device; not checked by a person." The device checks that the
patient exists. It cannot know who wears the sensor: the app answers for that.

## 6. Update it, or take the approval back

For an update, sign with a higher `--version`, push, and let the Admin approve
again. The device forgets the version number at a restart; an older signed
version then starts, but without approval.

`medical app remove ward-round --by <admin> <password> <code>` takes everything
back at once, also from a running app. Add a right and `server=<name>` to take
back only one. If the approvals cannot be read, `medical app reset --by ...`
starts over.

| Message | What to do |
| --- | --- |
| `only a signed app may do this ...` | Push the manifest and start with `app run <name>` |
| `the app's manifest has no right ...` | Sign again with that right |
| `not approved ...` | An Admin approves the app for this server |
| `approved for another version of the app ...` | Approve the new version |
| `the server entry is gone or was changed ...` | Check the entry, approve again |
| `switched off ...` | `medical remote on` or `medical send on` |

## The agent

The agent uses the same approvals, under the name `agent`:

```
medical app allow agent ask server=ehr --by <admin> <password> <code>
medical app allow agent send server=ehr-main --by <admin> <password> <code>
```

Without them it has access only in a session a clinician opens (`medical remote
session start`). With them, you type requests as ordinary lines:

```
Last potassium of patient=p1, born 1980-01-31?
Send the readings of patient p1, Miller, born 1980-01-31, from Oximeter-4 to ehr-main
```

It works only at the local console, not over SSH and not by speech.

Questions, patient data and answers appear on the local console, and a send
shows patient and values there. Anyone who sees or records the serial line can
read them, and a terminal program keeps its own copy.

### Which lines stay private

While the agent has any approval, or the approvals cannot be read, the device
looks at every line you type. A line about a patient is private: it is in no
history, no log and no chat, and it goes to no chat model, local or remote (file
names are an exception, see "It does not cover" below).
`medical ask <question>` is always taken as a question about a patient.

- **A question or an order to send** is worked on as described here.
- **A real command** (`cat`, `rm`, `app run`) still runs, but its line is not in
  the history and its output not in the console log.
- **A command that hands text to a model or to the network** (`llm infer`, `rag`,
  `handbook ask`, `web-search`) is refused. The console says
  `console: not given to a model or to the network - this line names a patient`
  and how to ask instead.
- **At the Python prompt** a whole block is judged, not only its last line.
- **Over SSH** such a line is private too, but not answered.

The device recognises:

- a number that goes with a word for a person: "patient 12345", "MRN: 12345",
  `patient="12345"`, "insurance number 12345", "chart 12345 of Miller";
- an id with a name or a medical word: "Miller id 12345";
- a birth date with a name, a patient or a medical word: "Miller, born
  1980-01-31", "potassium 1980-01-31".

In doubt a line counts as one about a patient.

### Lines the device does not recognise

**These lines go to the normal chat, with its history and log, and to the remote
model if you selected one.** Always write `patient=<id>`, or the name and the
birth date.

> **Variables in Python.** The device judges each line or block alone. After
> `x = "12345"`, a later line such as `_llm.chat("labs of " + x)` does not show
> that `x` is a patient's id. The id can reach a remote model that way. Do not
> put a patient's data in a variable at the Python prompt, and select no remote
> model on a device that has patients.

| What is missing | Examples |
| --- | --- |
| A name without a date or number | "Where is Tanaka?", "patient abc" |
| A name with a bare number | "Miller 12345" |
| A number of which nothing says that it is a patient's | "potassium of 12345", "case 12345", "chart 12345", "MR 12345", `get(id=12345)`, "nhs 943 476 5919" (with "number" it is recognised) |
| A short number that reads like a count | "chart 7 belongs to miller" (one or two digits), "patient 45 days", "patient with 77 items" |
| A date of the last year behind "since", "on" and the like | "Miller since 2026-12-20", "Miller labs on 2026-12-20" |
| A date without a year | "Miller 5 May" |
| A surname that is an everyday word, in lower case | "long since 1980-01-31" |

The rule looks at typed lines only. It does not cover:

- chat turns and memory facts (`memory set`) from before the approval: they can
  still go into a later prompt;
- `memory set-phi`, which stores what you give it;
- text an app writes itself, for example with `_memory.set` or to a file;
- files whose content names a patient, when a line that names nobody prints them
  (`cat`) or hands them on (`rag build`, a skill, workflow or package file);
- the names of files: `vitals export`, and a file read from the USB drive when it
  shows the home folder, write the file's path to `/var/log/audit.log`. Do not
  name a file after a patient;
- raw sockets of a script. Only HTTPS is checked.

**The audit trail can lose rows.** A script that makes the sandbox refuse things
in a loop, or that reads more than about 12 files in one run, can overflow the
audit queue. Rows are then lost and the saved chain shows a break. This is older
behaviour; a fix follows.

### Harmless lines that are held back

The rule rather holds back too much. With an approval these lines count as lines
about a patient:

- "make a chart with 12000 points in python", "make a chart of 2024 sales in
  Berlin", "plot a chart with 5000 random points";
- "what happened on 2025-01-01?", "report May 2026";
- "OrangePi firmware 2023-05-08", which reads like a name with a birth date.

A real command such as `time set 2026-12-24` still runs. For any other such line
the console says:

```
This line looks like one about a patient, so it was not given to the chat. If it is not, say it without the number or date.
```

So leave out the number or the date: "make a chart with many points in python",
"what happened at new year?".

**Such a line can become a patient search.** "show errors 2026-12-20" reads like
a name with a birth date. The device then searches the approved hospital server
for such a patient: a word and the date leave the device, to that server only.
Nothing goes to a chat. The search takes one of the 60 questions per hour, and
the sentence above comes after it when nobody was found.

### What it asks and what it refuses

The same words are refused as for apps, and then nothing is sent; such a
question does not count among the 60. Answers carry the time of their record,
and questions about another time get records only, as for apps. If a part of an
order to send is missing, the agent asks for it. It never fills in a
patient, a birth date or a device itself.

### Who confirms a send

A clinician does, on the panel. A step of a plan always opens the panel.

With `send-unattended`, an order typed as one line can go without a `yes`. The
agent then says why: you typed everything in that line, the device is clear,
every value has its own time, and nothing was left out. Any doubt opens the
panel instead:

- a part was asked for later;
- several devices could be meant;
- a reading has no time of its own, as from an oximeter that reports none;
- a reading is left out.

Readings already sent and readings older than 15 minutes count as left out.

## What is recorded

The audit log and `log io` hold the app (`app:<id>`) or `agent`, a mark for the
server, counts and the outcome. They hold no question, name, patient id, birth
date or value. When an app is refused again and again for the same reason, the
audit log has a row for the first refusals and then a count.

Rules: control `AC-019`, risk `R-047`, hazard `H-20`.

| Test (QEMU) | What it covers |
| --- | --- |
| `make test-app-medical` | Apps and the agent, end to end: ask, send, two boots |
| `make test-app-records` | An app asks; the agent's questions and private lines |
| `make test-app-results` | An app sends: the panel, and without a clinician |
| `make test-app-identity` | The signature, the rights and the approvals |
| `make test-python-fresh` | A signed app starts in a fresh Python |
