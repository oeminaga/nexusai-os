---
name: agent-overview
description: Agent overview: status, configuration, jobs
examples:
  - overview of the agent control plane
  - what is the agent allowed to do
  - agent mode workflows and jobs together
  - full picture of the agent setup
tags: [agent, autonomy, config, overview]
inject: on-match
tier: advisory
cost_tokens: 90
---
The autonomy mode decides which steps run without the operator:
advisory reads only, staged changes engine state, full everything.
Changing the mode is the operator's call.

```json
{"name":"agent-overview","steps":[{"id":"status","cmd":"agent_status"},{"id":"config","cmd":"agent_config"},{"id":"jobs","cmd":"agent_jobs"}]}
```
