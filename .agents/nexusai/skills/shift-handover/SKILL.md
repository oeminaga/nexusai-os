---
name: shift-handover
description: Shift handover: OS state, vitals feed, agent journal, storage
examples:
  - prepare a shift handover
  - end of shift device summary
  - handover notes for the next operator
  - what should the next shift know about this device
tags: [handover, shift, summary]
inject: on-match
tier: advisory
cost_tokens: 92
---
A device summary, not a clinical handover: no patient values go into
the notes, only whether the feed is live, simulated or absent.

```json
{"name":"shift-handover","steps":[{"id":"os","cmd":"status"},{"id":"feed","cmd":"vitals_status"},{"id":"storage","cmd":"storage_status"},{"id":"journal","cmd":"agent_journal","needs":["os"]}]}
```
