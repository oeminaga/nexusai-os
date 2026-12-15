---
name: rag-lookup
description: Search the RAG doc index for a topic, then its related graph terms
examples:
  - look up the clinical guideline on a topic
  - what does the knowledge base say about a condition
  - documents and related terms for a topic
  - look up a topic in the docs and show its related terms
tags: [rag, knowledge, clinical]
inject: on-match
tier: full
params:
  topic: { type: string, required: true }
cost_tokens: 117
---
PHI: the index may hold clinical text, so results stay on the device and
the topic must never be a patient identifier. Plan step: skill rag-lookup
topic=WORDS (multi-word is fine); console: agent skill run rag-lookup
topic=WORD.

```json
{"name":"rag-lookup","steps":[{"id":"query_docs","cmd":"rag_query ${topic}"},{"id":"related_terms","cmd":"rag_graph_show ${topic}","needs":["query_docs"]}]}
```
