---
name: storage-faults
description: Storage faults: recent events and volume state
examples:
  - is the card failing
  - storage fault history with the device list
  - io faults on the boot media
  - storage reliability review
tags: [storage, errors, events, disk]
inject: on-match
tier: advisory
cost_tokens: 77
---
Events come first: one retry is noise, a growing count on the same
device is a failing card. Read-only; never reformat from this skill.

```json
{"name":"storage-faults","steps":[{"id":"events","cmd":"storage_events"},{"id":"volume","cmd":"fs_status","needs":["events"]}]}
```
