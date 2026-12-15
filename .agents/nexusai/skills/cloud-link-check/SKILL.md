---
name: cloud-link-check
description: Cloud link: cloud client, network and zero-trust session
examples:
  - is the cloud connection healthy
  - cloud sync and uplink state
  - can the device talk to its cloud backend
  - cloud link and trust session
tags: [cloud, uplink, sync]
inject: on-match
tier: full
cost_tokens: 90
---
Status only: nothing is uploaded and no session is opened. A device that
runs offline by design reports the cloud client as disabled.

```json
{"name":"cloud-link-check","steps":[{"id":"network","cmd":"net_status"},{"id":"cloud","cmd":"cloud_status","needs":["network"]},{"id":"trust","cmd":"zt_status","needs":["network"]}]}
```
