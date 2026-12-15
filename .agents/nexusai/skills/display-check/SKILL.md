---
name: display-check
description: Display check: video output mode and input devices
examples:
  - is the screen working
  - display mode and touch input
  - monitor resolution and keyboard mouse
  - hdmi output and input devices
tags: [display, screen, hdmi, input, touch]
inject: on-match
tier: advisory
cost_tokens: 63
---
Reports the current mode and the input devices found; it does not
switch modes or take over the screen.

```json
{"name":"display-check","steps":[{"id":"video","cmd":"vga_status"},{"id":"input","cmd":"input_status"}]}
```
