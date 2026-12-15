---
name: logs-review
description: Log review: log workflow and the latest console log lines
examples:
  - what do the recent log lines say
  - console log tail with the log analysis
  - read the latest log output
  - anything odd in the logs
tags: [log, logs, console]
inject: on-match
tier: staged
cost_tokens: 74
---
Logs can carry clinical text typed at the console. Summarise on the
device; never paste log lines into a remote prompt.

```json
{"name":"logs-review","steps":[{"id":"analysis","cmd":"agent_workflow_log"},{"id":"tail","cmd":"console_tail","needs":["analysis"]}]}
```
