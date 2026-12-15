---
name: clock-check
description: Clock check: date, time source and network state
examples:
  - is the clock correct
  - verify system time and date
  - time sync state
  - the timestamps look wrong
tags: [time, clock, date, ntp]
inject: on-match
tier: advisory
cost_tokens: 76
---
Audit rows and TLS both depend on a sane clock. Without a network the
time source is the RTC or the build time; say which one is in use.

```json
{"name":"clock-check","steps":[{"id":"date","cmd":"date"},{"id":"source","cmd":"time"},{"id":"network","cmd":"net_status"}]}
```
