---
name: capacity-plan
description: Capacity forecast: volume usage, heaps and recordings
examples:
  - capacity forecast for the volume and ram
  - will recordings fill the card
  - what will run out first
  - capacity planning
tags: [capacity, forecast]
inject: on-match
tier: advisory
cost_tokens: 88
---
Recordings are usually what fills the volume. Report sizes and counts;
deleting anything is the operator's decision.

```json
{"name":"capacity-plan","steps":[{"id":"volume","cmd":"fs_status"},{"id":"storage","cmd":"storage_status"},{"id":"memory","cmd":"mem"},{"id":"recordings","cmd":"rec_list","needs":["volume"]}]}
```
