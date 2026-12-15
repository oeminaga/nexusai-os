---
name: clinical-endpoints
description: Medical interfaces: listeners, FHIR endpoints, OMOP
examples:
  - where do clinical systems send data
  - are the medical interfaces up
  - fhir and ehr integration endpoints
  - hospital integration readiness
tags: [medical, fhir, omop, clinical]
inject: on-match
tier: full
cost_tokens: 131
---
Medical tools: they report endpoint and listener configuration, never
patient records, and no step may carry a patient identifier. MLLP, DICOM
and IEEE 11073 have no listed tool, so use need_tool: for those.

```json
{"name":"clinical-endpoints","steps":[{"id":"list_servers","cmd":"servers"},{"id":"fhir_routes","cmd":"fhir_endpoints","needs":["list_servers"]},{"id":"omop_setup","cmd":"omop_status","needs":["list_servers"]}]}
```
