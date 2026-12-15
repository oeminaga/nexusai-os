---
name: plan-run-review
description: Plan run review: agent jobs and the journal of the last run
examples:
  - is a plan still executing
  - progress of the current plan
  - last plan run result
  - which plan steps failed
tags: [plan, dag, run, progress]
inject: on-match
tier: advisory
cost_tokens: 59
---
Reports the last or current plan; it never starts or cancels one.

```json
{"name":"plan-run-review","steps":[{"id":"jobs","cmd":"agent_jobs"},{"id":"journal","cmd":"agent_journal","needs":["jobs"]}]}
```
