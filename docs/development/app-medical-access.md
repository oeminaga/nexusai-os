# Medical access for your app and the agent

An app on the device can ask a hospital's records about a patient, and send a
connected device's readings to the hospital's electronic health record (EHR).
Both start with a permission: you sign the app, and an Admin of the site
approves it for one server. The device's own agent can get the same permissions,
except the one for raw records.

| What | In Python | Approval |
| --- | --- | --- |
| Ask about a patient | `records.ask()` | `ask` |
| Read raw records | `fhir.remote_read()`, `remote_search()`, `remote_next()`, `hl7.remote_patients()` | `search` |
| Send readings, a clinician confirms | `results.send()` | `send` |
| Send readings, nobody is asked | `results.send(..., unattended=True)` | `send-unattended` |

The functions are described in [records](../python_api/records.md),
[results](../python_api/results.md), [fhir](../python_api/fhir.md) and
[hl7](../python_api/hl7.md). A small complete app is
[`examples/nxtools/ward-round`](../../examples/nxtools/ward-round/main.py).

**Tested** in QEMU (the emulator) with test servers from this repository,
made-up patients, scripted model replies and sends in test mode only. **Not
tested:** a board, a real EHR, a real IEEE 11073 device, a real model behind
`records.ask`, and production mode. Do not rely on any of this for patient
care.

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
| `records-search` | `fhir.remote_read()`, `remote_search()`, `remote_next()`, `hl7.remote_patients()`. Does not include `records-ask`, nor the other way round |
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

**`search` gives raw records.** The app gets them as the server sends them.
Nothing checks what it makes of them, and nobody signs in. The command says so
and waits for a typed `yes`. Give `ask` when answers are enough. `search` is for
apps only: it cannot be approved for the agent, and an app the agent started is
refused.

```
medical app allow ward-round search server=ehr --by <admin> <password> <code>
medical app allow ward-round search server=ehr patients=5 --by <admin> <password> <code>
```

An app with `search` cannot make a list of patients (2026-12-27):

- **It finds one patient first:** by id or one full identifier, or by the whole
  family name and full birth date. A name alone, or a range of birth dates, is refused before
  anything is sent.
- **One or none:** if more than one patient fits, the app gets an error and no
  names. A patient found under another family name is refused too, but counts
  towards the hourly number below.
- **Then it reads that patient's records.** Records of a patient it did not find
  in this run are refused, also when it guesses an id.
- **The Admin sets how many different patients** it may read in one hour:
  `patients=<n>`, 1 to 60, or 20 when left out. To change it, approve again with
  another number. The app cannot change it. `medical app list` shows it.

A clinician at the console can still search by name alone (`medical remote`).

An approval belongs to this version of the code and this entry of the server.
Change either one, and the Admin approves again. Nobody can approve from a
script, over SSH or as the agent.

## 5. Run it

`app run ward-round`. A signed app starts in a fresh Python, so variables of
the Python prompt are gone, and a background app is stopped. If the code does
not fit the manifest, the app does not start and the console says why. Without
a manifest it runs as any other app, and medical calls are refused.

**Asking** is limited to 60 questions an hour; a question that is refused for
its words counts too. The count belongs to the app's name: signing it again, a new
version, another script id, or taking the approval back and giving it again does
not start a new one, and no other app inherits it. A restart of the device does
not either (see [Limits and restarts](#limits-and-restarts)). When 64 different
apps made a call within the hour, one more is refused until a place is free.
The agent has a count and a place of its own. While a clinician's own session
is open, an app is refused. After its first answer an app can no longer use a
remote model. `records.ask` itself prints nothing on the console, neither the
question nor the answer; only the app decides where they appear.

**Raw look-ups** are limited to 60 calls an hour, counted in the same way but
apart: they use up no question and no send. Every page is a call, and so is the
last one that returns `None`. A refused call raises `OSError` (EPERM); its second
argument is one of the messages below. An app can no longer use a remote model
after its first look-up. When it ends, its search ends too: `remote_next` does
not go on in the next run, and the app has to find its patient again.

**Different patients** are counted over all servers of the app; the number that
holds is that of the approval in use. A patient counts until one hour after the
last look-up. The saved file holds only times, never who it was, so after a
restart the same patient counts once more. So does the same person on a FHIR and
on an HL7 server.

**Sending** is limited to 30 tries an hour, counted in the same way and apart.
Id, family name and birth date must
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

### Limits and restarts

The device saves the hourly counts of every app and of the agent beside the
approvals. The file holds names, `ask`, `send`, `search` or `patients`, and times; no question,
patient or answer. Only the device's own software can read or write it.

- **A call is saved before it goes out.** If it cannot be saved, it is refused:
  `the device could not save the count of this call ...`.
- **While the device runs, setting its clock changes nothing.** The hour is
  measured by a counter nobody can set.
- **Over a restart the clock says how long the device was off.** When the clock is
  set forward, the ages are saved again before the battery-backed clock follows.
  If that fails, it keeps its old time, the console says so, and the device tries
  again.
- **Without a clock that fits, the time off does not count.** That is a clock that
  is not set at the start, is earlier than the saved time, or is more than 31 days
  later. Then only the running time that was saved counts. The device saves it with
  each call and every 10 minutes. So without a clock, starts shorter than 10
  minutes do not count towards the hour.
- **If the file is damaged, nobody may ask, search or send for one hour.**
  The console log and the audit log (`app/limits-unreadable`) say so, and a new file is
  started. A restart does not end that hour; it goes on as above.
- **If the file system did not mount, every call is refused**, as without
  approvals. If you set the clock then, the battery-backed clock keeps its old
  time: restart the device and set the time again.
- **Without a persistent file-system key** a restart loses this file and the
  approvals together, the agent's too. No app can ask, search or send until an
  Admin approves it again; its count then starts at zero.

What remains: someone who can change the battery-backed clock while the device is
off can make saved calls look old. After `format fs` the counts are gone, like the
approvals.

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
| `only a signed app may do this ...`, `only a signed app with the right search ...` | Push the manifest and start with `app run <name>` |
| `not for the agent or an app it started ...` | A person starts the app. The agent can have `ask` |
| `the app's manifest has no right ...` | Sign again with that right |
| `not approved ...` | An Admin approves the app for this server |
| `approved for another version of the app ...` | Approve the new version |
| `the server entry is gone or was changed ...` | Check the entry, approve again |
| `the saved settings of medical ... could not be read ...` | See `medical remote status` or `medical send status`; approving again does not help |
| `switched off ...` | `medical remote on` or `medical send on` |
| `too often ...`, `too many different apps ...` | Wait; a restart does not help |
| `the device could not save the count ...` | Check the storage (`fs check`) |

### Scripts from before 2026-12-24

`fhir.remote_*` and `hl7.remote_patients` used to work in any script a person
started while `medical remote` was on, also at the Python prompt. They do not any
more. Make the script an app (step 1), sign it with `records-search` and let an
Admin approve `search` for each server it reads. `medical remote ...` at the
console, with a sign-in, works as before.

## The agent

The agent uses the same approvals, under the name `agent`. `search` is not among
them:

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
history, no log and no chat, and it goes to no chat model, local or remote.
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
- file names in lines and outputs that name nobody else: a command such as
  `rm /rec/miller.wav` stands in the history, and what `ls`, `rec list` or
  `rec export` prints stands in the console log. Better not name a file after a
  patient. The event log (`/var/log/audit.log`) holds no name of such a file, with
  or without an approval: `vitals export`, exports and reads over USB write the
  kind, the size and the result. `vitals export` is not in the history or the
  console log, also with one letter wrong, and its audit row has no checksum of
  the line. A command with more wrong letters is not recognised and is kept;
- the text of a task for a script. The device keeps the last ones in
  `/var/log/script-recall` and `/var/log/rag-last-answer.txt`, the latter also
  with the last answer from the documents;
- raw sockets of a script. Only HTTPS is checked.

**Which file was read over USB?** A file from the home folder stands in the event
log as `home:<number>` with its kind and size, for example
`target=home:3 reason=kind:wav/size:48044/via:msc/...`. The number counts within
one session. Compare kind and size with the files on the device. To check one of
them, use the row `usb_export/object_read` of the audit chain from the same time:
its `data_hash` is the CRC32 of `<path> size:<bytes>/via:msc/read-by:host/plain/scope:home`.
It is 0 when the path names a patient and the agent has an approval; then only
kind and size are left, and two files that share both cannot be told apart. A
deleted or renamed file is found only by somebody who still knows its path. The
checksum has no secret in it: whoever can read the chain can also test a guessed
name against it, here and in the row of `vitals export`.

**The audit trail of a busy script.** The first refusals have a row each: up to
32 different targets (paths, or app, right and server) per user, script and
reason. After that one new target a minute has a row. The others are counted
once a minute and when the script ends: `<reason>-again` is how many refusals,
`refused/targets-without-a-row` how many different targets at least, 1024 at
most. So you see that something else was tried, but not what. A power cut loses
up to a minute of these counts. Every file read or written has a row of its own. When the storage
takes no rows for so long that more than 4096 wait, the oldest are lost; a row
`audit/rows-lost` then says how many, and `audit verify` still finds a row that
was removed or changed. The log keeps two files of 256 KiB, about 3000 rows each:
an app that reads files all day pushes older rows out.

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
every value has its own time, and no value was left out that somebody should
look at. Any doubt opens the panel instead:

- a part was asked for later;
- several devices could be meant;
- a reading has no time of its own, as from an oximeter that reports none;
- a reading is left out, for example because it has no approved code, its time
  does not fit, or an earlier send of it was not confirmed and may have arrived.

Values already sent and values older than 15 minutes do not open the panel. The
device still counts them, in the reasons it prints, in the audit log and after
the result: `already sent: 2, older than 15 minutes: 3`. "Already sent" is said
only when all of this is true:

- the same server, with an unchanged entry, accepted the value in production
  mode;
- it was sent for the same patient;
- the value has the measuring device's own time.

A value that went to another server or was filed for another patient is not
sent again, but it opens the panel: a person should look at it. So does a value
of a send that was not confirmed, also when it is older than 15 minutes. When
nothing is left to send, nothing is sent, and the agent says so, with all
counts.

This rule was tested on the host (2026-12-24). It has not run in QEMU, on a
board or with a real EHR.

## What is recorded

The audit log and `log io` hold the app (`app:<id>`) or `agent`, a mark for the
server, counts and the outcome. They hold no question, name, patient id, birth
date or value. When an app is refused again and again for the same reason, the
audit log has a row for the first refusals and then counts.

Rules: control `AC-019`, risk `R-047`, hazard `H-20`.

| Test (QEMU) | What it covers |
| --- | --- |
| `make test-app-medical` | Apps and the agent, end to end: ask, send, two boots |
| `make test-app-records` | An app asks; the agent's questions and private lines |
| `make test-app-results` | An app sends: the panel, and without a clinician |
| `make test-medical-remote` | The right `search`: a signed app reads, and who is refused |
| `make test-app-identity` | The signature, the rights and the approvals |
| `make test-python-fresh` | A signed app starts in a fresh Python |
