# Medical access for apps with a permission

Status: approved by the owner on 2026-12-24. The owner added the same day that
the agent has to have access (section 7a).
Date: 2026-12-24

"Owner" marks what the owner decided. "Call" marks a choice made by the author
of this document; the owner can overrule it.

## 1. Purpose

Two functions work today for a person at the device console only: asking about
a patient in free text, and sending measurements to an EHR. A Python app shall
be able to use both when it holds a permission. So shall the device's agent.
(Owner)

Goals

- A hospital or vendor app asks a free-text question and gets the checked
  answer and the records behind it.
- An app sends measurements at one of two levels (Owner):
  - **confirmed**: the app prepares the set, a clinician checks and releases it;
  - **unattended**: the app sends by itself. A separate, stronger permission.
- The permission is tied to the app's exact code. A changed app loses it.
- The hospital decides per app and per server, and can take it back at once.

Not goals

- Access for an ordinary unsigned script, also when the agent starts it.
- Wasm and Rattle apps. They have signed permissions already; the medical
  calls can be added to them later on the same rules. (Call)
- Relaying received data, correcting a sent result, monitor-screen values.

It has failed if code nobody signed can ask or send, if a result is filed
under the wrong patient, or if a result nobody checked looks checked.

## 2. What is there today

- Signed permissions (NSMF manifests) exist for Wasm apps and drivers. A
  manifest binds a set of rights to a SHA-256.
- **All Python scripts run under one identity** with one fixed set of rights.
  The device cannot tell one Python app from another.
- **The Python interpreter is never restarted.** Modules and variables of one
  script are still there for the next. An unsigned script could change a
  module that a signed app then uses.
- **An app can import files.** A signature on `main.py` alone would not cover
  them. Under `app run` an app cannot import its own helper files at all today:
  they are looked for in `/`, outside the app's folder.

So the app identity comes first. Without it, any permission would be a label.

## 3. Approaches

| Approach | Trade-off | Outcome |
|---|---|---|
| A. Signed manifest for Python apps, plus the hospital's approval on the device | One permission system for all kinds of app; needs work on the interpreter | **Chosen (owner)** |
| B. A client certificate in the app, checked by the device | An app cannot keep a key secret on the device, and a certificate says nothing about the code that uses it | Rejected |
| C. A switch per function for all scripts | Little work; every script on the device could then send | Rejected |

For sending: always confirmed, always unattended, or both. **Both** was chosen
(Owner).

## 4. App identity

An app is the folder `/sandbox/<name>/` with `main.py`. Its manifest is
`/opt/nxapps/<name>.py.nsmf`, in the present NSMF format, signed with the
sandbox key. A manifest needs the ML-DSA-65 part as everywhere else.

**What is signed.** The digest of all code in the folder:

```
nxapp-py-1\n
<name>\n
<relative path> <size> <sha256 hex>\n      one line per .py and .mpy file, sorted by path bytes
```

The manifest's `source_hash` is the SHA-256 of this text. At most 64 files and
2 MiB together; a path with a space or a control character is refused. (Call)

**How it runs.** Only `app run <name>` gives an app its identity (also the
startup app and a management profile, which use the same verb).

| Manifest | Result |
|---|---|
| none | runs as today, under the common identity |
| fits | runs under its own identity, with exactly the rights in the manifest |
| does not fit, not readable, bad signature, older version | refused, with the reason |

While an app runs under its own identity:

1. The interpreter starts fresh before it and is wiped after it. Variables of
   the interactive prompt are lost; the console says so. A background GUI app
   is stopped first, and a signed app cannot stay in the background itself. The
   interpreter's memory is overwritten afterwards, so no patient data stays.
2. An import takes a module of this OS, or a file in the app's folder whose
   bytes match the list computed at the start. Nothing else: not `/packages`,
   not `/lib`, not a file changed since. An own file never replaces a module
   of this OS here.
3. The agent may start it, under its normal autonomy tier. The app then keeps
   its own rights; unattended sending needs the agent's approval too (7a).

The manifest's rights replace the common set. An app without `fs-read` cannot
import its helpers, and one without `audit-write` prints nothing; the signing
tool warns about both.

Code that the app itself reads and runs with `exec()` is not covered. The
signer answers for that; the guide says so. Data files (settings, pictures) are
not covered either: an app must not take a rule it relies on from a file anyone
can write.

Script ids stay 32 to 63 and are shared with Wasm apps and drivers. One id
belongs to one owner. (Call) The device forgets the last version number at a
reboot, as it does for Wasm apps, so an old signed version can be put back. It
then has no approval, because only the newest approved digest counts (section 5).

## 5. The rights

Four new rights in the manifest. None is in the common script set.

| Right | Allows |
|---|---|
| `records-ask` | free-text questions about patients |
| `results-send` | prepare a set; a clinician releases it |
| `results-unattended` | send without a clinician |
| `records-search` | raw records: `fhir.remote_*`, `hl7.remote_patients` (section 6a) |

`results-unattended` does not include `results-send`: an app that wants both
asks for both. (Call)

**The hospital's approval.** The signature alone is not enough. An Admin
approves an app for one right and one server at the local console:

```
medical app list
medical app allow  <app> ask|search|send|send-unattended server=<name> --by <admin> <password> <code>
medical app remove <app> [ask|search|send|send-unattended] [server=<name>] --by <admin> ...
medical app reset --by <admin> ...                  only while the file cannot be read
```

- `allow` works only for an installed app whose manifest has that right and
  whose code matches. It shows the app, the digest and the server.
- `allow ... send-unattended` prints what it means and takes effect only after
  the typed word `yes`: "Results go to `<server>` without anybody checking the
  patient or the values."
- The approval is bound to the digest. **After an update the Admin approves
  again**, and this takes the approval from every older version. (Call)
- It is also bound to the server's whole entry, `mode` included. If an Admin
  changes the address, a certificate or test to production, the app has to be
  approved again.
- Saved in `/etc/agentic/medical/apps.conf`, kernel-written only,
  `end`-terminated. An unreadable file means no app is approved, and it is not
  written over; `reset` starts anew. At most 32 approvals.
- `remove` works at once, also for the next call of a running app.
- `list` needs no sign-in. The agent and scripts can never change an approval.

Each call checks, in this order: output not captured by another part of the
system, own identity (or the agent, section 7a), right
in the manifest, approval for this digest and server, then the function's own
switch (`medical remote on` or `medical send on`).

## 6. Asking in free text

```python
import records
r = records.ask("What is the last potassium of the patient Miller, born 1980-01-31?",
                server="ehr")
r.answer      # one sentence with the time of its record, or None
r.by          # "model" or "device"
r.patient     # the patient line, or None
r.records     # list of lines, as the console shows them
r.notes       # list of lines: what was read, limits, reference-range notice
```

- The same turn as in a clinician's session, `med_agent::turn`: the device
  builds every look-up, at most 6; the model's sentence is dropped unless it
  passes the checks.
- **`answer` always says of when it is.** The device adds the day and time of
  each record the model's sentence is about, from the checked record:
  "(record of 2026-12-20 08:00 UTC)", or "(the record has no time)". A stay has
  its admission day, an order its order day. The device's own sentence has the
  time in its words. Text and times are whole (at most 1024 bytes) or there is no
  answer. Reason: a list of time words in questions is never complete, so the
  reader must see the time. (Call, 2026-12-24)
- A question that names another time without a date the device can look for, or
  asks for the highest or lowest value, gets `records` and a note, no `answer`.
  So does a question about orders or stays that names any time: the device does
  not compare them with one.
- "He", "her" and the like must fit the sex on record, as "male" or "Mr" do.
- Every question stands alone and names the patient. "Their" and "this
  patient" are not understood, because the device keeps no patient between
  calls. (Call)
- **A name alone is not enough for an app.** The question holds the patient's id
  or birth date, and the record found must confirm it; a record without a birth
  date is found by id only. No clinician is there to notice a mix-up. (Call)
- At most 60 questions per app and hour. (Call) The app is its name, as in the
  approval, not its script id: signed again, a new version or a new approval, it
  keeps its count, and an app that takes over an id inherits none. The table has
  64 apps and the agent; when it is full, a new app is refused and no live count
  is dropped. The counts are saved before a call goes out and outlast a restart
  (owner, 2026-12-24); the rules are in the guide, "Limits and restarts".
- `notes` must be shown with the answer. The guide says so; the device cannot
  enforce it.
- On-device model only. Refused while a remote model is active, while no model
  is loaded, and while a clinician's session is open.
- No clinician signs in. The Admin's approval stands in for that; who may see
  the app's screen is up to the app and the hospital.
- The switch `medical remote agent on` is not needed: it is about sessions.
- Nothing is kept: no prompt cache, history, log or interaction-log text. The
  model's working memory is wiped after each call.
- The call blocks. Ctrl-C stops it. It is refused inside a voice or model tick.

## 6a. Raw records

Until the evening of 2026-12-24 any script a person started could call
`fhir.remote_read()`, `remote_search()`, `remote_next()` and
`hl7.remote_patients()` while `medical remote` was on. They now need the same
two permissions as `records.ask`. (Owner)

- A right of its own, `search`, because the app gets raw records and not a
  checked answer. `ask` does not include it, nor the other way round. `allow`
  says this in one sentence and waits for a typed `yes`. (Owner; the typed word
  was asked for with it)
- Asked again on every call, also for the next page. At most 60 calls per hour
  with a counter of their own, saved like the others; every page is one. (Owner)
- The Python prompt, unsigned scripts and everything of agent origin are refused
  with a text that says what is needed. The agent cannot get the right, and an
  approved app the agent started is refused too. (Owner)
- The next page belongs to the app's last search of this run. It is dropped when
  another search is asked for, also a refused one, and when the app ends. (Call)
- No list of patients (Owner, 2026-12-27): an app finds one patient, by id or by
  family name and full birth date, and reads only that patient's records in this
  run. Several that fit give an error without names.
- How many different patients one app may read in one hour is set by the Admin
  with the approval, `patients=<n>`, never by the app (Owner). 1 to 60, 20 when
  left out; the saved count holds times only, no patient. (Call)
- What `medical remote` requires stays: switch, server entry, allowed searches,
  one patient per answer, read-only.
- A refusal is `OSError` (EPERM) with the text as its second argument. (Call)
- An approvals file from before loads unchanged, with 20 patients per hour. A kernel from before cannot read
  a file with `search` in it and then approves no app. (Call)

## 7. Sending

```python
import results
for d in results.offered("ehr-main"):
    print(d.device, d.label, d.readings, d.left_out)
out = results.send("ehr-main", patient="12345", family="Smith", birth="1980-01-01",
                   device=d.device, readings=[r.n for r in d.readings])
out.outcome     # "accepted" | "refused" | "not-sent" | "unknown"
out.reference; out.why; out.n
results.unconfirmed()     # number of sends whose outcome is not known
```

`results.send(..., unattended=True)` uses the second level. The app has to ask
for it by name; it is never chosen for it. (Call)

### Rules for both levels

- All rules of `medical send` hold: readings of the last 15 minutes from a
  labelled 11073 device, approved codes, no reading twice in production, own
  keys, the pinned server, production closed until the code table is reviewed.
- **Three things must fit** the hospital's record: the id, the family name
  (letters compared without case) and the birth date. The app has to give all
  three. A wrong id alone can then not pick another patient. (Call)
- One device and one patient per call.
- No automatic retry, by the device or by an app: there is no retry call.
  "Unknown" is settled by a clinician at the console with `retry` or
  `discard`, as today. With 8 open ones, further sends are refused.
- `results.unconfirmed()` names no server. An app needs the right in its
  manifest for it, but no approval: it is a number and nothing else. The
  agent has no manifest, so it needs an approval to send to some server.
- At most 30 tries per app and hour, counted as in section 6. A failed patient check counts too, so an
  app cannot guess ids. (Call)

### Confirmed

The device, not the app, asks. `results.send` opens a panel drawn by the
kernel over the app. The panel also appears on the local serial console,
with or without a display: that is where a clinician confirms `medical send`
today. Why a sign-in failed is shown there only; the app hears "no clinician
confirmed it". The app gets the outcome, and so does the clinician:

1. sign-in of a **Clinician**: user, password, one-time code; password and
   code are not shown;
2. patient, device and every value with its time, as in `medical send results`;
3. only the typed word `yes` sends. ESC, another word or 2 minutes without an
   answer cancel.

The app never sees the sign-in. Keys typed for the panel do not reach the app.
What was shown is what is sent. The panel is on the main screen, and a screen
recording leaves it out.

**What stays open:** any script can draw a picture that looks like this panel
and ask for a password. The device cannot prevent that. The one-time code limits
what a stolen password is worth; `R-047` and the guide name it.

### Unattended

- Nobody checked the values, and the message says so:

  | | confirmed | unattended |
  |---|---|---|
  | HL7 OBR-25, OBX-11 | `F` | `R` (results not verified) |
  | HL7 NTE after each OBX | as today | also `Sent automatically by a monitoring device; not checked by a person.` |
  | FHIR `status` | `final` | `preliminary`, with the same sentence in `note` |

  `R` is "Results entered -- not verified" in HL7 table 0085 (OBX-11) and
  "Results stored; not yet verified" in table 0123 (OBR-25), looked up on HL7's
  terminology server on 2026-12-24. The hospital has to say how its EHR shows
  such results.
- **The device cannot know who wears the sensor.** It checks that the patient
  exists, not that the reading is theirs. The app is responsible for that link,
  and the hospital for approving the app. The guide, the `allow` text and the
  risk record say so.

## 7a. The agent

The agent is one more name in the approval list. (Owner: it has access. The way
is a call.)

```
medical app allow agent ask|send|send-unattended server=<name> --by <admin> <password> <code>
```

- `agent` is a reserved app name. It has no code digest; the approval is bound
  to the server entry like every other. Without an approval nothing changes.
- **Ask.** The user types the question at the local console as in any chat.
  The device recognises a question about a patient's records by a fixed rule,
  before history and before the planner, and answers it with the same turn as
  `records.ask`. So the question reaches no history, log, cache or remote model.
  The rule of section 6 holds: id or birth date in the question. A question
  refused for its words is not counted among the 60.
- **One rule says that a line names a patient.** It takes in more than a
  look-up accepts, never less. The line, typed, JSON or Python, is first brought
  into one form of words and keys. It is private when it holds a number that
  goes with a word for a person ("patient" anywhere in the line; "case", "chart",
  "record", "insurance" with "number" or a name), an id with a name or a medical word, or a
  full date with a possible name, whatever stands between. A date of the last
  year counts next to the name, with a word for a birth, and wherever the
  look-up itself would take it for a birth date ("Miller potassium 2026-12-20"
  may be a newborn; so "show errors 2026-12-20" is private too). Not private is what
  the line says is something else: a count or a unit, a screen size, "patient
  monitor 2", a command word in place of a name. In doubt it is a patient.
  Without a clock every date counts as old. When the look-up refuses a line that
  this rule took, before any request to a server, the console first says that
  the line only looked like one about a patient, and how to say it otherwise.
- While the agent has any approval, or the list of approvals cannot be read,
  such a line is private from every origin: no history, no hash, no text
  capture, no console log, no chat or planner; the audit row of a capture holds
  0 in place of the hash of its path. A real command still runs, but
  one that hands text to a model, local or remote, or to the network is refused
  before the text is in a prompt, and says how to ask. The local inference, the
  remote model, HTTPS and the console log check it once more themselves. Only
  the turn of `medical ask` passes, and servers an Admin entered.
- In the Python prompt the whole block is judged, not the line that runs it.
- The kernel's own notices (heap pressure, USB, certificates, drivers) stand in
  the console log also during such a line, with a file name left out (also when
  a recording that the line started ends later), and its
  own requests (certificate check-in, weather of the default place) go on. For
  what was left out the log holds one fixed line with the number of lines; an
  app that prints for long is noted while it runs.
- **Not recognised:** a name without a date or id ("Where is Tanaka?", "patient
  abc"), a name with a bare number ("Miller 12345"), a number of which nothing
  is said ("potassium of 12345", "case 12345", `get(id=12345)`), up to three
  digits before a unit and up to four before things ("patient 45 days",
  "patient with 77 items"), one or two digits before "belongs to" ("chart 7
  belongs to miller"), a date of the last year behind a word such as
  "since" or "on" ("Miller since 2026-12-20"), a date without a year or in
  words, and an everyday word as a name in lower case ("long since
  1980-01-31"). A value that an earlier line of the Python prompt put in a
  variable is not seen: `x = "12345"`, then `ask(patient=x)`.
  Such a line is an ordinary one: it goes to the chat and stays in
  the history. `medical app allow agent` says so for the name, and warns while
  a remote model is selected.
- **Send.** "Send the readings of patient 12345, Smith, born 1980-01-01, from
  the oximeter to ehr-main" is recognised the same way. The device takes id,
  name, birth date and device label from the typed words only, never from a
  model, offers all readings of that device, and opens the clinician's panel. A
  missing part is asked for, not guessed. A word it does not understand stops
  the send and is named on the console: "only the pulse" must not send all.
- One typed line sends once, also when a plan tries a step again. (Call)
- **As a step of a plan** (`medical ask ...`, `medical send prepare ...`): the
  words must stand in the line the operator typed, an id in the same form
  (`patient=77` is not "mrn=77"), with every name and birth date of the line. A
  step that sends ALWAYS opens the clinician's panel, and it is refused when
  the line negates or restricts the send, or names two patients or two devices.
  The records of the plan keep the step without its values. The result goes to the
  screen; the model gets only "answered" or "not answered", because what a
  hospital record contains must not steer a plan. A send from a plan step always
  opens the panel.
- While the approvals cannot be read, a line that names a patient is refused.
- **The clinician's `yes` is the default, and an Admin can switch it off per
  server** with `send-unattended`. (Owner) The command prints the warning of
  section 5, says that the agent sends, and needs the typed word `yes`. Then a
  send request to that server goes out without the panel, in the unattended
  form of section 7 ("not verified"). The device first prints what it sends and
  to whom. The three-part patient check, the values from typed words only, the
  labelled device and the limit of 30 tries stay.
- **The agent justifies it.** (Owner) Before a send without a `yes` the device
  states why none is needed, from facts it checked, never from model text: the
  Admin's approval, id, name and birth date all typed in this one line and equal
  to the record, exactly one device with that label, every reading with its own
  time, no reading left out. Values already sent and values older than 15
  minutes do not count as left out (Owner, later the same day); they are
  counted and told in the justification, in two audit rows and after the
  result. "Already sent" = accepted by this server (same entry), for this
  patient (id and issuer), and stamped by the measuring device. One that went
  to another server or patient opens the panel. So does one that only may have
  arrived, also after `discard` and also when it is older than 15 minutes.
  Limit: 35 minutes after a discarded send, a late copy of a reading whose
  first record has left the device's store counts as too old, not as a doubt.
  (Call) If one of these does not hold, the clinician's panel opens and names
  the reason, although the `yes` is switched off. (Call)
  The audit row holds a fixed word for the reason, no patient data. The
  justification can only add a check; it never replaces the Admin's approval.
- An app the agent started sends unattended only if the app AND the agent have
  `send-unattended` for that server. (Call)

## 8. Records

- Each `ask`, `send`, approval, removal and refusal writes audit rows. The user
  field holds the app: `0x8000_0000 + script id`, above every person's number;
  `audit` prints it as `app:<id>`. The agent is `0x8000_0000`. The row's hash covers the app's digest, as ids
  can be used again. For a confirmed send the outcome row holds the clinician, and a
  second row the app.
- Of the refusals of a script the first ones have a row each, the rest is a
  count, so a loop cannot push older rows out of the log.
- Never a question, name, id, value, time or message id in any row.
- The interaction log gets one metadata row per call, as for the console.
- App output on the console is the app's own. The guide tells developers not
  to print patient data.

## 9. Structure

| Part | Responsibility |
|---|---|
| `kernel/app_code.rs` (pure) | the digest text, limits, which import may load |
| `kernel/app_identity.rs` | manifests of Python apps, the running app, id ownership shared with `wasm_app` |
| `micropython_port/nexusai_mp.c`, `kernel/python.rs` | fresh interpreter, import rule, running under an identity |
| `kernel/med_app.rs` (pure) | approvals file, the order of the checks, rate limit |
| `kernel/med_app_svc.rs`, `med_app_cli.rs` | state, saved file, `medical app` |
| `kernel/med_agent.rs`, `med_agent_svc.rs` | a turn whose output is structured, for an app |
| `kernel/med_send_flow.rs`, `med_send_svc.rs`, `_hl7.rs`, `_fhir.rs` | a release from named readings; the "not checked" form |
| `kernel/release_panel.rs` | the clinician's panel |
| `micropython_port/records.py`, `results.py` | what an app imports |
| `tools/sign_sandbox_manifest.py`, `tools/nxdev.py` | sign an app folder, push it with its manifest |

`Release` is still made only inside `med_send_flow`; the unattended form needs
a proof value that only `med_app` can make.

No new feature flag: asking follows `medical-remote`, sending `medical-send`,
the app identity `micropython`. (Call)

## 10. Tests

- Host: digest (kernel and Python tool on the same fixtures), import rule,
  approvals file, order of checks, rate limit, structured turn against the
  present console text, release from named readings, message bytes of both
  levels, the three-part patient check.
- QEMU `make test-app-medical`: a signed app and the agent ask and send at both
  levels to the test servers, end to end; two boots. The parts have targets of
  their own: `test-app-identity` (signature, rights, approvals, refusals of
  sections 4 and 5), `test-python-fresh` (nothing of an earlier script is left),
  `test-app-records` (asking), `test-app-results` (sending and the panel).
- `test-medical-send`, `test-medical-remote`, `test-wasm-app`, `test-python`,
  `test-gui-python` stay green.
- Not covered: a real EHR, a real 11073 device, a board.

## 11. Compliance

- New controls: app identity for Python (extends `SBX-001`) and `AC-019`
  medical access for apps. `AC-018` changes: a script can send now.
- New risk `R-047`: an app sends results nobody checked, or of another person.
  Patient safety: yes. New hazard `H-20` in the ISO 14971 file.
- Needed from people before production use: clinical review of the code table,
  acceptance of `R-045`, `R-047`, `H-19` and `H-20`, a check of the intended
  use, a privacy review of access without a clinician's sign-in.

## 12. Left to the builder

Refusal wording, buffer sizes, look of the panel, how the interpreter is reset
inside the C port, test server details.
