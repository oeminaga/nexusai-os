---
name: system-health
description: Aggregate OS status then LLM engine status in one pass
examples:
  - check overall system health
  - show system and llm status together
tags: [status, llm, system]
inject: on-match
tier: advisory
cost_tokens: 80
---
Pull the aggregate status first; the LLM status step then adds engine
detail the aggregate summary omits.

```json
{"name":"system-health","steps":[{"id":"status","cmd":"status"},{"id":"llm","cmd":"llm_status","needs":["status"]}]}
```
