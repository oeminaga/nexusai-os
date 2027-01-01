---
name: ram-reclaim
description: Free memory: unload the planner model, show before and after
examples:
  - free up memory
  - reclaim ram
  - the heap is tight, give memory back
  - manage memory
tags: [ram, heap, memory, reclaim, free]
inject: on-match
tier: staged
cost_tokens: 125
---
Changes engine state, so it needs staged autonomy. Gives back the planner
model and its NPU buffers; plans are then written by the primary model
until `llm planner open`. Run it only when `mem advise` says the heap or
the model heap is tight. The primary model stays loaded.

```json
{"name":"ram-reclaim","steps":[{"id":"before","cmd":"mem_advise"},{"id":"planner","cmd":"llm_planner_unload","needs":["before"]},{"id":"after","cmd":"mem","needs":["planner"]}]}
```
