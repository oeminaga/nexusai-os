---
name: document-to-rag
description: Index one document file, then look up a topic in the index
examples:
  - add the pdf to the knowledge base and look up a topic
  - index the word document then look in it
  - learn this document and look up a topic
tags: [document, index, pdf, docx]
inject: on-match
tier: full
params:
  file: { type: string, required: true }
  topic: { type: string, required: true }
cost_tokens: 83
---
PHI: do not index a document about a patient. The index is kept in memory
until the operator types rag save. Plan step: skill document-to-rag
file=PATH topic=WORDS.

```json
{"name":"document-to-rag","steps":[{"id":"index","cmd":"doc_index ${file}"},{"id":"query","cmd":"rag_query ${topic}","needs":["index"]}]}
```
