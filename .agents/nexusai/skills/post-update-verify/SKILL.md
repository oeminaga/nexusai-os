---
name: post-update-verify
description: Post-update verification: build, OS, model self test, firewall, network
examples:
  - verify the device after an update
  - post upgrade smoke test
  - did the new firmware come up clean
  - after flashing confirm everything works
tags: [update, upgrade, firmware, verify, smoke]
inject: on-match
tier: advisory
cost_tokens: 112
---
Run once after a new image boots. The build line must match the image
that was meant to be installed; a mismatch means the old slot booted.

```json
{"name":"post-update-verify","steps":[{"id":"build","cmd":"uname"},{"id":"os","cmd":"status","needs":["build"]},{"id":"firewall","cmd":"fw_status","needs":["os"]},{"id":"network","cmd":"net_status","needs":["os"]},{"id":"model","cmd":"llm_verify","needs":["os"]}]}
```
