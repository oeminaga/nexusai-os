---
name: network-triage
description: Connectivity triage: Wi-Fi, IP, fw, server diagnose
examples:
  - the device is offline, troubleshoot it
  - i cannot connect to the device remotely
  - why did the network drop
  - debug lost connectivity end to end
tags: [network, connectivity, troubleshoot, offline]
inject: on-match
tier: full
cost_tokens: 149
---
Walks from the local link outward: Wi-Fi and IP state, the firewall
policy, then the per-protocol server diagnostic with next steps. Use
net-check for a quick link check; this one is for cannot-connect reports.

```json
{"name":"network-triage","steps":[{"id":"check_wifi","cmd":"wifi_status"},{"id":"check_link","cmd":"net_status"},{"id":"check_firewall","cmd":"fw_status","needs":["check_wifi","check_link"]},{"id":"diagnose_servers","cmd":"servers_diagnose","needs":["check_firewall"]}]}
```
