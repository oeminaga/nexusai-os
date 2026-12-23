# Sending measurements to a hospital's EHR (HL7 v2 and FHIR)

Status: approved by the owner on 2026-12-23. Built; tested on the host and in
QEMU against test servers from this repository, with made-up data and in test
mode only. Production mode not tested end to end; no real EHR, 11073 device or
board.
Date: 2026-12-23

"Owner" marks what the owner decided. "Call" marks a choice made by the author
of this document; the owner can overrule it.

## 1. Purpose

A hospital's EHR should receive the measurements this device collected, filed
under the right patient. A clinician checks patient and values together and
releases them.

Goals

- Send spot-check measurements from IEEE 11073 devices to an EHR.
- Support HL7 v2 (`ORU^R01`) and FHIR R4 (`Observation`) equally. (Owner)
- A person releases every set. (Owner)
- The person always learns one of: accepted, refused, or not known.

Not goals

- Automatic or continuous sending.
- Relaying received HL7, DICOM or FHIR data. The 2026-12-23 decision against
  forwarding stands; this function never reads the received orders or results.
- Monitor-screen values: simulator, NXSS sensor, safety MCU.
- Correcting or withdrawing a sent result. That is done in the EHR. (Call)
- Any use by the agent, a script or a remote caller.

It has failed if a value is filed under the wrong patient, a value is filed
twice unnoticed, or a failed send looks like a successful one.

## 2. Approaches

| Approach | Trade-off | Outcome |
|---|---|---|
| A. A person releases each set | Someone can forget to send; no background queue | **Chosen (owner)** |
| B. Automatic once a device is linked to a patient | Suits continuous data; misfiles when the device moves to another patient; needs a queue and link expiry | Possible later on the same sender |
| C. A device script does the sending | Little kernel work; patient check, retry and audit would differ per script | Rejected |

## 3. What the clinician sees

Version 1 runs at the local console. (Call: a window can later drive the same
state machine.)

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
  SpO2 97 %   10:42
  pulse rate 71 /min   10:42
Type yes to send.
> yes
ACCEPTED by ehr-main at 10:45. Reference NX4c1e...
```

Rules

- Readings are never pre-selected, and there is no "all". (Call)
- Only the exact word `yes` sends. Any other line cancels.
- One device per release. The device is always asked for, even if there is
  only one. (Call)
- Each answer must come within 2 minutes; then the flow ends.
- Values are frozen when the readings are shown. What is confirmed is what is sent.
- The answers are taken at the top of `execute_command`, like the sign-in
  reply: no history, no chat route, no model, no text capture.
- Patient and values are printed with `write_echo` only.

Other commands

```
medical send status                                  counts and states, no patient data
medical send list | on | off | remove <name> | key [renew]
medical send utc-offset <+hh:mm>
medical send add hl7 <name> <host:port> ca=|leaf= authority=<x> [lookup=<name>] [app=] [facility=] [mode=test|production]
medical send add fhir <name> <https-url> client= ca=|leaf= idsystem=<uri> [authority=<x>] [scope=] [token=] [mode=test|production]
medical send add pdq <name> <host:port> ca=|leaf= [app=] [facility=]
medical send device <id> <label> | device remove <id>
medical send test <name>
medical send retry <n> | discard <n>
medical send reset                                   only while the settings cannot be read
```

`status` and `list` need no sign-in. Configuration needs an Admin. `results`,
`retry` and `discard` need a Clinician; an Admin who is not a clinician cannot
release results. (Call) A device user has exactly one role, so a person who
does both needs two accounts. `test` takes either role.

## 4. Which readings are offered

Source: the RAM store of `ieee11073_obs`. All conditions must hold:

1. Received within the last 15 minutes. (Call)
2. A finite number.
3. No person number in the report. A multi-person device cannot say which
   patient a number means.
4. Quantity and unit are in the approved mapping table (section 5).
5. The time is trustworthy:
   - The 11073 stamp has no time zone. It is read with the Admin's
     `utc-offset`. If it differs from the time of receipt by more than
     5 minutes, the reading is not offered: it is an old stored reading or a
     wrong clock. After a daylight-saving change with an old offset, readings
     are withheld. One case is mistimed: after the clocks go
     forward, with the old offset, a stored reading uploaded about an hour late
     passes and is sent an hour too late. The Admin changes the setting at
     once.
   - Without a stamp, the time of receipt is used and shown as `received`.
     The message says so too (section 7), so the EHR does not take a time of
     receipt for a time of measurement.
     The standard pulse-oximeter layout never has one. A device that uploads
     an unstamped old reading late cannot be detected; the clinician must know
     the reading is current. This limit goes into the guide and `R-045`.
   - A stamp that does not decode is not the same as none: not offered.
   - With no offset set, only readings without a stamp are offered.
6. Not already accepted by a `production` destination, and not part of a
   production send whose outcome is not known. Test sends use nothing up.
7. The device has a label given by an Admin (`medical send device`). The label
   belongs to certificate identity plus system-id. (Call)
8. Not a repeat: same device, object, stamp and value counts once. Unstamped
   repeats cannot be told apart and are all listed.

Systolic, diastolic and mean from the same agent, object and report form one
blood pressure. A systolic or diastolic value alone is not offered.

`ieee11073_obs` has to change for this: a stamp is kept as valid, bad or
absent, and each record gets a report number and a record number.

The list says how many readings were left out and why.

## 5. Codes and units

One data file, `assets/medical/send_codes.json`, maps 11073 codes to LOINC and
UCUM. It has a `review` entry (name, date). **Without that entry a destination cannot
be set to `mode=production`**, HL7 or FHIR; test mode works. Nobody but the clinical reviewer fills
it in, never an assistant.

Proposed rows, written from memory and to be checked against LOINC and UCUM:

| 11073 | LOINC | UCUM |
|---|---|---|
| 19384 SpO2 | 59408-5 (FHIR also 2708-6) | `%` |
| 18458, 18474 pulse rate; 16770 heart rate | 8867-4 | `/min` |
| 18949 / 18950 / 18951 | 8480-6 / 8462-4 / 8478-0, panel 85354-9 | `mm[Hg]`, `kPa` |
| 19292 body temperature | 8310-5 | `Cel`, `[degF]` |
| 57664 body mass | 29463-7 | `kg`, `[lb_av]` |
| 20490 respiration rate | 9279-1 | `/min` |

Glucose, body mass index and peak flow are left out until the reviewer picks a
code; glucose depends on the specimen. Values are never converted: the unit
the device reported is sent, with the digits it reported.

## 6. Patient

The clinician types the patient's ID. A name search is not offered here; use
`medical remote patient` first. The device must find that patient itself:

- **HL7 destination.** The patient comes from the admission list, or from the
  PDQ server named in `lookup=`. **Production needs `lookup=`** (Owner): the admission list does not process patient merges and can be
  out of date. The identifier's assigning authority must
  equal the destination's `authority=`, as a name or as a universal ID (OID). The parser keeps only
  the name today and has to keep the OID too. If both sources know the ID and
  disagree on birth date or sex, nothing is sent. The visit number goes along
  only when it comes from the admission list.
- **FHIR destination.** `Patient?identifier=<idsystem>|<id>` on the
  destination itself. The returned resource must carry that identifier. With
  `authority=` set, a matching admission-list entry is compared as above.

Zero or several matches, an inactive or deceased record, a discharged stay as
the only match, or a missing birth date end the flow. So does a name, birth
date, sex or death note that cannot be read, and a record without a name; text
must be UTF-8. A discharged stay ends the flow only for HL7 without `lookup=`. An ID that
only the clinician typed, and no system confirmed, is never enough.

An admission-list record keeps at most 4 identifiers. One with more, none of
the kept ones being the patient's, still stops the release when it carries a
death note and its birth date and sex contradict nothing (a record with neither
stops every release until it leaves the list).

## 7. What is sent

### HL7 v2.5.1

One `ORU^R01` over MLLP, TLS 1.3, both certificates. Hospital servers may use
classical certificates and key exchange, under the same rules as `medical
remote`; this holds for HL7, PDQ and FHIR (owner decision 2026-12-23).

| Field | Content |
|---|---|
| MSH-10 | `NX` + 16 random hex digits; kept for retries |
| MSH-11 | `T` or `P` from `mode=`; new destinations of both kinds start as `test` |
| PID-3, 5, 7, 8 | ID with authority, name, birth date, sex as found |
| PV1-19 | visit number, when known from the admission list |
| OBR-3, OBR-4, OBR-7, OBR-25 | our reference, vital signs, earliest time, `F` |
| OBX-3, 5, 6 | LOINC with system `LN`, value, UCUM unit |
| OBX-11, 14, 18 | `F`, time of this reading, the device's label |
| NTE-3 | after every OBX of a reading without its own time: `Time of receipt by the monitoring device; the measuring device sent no time.` |

`F` is justified by the clinician's release. Accepted = `MSA-1` is `AA` and
`MSA-2` is our MSH-10. `AE` / `AR` = refused. Everything else, including `CA`
(received, not yet processed), = not known.

`hl7.rs` has to change first: a control character inside a field must not
start a new segment. Results get a builder of their own, because `hl7.rs` has
one time and no coding system for a whole message.
No parser for a plain acknowledgement exists yet; it is new work.

`test` on an HL7 or PDQ entry does the TLS handshake with both certificates
and sends no message. The full path is tried with `mode=test`.

### FHIR R4

One transaction `Bundle`. Each entry is a `POST Observation` with
`ifNoneExist: identifier=<our system>|<uuid>`. The UUID is made at release.

- `status: final`, category `vital-signs`, LOINC and 11073 codings, `subject`
  = the server's own Patient id, `effectiveDateTime` with offset,
  `valueQuantity` in UCUM, `device.display` (the label).
- A reading without its own time carries `note.text`: `Time of receipt by the
  monitoring device; the measuring device sent no time.`
- Blood pressure is one `85354-9` with components.
- Sign-in is SMART Backend Services with an own client id. Allowed scopes:
  Patient read/search, Observation `.c` / `.cs`, or `.write` for SMART v1
  servers. Nothing else can be entered.
- Accepted = a `transaction-response` with one entry per result, in order,
  each `201` or `200`. HTTP 4xx = refused. 5xx, a timeout after the request
  started, or an unreadable answer = not known.
- `test` reads `/metadata` and requires Observation create, conditional create
  and `transaction`. A server without them is not usable; use HL7 there. A
  release and a retry refuse one without conditional create or `transaction`,
  a release before its questions.
- FHIR has no test flag in the message. `mode=test` is the device's own mark:
  the Admin enters a test server, the prompt says TEST, nothing is used up.

## 8. Outcome and retry

| State | Shown | Next step |
|---|---|---|
| accepted | `ACCEPTED by <name> at <time>` | these records are not offered again; an unstamped reading uploaded again is |
| refused | `NOT DELIVERED - refused` + code | readings are offered again |
| failed before sending | `NOT DELIVERED` + reason | readings are offered again |
| not known | `NOT CONFIRMED - it may have arrived` | `retry` or check the EHR and `discard` |

- `retry` sends the stored bytes with the same IDs to the same destination and
  patient, after a new sign-in. There is no automatic retry.
- A retry that is refused or fails stays "not known": the first copy may be
  filed. Only acceptance or `discard` ends it.
- `discard` requires the person to confirm that they checked the EHR; its
  records are not offered again in production mode (an unstamped reading
  uploaded again is).
- At most 8 unconfirmed sends are kept. A further release is refused then.
- They live in RAM only. (Call) A restart loses them, and also the readings
  themselves and what was already sent; the EHR has to be checked by hand.
  While one exists, `status` shows it and the idle console prints
  `n result set(s) not confirmed`, on change and hourly, whatever
  `console notices` says; without patient data.
- A question not answered within 2 minutes ends the flow; the late line is
  taken as its answer and not run as a command.
- Whether an HL7 receiver drops a repeated MSH-10 is the hospital's side and
  part of the setup checklist.
- No text from the server's error reply is shown or logged, only its code.

One send runs at a time, with the existing 45-second limit; the console waits
and Ctrl-C ends it. Ctrl-C after sending began gives "not known".

## 9. Security and records

- Feature `medical-send` (needs `medical-remote` and `ieee-11073`), in no
  bundle until the risk review is done. Off at first boot; saved switch.
- Own configuration file, own keys and own FHIR client id, separate from
  `medical remote`. Permission to read never becomes permission to send.
  `medical remote` stays read-only,
  and neither function needs the other's switch. Patient lookups use the
  entries and keys of `medical send`.
- Kernel-only files `/etc/agentic/medical/send.conf` and `send_key.bin`, same
  `end`-terminated form; an unreadable file means off and is not written over.
  `reset` (settings) and `key renew` (keys), both by an Admin, start over. On a
  file system that did not mount nothing is sent or changed.
- Local console only. Agent origin, scripts and intercepted output are
  refused before the sign-in is read. No Python function.
- `utc-offset`, destination, mode and switch changes are audited.
- Each send writes one audit row before the first packet and one with the
  outcome: user, hash of the destination name, number of results. No patient
  ID, value, time or message ID. The interaction log gets one metadata row.
- An unset clock refuses everything.

## 10. Structure

| Part | Responsibility |
|---|---|
| `kernel/med_send.rs` (pure) | destinations, eligibility, mapping, patient comparison, both message builders, both answer checks, flow and outcome state machine |
| `kernel/med_send_svc.rs` | network, keys, saved settings, unconfirmed sends, audit |
| `kernel/med_send_cli.rs` | the `medical send` commands and prompts |
| `kernel/med_link.rs` | the TLS/MLLP/HTTPS/sign-in code now private in `med_remote_svc`, moved and used by both; it must report whether the request had started |

Order of work: (1) `hl7.rs` fix, `med_link` move, OID in `hl7_msg.rs`, record
numbers and stamp state in `ieee11073_obs.rs`;
(2) eligibility, patient, flow, HL7; (3) FHIR; (4) guide and compliance records.

## 11. Tests

- Host: every rule in sections 4 to 8, each refusal, message bytes read back
  by the project's own parser, control characters in every text field.
- QEMU `make test-medical-send`: 11073 client, HL7 and FHIR host servers.
  Accept, refuse, wrong message ID, close after sending, retry with identical
  IDs, two patients with one ID, wrong authority, agent refusal, timeout of
  the question, restart.
- Outgoing FHIR checked with the HL7 validator (`tools/fhir_check`).
- Not covered by any of these: a real EHR, a real 11073 device, a board. The
  guide must say so.

## 12. Compliance

- New control `AC-018`; new risk `R-045`: result filed under the wrong
  patient, twice, with a wrong time or unit, or believed sent when it was not.
  Patient safety: yes. The matching hazard goes into the ISO 14971 file.
- Needed from people before production use: clinical review of the code table,
  acceptance of `R-045`, a check of the intended use, a privacy review.

## 13. Left to the builder

Refusal codes and exact wording, buffer sizes, file layout inside the modules,
test server implementation, how the flow state is held in `CliState`.
