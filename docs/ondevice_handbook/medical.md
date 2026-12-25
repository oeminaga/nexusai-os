# Medical protocols

Default posture: HIPAA-bound clinical-adjacent workloads.
Feature-gated; the `medical-device` build bundle pulls in
`fhir-r4` + `hl7-v2` + `ieee-11073` + `dicom` + `mllp` + `smart-on-fhir`.

## Status

- `medical status` — lists which protocol modules are compiled in.

## FHIR R4

- Builders: observation, bundle, patient, device, device-metric; a parser
  for resource type and string fields.
- Default port 8443 (HTTPS — TLS 1.3 only).
- `medical fhir ping https://<host>[/base-path]` checks connectivity;
  `medical fhir ping-ip <ipv4> https://<host>[/base-path]` skips DNS.
- SMART: JWT client assertion; hospital access tokens on reads:
  `medstream smart load`, `enable smart`.
- `medical remote`: read-only look-ups on a hospital's FHIR or HL7 server
  an Admin added; off by default. The agent looks up in a Clinician's
  session (`medical remote session start`) once an Admin allows it, or with an
  approval (`medical app allow agent ask`). `medical remote help` lists the commands;
  the operator handbook has the setup steps.
- `medical send`: a Clinician releases recent 11073 measurements to a
  hospital EHR (HL7 v2 or FHIR). Experimental, off by default, only in builds
  with `medical-send`. The operator handbook has the steps.
- `medical app allow <app|agent> ask|search|send|send-unattended server=<name>`:
  an Admin lets a signed app or the agent ask, search or send; `medical app list`,
  `remove`. `ask` needs no sign-in; with `send-unattended`
  no clinician checks. `search` = raw records, for a signed app only.
- Change notices: `fhir.open()` tells a Python app which kept records
  changed, `fhir.kept()` reads them; needs `medstream enable mllp` or
  `ieee11073`.

## HL7 v2 + MLLP

- HL7 v2.5.1 codec: ORU^R01, ADT, orders; MLLP framing (SB/EB/CR).
- The MLLP listener (2575, TLS) receives and ACKs only (AA/AE/AR); rows
  stay in RAM; received messages are not forwarded.

## DICOM

- Codec: C-ECHO/C-STORE/C-FIND request builders (SCU).
- The SCP (11112, TLS) serves C-ECHO, C-STORE (Part 10 files)
  and Study Root C-FIND; `medstream enable`: C-GET `dicom-get`, worklist `fhir`;
  no C-MOVE.
- Exam reports (MPPS) from an imaging device show as `exam=` at the end of
  each order in `medical hl7 orders`. `medstream enable hide-done-exams`
  (off by default) also takes completed ones off the worklist.

## IEEE 11073

- ISO/IEEE 11073 PHD personal health device exchange (AARQ, AARE, RLRQ,
  RLRE, PRST); manager on port 11073, TLS.

## Monitoring screens

Patient-monitor, ultrasound and form screens, vitals simulator and sensor
connection (`monitor ...`, `vitals ...`) are in the `monitor` topic:
`handbook show monitor`.

## Compliance note

Compliance (SOC 2, ISO 27001/13485, IEC 62304, HIPAA, …) is tracked in
`docs/compliance/UCF.md`; cross-walks are generated. The release gate is
`docs/PRODUCTION_READINESS.md`.
