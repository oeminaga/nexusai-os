---
name: uplink-compare
description: Uplink comparison: Wi-Fi, cellular and wired link side by side
examples:
  - which uplink is active
  - wifi versus cellular versus ethernet
  - active internet path
  - failover link state
tags: [uplink, ethernet, failover, link]
inject: on-match
tier: advisory
cost_tokens: 68
---
Reports each link; it does not switch the default route.

```json
{"name":"uplink-compare","steps":[{"id":"wifi","cmd":"wifi_status"},{"id":"cellular","cmd":"modem_status"},{"id":"wired","cmd":"net_status","needs":["wifi","cellular"]}]}
```
