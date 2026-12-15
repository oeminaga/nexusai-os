---
name: audit-trail
description: Audit trail: latest audit rows, agent journal, command history
examples:
  - show the audit trail
  - who did what recently
  - accountability record review
  - audit trail with the agent journal
tags: [audit, trail, accountability, history]
inject: on-match
tier: advisory
cost_tokens: 82
---
Read-only. Chain verification (audit verify) is an operator verb and is
not run here; say so when integrity, not content, is the question.

```json
{"name":"audit-trail","steps":[{"id":"audit_rows","cmd":"audit_tail"},{"id":"journal","cmd":"agent_journal"},{"id":"commands","cmd":"history"}]}
```
