---
name: session-review
description: Session review: command history and latest audit rows
examples:
  - what did i run this session
  - session activity review
  - commands typed since login with their audit rows
  - review my console session
tags: [session, commands, history, login]
inject: on-match
tier: advisory
cost_tokens: 58
---
Secret-bearing commands are never kept in history, so their absence is
expected.

```json
{"name":"session-review","steps":[{"id":"commands","cmd":"history"},{"id":"audit_rows","cmd":"audit_tail"}]}
```
