---
name: compliance-evidence
description: Compliance evidence: safeguards, access rules, firewall, audit rows
examples:
  - collect compliance evidence for an audit
  - hipaa technical safeguards evidence
  - soc 2 control evidence snapshot
  - evidence of encryption access control and audit logging
tags: [compliance, hipaa, soc2, evidence, audit]
inject: on-match
tier: advisory
cost_tokens: 122
---
Evidence is what the device prints, unedited. Audit rows can name users;
keep the output on the device or in the evidence store, never in a
search query or a remote prompt.

```json
{"name":"compliance-evidence","steps":[{"id":"safeguards","cmd":"posture"},{"id":"access","cmd":"fs_acl_list"},{"id":"firewall","cmd":"fw_list"},{"id":"agent","cmd":"agent_config"},{"id":"audit_rows","cmd":"audit_tail","needs":["safeguards","access","firewall","agent"]}]}
```
