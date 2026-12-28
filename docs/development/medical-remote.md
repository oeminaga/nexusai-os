# Reading from a hospital's FHIR or HL7 server

The device can look records up on a hospital's own servers: FHIR R4 with
SMART Backend Services sign-in, and HL7 v2 patient queries (IHE PDQ) over
mutual TLS. It only reads. It is off until an administrator sets it up, and
answers are not stored on the device. The agent looks records up in a session
that a clinician opens (see "Ask the agent"), or with an approval of its own
([medical access for apps and the agent](app-medical-access.md)).

Tested in QEMU against the test servers of this repository (`make
test-medical-remote`). Not yet run on a board or against a hospital's system.

## Try it on a board

You need no hospital for this: your computer plays one, with made-up patients.

```
make flash BOARD=orangepi-5-plus DEV=1 MEDICAL_REMOTE=1 LAB_NO_MFA=1   # or orangepi-5b
make lab-hospital        # on the computer: prints what to type on the board
```

`MEDICAL_REMOTE=1` adds this function to a board image; images are built
without it otherwise, the ready-made ones too. `LAB_NO_MFA=1` lets any six
digits pass as the sign-in code, so use that card for made-up data only.
[The test sheet](../evidence/board/2026-12-24-medical-remote-agent-g1.md) has
every step for the Orange Pi 5B and 5 Plus, with the expected answers. To test
the SSH block on the same card, follow
[one lab card for both tests](../evidence/board/2026-12-27-lab-card.md).

## What the hospital needs to provide

| For FHIR | For HL7 v2 |
|---|---|
| the server's base address (`https://...`) | host name and port |
| a client id for the device, allowed to read | permission for the device's certificate |
| the SHA-256 of the server's certificate or of its CA | the same |
| TLS 1.3 | TLS 1.3, QBP^Q22 patient queries |

A search sends what you typed, for example a name, to that server. Agree with
the hospital that this is allowed.

## Set it up

At the local console, signed in as an Admin. Values cannot contain spaces.

1. Make the device's keys and give the public halves to the hospital: the key
   set (JWKS) for FHIR, the certificate for HL7. The private halves never
   leave the device.

   ```
   medical remote key --by <admin> <password> <code>
   ```

2. Enter the servers. Use `ca=` for the CA's fingerprint or `leaf=` for the
   server's own certificate.

   ```
   medical remote add fhir ehr https://ehr.example/fhir client=<id> ca=<sha256> --by ...
   medical remote add hl7 mpi mpi.example:2576 leaf=<sha256> --by ...
   ```

   The fingerprint is the SHA-256 of the DER certificate:
   `openssl x509 -in cert.pem -outform DER | openssl dgst -sha256`.

3. Switch it on and test.

   ```
   medical remote on --by ...
   medical remote test ehr --by ...
   ```

Options for `add fhir`: `scope=system/Patient.rs,system/Observation.rs` (the
default is `.read` for all four types) and `token=<https-url>` when the
hospital's sign-in server is another machine; its certificate must come from
the same CA. Options for `add hl7`: `app=` and `facility=` (MSH-5 and MSH-6).

## Read

An Admin or a Clinician, at the local console:

```
medical remote read ehr Patient family=SMITH birthdate=1980-01-01 --by ...
medical remote read ehr Observation patient=<id> code=8867-4 --by ...
medical remote next ehr --by ...
medical remote read ehr Patient/<id> --by ...
medical remote patient mpi family=SMITH birth=19800101 --by ...
```

The types are Patient, Encounter, Observation and ServiceRequest. Every
search must name a patient or a record. If the answer contains another
patient's record, nothing of it is shown. The same holds for a patient search
by birth date (a full date), sex or identifier: a patient who does not match
refuses the answer. A name is not compared, because servers match names in
their own way, so check who was found.

A record asked for by its own id can belong to anyone. Its line therefore
says `patient=`, or `patient=NOT STATED`. A text longer than 400 characters
ends in `[CUT]`. `next` continues only your own last search, and only if that
search succeeded.

From a signed app that an Admin approved for this server
(`medical app allow <app> search server=<name> --by ...`, see
[the guide](app-medical-access.md)):

```python
import fhir, hl7
found = fhir.remote_search("ehr", "Patient", {"family": "Smith", "birthdate": "1980-01-01"})
who = found["entry"][0]["resource"]["id"]    # one patient; no "entry" = nobody
page = fhir.remote_search("ehr", "Observation", {"patient": who})
while page:
    for entry in page.get("entry", []):
        show(entry["resource"])      # your app's own window; the console is logged
    page = fhir.remote_next("ehr")   # numbers are text: float("4.10")
patients, more = hl7.remote_patients("mpi", family="SMITH", birth="19800101")
```

A search for one patient's records also refuses a record that names this patient
at another server address than the one entered: the same id on another server is
another person. If a hospital's server sits behind a proxy and writes its inner
address into its records, every such search is refused. The hospital then has to
send its public address, or a reference without an address (`Patient/<id>`).

An app finds one patient, then reads that patient's records; it gets no list of
patients. The Admin sets how many different patients it may read in one hour
([the rules](app-medical-access.md)).

The Python prompt, unsigned scripts and everything the agent started are refused
with `OSError` (EPERM) and a text that says what is missing. At most 60 calls an
hour, every page is one.

## Ask the agent

Instead of typing searches, a clinician can ask the device's agent. This is
off by default. An Admin allows it once, at the local console:

```
medical remote agent on --by <admin> <password> <code>
```

A Clinician then opens a session of 5 to 60 minutes (15 when no number is
given). An Admin cannot open one.

```
medical remote session start 15 --by <clinician> <password> <code>
What was the last potassium of the patient Miller, born 1980-01-31?
And their orders?
end
```

Until `end` or the end of the time, every line typed at the console is a
question to the agent; commands do not run. Anyone at the console can ask
while the session is open, so type `end` before you walk away. A line that is
being typed when the session ends is thrown away, never run as a command.

- **What it does.** The model on the device reads the patient's name and the
  kind of records from your question. The device makes the look-ups (up to
  six, further pages included), shows each one, and prints the records. The
  model's own sentence comes last, and it can be wrong: the records above it
  count. The sentence has to name the result it
  speaks of. A sentence with a figure that is not in the newest result you or the sentence name, or in one whose day is named, is left out, and so is
  one with any word that is neither on record nor a plain one such as "was" or
  "last". So the model cannot say "normal", "adequate" or "no problem".
  Whether something is missing is said by the device, not by the model.
- **What the model reads.** Not the record lines, but one plain sentence per
  record that the device builds from them, for example "The Potassium of Ann
  Miller is 4.10 mmol/L, within the lab range of 3.6 to 5.2 mmol/L." If your
  question names a result, the model gets only that result: the newest one, or
  the one of the day you name. It is asked to copy the sentence that answers.
- **When the model's sentence is left out.** This also happens when you ask for
  several results ("the electrolytes") and it does not name all of them. The device writes one itself from
  the record, marked `device:`, such as `Newest "Sodium" read: 131 mmol/L,
  below the lab range of 136 to 145 mmol/L (2026-12-23 08:00 UTC).` Text in
  quotes is the hospital's. When you name a
  day ("on 2026-12-20"), it takes that day's result; for "after" or "between"
  it writes nothing. It does this for results, stays and orders, not for notes
  or values with several parts.
- **Other times.** For a day without a result, or for words such as "before"
  and "yesterday", no sentence of the model about a result is shown: the newest
  value would pass for the answer. The line below a sentence says of which time
  its value is.
- **Stays and orders.** Every word of such a sentence has to stand in one
  record, its days included. A stay or an order that is planned, over or
  revoked is only told with that status, and only an inpatient stay is called
  an admission.
- **Is it normal?** The device compares the value with the reference range
  (see "Reference ranges"). The model is given the ranges and may repeat the
  device's `within`, `below` or `above` in one fixed form, such as "The
  potassium is 4.10 mmol/L, within the lab range of 3.6 to 5.2 mmol/L." Any
  other sentence about a range is left out; the `newest read:` line answers.
- **Who it looks up.** Only people you name, by name, birth date or id. "Their"
  or "this patient" means the patient of the last question. If several patients
  match, it stops and lists them; ask again with `patient=<id>`. When you type
  "Mill" and the hospital finds Miller, the device says that the name differs.
  A given name or any other word that is not in the record stops the question
  too; ask again with the id if the person is right.
  A birth date that does not fit stops the question. Always check who was found.
- **Id and name.** In "Miller, patient 45 F" the 45 may be an age. When the
  patient with that number is not Miller, the device stops. `patient=45` is
  taken as the id; the device then says which name does not fit.
- **Newest value.** For a result you ask about, `newest read:` repeats the
  latest one by its own time, with its status when it is not final. Withdrawn
  results are left out. If the hospital has more than was read, the device says
  that a newer one may be missing.
- **What it cannot do.** Add servers, change keys, switch itself on, write or
  send anything, or see your password.
- **On-device model only.** The session does not start, and look-ups stop,
  while a remote model is active (`llm priority local-only`).
- **What is kept.** The audit log names the clinician and says that the agent
  asked, with the number of records. Questions, records and answers are in no
  log and no history. They stay on the terminal's own screen, and memory the device has
  freed is not cleared until it is used again.
- **Turning it off.** `medical remote agent off --by <admin> ...`.

Outside a session the agent has no access unless an Admin approved it:
`medical app allow agent ask server=<name> --by ...`. It then takes questions
about a patient at the ordinary prompt; which lines it recognises, and which go
to the normal chat, is in [the guide](app-medical-access.md#the-agent).
The Python look-ups above (`fhir.remote_search`, `hl7.remote_patients`) need an
approval of their own, `search`, and are not for the agent.

## Questions from an app

A signed app can ask the same kind of question with `import records`
([reference](../python_api/records.md)). An Admin approves the app for one
server first: `medical app allow <app> ask server=<name> --by ...`. An app has
no session: every question names the patient by id, or by name and birth date.
While a clinician's session is open, an app is refused. How to sign, approve
and run one: [medical access for your app](app-medical-access.md).

## Reference ranges

Each laboratory value is shown with a reference range when there is one:

```
Potassium  value=4.10 mmol/L  lab range=3.6 to 5.2 mmol/L: within
Potassium  value=5.0 mmol/L  general adult range=3.5 to 5.0 mmol/L (ABIM 2026-01)
```

- **`lab range`** is the laboratory's own, sent with the result. The device
  adds `below`, `within` or `above`. It does not when the range is only for
  some patients (an age, a pregnancy), the units differ or the value is given
  as "less than".
- **`general adult range`** appears when the hospital sent none. It comes from
  the American Board of Internal Medicine's [Laboratory Tests Reference
  Ranges](https://www.abim.org/Media/bfijryql/laboratory-reference-ranges.pdf),
  January 2026. It is for adults, it is not your laboratory's, and nobody has
  reviewed it for this device, so the device draws no conclusion from it.
- **No range** is shown when the hospital sent none and the result has no
  LOINC code or a unit that is not in the list. Creatinine in µmol/L and
  glucose in mmol/L are examples.

The list is `assets/medical/lab_ranges.txt`.

## What to know

- **Encryption.** TLS 1.3 only. The post-quantum key exchange is offered
  first and used when the server knows it. Classical certificates and key
  exchange are accepted on these connections only.
- **Records of use.** The audit log names the user, a hash of the server's
  name and the number of records. It never holds a name or a value.
- **Reboots.** Servers and keys are saved in the device's encrypted file
  system. With the default key strategy that file system starts empty after a
  reboot, so an image for daily use needs a provisioned key
  (`docs/REFERENCE.md`).
- **Clock.** The device clock must be set.
- **Key change.** `medical remote key renew` makes new keys; the hospital has
  to register them before the next read. The certificate is valid for five
  years.
- **Limits.** Servers with TLS 1.2 only, or with a P-384 server certificate,
  do not work. The device cannot yet take a client certificate issued by the
  hospital's own CA. Eight servers, one request at a time, answers up to
  1 MiB.

## If the saved settings or keys cannot be read

The device does not write over a damaged file, and it does not start again as
if it were new. The same holds for files lost in a power cut. `medical remote
status` says what is wrong and what to do; the start-up note goes to the
console log.

| The console says | What to do |
|---|---|
| `the saved settings could not be read` | Restart the device. If that does not help, `medical remote reset --by <admin> ...`: the server list is then empty and reading is off. Enter the servers again; the keys are kept. |
| `the saved keys could not be read` | Restart the device. If that does not help, `medical remote key renew --by <admin> ...` makes new keys. The hospital must register them. |
| `the keys are NOT saved` | The device could not write its new keys. Do not register them yet. Make room on the device, then repeat `medical remote key --by <admin> ...` until it says `keys saved`. If the device restarts before that, it goes back to the keys it had before. |
| `the file system did not mount` | Restart the device; `fs check` says more. Nothing can be read or changed until then. |

`reset` is refused while the settings can be read.

After a power cut the device cannot always tell a lost file from one that never
existed. The messages can therefore appear on a device where nothing was set up
yet. A restart does not clear them then: use `medical remote reset` and `medical
remote key renew`.

Rules and tests: control `AC-016`, risk `R-043`.
