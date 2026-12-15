---
name: isolation-check
description: Isolation check: sandboxes and file access rules
examples:
  - are the sandboxes isolating apps
  - isolation boundaries review
  - verify sandbox and file access protection together
  - containment check
tags: [isolation, sandbox, containment]
inject: on-match
tier: advisory
cost_tokens: 72
---
Expected: every app in its own sandbox and no writable path outside
the listed ones. Read-only; changing a rule is an operator action.

```json
{"name":"isolation-check","steps":[{"id":"sandbox","cmd":"sandbox_status"},{"id":"acl","cmd":"fs_acl_list"}]}
```
