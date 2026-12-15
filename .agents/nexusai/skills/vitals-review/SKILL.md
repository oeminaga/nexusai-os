---
name: vitals-review
description: Vitals review: current values with units and alarm limits
examples:
  - current vitals and alarm limits
  - review patient values against the limits
  - vital signs with their units
  - alarm thresholds next to the readings
tags: [vitals, alarm, limits, units]
inject: on-match
tier: advisory
cost_tokens: 81
---
Read-only and for a secondary display. Say whether the source is the
simulator. An agent never changes a limit or a unit: ask the operator
to use medical config.

```json
{"name":"vitals-review","steps":[{"id":"values","cmd":"vitals_status"},{"id":"settings","cmd":"medical_config_show"}]}
```
