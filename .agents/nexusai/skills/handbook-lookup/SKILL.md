---
name: handbook-lookup
description: Look up a topic in the operator handbook
examples:
  - how do i do something according to the handbook
  - operator manual entry for a topic
  - handbook instructions on a topic
  - look in the manual
tags: [handbook, manual, howto, docs]
inject: on-match
tier: advisory
params:
  topic: { type: string, required: true }
cost_tokens: 67
---
The handbook is the operator documentation shipped in the image; it
holds no patient data. Plan step: skill handbook-lookup topic=WORDS.

```json
{"name":"handbook-lookup","steps":[{"id":"search","cmd":"handbook_search ${topic}"}]}
```
