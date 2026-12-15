---
name: perf-snapshot
description: Performance snapshot: load, heaps and token rate
examples:
  - the device feels slow
  - performance snapshot
  - what is using the processor
  - load and token rate together
tags: [performance, load, slow]
inject: on-match
tier: advisory
cost_tokens: 82
---
One-shot snapshot, not a trend: run it twice a minute apart before
concluding anything. Decode speed is the tok/s figure in llm_status.

```json
{"name":"perf-snapshot","steps":[{"id":"cpu","cmd":"htop_snapshot"},{"id":"heap","cmd":"mem"},{"id":"decode","cmd":"llm_status","needs":["cpu"]}]}
```
