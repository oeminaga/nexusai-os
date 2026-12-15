---
name: model-inventory
description: Model inventory: registered packs, planner slot, engine status
examples:
  - which models are installed
  - model slots and the selected one
  - list language models on the card
  - what model is active and what else is available
tags: [model, models, inventory, slots]
inject: on-match
tier: advisory
cost_tokens: 82
---
Lists and reports only. Selecting another slot is an operator verb
(llm model select) because it changes what every later request uses.

```json
{"name":"model-inventory","steps":[{"id":"packs","cmd":"llm_model_list"},{"id":"planner","cmd":"planner_status"},{"id":"engine","cmd":"llm_status"}]}
```
