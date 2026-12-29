---
name: document-answer
description: Answer a question from one document file by finding its words
examples:
  - what does the pdf say about the warranty
  - answer a question from the document report.docx
  - according to the presentation how long is the training
  - look up a term in the word file
tags: [document, question, pdf, docx, pptx, html]
inject: on-match
tier: advisory
params:
  file: { type: string, required: true }
  words: { type: string, required: true }
cost_tokens: 82
---
Answer only from the lines found; when none is found, say that the
document does not say it. words = the two to five words that matter, not
the whole question. Plan step: skill document-answer file=PATH words=WORDS.

```json
{"name":"document-answer","steps":[{"id":"find","cmd":"doc_find ${file} ${words}"}]}
```
