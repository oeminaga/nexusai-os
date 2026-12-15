---
name: fw-traffic
description: Firewall traffic: packet counters, per-rule hits, rule list
examples:
  - blocked traffic statistics against the rule list
  - which rule is dropping traffic
  - firewall traffic review
  - who is knocking on closed ports
tags: [firewall, traffic, packets, dropped]
inject: on-match
tier: advisory
cost_tokens: 88
---
Counters since boot. Read drops against the rule list: drops on the
default rule are background noise, drops on a named rule are someone
trying that service.

```json
{"name":"fw-traffic","steps":[{"id":"state","cmd":"fw_status"},{"id":"counters","cmd":"fw_stats"},{"id":"rules","cmd":"fw_list","needs":["counters"]}]}
```
