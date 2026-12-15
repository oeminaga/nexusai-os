---
name: medical-readiness
description: Clinic readiness: medical subsystem, settings, vitals feed, FHIR, OMOP
examples:
  - is the clinical stack ready for a shift
  - pre clinic readiness round
  - clinic readiness before the first patient
  - ready the clinical subsystem checklist
tags: [readiness, clinic, shift]
inject: on-match
tier: full
cost_tokens: 132
---
Screens are a secondary display, never the primary monitor. Settings
are shown, not changed: units and alarm limits belong to the operator
(medical config). Simulated data must be reported as simulated.

```json
{"name":"medical-readiness","steps":[{"id":"subsystem","cmd":"medical_status"},{"id":"settings","cmd":"medical_config_show"},{"id":"vitals","cmd":"vitals_status"},{"id":"fhir","cmd":"fhir_endpoints","needs":["subsystem"]},{"id":"omop","cmd":"omop_status","needs":["subsystem"]}]}
```
