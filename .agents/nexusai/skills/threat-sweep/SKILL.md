---
name: threat-sweep
description: Threat sweep: scan workflow, firewall counters, latest audit rows
examples:
  - sweep for intrusions
  - hunt for suspicious activity
  - are we under attack
  - intrusion sweep with firewall counters
tags: [threat, intrusion, attack, sweep]
inject: on-match
tier: staged
cost_tokens: 91
---
The scan workflow is the only step that writes (to the journal). The
sweep reports; containment (lockdown rules) is a separate, operator-
approved action.

```json
{"name":"threat-sweep","steps":[{"id":"scan","cmd":"agent_workflow_scan"},{"id":"counters","cmd":"fw_stats"},{"id":"audit_rows","cmd":"audit_tail","needs":["scan"]}]}
```
