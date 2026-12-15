---
name: kg-explore
description: Knowledge-graph counts, then the entities and edges around a term
examples:
  - explore the knowledge graph around a term
  - which concepts link to this term
  - how big is the knowledge graph and what connects to a term
  - entities and edges related to a concept in the graph
tags: [graph, knowledge, entities]
inject: on-match
tier: advisory
params:
  term: { type: string, required: true }
cost_tokens: 119
---
PHI: graph entities come from indexed clinical documents; output stays on
the device and the term must never be a patient identifier. Plan step:
skill kg-explore term=WORDS; console: agent skill run kg-explore term=WORD.

```json
{"name":"kg-explore","steps":[{"id":"graph_counts","cmd":"rag_graph_status"},{"id":"term_neighbors","cmd":"rag_graph_show ${term}","needs":["graph_counts"]}]}
```
