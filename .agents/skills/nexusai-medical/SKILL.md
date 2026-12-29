---
name: nexusai-medical
description: Write a NexusAI OS app that works with patient data - ask a hospital's records about a patient, read raw FHIR or HL7 records, send a device's readings to an EHR, or use messages the device received over FHIR, HL7, DICOM or IEEE 11073 - and sign it, deploy it and prepare the Admin's approval. Use for requests that name patients, an EHR, FHIR, HL7, DICOM, lab values or connected medical devices.
---

# Medical apps for NexusAI OS

Work in the NexusAI OS repository root. Create and check the app with
`.agents/skills/nexusai-app/SKILL.md`; this file covers the patient data. For
monitor screens and detector overlays use `nexusai-vision-gui`, for a new
sensor `nxss-sensor`.

## Pick the function

Read the page before calling anything. Never invent a function, a code or a
unit.

| Need | Use | Right in the manifest | Page |
| --- | --- | --- | --- |
| An answer about one patient, checked by the device | `records.ask(question, server=...)` | `records-ask` | `docs/python_api/records.md` |
| Raw records of one patient | `fhir.remote_read`, `fhir.remote_search`, `hl7.remote_patients` | `records-search` | `docs/python_api/fhir.md`, `docs/python_api/hl7.md` |
| Send readings, a clinician confirms | `results.offered`, `results.send` | `results-send` | `docs/python_api/results.md` |
| Send readings, nobody is asked | `results.send(..., unattended=True)` | `results-unattended` | same |
| Open a received DICOM picture | `dicom.load_image(path)` | `med-stream` and `phi-read` | `docs/python_api/dicom.md`, `docs/python_api/medimage.md` |
| What the device received and kept | `hl7.census()`, `fhir.kept()`, `ieee11073.measurements()`, `dicom.stored()` | `med-stream` | `docs/development/medical-listeners.md` |
| Take the messages themselves | `mllp.open()`, `fhir.open()`, `ieee11073.open()`, `dicom.open()` | `med-stream` | same |

The last two rows also work in an unsigned app, once an Admin ran `medstream
enable <listener>`.

Choose the weakest one that does the task: `records-ask` before
`records-search`, `results-send` before `results-unattended`. Ask the user
before choosing a stronger one. The app never gets a list of patients.

## Rules

- **Never print, log or save patient data.** The console is logged. Show it in
  the app's own window. The question counts as patient data too.
- Show `notes` and `records` beside the answer, and the whole answer: it ends
  with the time of its record. `answer` is `None` when the device has none;
  show the notes then.
- **Never send again after `"unknown"`.** The results may have arrived. A
  clinician settles it at the device's console.
- One patient per question, by id (`patient=<id>`, or `id=<id>` on an HL7
  server) or by name and birth date (`born 1980-01-31`).
- Catch `NotAllowed`, `Unavailable` and `NotOffered` and show their text: it
  names the next step. Do not retry in a loop; calls are limited per hour.
- Received values are the sender's. Never present a result as a diagnosis, fill
  in a missing value, or let the app raise or silence an alarm.
- `dicom.load_image()` gives `None` without the right to read images, for a picture
  the device does not decode, and for a compressed one that is cut short or
  damaged. Say that the image cannot be
  opened. Never show part of it or fill in what is missing.
- Use made-up patients in code, tests and examples. Never put real patient
  data into a file, a prompt or a command.
- An app cannot approve itself or switch a listener on. An Admin does that at
  the device's own console. Never ask for that sign-in, and never put one in a
  command.

## Sign, deploy, approve

Follow `docs/development/app-medical-access.md`; its finished example is
`examples/nxtools/ward-round/main.py`. `records` and `results` work only in a
signed app.

```bash
node tools/vscode-nexusai/src/cli.js check-app --name ward-round
node tools/vscode-nexusai/src/cli.js sign-app --name ward-round \
  --key /path/to/ed.pem --mldsa-key /path/to/pq.pem \
  --script-id 40 --version 1 --caps fs-read,audit-write,records-ask
node tools/vscode-nexusai/src/cli.js push-app --name ward-round --host <address>
```

- Signing is the user's act: run it only on request, pass keys by path, never
  read or print them.
- A signed app has only the rights in `--caps`. Without `audit-write` it prints
  nothing, without `fs-read` it cannot import its own files.
- The script id (32 to 63) must be unique on the device.
- Pushing changes a device: confirm the target host with the user first.
- After any change of the code: sign again with a higher version, push, and the
  Admin approves again.

Then give the user the lines an Admin types at the device, with the sign-in as
a placeholder:

```text
medical app allow ward-round ask server=<name> --by <admin> <password> <code>
app run ward-round
```

## Image and test

| Function | Build |
| --- | --- |
| Asking and raw records | `make flash MEDICAL_REMOTE=1` |
| Sending | feature `medical-send`, in no board image |
| All four listeners | feature `medical-device`, not in the board images |

`make test-app-records`, `make test-app-results` and `make test-app-medical` run
the sample apps in QEMU with made-up patients. `make lab-hospital` plays a
hospital on the local network for a board. Setup of the servers:
`docs/development/medical-remote.md` and `docs/development/medical-send.md`.

## Finish with evidence

Report the rights the app asks for, what it shows and sends, what an Admin
still has to do, where it ran, and what was not tested. Say that nothing here
has run against a hospital's real system. Never call the app certified,
compliant, clinically validated or ready for patient care.
