---
name: data-at-rest-check
description: Data at rest: encryption summary, volume key mode, storage state
examples:
  - is the disk encrypted
  - data at rest protection
  - encryption of stored files
  - filesystem key mode
tags: [encryption, at-rest, disk, key]
inject: on-match
tier: advisory
cost_tokens: 91
---
A per-boot random key is the default and means stored files do not
survive a reboot readable; a provisioned key keeps them. Report which
mode is active, never key material.

```json
{"name":"data-at-rest-check","steps":[{"id":"summary","cmd":"posture"},{"id":"volume","cmd":"fs_status"},{"id":"storage","cmd":"storage_status"}]}
```
