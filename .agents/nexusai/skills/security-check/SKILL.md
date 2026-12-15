---
name: security-check
description: Audit the firewall then report agent status in one pass
examples:
  - run a security check
  - audit firewall and agent status
tags: [security, firewall, agent]
inject: on-match
tier: advisory
cost_tokens: 80
---
Check the firewall first; the agent counters read more usefully once the
firewall policy is known.

```json
{"name":"security-check","steps":[{"id":"firewall","cmd":"fw_status"},{"id":"agent","cmd":"agent_status","needs":["firewall"]}]}
```
