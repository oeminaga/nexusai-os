---
name: phi-exposure-review
description: PHI exposure review: file access, firewall, cloud link, trust session
examples:
  - could patient data leave the device
  - phi egress exposure review
  - paths by which data can leave
  - privacy exposure audit
tags: [phi, privacy, egress, exposure]
inject: on-match
tier: full
cost_tokens: 119
---
Looks for ways data could leave: writable paths, admitted ports, an
active cloud link. It reads configuration only and never opens a
record, so no patient data is printed.

```json
{"name":"phi-exposure-review","steps":[{"id":"access","cmd":"fs_acl_list"},{"id":"firewall","cmd":"fw_list"},{"id":"cloud","cmd":"cloud_status"},{"id":"trust","cmd":"zt_status"},{"id":"safeguards","cmd":"posture","needs":["access","firewall","cloud","trust"]}]}
```
