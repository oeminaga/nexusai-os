---
name: document-figures
description: Tables of one document file with its kind and title
examples:
  - which values are in the tables of the pdf
  - go through the tables of the word file
  - numbers in the tables of the presentation
tags: [document, tables, values]
inject: on-match
tier: advisory
params:
  file: { type: string, required: true }
cost_tokens: 71
---
Copy numbers as printed. Columns marked as a guess may be wrong: say so.
Plan step: skill document-figures file=PATH.

```json
{"name":"document-figures","steps":[{"id":"about","cmd":"doc_info ${file}"},{"id":"tables","cmd":"doc_tables ${file}","needs":["about"]}]}
```
