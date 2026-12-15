---
name: fw-audit
description: Firewall policy and rule audit workflow, journaled
examples:
  - review every firewall rule and log the result
  - is the firewall locked down properly
  - firewall compliance audit with a journal entry
  - deep inspection of the inbound blocking rules
tags: [firewall, audit, compliance]
inject: on-match
tier: staged
cost_tokens: 132
---
Reads the policy first, then runs the staged rule audit workflow, which
inspects rules and never edits them; the journal step records the outcome.
Prefer security-check when only the policy line is wanted.

```json
{"name":"fw-audit","steps":[{"id":"check_policy","cmd":"fw_status"},{"id":"audit_rules","cmd":"agent_workflow_firewall","needs":["check_policy"]},{"id":"journal_findings","cmd":"agent_journal","needs":["audit_rules"]}]}
```
