---
name: security-review
description: Security posture: fw, sshd, listeners, log review
examples:
  - review the security posture of this device
  - hardening review before going live
  - who can reach this box over ssh
  - pre-audit security sweep
tags: [security, posture, ssh, hipaa]
inject: on-match
tier: full
cost_tokens: 177
---
Covers the inbound attack surface (firewall policy, sshd, listening
servers) plus the log review workflow, then journals; every step reads,
none changes rules, keys or sessions. Full tier because sshd_status and
servers are full-tier tools.

```json
{"name":"security-review","steps":[{"id":"check_firewall","cmd":"fw_status"},{"id":"check_sshd","cmd":"sshd_status"},{"id":"list_servers","cmd":"servers"},{"id":"review_logs","cmd":"agent_workflow_log","needs":["check_firewall","check_sshd","list_servers"]},{"id":"journal_findings","cmd":"agent_journal","needs":["review_logs"]}]}
```
