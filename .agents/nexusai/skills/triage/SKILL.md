---
name: triage
description: Run the error triage workflow then show agent status
examples:
  - run the error triage workflow and summarize
  - triage errors and show agent status
tags: [agent, triage]
inject: on-match
tier: staged
cost_tokens: 80
---
Run the triage workflow first; the agent status step then reflects any
queue change it made.

```json
{"name":"triage","steps":[{"id":"triage","cmd":"agent_workflow_triage"},{"id":"status","cmd":"agent_status","needs":["triage"]}]}
```
