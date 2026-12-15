---
name: ward-morning-check
description: Morning device check before clinic hours
version: 1.0.0
publisher: acme-medical
origin: workflow
examples:
  - run the ward morning check
  - morning ward round: device check
tags: [daily, ward]
inject: on-match
tier: advisory
cost_tokens: 59
---
Read-only sweep; report storage before network.

```json
{"name":"ward-morning-check","steps":[{"id":"os","cmd":"status"},{"id":"storage","cmd":"storage_status","needs":["os"]},{"id":"note","cmd":"agent_journal","needs":["storage"]}]}
```
