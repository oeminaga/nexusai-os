---
name: storage-health
description: Filesystem summary and SD controller diagnostics
examples:
  - is the sd card healthy
  - how much disk space is left
  - storage feels slow, inspect the card
  - filesystem and sd controller health
tags: [storage, filesystem, sd, disk]
inject: on-match
tier: full
cost_tokens: 96
---
dwmmc_info is full-tier but read-only (bus mode, clock, tuning). Never add
a format, wipe or flash step to this check; those are explicit operator
actions.

```json
{"name":"storage-health","steps":[{"id":"check_storage","cmd":"storage_status"},{"id":"sd_diagnostics","cmd":"dwmmc_info","needs":["check_storage"]}]}
```
