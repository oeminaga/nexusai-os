---
name: daily-check
description: Routine self-check: OS, storage, network, fw, LLM
examples:
  - run the daily self check
  - morning health round for the device
  - routine checkup of everything
  - all-systems check before clinic hours
tags: [daily, routine, health, checkup]
inject: on-match
tier: advisory
cost_tokens: 179
---
The broadest read-only sweep; prefer a narrower skill when the request
names one area. Every step is advisory, so it suits unattended runs.

```json
{"name":"daily-check","steps":[{"id":"os_status","cmd":"status"},{"id":"check_storage","cmd":"storage_status","needs":["os_status"]},{"id":"check_network","cmd":"net_status","needs":["os_status"]},{"id":"check_firewall","cmd":"fw_status","needs":["os_status"]},{"id":"check_llm","cmd":"llm_status","needs":["os_status"]},{"id":"journal_findings","cmd":"agent_journal","needs":["check_storage","check_network","check_firewall","check_llm"]}]}
```
