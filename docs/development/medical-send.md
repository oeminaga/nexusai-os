# Sending measurements to a hospital's EHR

The device can send measurements from IEEE 11073 devices (for example a pulse
oximeter or a blood pressure monitor) to a hospital's electronic health record
(EHR). It uses HL7 v2 or FHIR R4, two common standards for health data. A
clinician checks the patient and the values, then releases them. An Admin can
also approve a signed app or the agent to prepare a set or, as a separate
permission, to send without a clinician
([medical access for apps and the agent](app-medical-access.md)). Without such an
approval nothing is sent by itself.

**Experimental.** It has been tested on the host (a development computer) and
in QEMU (the emulator used for testing) against test servers from this
repository, with made-up data and in test mode only. Production mode has not
been tested end to end. No real EHR, no real IEEE 11073 device and no device
board has been used with it. Do not rely on it for patient care. The table of
medical codes has not been reviewed by anyone.

## What it does and does not do

- It sends measurements that arrived in the last 15 minutes. The age is checked
  when the list of readings is made.
- With `medical send results` a person at the device's own console releases each
  set, for one patient and one measuring device.
- It is off until an administrator switches it on.
- An AI agent, a script or a remote user can not use these commands. A signed
  app and the agent send only with an Admin's approval, and the same checks of
  patient, readings and server apply. A set nobody checked says so in the message.
- It does not pass on messages or images the device received from other
  systems. It does not send values from monitor screens, the simulator or
  connected sensors.
- It can not correct or withdraw a result. Do that in the EHR.

It is separate from `medical remote`, which only reads
([medical-remote.md](medical-remote.md)). Permission to read is not permission
to send: this function has its own servers, keys, client id and switch.

## Before you start

You need:

- A device image built with the `medical-send` feature (with
  `medical-device`). No ready-made image includes it.
- A device clock that is set. Without it, nothing is sent.
- Measuring devices that reach this device's 11073 listener
  ([medical-listeners.md](medical-listeners.md)).
- Two kinds of device user. An **Admin** sets the function up. A
  **Clinician** releases results. A device user has exactly one role, so a
  person who does both needs two accounts.

## What the hospital needs to provide

| For FHIR R4 | For HL7 v2 |
|---|---|
| the server's base address (`https://...`) | host name and port of the receiver for results (`ORU^R01` over MLLP) |
| a client id for the device (SMART Backend Services), allowed to search Patient and create Observation | permission for the device's certificate |
| the identifier system of the patient ID (a URI) | the assigning authority of the patient ID (its name or OID) |
| support for `transaction` and conditional create | for production: a patient query server (IHE PDQ) |
| the SHA-256 of the server's certificate or of its CA | the same, for each server |
| TLS 1.3; standard RSA or ECDSA certificates are accepted for the servers you enter | TLS 1.3 with both certificates; the same |
| a test server for the first trials | a receiver that accepts test messages |

Ask the hospital this too: **does the HL7 receiver drop a message whose
message ID (field `MSH-10`) it has seen before?** A retry sends the same ID.
If the receiver does not drop repeats, a retry can file the results twice.

Patient data leaves the device for these servers. Agree with the hospital that
this is allowed.

## Set it up

All commands are typed at the local console, by a person. A line from a script
or from `watch` is refused. Values can not contain spaces. `--by` is the
sign-in of an Admin: user name, password and one-time code.
`medical send help` lists the commands.

1. Make the device's keys and give the public halves to the hospital: the key
   set (JWKS) for FHIR, the certificate for HL7. The private halves stay on
   the device.

   ```
   medical send key --by <admin> <password> <code>
   ```

   Each certificate has its own name (`nexusai-device-` and 8 characters). A
   certificate made before this change keeps its old name until
   `medical send key renew`.

2. Enter the servers. `ca=` is the CA's fingerprint, `leaf=` is the server's
   own certificate. The fingerprint is the SHA-256 of the DER certificate:
   `openssl x509 -in cert.pem -outform DER | openssl dgst -sha256`.

   For HL7, enter the patient query server first, then the results receiver:

   ```
   medical send add pdq mpi mpi.example:2576 ca=<sha256> --by ...
   medical send add hl7 ehr-main hl7.example:2575 ca=<sha256> authority=HOSP lookup=mpi --by ...
   ```

   For FHIR:

   ```
   medical send add fhir ehr-fhir https://ehr.example/fhir client=<id> ca=<sha256> idsystem=<uri> --by ...
   ```

   Options: `app=` and `facility=` (HL7 and PDQ) name the receiving system.
   If you leave them out they are `EHR` (`PDQ` for a patient query server) and
   `HOSPITAL`. The device names itself `NEXUSAI` / `DEVICE`. For FHIR, `authority=` also compares the patient with the device's own
   admission list, `token=<https-url>` names a separate sign-in server, and
   `scope=` changes the rights asked for. The default is
   `system/Patient.rs` and `system/Observation.c`. For Patient, `.read`, `.r`,
   `.s` and `.rs` can be entered. For Observation, `.c`, `.cs` and `.write` can
   be entered; ask the hospital for `.c`, which only creates.

   There is no command to change an entry. Remove it and add it again. Up to 8
   entries can be saved.

3. Tell the device the time zone of the measuring devices, as the difference
   from UTC (world time). Measuring devices do not send a time zone.

   ```
   medical send utc-offset +01:00 --by ...
   ```

   **Change it at once when daylight saving time starts or ends.** With an old
   value, current readings are held back. But after the clocks go forward, a
   stored reading that a measuring device uploads about an hour late passes the
   check and **is sent with a time one hour too late**. If the change is refused
   (see below), do not release readings with the device's own time until you
   have made it.

   For 35 minutes after a production send of readings that carry the device's
   own time, this setting can not be changed. The device recognises a reading it
   already sent partly by that time. With another offset, the same reading
   uploaded again would look new and could be filed twice. Wait, then change
   it. The change is also refused while such a send is not confirmed; check the
   EHR first, then a clinician uses `medical send retry` or `discard`.

4. Give each measuring device a label that staff recognise, such as
   `Oximeter-Room-4`. A device without a label is not offered. A label has 1
   to 24 letters, digits, `-` or `_`.

   ```
   medical send device <id> <label> --by ...
   ```

   `medical send list` needs no sign-in. It shows the servers, and each
   measuring device with its id, its label and its system-id (the number the
   device reports about itself). For a FHIR entry it shows `authority=<x>`, or
   `authority=- (admission list not compared)`. If the saved settings or keys
   can not be read, it says so first. A device appears after it has sent a report:

   ```
   medical send: 1 device(s)
     3f9a0c1b7d22  (no label)               system-id 0011223344556677, last report 2 min ago
   ```

   Two devices can not have the same label.

5. Switch it on and test each server.

   ```
   medical send on --by ...
   medical send test ehr-main --by ...
   ```

   `test` takes an Admin or a Clinician sign-in. For HL7 and PDQ, it checks the
   encrypted connection with both certificates and sends no message.

   For FHIR, `test` first checks that the entry's `scope=` has a Patient and an
   Observation right. Then it signs in and reads the server's description
   (`/metadata`). It says what is missing: FHIR version 4, Patient search,
   Observation create, conditional create or `transaction`. If the sign-in
   server names the rights it granted and Observation create is not among
   them, it says so. If it names none, the result says that it is not known
   whether this device may send. **`test` does not check that the Patient right
   was granted.** It sends no result.

   The server's description is also read when you release results, before any
   question is asked, and at `retry`. A server that lacks one of these, such as
   `transaction` or conditional create, is refused:
   `the server cannot be used for sending: <what is missing>`.

Other settings commands: `medical send off`, `medical send remove <name>`,
`medical send device remove <id>`, `medical send key renew` (the hospital must
then register the new keys).

## If the saved settings or keys can not be read

A damaged file is not treated like a new device: the device does not write over
it. The same holds for files lost in a power cut. It switches sending off or
refuses to send and notes it in the console log at start-up. `medical send status` says which of these it is. `medical send list` shows the
reason too.

| The console says | What to do |
|---|---|
| `the saved settings could not be read` | Restart the device. If that does not help, `medical send reset --by <admin> ...`: the settings are then empty and sending is off. Enter servers, device labels and `utc-offset` again. |
| `the saved keys could not be read` | Restart the device. If that does not help, `medical send key renew --by <admin> ...` makes new keys. The hospital must register them. |
| `the keys are NOT saved` | The device could not write its new keys. Do not register them yet. Make room on the device, then repeat `medical send key --by <admin> ...` until it says `keys saved`. If the device restarts before that, it goes back to the keys it had before. |
| `the file system did not mount` | Restart the device; `fs check` says more. Nothing can be sent or changed until then. |

`reset` is refused while the settings can be read.

After a power cut the device cannot always tell a lost file from one that never
existed. The messages can therefore appear on a device where nothing was set up
yet. A restart does not clear them then: use `medical send reset` and `medical
send key renew`.

## Test mode and production

Every new server entry starts in **test mode** (`mode=test`).

- HL7 messages carry the test flag `T` (field `MSH-11`). Whether a message with
  `T` stays out of patient records is a setting of the receiver. Ask the
  hospital before the first test.
- FHIR has no test flag. Enter the hospital's **test server**. The device can
  not tell a test server from a real one.
- The last question and the result say `TEST`.
- A test send does not mark readings as sent.

`mode=production` is refused until:

- a clinical reviewer has reviewed the code table (see below), and
- for HL7, the entry names a patient query server with `lookup=`.

Without a patient query server, a hospital can use production mode with FHIR
only. The reason: the device's admission list does not handle patient merges
and can be out of date.

## Release results

A Clinician does this at the local console. An Admin who is not a clinician
can not. This example uses an entry in test mode:

```
> medical send results ehr-main patient=12345 --by <user> <password> <code>
Patient: SMITH, ANNA   born 1980-01-01   sex F   ID 12345 (HOSP)
Which device?
   1  Oximeter-Room-4     2 readings, last 10:42
   2  BP-Cart-2           1 reading, last 10:44
> 1
Oximeter-Room-4, last 15 minutes:
   1  SpO2             97 %          received 10:42
   2  pulse rate       71 /min       received 10:42
Not offered: 1 (no approved code)
Which readings? (numbers, or cancel)
> 1 2
Send to ehr-main for SMITH, ANNA, born 1980-01-01, ID 12345,
from Oximeter-Room-4:
  SpO2 97 %   received 10:42
  pulse rate 71 /min   received 10:42
This is a TEST. Type yes to send.
> yes
TEST: ACCEPTED by ehr-main at 10:45. Reference NX4c1e09ab5d2f7e31
```

- **Check the name and the birth date** against the person in front of you.
- **Check that each reading is current.** `received` means the measuring device
  sent no time: it may be an old stored value that was uploaded just now.
- The last question shows each reading with `measured` (the measuring device's
  own time) or `received`, and the time.
- Wait for each question before you type. What you type before it appears is
  thrown away.
- You always choose the device and the readings. There is no "all".
- A patient record without a name is refused. Nothing is sent.
- Only the exact word `yes` sends. Any other line cancels.
- `cancel` stops at any question. A number that was not shown also stops.
- Answer each question within 2 minutes. After that the console says
  `No answer within 2 minutes; nothing was sent.` The next line typed is still
  taken as the late answer: it is not run as a command.
- Values and units are sent as shown; they are not converted. The HL7 message
  also carries the patient's sex and, when known, the visit number. Both formats
  carry a note for a reading without its own time.
- Times ending in `Z` are UTC: no `utc-offset` is set.
- Your answers are not kept in the command history or given to the AI.

**Before you restart or switch off the device:** run `medical send status`. A
send that is not confirmed is kept in memory only. After a restart the device
no longer knows about it and does not remind you. Check the EHR by hand.

### When the patient is refused

The device must find the patient itself, in the hospital's server or in its
own admission list. A typed ID alone is never enough. Nothing is sent when the
console says:

| The console says | Meaning |
|---|---|
| no patient with this ID was found | Also: the FHIR server lists the number only as an old one. |
| more than one patient has this ID | Also, for HL7 without `lookup=`: more than one present stay on the admission list. |
| the patient server has more patients for this ID than it sent | The answer was not complete. |
| the patient record is not active | FHIR: not active, merged into another record, or marked in a way the device does not understand. |
| the patient is recorded as deceased | |
| the patient is discharged | HL7 without `lookup=` only: the only match on the admission list is a discharged stay. |
| the patient record has no full birth date | |
| the patient record has no name; ask the hospital to correct the record, then try again | Neither a family nor a given name: nobody could check who it is. |
| this ID belongs to another issuer | The assigning authority differs. |
| two records of this patient differ in birth date or sex | |
| the patient data received could not be read | For example a name that is not UTF-8, or a birth date, sex or death note in a form the device can not read. |
| the admission list is busy, try again | Try again. |

With a patient query server, and with FHIR, **a discharged patient is not
refused**. Two present stays on the admission list then only mean that no visit
number is sent.

### A death note on the admission list can stop every release

The admission list is the list of patients the device keeps from the HL7
messages it receives. It keeps at most 4 ID numbers of a patient. A record with
more numbers may be the patient you want, so a death note on it counts. The
release is refused with `the patient is recorded as deceased` in two cases: the
record has the same full birth date as your patient (whatever the sex says), or
neither its birth date nor its sex differs from your patient's.

**A deceased patient with more than 4 numbers and no birth date or sex
therefore stops every release, for every patient,** until the record leaves the
list. This applies to HL7 entries, and to FHIR entries with `authority=`.

What to do:

1. Make sure your own patient is not the one recorded as deceased.
2. Ask the hospital to correct the record and to send it with the birth date.
3. If you can not wait, an Admin can empty the list with
   `medical hl7 clear --by ...`. This forgets **all** received patients, orders
   and results. The record comes back if the hospital sends it again. A restart
   also empties the list, but loses unconfirmed sends.

Two limits follow from this:

- **Names with accents or umlauts.** The device reads UTF-8, and Latin-1
  (another way to write letters such as the `ü` in `Müller`) when the
  hospital's message says so: `8859/1` in field MSH-18. Any other character set,
  or Latin-1 that is not declared, is not guessed, and such a patient can not
  be sent to. The same holds for UTF-8 names in a message that says Latin-1:
  ask the hospital to correct MSH-18. The device does not send with half a
  name.
- **Merged records on FHIR.** If a hospital keeps a merged patient number only
  as an `old` number on the remaining record, that number is not found. Some
  merged records can therefore not be sent to. Use the current number.

## Which readings are offered

A reading is offered only if all of this is true:

- it arrived in the last 15 minutes, counted when the list is made;
- it is a plain number, such as `97` or `36.5`;
- the device's report does not name a person number (a multi-person device can
  not say which patient a number means);
- its kind and unit are in the code table;
- its time can be trusted;
- its measuring device has a label;
- its record was not already sent in production mode, and is not part of a
  production send that is not confirmed. A reading with the device's own time
  is also recognised when the device uploads it again; a reading without one is
  not (see "Limits").

Blood pressure is one reading: systolic, diastolic and, if there is one, mean.
A systolic or diastolic value alone, a mean alone, or values that can not be
matched to each other are not offered. The device says how many values it left
out and why.

Sent kinds: oxygen saturation (SpO2), pulse and heart rate, blood pressure,
body temperature, body weight, breathing rate. Glucose, body mass index and
peak flow are not sent.

**Readings without their own time.** Some devices send no time. The console
shows `received` for such a reading, not `measured`. The message to the EHR
then carries this note (HL7: a note after each value; FHIR: a note on the
result):

> Time of receipt by the monitoring device; the measuring device sent no time.

### For the clinical code reviewer

The codes (LOINC for the kind of measurement, UCUM for the unit) are a
**proposal that nobody has reviewed**. Only the clinical reviewer may record a
review, in `assets/medical/send_codes.json`. Open points to look at:

- The HL7 FHIR validator has a table that pairs LOINC with the codes of the
  measuring devices (IEEE 11073, "MDC"). It differs from ours in these places.
  Which is right has not been decided.

  | LOINC | Validator's MDC code | Ours |
  |---|---|---|
  | 8310-5 (body temperature) | 150344 | 150364 |
  | 2708-6 (oxygen saturation) | 150324 | 150456 |

  | MDC code | Validator's LOINC | Ours |
  |---|---|---|
  | 150021 (systolic) | 76534-7 | 8480-6 |
  | 150022 (diastolic) | 76535-4 | 8462-4 |

- `85353-1` (the heading of the HL7 result, "Vital signs") has not been checked
  against LOINC.
- Blood pressure in `kPa` is sent as the device reports it. A FHIR server may
  refuse it.
- Breathing rate: the unit code 2784 was added beside 2720; both are sent as
  `/min`.

## The four results, and what to do

In test mode each line starts with `TEST:`.

| The console shows | Meaning | What to do |
|---|---|---|
| `ACCEPTED by <name> at <time>. Reference <ref>` | The server took the results. | Nothing. In production mode the device does not offer these records again. **A reading without its own time (`received`) that the measuring device uploads a second time looks new: it is offered again and can be filed twice.** Look in the EHR before you release a value that may already have been sent. |
| `NOT DELIVERED - refused by <name> (<code>)` | The server said no. For FHIR the code is the HTTP status. | Find the cause with the hospital. The readings can be released again. |
| `NOT DELIVERED - <reason>` | Sending failed before any result left the device. | Fix the cause, then release again. |
| `NOT CONFIRMED - it may have arrived at <name>. Reference <ref>` | The device does not know. | See below. |

There is no automatic retry. A connection that breaks can show
`NOT CONFIRMED` even when nothing arrived. So does an answer that is late, cut
short or unclear. For FHIR, this includes a server error (HTTP 5xx, 408 or
429) and any answer that does not confirm every result.

`secure connection failed (TLS 1.3 needed, or the server refused this device's
certificate)` means the encrypted connection could not be set up. Check that the
server speaks TLS 1.3 and that the hospital has registered this device's current
certificate.

The reference finds the results in the EHR. For HL7 it is the message ID. For
FHIR it is the identifier of the first result, such as
`urn:uuid:... (first of 2)`.

### NOT CONFIRMED

**A restart makes the device forget this send.** Settle it first, or note it
and check the EHR by hand.

The line ends with the number of the open send. Do one of these. Both need a
Clinician sign-in.

- `medical send retry <n> --by ...` sends exactly the same message again, to
  the same server, for the same patient. For FHIR, the server is asked not to
  create a result it already has. For HL7, this is safe only if the receiver
  drops repeated message IDs. `retry` is refused if the entry was removed, or
  if **anything** in it differs from the first try (address, names,
  identifiers, mode or certificate fingerprint): then look in the EHR and
  discard. It also needs the function to be switched on.
- Look in the EHR. Then `medical send discard <n> --by ...`. It asks
  `Did you check the EHR? Type yes.` After `yes`, in production mode, these
  records are not offered again. A reading without its own time that is
  uploaded again is offered as new. For a test send the console says
  `TEST: discarded`; a test uses no reading up.

A retry that is refused or fails stays `NOT CONFIRMED`, because the first copy
may be in the EHR. Only acceptance or `discard` ends it.

`medical send status` needs no sign-in and shows no patient data:

```
medical send: on, 2 entries, 1 labelled device(s), utc-offset +01:00, keys yes, code table reviewed no
medical send: 1 result set(s) not confirmed
  1  ehr-main (test), 2 reading(s), 10:45
```

The device also prints `medical send: <n> result set(s) not confirmed` on the
console, when the number changes and then every hour. It does this even when
console notices are off. It waits while somebody is typing or a question is
open, and it shows only on the device's own console: check the status if nobody
watches that console.

At most 8 sends can be open. Then no further release is possible
(`too many unconfirmed or recent sends`). The same message can also appear after
very many production sends in a short time: wait 35 minutes.

## Limits

- **Old readings without a time.** Some devices, including the standard pulse
  oximeter layout, send no time. The device then uses the time of arrival and
  shows `received`. If a device uploads an old stored reading late, **this can
  not be detected**. Check that the reading is current.
- **Device time.** A reading whose time differs from its arrival by more than
  5 minutes is not offered. A time that can not be read, or is written in a form
  the device does not support, is not offered. With no `utc-offset` set, only
  readings without a time are offered.
- **Repeats.** A repeat of a reading with no time can not be told apart from a
  new reading, so both are listed. This also holds after it was sent: **after
  `ACCEPTED` or `discard`, and without any restart,** a reading without its own
  time that the measuring device uploads again is offered again and can be filed
  twice. The standard IEEE 11073
  pulse oximeter layout has no time. Look in the EHR first.
- **Names in an undeclared character set,** or one other than UTF-8 and
  declared Latin-1 (`8859/1`), or with the wrong label, stop the send, and some
  merged FHIR records can not be sent to. See "When the patient is refused".
- **Restart.** Open sends, the readings and the list of what was already sent
  are kept in memory only. **A restart loses them.** Check the EHR by hand for
  unconfirmed sends. After a restart, readings with their own time can also be
  offered again when the measuring device uploads them.
- **Corrections** are made in the EHR only.
- **Accounts.** A person who sets up and also releases needs two accounts.
- **No patient query server** means production use with FHIR only.
- **Settings after a restart.** Servers and keys are saved in the device's
  encrypted file system. With the default key strategy that file system starts
  empty after a restart, so daily use needs a provisioned key
  (`docs/REFERENCE.md`).
- One send at a time, 45 seconds per request. Ctrl-C after sending has begun
  gives `NOT CONFIRMED`. Up to 8 server entries and 16 device labels.

## Records

The audit log names the user, a hash (scrambled form) of the server entry's
name and the number of results. Changes of the settings are also recorded.
The logs never hold a patient ID, a value, a measurement time or a message ID.
The audit row is written before the first packet leaves, if the file system
accepts the write.

Rules and tests: control `AC-018`, risk `R-045`, hazard `H-19`; for apps and the
agent `AC-019`, `R-047`, `H-20`.
