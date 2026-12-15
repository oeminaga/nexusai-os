---
name: omop-check
description: OMOP check: research database state and table definitions
examples:
  - omop database state
  - research data model tables
  - cdm schema and row counts
  - is the omop store populated
tags: [omop, cdm, research, database]
inject: on-match
tier: full
cost_tokens: 60
---
Status and schema only; no row content is read, so no patient data is
printed.

```json
{"name":"omop-check","steps":[{"id":"state","cmd":"omop_status"},{"id":"schema","cmd":"omop_ddl","needs":["state"]}]}
```
