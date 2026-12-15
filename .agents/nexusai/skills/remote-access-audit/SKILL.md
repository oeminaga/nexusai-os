---
name: remote-access-audit
description: Remote access audit: SSH daemon, listening services, firewall rules
examples:
  - who can log in remotely
  - review ssh access and open services
  - remote login exposure
  - which listening services accept connections
tags: [ssh, remote, access, exposure]
inject: on-match
tier: full
cost_tokens: 109
---
Password login must read disabled and keys required; anything else is a
finding. Compare each listening service with a firewall rule that admits
it: a listener without a rule is closed, a rule without a listener is stale.

```json
{"name":"remote-access-audit","steps":[{"id":"sshd","cmd":"sshd_status"},{"id":"listeners","cmd":"servers"},{"id":"rules","cmd":"fw_list","needs":["sshd","listeners"]}]}
```
