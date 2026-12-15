---
name: recordings-check
description: Recordings inventory with volume usage and free space
examples:
  - recordings inventory and free space
  - how much room do recordings take
  - recordings against the volume usage
  - are recordings filling the volume
tags: [recordings, rec, space]
inject: on-match
tier: advisory
cost_tokens: 79
---
Recording names may identify a case: list them on the device only and
never copy a name into a plan step or a search query.

```json
{"name":"recordings-check","steps":[{"id":"recordings","cmd":"rec_list"},{"id":"volume","cmd":"fs_status"},{"id":"storage","cmd":"storage_status"}]}
```
