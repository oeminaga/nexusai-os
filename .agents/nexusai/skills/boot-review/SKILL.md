---
name: boot-review
description: Boot review: OS state, latest console log lines, storage events
examples:
  - did the device boot cleanly
  - review the last boot
  - boot errors and warnings
  - startup problems after power on
tags: [boot, startup, reboot]
inject: on-match
tier: advisory
cost_tokens: 86
---
The console log tail holds the end of the boot transcript on a freshly
started device; on a long-running one it holds later output instead,
so say which case applies.

```json
{"name":"boot-review","steps":[{"id":"os","cmd":"status"},{"id":"log","cmd":"console_tail"},{"id":"storage","cmd":"storage_events"}]}
```
