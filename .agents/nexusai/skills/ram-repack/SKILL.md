---
name: ram-repack
description: Relocate memory: unload all models, load again in one piece
examples:
  - relocate memory
  - defragment the heap
  - the heap is in pieces
  - repack memory
tags: [ram, heap, memory, relocate, defragment, repack]
inject: on-match
tier: staged
cost_tokens: 150
---
Changes engine state, so it needs staged autonomy. No live buffer can be
moved; this releases every model and NPU buffer and loads the selected
model again, so its buffers lie side by side. No local answers for the
seconds the load takes. The planner and coder models stay unloaded
afterwards. Run it only when `mem advise` says the heap is in pieces.

```json
{"name":"ram-repack","steps":[{"id":"before","cmd":"mem_advise"},{"id":"unload","cmd":"llm_unload_all","needs":["before"]},{"id":"load","cmd":"llm_open","needs":["unload"]},{"id":"after","cmd":"mem","needs":["load"]}]}
```
