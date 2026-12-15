---
name: topic-lookup
description: Look a topic up in the handbook, then in the RAG store
version: 2.10.3
publisher: acme_medical
origin: workflow
inject: never
tier: staged
params:
  topic: { type: string, required: true }
  second: { type: string, required: true }
cost_tokens: 36
---
```json
{"name":"topic-lookup","steps":[{"id":"hb","cmd":"handbook_search ${topic}"},{"id":"rag","cmd":"rag_query ${second}","needs":["hb"]}]}
```
