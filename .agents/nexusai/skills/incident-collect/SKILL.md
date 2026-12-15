---
name: incident-collect
description: Incident evidence: logs, threat scan, fw, history
examples:
  - we may have been breached, collect evidence
  - gather everything for an incident report
  - suspicious activity, capture the state now
  - security incident response collection
tags: [incident, forensics, breach, evidence]
inject: on-match
tier: staged
cost_tokens: 170
---
Evidence collection only: the steps review logs, scan and record; none
contains, isolates or changes rules. The journal step runs last so it
follows every finding; containment needs an explicit operator request.

```json
{"name":"incident-collect","steps":[{"id":"review_logs","cmd":"agent_workflow_log"},{"id":"threat_scan","cmd":"agent_workflow_scan"},{"id":"check_firewall","cmd":"fw_status"},{"id":"command_history","cmd":"history"},{"id":"journal_findings","cmd":"agent_journal","needs":["review_logs","threat_scan","check_firewall","command_history"]}]}
```
