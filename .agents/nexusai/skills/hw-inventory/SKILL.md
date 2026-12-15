---
name: hw-inventory
description: Hardware inventory: camera, input, display, modem
examples:
  - list attached hardware
  - what peripherals are connected
  - hardware inventory
  - which devices does the board detect
tags: [hardware, inventory, peripherals]
inject: on-match
tier: advisory
cost_tokens: 87
---
Detection only; nothing is enabled or probed beyond what boot found.
A missing device is reported as absent, not as a fault.

```json
{"name":"hw-inventory","steps":[{"id":"camera","cmd":"camera_status"},{"id":"input","cmd":"input_status"},{"id":"display","cmd":"vga_status"},{"id":"modem","cmd":"modem_status"}]}
```
