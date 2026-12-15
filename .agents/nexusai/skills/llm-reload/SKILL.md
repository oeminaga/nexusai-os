---
name: llm-reload
description: Reload the selected language model: unload, load, status
examples:
  - reload the language model
  - restart the llm engine
  - unload and load the model again
  - the model is stuck, reload it
tags: [llm, reload, restart, model]
inject: on-match
tier: staged
cost_tokens: 102
---
Changes engine state, so it needs staged autonomy. Unload ALWAYS comes
first: opening a model while another is staged can wedge the board.
Inference is unavailable for the seconds the load takes.

```json
{"name":"llm-reload","steps":[{"id":"unload","cmd":"llm_unload"},{"id":"load","cmd":"llm_open","needs":["unload"]},{"id":"status","cmd":"llm_status","needs":["load"]}]}
```
