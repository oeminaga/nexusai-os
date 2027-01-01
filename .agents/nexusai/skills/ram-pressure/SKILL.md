---
name: ram-pressure
description: RAM pressure: heaps and resident models
examples:
  - are we running out of ram
  - heap pressure before loading a model
  - ram headroom and resident models
  - why did an allocation fail
tags: [ram, heap, pressure]
inject: on-match
tier: advisory
cost_tokens: 125
---
Three pools that cannot lend to each other: the heap (below 4 GiB, also
holds the NPU weights), the page pool and the model heap. `mem advise`
names what is tight and the command that helps. Read-only: this skill
never unloads a model; `ram-reclaim` and `ram-repack` do.

```json
{"name":"ram-pressure","steps":[{"id":"heaps","cmd":"mem"},{"id":"advise","cmd":"mem_advise","needs":["heaps"]},{"id":"models","cmd":"llm_model_list"},{"id":"top","cmd":"htop_snapshot","needs":["heaps"]}]}
```
