---
name: agent-activity
description: Agent activity: journal and jobs
examples:
  - what has the agent been doing
  - pending and finished agent jobs with the journal
  - recent autonomous actions
  - agent activity review
tags: [agent, activity, journal, jobs]
inject: on-match
tier: advisory
cost_tokens: 69
---
Routine ticks are collapsed in the journal; a long quiet stretch is
normal. Anything the agent changed has its own audit row.

```json
{"name":"agent-activity","steps":[{"id":"journal","cmd":"agent_journal"},{"id":"jobs","cmd":"agent_jobs"}]}
```
