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
cost_tokens: 100
---
The low heap never returns memory before a reboot, so a low figure there
is expected after model switches; the model heap is the one that matters
for loading. Read-only: this skill never unloads a model.

```json
{"name":"ram-pressure","steps":[{"id":"heaps","cmd":"mem"},{"id":"models","cmd":"llm_model_list"},{"id":"top","cmd":"htop_snapshot","needs":["heaps"]}]}
```
