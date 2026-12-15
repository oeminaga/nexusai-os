---
name: zero-trust-check
description: Zero-trust posture: trust session, security summary, firewall
examples:
  - zero trust posture
  - is the device attested and trusted
  - trust session and policy state
  - zt verification state
tags: [zero-trust, zt, attestation]
inject: on-match
tier: staged
cost_tokens: 65
---
Reports the current trust decision; it does not re-attest or renew a
session.

```json
{"name":"zero-trust-check","steps":[{"id":"trust","cmd":"zt_status"},{"id":"summary","cmd":"posture"},{"id":"firewall","cmd":"fw_status"}]}
```
