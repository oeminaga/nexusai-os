---
name: planner-health
description: Planner health: planner slot and agent status
examples:
  - why is planning slow
  - plan author readiness
  - planner slot together with the agent state
  - is the plan author ready to write plans
tags: [planner, plan, prefix]
inject: on-match
tier: advisory
cost_tokens: 85
---
Plans are written by the planner model when it is loaded, otherwise by
the primary. Read-only: loading or unloading the planner is an operator
verb (llm planner open, llm planner unload).

```json
{"name":"planner-health","steps":[{"id":"slot","cmd":"planner_status"},{"id":"agent","cmd":"agent_status"}]}
```
