# RAG Knowledge Graph — Design Spec

Date: 2026-08-22
Status: approved (switchable-mode design)
Sub-project: 3 of 4 in the graph-engineering program
(1 graph core [72e8ccb] → 2 task DAG runner [6ef7de5] → 3 KG for RAG →
4 compute-graph engine)

## Purpose

An entity layer over the existing RAG chunk store (`kernel::rag`, 128
chunks × 256 bytes): chunks that mention the same medical code or
recurring term become graph-connected, so `rag answer` retrieves
context ACROSS documents instead of only adjacent chunks of one file.
Three operator-selectable capabilities (the A/B/C approaches unified):

- Mode `det` (default): deterministic extraction — vocab-validated
  medical codes + recurring terms. No LLM anywhere.
- Mode `llm`: deterministic entities PLUS LLM-extracted ones, produced
  only by an explicit `rag graph extract` command (never implicitly —
  on-device decode is ~11 tok/s).
- Persistence: `rag graph save/load` for the entity graph, so LLM
  extraction survives reboot without re-running inference.

## Non-goals

- Typed relations beyond mention/co-occurrence (no UMLS hierarchies).
- Automatic/implicit LLM extraction at index time.
- Modifying the chunk store format or `rag-index.bin`.
- Remote-LLM extraction (local engine only; PHI never leaves device).

## Placement

- New file `src/kernel/rag_kg.rs` — PURE core: code scanners, term
  extraction, entity table, expansion graph build (over
  `super::graph`), expansion ranking, and the save/load codec. No
  `STORE` access, no fs, no LLM calls, no statics, no unsafe, no
  recursion, no panics from public API. Host tests `#[path]`-mount it
  next to `graph.rs` (same nested-sibling mount as `taskgraph.rs`).
- Glue in `src/kernel/rag.rs`: owns the singleton KG state alongside
  `STORE`, rebuilds on `build/load/clear`, rewires the inside of
  `query_graph` (public signature unchanged), fs read/write for
  save/load.
- CLI in `src/kernel/cli.rs`: `rag graph
  {status|show <x>|mode [det|llm]|extract|save|load}`.

## Entity model (`rag_kg.rs`)

```rust
pub const MAX_ENTITIES: usize = 256;
pub const ENTITY_LABEL_LEN: usize = 48;
pub const MAX_MENTIONS_PER_CHUNK: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntityKind { Loinc, Icd10, Snomed, RxNorm, Cpt, Term, LlmTerm }

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntitySource { Det, Llm }

pub struct Entity {
    pub label: String,          // normalized (lowercase for terms; code as-written)
    pub kind: EntityKind,
    pub source: EntitySource,   // Det for code/Term, Llm for LlmTerm
    pub concept_id: i64,        // OMOP concept id, 0 if none
    pub mention_chunks: Vec<u16>, // chunk indices, deduped, sorted
}

pub struct KnowledgeGraph {
    pub entities: Vec<Entity>,
    // Expansion CSR built lazily per active mode; see below.
}
```

## Extraction

Deterministic (`extract_det(chunks: &[&str]) -> Vec<Entity>`):

- Code scanners over each chunk's text, validated against the bundled
  omop subsets so only KNOWN codes become entities (the pure core takes
  the validators as function references — `super::omop::*_to_concept_id`
  passed in by the glue; host tests pass fixture validators):
  - LOINC: `\d{1,5}-\d` shape → `omop::loinc_to_concept_id`.
  - ICD-10-CM: letter + 2 digits + optional `.` subcode →
    `omop::icd10cm_to_concept_id`.
  - SNOMED / RxNorm / CPT: numeric tokens (6..=9 / 1..=7 digits / 5
    digits) → respective `*_to_concept_id`; a numeric token becomes at
    most ONE entity, first validator that resolves wins in the order
    SNOMED, RxNorm, CPT.
- Term entities: ASCII-alphabetic words, lowercased, length 4..=24,
  appearing in ≥2 DISTINCT chunks; stop-list of ~40 common English
  words (the, this, with, from, …). Cap: after codes, remaining entity
  slots fill by descending distinct-chunk count then first-seen order.

LLM (`parse_llm_entities(reply: &str, chunk: u16) -> Vec<Entity>` pure;
the inference call lives in the CLI layer):

- Prompt per chunk (built by glue): fixed instruction asking for one
  clinical entity per line, ≤5 lines. The PURE parser accepts the
  reply: split lines, trim, lowercase, keep 4..=48-char
  ASCII-printable lines, drop lines that duplicate an existing entity
  label; tag `LlmTerm`/`Llm`.
- `rag graph extract` iterates chunks 0..count with the usual infer
  timeout/cancel machinery; merge into the entity table (dedupe by
  label; append mention chunk).

## Expansion graph + ranking

`build_expansion(kg, chunk_count, mode) -> graph::Csr`

- Nodes: `chunk_count` chunks then entities (only those admitted by
  `mode`: Det always; Llm-sourced only in mode `llm`).
- Edges both directions: chunk↔entity weight = mention count (≥1);
  entity↔entity co-occurrence (same chunk) weight = co-occurring chunk
  count. Freeze limits: `max_nodes: 512, max_edges: 8192`.
- Edge budget: mention edges are added first (bounded: ≤128 chunks ×
  16 mentions × 2 directions = 4096). Distinct co-occurrence pairs can
  exceed the remaining budget (up to C(256,2)); they are added in
  descending weight order (ties: lower entity-index pair first) until
  the arc budget is reached, rest dropped. Deterministic, and the
  weakest links are the ones sacrificed.

`expand_seeds(csr, chunk_count, seeds, limit) -> Vec<u16>` (pure):

- For each seed chunk, walk chunk→entity→chunk (one entity hop);
  candidate chunks scored by sum of min(edge weights) over connecting
  entities; dedupe seeds; return top candidates by score then chunk
  index. The rag glue then appends the EXISTING same-document
  neighbors to fill remaining `MAX_TOP_K` slots (current behavior
  preserved as the fallback tier).

`query_graph` keeps its exact public signature and its behavior when
the KG is empty (falls back to same-doc expansion only).

## Persistence (`rag graph save/load`)

- Path `/etc/agentic/rag-kg.bin`, magic `RAGK`, version 1.
- Header: magic(4) version(1) mode(1) entity_count(2) chunk_count(2)
  store_hash(4) — store_hash = FNV-1a over every chunk's (path_len,
  path, text_len, text) in index order, computed by the glue. mode is
  the active KgMode at save time (0=det, 1=llm), restored on load.
- Per entity: kind(1) source(1) concept_id(8 LE) label_len(1)
  label(≤48) mention_count(1) mentions(2×count LE).
- Pure codec: `encode_kg(&KnowledgeGraph, chunk_count, store_hash) ->
  Vec<u8>` / `decode_kg(&[u8]) -> Result<(KnowledgeGraph, u16 /*chunk_count*/, u32 /*store_hash*/), KgError>`.
  Decode is cap-checked and panic-free on arbitrary bytes.
- Load refuses (with a distinct message) when chunk_count or
  store_hash mismatch the live store — a stale KG never silently
  attaches.

```rust
pub enum KgError { Corrupt(&'static str), TooLarge, StoreMismatch }
```

## Mode handling

- `rag graph mode` prints current; `rag graph mode det|llm` switches
  and rebuilds the expansion CSR (instant — filter + rebuild, no
  re-extraction). The mode persists as a byte in the rag-kg.bin header
  (see Persistence) — saved/restored with the graph; volatile
  otherwise, defaulting to det. No new config file.
- Entities are never deleted on mode switch; `rag clear` wipes both
  store and KG.

## CLI surface (all Advisory tier except `extract` = Staged)

- `rag graph status` — mode, entity counts by kind, edge count, top 5
  entities by mention count.
- `rag graph show <code-or-term>` — kind, source, concept id, linked
  chunk indices + path labels.
- `rag graph mode [det|llm]`
- `rag graph extract` — LLM extraction pass (Staged; prints progress
  per chunk; Ctrl-C cancellable like other infer paths).
- `rag graph save` / `rag graph load`.

## Security / compliance

- Chunk text and entity labels may be PHI-adjacent: they go in the KG
  file on the encrypted FS, but NEVER into `note_agent_action`
  journal entries (counts only, matching dag/llm precedent).
- LLM extraction uses the LOCAL engine only — never the remote path
  (`rag graph extract` calls the local-only infer entry).

## Testing (host, real source `#[path]`-mounted)

- Code scanners: fixtures per vocab (valid → entity with concept id;
  unknown code → no entity; boundary shapes).
- Term extraction: ≥2-chunk threshold, stop-list, caps, ordering.
- LLM reply parser: well-formed, garbage, over-long, duplicate lines.
- Expansion: hand-built corpus where cross-document entity hop beats
  same-doc adjacency; empty-KG fallback; mode filter excludes LlmTerm
  in det mode.
- Codec: round-trip; truncated/corrupt/oversize inputs error, never
  panic; store-hash mismatch → StoreMismatch.
- No-panic sweep over decode + extraction on adversarial bytes.

Kernel gate `cargo check --target aarch64-unknown-none` clean; full
host suite green.

## Build sequence (plan input)

1. Entity model + deterministic extraction (scanners + terms), tests.
2. Expansion graph build + seed expansion ranking, tests.
3. Codec (encode/decode + store-hash contract), tests.
4. LLM reply parser + glue in rag.rs (query_graph rewire, singleton KG,
   rebuild triggers), host tests for the pure parts.
5. CLI wiring (`rag graph …`), extract loop over local infer, config
   mode persistence; kernel gate; board smoke deferred as usual.
