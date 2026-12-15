---
name: llm-health
description: LLM decode speed, NPU runtime, models, NPU selftest
examples:
  - is the local model healthy
  - the assistant answers slowly, inspect the ai stack
  - verify the npu offload and the loaded model
  - inference health and tokens per second
tags: [llm, npu, model, inference]
inject: on-match
tier: advisory
cost_tokens: 142
---
llm_status carries the decode tok/s figure; the selftest runs last because
it exercises the NPU and is the slowest step. All steps are read-only:
loading, unloading or re-budgeting a model is never part of this check.

```json
{"name":"llm-health","steps":[{"id":"check_llm","cmd":"llm_status"},{"id":"check_npu","cmd":"npu_status"},{"id":"list_models","cmd":"llm_model_list"},{"id":"npu_selftest","cmd":"llm_verify","needs":["check_llm","check_npu","list_models"]}]}
```
