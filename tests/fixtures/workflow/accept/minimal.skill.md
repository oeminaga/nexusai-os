---
name: os-look
description: Show the OS status
version: 0.1.0
publisher: acme-medical
origin: workflow
inject: on-match
tier: staged
cost_tokens: 17
---
```json
{"name":"os-look","steps":[{"id":"os","cmd":"status"}]}
```
