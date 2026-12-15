---
name: reach-test
description: Reachability test: link state, then an outbound probe to a host
examples:
  - can the device reach a server
  - test outbound access to a host
  - probe a host and port from the device
  - is a remote endpoint reachable from here
tags: [reachability, probe, outbound, host]
inject: on-match
tier: full
params:
  host: { type: string, required: true }
cost_tokens: 82
---
The probe opens one outbound connection, so it needs full autonomy and
is subject to the egress policy. Plan step: skill reach-test host=NAME
(host or host:port).

```json
{"name":"reach-test","steps":[{"id":"link","cmd":"net_status"},{"id":"probe","cmd":"net_reach ${host}","needs":["link"]}]}
```
