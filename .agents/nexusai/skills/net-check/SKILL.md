---
name: net-check
description: Check Wi-Fi then wired network status and report connectivity
examples:
  - check connectivity
  - is the network up
tags: [network, wifi]
inject: on-match
tier: advisory
cost_tokens: 80
---
Run both checks; report link state before routes.

```json
{"name":"net-check","steps":[{"id":"wifi","cmd":"wifi_status"},{"id":"net","cmd":"net_status","needs":["wifi"]}]}
```
