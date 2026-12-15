---
name: build-info
description: Build information: build line, OS state and date
examples:
  - which build and version is running
  - build commit and os state
  - firmware version with the os state
  - full build information
tags: [build, version, firmware]
inject: on-match
tier: advisory
cost_tokens: 73
---
Read-only. uname carries the build and commit; whoami the console role.
Quote the build line unchanged when it goes into a ticket.

```json
{"name":"build-info","steps":[{"id":"build","cmd":"uname"},{"id":"os","cmd":"status"},{"id":"clock","cmd":"date"}]}
```
