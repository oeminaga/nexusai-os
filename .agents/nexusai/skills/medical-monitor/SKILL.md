---
name: medical-monitor
description: Patient monitoring screens, simulated vitals and case records
examples:
  - open the anesthesia monitor with cvp
  - show vitals and start the simulator
  - export the case record
  - which monitoring screens can i open
tags: [medical, monitor, vitals, gui]
inject: on-match
tier: staged
cost_tokens: 170
---
Medical screens are a secondary display (never for primary monitoring) and
the data is simulated unless a real source is connected. Open a screen with
monitor_open (name from monitor_list, optional changes such as "add cvp"),
read values with vitals_status or vitals_show, start the simulator with
vitals_sim, export with vitals_export (the case name must never identify the
patient). Settings (units, alarm limits) are shown with medical_config_show
and are never changed by an agent: ask the operator to use medical config.

```json
{"name":"medical-monitor","steps":[{"id":"list","cmd":"monitor_list"},{"id":"vitals","cmd":"vitals_status","needs":["list"]}]}
```
