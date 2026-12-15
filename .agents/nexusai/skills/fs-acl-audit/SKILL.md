---
name: fs-acl-audit
description: Filesystem access audit: ACL table, volume and sandbox state
examples:
  - audit who may write where
  - review filesystem access rules with the sandbox
  - protected folders review
  - write access audit
tags: [acl, permissions, filesystem, access]
inject: on-match
tier: advisory
cost_tokens: 89
---
The ACL table decides where operator writes may land; everything not
listed is read-only. Changing it is an operator action (fs acl set) and
is never part of this audit.

```json
{"name":"fs-acl-audit","steps":[{"id":"acl","cmd":"fs_acl_list"},{"id":"volume","cmd":"fs_status"},{"id":"sandbox","cmd":"sandbox_status"}]}
```
