---
name: maint-snapshot
description: Pre-maintenance baseline: build, OTA slot, storage
examples:
  - snapshot the device before the update
  - record the current state before maintenance
  - capture a baseline before i reboot
  - which build and update slot is running
tags: [maintenance, ota, baseline, update]
inject: on-match
tier: advisory
cost_tokens: 162
---
Captures a baseline only; it never starts an update, reboots or switches
slots. There is no dedicated OTA tool: the aggregate status line carries
the A/B slot state.

```json
{"name":"maint-snapshot","steps":[{"id":"build_id","cmd":"uname"},{"id":"os_status","cmd":"status"},{"id":"check_storage","cmd":"storage_status"},{"id":"agent_state","cmd":"agent_status"},{"id":"command_history","cmd":"history"},{"id":"journal_baseline","cmd":"agent_journal","needs":["build_id","os_status","check_storage","agent_state","command_history"]}]}
```
