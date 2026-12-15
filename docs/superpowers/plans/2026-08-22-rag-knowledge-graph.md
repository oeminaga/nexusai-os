# RAG Knowledge Graph Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `src/kernel/rag_kg.rs` — pure entity extraction (det + LLM-reply parsing), expansion graph over `kernel::graph`, save/load codec — wired into `rag.rs`/`cli.rs` as `rag graph {status|show|mode|extract|save|load}` with cross-document expansion inside the existing `query_graph`.

**Architecture:** All logic that can be pure IS pure and lives in `rag_kg.rs` (host-tested via the nested-sibling `#[path]` mount next to `graph.rs`). `rag.rs` owns the singleton KG state and rebuild triggers; `cli.rs` owns the commands and the LLM extract loop (local engine only).

**Tech Stack:** Rust no_std + alloc; `kernel::graph` CSR; omop vocab validators passed in as fn pointers; existing rag STORE and fs helpers.

**Spec:** `docs/superpowers/specs/2026-08-22-rag-knowledge-graph-design.md`

## Global Constraints

- `rag_kg.rs` imports only `alloc::*`, `core::*`, `super::graph`. No statics, no unsafe, no recursion, no panics on any public-API input (including `decode_kg` on arbitrary bytes).
- Exact caps: `MAX_ENTITIES = 256`, `ENTITY_LABEL_LEN = 48`, `MAX_MENTIONS_PER_CHUNK = 16`; expansion freeze `GraphLimits { max_nodes: 512, max_edges: 8192 }`; mention arcs added before co-occurrence arcs; co-occurrence pairs admitted in descending weight (ties: lower `(i,j)` pair first) until the arc budget is exhausted.
- Term entities: ASCII-alphabetic, lowercased, length 4..=24, in ≥2 distinct chunks, minus the stop-list; code entities validated through the passed-in validators only — an unvalidated code never becomes an entity.
- Wire format exactly per spec: magic `RAGK`, version 1, mode(1), entity_count(2 LE), chunk_count(2 LE), store_hash(4 LE); per entity kind(1) source(1) concept_id(8 LE) label_len(1) label mention_count(1) mentions(2 LE each). Decode rejects: bad magic/version, entity_count > 256, label_len 0 or > 48, mention_count > 128, mention index ≥ chunk_count, trailing bytes.
- Journaling: counts only — entity labels/chunk text never in `note_agent_action`.
- LLM extraction: local engine only (`kernel::llm_engine::infer*` directly — never the console remote routing).
- Host tests: filter `cargo test-host --quiet kg_`. Kernel gate `cargo check --target aarch64-unknown-none` clean after every task. Full suite green before merge.
- Commits end with `Co-Authored-By: Claude Fable 5 <noreply@anthropic.com>`.

---

### Task 1: Entity model + deterministic extraction

**Files:**
- Create: `src/kernel/rag_kg.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod rag_kg;` alphabetically after `pub mod rag;`)
- Test: `tests/kernel_unit_tests.rs` (append nested mount + `mod kg_tests`)

**Interfaces:**
- Produces: `EntityKind{Loinc,Icd10,Snomed,RxNorm,Cpt,Term,LlmTerm}`, `EntitySource{Det,Llm}`, `KgMode{Det,Llm}` (all Copy+PartialEq+Eq+Debug), `Entity{label:String,kind:EntityKind,source:EntitySource,concept_id:i64,mention_chunks:Vec<u16>}` (Clone), `CodeValidators{loinc,icd10,snomed,rxnorm,cpt: fn(&str)->Option<i64>}`, `pub fn extract_det(chunks:&[&str], v:&CodeValidators)->Vec<Entity>`, consts `MAX_ENTITIES`, `ENTITY_LABEL_LEN`, `MAX_MENTIONS_PER_CHUNK`.

- [ ] **Step 1: Write the failing tests** — append at the END of `tests/kernel_unit_tests.rs`:

```rust
// ── kernel::rag_kg host tests (real source; graph mounted as sibling so
//    rag_kg's `use super::graph` resolves exactly as in the kernel) ─────────
#[allow(dead_code)]
#[path = "."]
mod kernel_kg_host {
    #[path = "../src/kernel/graph.rs"]
    pub mod graph;
    #[path = "../src/kernel/rag_kg.rs"]
    pub mod rag_kg;
}

mod kg_tests {
    use super::kernel_kg_host::rag_kg::*;

    fn fixture_validators() -> CodeValidators {
        // Host stand-ins for the omop tables: exactly one known code per vocab.
        fn loinc(c: &str) -> Option<i64> { (c == "2160-0").then_some(3016723) }
        fn icd10(c: &str) -> Option<i64> { (c == "C61").then_some(4163261) }
        fn snomed(c: &str) -> Option<i64> { (c == "399068003").then_some(4163262) }
        fn rxnorm(c: &str) -> Option<i64> { (c == "197696").then_some(19019073) }
        fn cpt(c: &str) -> Option<i64> { (c == "55700").then_some(2211359) }
        CodeValidators { loinc, icd10, snomed, rxnorm, cpt }
    }

    #[test]
    fn kg_codes_extract_only_when_validated() {
        let chunks = [
            "psa level loinc 2160-0 confirms diagnosis C61 today",
            "biopsy cpt 55700 for prostate cancer C61 and snomed 399068003",
            "bogus codes 9999-9 Z99 123456789 55701 stay out",
        ];
        let v = fixture_validators();
        let ents = extract_det(&chunks, &v);
        let find = |label: &str| ents.iter().find(|e| e.label == label);
        let loinc = find("2160-0").expect("loinc entity");
        assert_eq!(loinc.kind, EntityKind::Loinc);
        assert_eq!(loinc.concept_id, 3016723);
        assert_eq!(loinc.mention_chunks, &[0]);
        let icd = find("C61").expect("icd entity");
        assert_eq!(icd.kind, EntityKind::Icd10);
        assert_eq!(icd.mention_chunks, &[0, 1]);
        let sno = find("399068003").expect("snomed entity");
        assert_eq!(sno.kind, EntityKind::Snomed);
        let cpt = find("55700").expect("cpt entity");
        assert_eq!(cpt.kind, EntityKind::Cpt);
        // Unvalidated shapes never become entities.
        assert!(find("9999-9").is_none());
        assert!(find("Z99").is_none());
        assert!(find("123456789").is_none());
        assert!(find("55701").is_none());
        // All code entities are Det-sourced.
        assert!(ents.iter().all(|e| e.source == EntitySource::Det));
    }

    #[test]
    fn kg_terms_need_two_distinct_chunks_and_skip_stopwords() {
        let chunks = [
            "the prostate gland shows lesion patterns",
            "prostate imaging shows the lesion clearly",
            "unrelated cardiology text here",
        ];
        let v = fixture_validators();
        let ents = extract_det(&chunks, &v);
        let find = |label: &str| ents.iter().find(|e| e.label == label);
        let prostate = find("prostate").expect("term in 2 chunks");
        assert_eq!(prostate.kind, EntityKind::Term);
        assert_eq!(prostate.mention_chunks, &[0, 1]);
        assert!(find("lesion").is_some());
        assert!(find("shows").is_some()); // 2 chunks, not a stop word
        // Stop-list and single-chunk words excluded.
        assert!(find("the").is_none());
        assert!(find("cardiology").is_none());
        // Single-chunk words excluded ("gland" appears once).
        assert!(find("gland").is_none());
    }

    #[test]
    fn kg_entity_cap_and_label_bounds() {
        // 300 candidate terms across 2 chunks each — cap at MAX_ENTITIES.
        let mut a = alloc::string::String::new();
        let mut b = alloc::string::String::new();
        for i in 0..300usize {
            // Alphabetic-only labels (digits are rejected by the term rule):
            // termaa, termab, ... termln.
            let w = alloc::format!(
                "term{}{} ",
                (b'a' + (i / 26) as u8) as char,
                (b'a' + (i % 26) as u8) as char
            );
            a.push_str(&w);
            b.push_str(&w);
        }
        let chunks = [a.as_str(), b.as_str()];
        let v = fixture_validators();
        let ents = extract_det(&chunks, &v);
        assert_eq!(ents.len(), MAX_ENTITIES, "cap reached exactly");
        assert!(ents.iter().all(|e| !e.label.is_empty() && e.label.len() <= ENTITY_LABEL_LEN));
    }

    #[test]
    fn kg_extract_no_panic_sweep() {
        let v = fixture_validators();
        let cases: [&[&str]; 4] = [
            &[],
            &[""],
            &["-- . -- 12-", "...."],
            &["a b c d e f", "\u{7f}\u{1}"],
        ];
        for c in &cases {
            let _ = extract_det(c, &v);
        }
    }
}
```

- [ ] **Step 2: Run to verify failure** — `cargo test-host --quiet kg_` → compile FAIL.

- [ ] **Step 3: Implement** — create `src/kernel/rag_kg.rs`:

```rust
//! RAG knowledge-graph core: entity extraction, expansion graph, codec.
//!
//! PURE module — only `alloc`/`core` + the sibling `graph` module.  No
//! rag STORE access, no fs, no LLM calls, no statics, no unsafe, no
//! recursion, no panics from public API.  The glue in `rag.rs` owns the
//! singleton state; `cli.rs` owns commands and the LLM extract loop.
//! Spec: docs/superpowers/specs/2026-08-22-rag-knowledge-graph-design.md

use alloc::string::String;
use alloc::vec::Vec;

pub const MAX_ENTITIES: usize = 256;
pub const ENTITY_LABEL_LEN: usize = 48;
pub const MAX_MENTIONS_PER_CHUNK: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntityKind {
    Loinc,
    Icd10,
    Snomed,
    RxNorm,
    Cpt,
    Term,
    LlmTerm,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EntitySource {
    Det,
    Llm,
}

/// Active expansion filter: `Det` admits only deterministic entities;
/// `Llm` admits everything.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KgMode {
    Det,
    Llm,
}

#[derive(Clone, Debug)]
pub struct Entity {
    pub label: String,
    pub kind: EntityKind,
    pub source: EntitySource,
    /// OMOP concept id; 0 when none (terms).
    pub concept_id: i64,
    /// Chunk indices mentioning this entity — deduped, ascending.
    pub mention_chunks: Vec<u16>,
}

/// Vocabulary validators, injected so the core stays pure (the glue
/// passes `omop::*_to_concept_id`; host tests pass fixtures).
pub struct CodeValidators {
    pub loinc: fn(&str) -> Option<i64>,
    pub icd10: fn(&str) -> Option<i64>,
    pub snomed: fn(&str) -> Option<i64>,
    pub rxnorm: fn(&str) -> Option<i64>,
    pub cpt: fn(&str) -> Option<i64>,
}

/// ~40 common English words that never become term entities.
const STOP_WORDS: &[&str] = &[
    "able", "about", "after", "also", "and", "are", "been", "before",
    "being", "both", "does", "each", "for", "from", "have", "here", "into",
    "just", "like", "made", "more", "most", "much", "not", "only",
    "other", "over", "same", "some", "such", "than", "that", "the",
    "their", "them", "then", "there", "these", "they", "this", "very",
    "was", "were", "when", "which", "will", "with", "would", "your",
];

fn is_stop_word(w: &str) -> bool {
    STOP_WORDS.iter().any(|s| *s == w)
}

fn push_mention(mentions: &mut Vec<u16>, chunk: u16) {
    if let Err(pos) = mentions.binary_search(&chunk) {
        mentions.insert(pos, chunk);
    }
}

/// LOINC shape: 1-5 digits, '-', 1 digit.
fn is_loinc_shape(t: &str) -> bool {
    let Some(dash) = t.find('-') else {
        return false;
    };
    let (a, b) = t.split_at(dash);
    let b = &b[1..];
    (1..=5).contains(&a.len())
        && b.len() == 1
        && a.bytes().all(|c| c.is_ascii_digit())
        && b.bytes().all(|c| c.is_ascii_digit())
}

/// ICD-10-CM shape: uppercase letter, 2 digits, optional '.' + 1-4 alnum.
fn is_icd10_shape(t: &str) -> bool {
    let b = t.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_uppercase() || !b[1].is_ascii_digit() || !b[2].is_ascii_digit()
    {
        return false;
    }
    match b.get(3) {
        None => true,
        Some(b'.') => {
            let tail = &b[4..];
            (1..=4).contains(&tail.len()) && tail.iter().all(|c| c.is_ascii_alphanumeric())
        }
        _ => false,
    }
}

fn all_digits(t: &str) -> bool {
    !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit())
}

/// Tokenizer: splits on anything that is not alphanumeric, '-', or '.',
/// then trims leading/trailing '-'/'.' so sentence punctuation does not
/// glue onto codes.
fn tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
        .map(|t| t.trim_matches(|c: char| c == '-' || c == '.'))
        .filter(|t| !t.is_empty())
}

fn find_entity(entities: &[Entity], label: &str, kind: EntityKind) -> Option<usize> {
    entities
        .iter()
        .position(|e| e.kind == kind && e.label == label)
}

fn add_code_entity(
    entities: &mut Vec<Entity>,
    label: &str,
    kind: EntityKind,
    concept_id: i64,
    chunk: u16,
) {
    if let Some(i) = find_entity(entities, label, kind) {
        push_mention(&mut entities[i].mention_chunks, chunk);
        return;
    }
    if entities.len() >= MAX_ENTITIES || label.len() > ENTITY_LABEL_LEN {
        return;
    }
    entities.push(Entity {
        label: String::from(label),
        kind,
        source: EntitySource::Det,
        concept_id,
        mention_chunks: alloc::vec![chunk],
    });
}

/// Deterministic extraction over the chunk texts.  Codes first (only
/// validator-resolved codes become entities; a numeric token resolves
/// through SNOMED → RxNorm → CPT, first hit wins), then recurring terms
/// (lowercase alphabetic, 4..=24 chars, ≥2 distinct chunks, stop-list
/// filtered) fill the remaining entity slots by descending
/// distinct-chunk count, ties by first appearance.
pub fn extract_det(chunks: &[&str], v: &CodeValidators) -> Vec<Entity> {
    let mut entities: Vec<Entity> = Vec::new();

    // Pass 1: codes.
    for (ci, text) in chunks.iter().enumerate() {
        let chunk = ci as u16;
        for t in tokens(text) {
            if is_loinc_shape(t) {
                if let Some(id) = (v.loinc)(t) {
                    add_code_entity(&mut entities, t, EntityKind::Loinc, id, chunk);
                }
                continue;
            }
            if is_icd10_shape(t) {
                if let Some(id) = (v.icd10)(t) {
                    add_code_entity(&mut entities, t, EntityKind::Icd10, id, chunk);
                }
                continue;
            }
            if all_digits(t) {
                if (6..=9).contains(&t.len()) {
                    if let Some(id) = (v.snomed)(t) {
                        add_code_entity(&mut entities, t, EntityKind::Snomed, id, chunk);
                        continue;
                    }
                }
                if t.len() <= 7 {
                    if let Some(id) = (v.rxnorm)(t) {
                        add_code_entity(&mut entities, t, EntityKind::RxNorm, id, chunk);
                        continue;
                    }
                }
                if t.len() == 5 {
                    if let Some(id) = (v.cpt)(t) {
                        add_code_entity(&mut entities, t, EntityKind::Cpt, id, chunk);
                    }
                }
            }
        }
    }

    // Pass 2: recurring terms — (word, chunks, first_seen) accumulator.
    let mut terms: Vec<(String, Vec<u16>, usize)> = Vec::new();
    let mut seen_order = 0usize;
    for (ci, text) in chunks.iter().enumerate() {
        let chunk = ci as u16;
        for t in tokens(text) {
            if !(4..=24).contains(&t.len()) || !t.bytes().all(|c| c.is_ascii_alphabetic()) {
                continue;
            }
            let mut word = String::new();
            for b in t.bytes() {
                word.push(b.to_ascii_lowercase() as char);
            }
            if is_stop_word(&word) {
                continue;
            }
            match terms.iter_mut().find(|(w, _, _)| *w == word) {
                Some((_, cs, _)) => push_mention(cs, chunk),
                None => {
                    terms.push((word, alloc::vec![chunk], seen_order));
                    seen_order += 1;
                }
            }
        }
    }
    terms.retain(|(_, cs, _)| cs.len() >= 2);
    // Descending distinct-chunk count, then first-seen order.
    terms.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.2.cmp(&b.2)));
    for (word, cs, _) in terms {
        if entities.len() >= MAX_ENTITIES {
            break;
        }
        entities.push(Entity {
            label: word,
            kind: EntityKind::Term,
            source: EntitySource::Det,
            concept_id: 0,
            mention_chunks: cs,
        });
    }
    entities
}
```

Register `pub mod rag_kg;` in `src/kernel/mod.rs`.

- [ ] **Step 4: Verify** — `cargo test-host --quiet kg_` → 4 passed; kernel gate clean.

- [ ] **Step 5: Commit** — `git add src/kernel/rag_kg.rs src/kernel/mod.rs tests/kernel_unit_tests.rs && git commit -m "feat(kg): entity model + deterministic code/term extraction"`

---

### Task 2: Expansion graph + seed expansion

**Files:**
- Modify: `src/kernel/rag_kg.rs` (append)
- Test: `tests/kernel_unit_tests.rs` (`mod kg_tests`)

**Interfaces:**
- Consumes: Task 1 types; `super::graph::{GraphBuilder, GraphLimits, Csr}`.
- Produces: `KgError{Corrupt(&'static str), TooLarge, StoreMismatch}` (Copy+PartialEq+Eq+Debug); `pub fn build_expansion(entities:&[Entity], chunk_count:u16, mode:KgMode) -> Result<super::graph::Csr, KgError>`; `pub fn expand_seeds(csr:&super::graph::Csr, chunk_count:u16, seeds:&[u16], limit:usize) -> Vec<u16>`.

- [ ] **Step 1: Write the failing tests** — append inside `mod kg_tests`:

```rust
use super::kernel_kg_host::graph;

fn two_doc_entities() -> alloc::vec::Vec<Entity> {
    // chunks 0,1 = doc A; chunks 2,3 = doc B.
    // "c61" links chunks 0 and 2 across documents.
    alloc::vec![
        Entity {
            label: "C61".into(),
            kind: EntityKind::Icd10,
            source: EntitySource::Det,
            concept_id: 42,
            mention_chunks: alloc::vec![0, 2],
        },
        Entity {
            label: "prostate".into(),
            kind: EntityKind::Term,
            source: EntitySource::Det,
            concept_id: 0,
            mention_chunks: alloc::vec![0, 3],
        },
        Entity {
            label: "llmonly".into(),
            kind: EntityKind::LlmTerm,
            source: EntitySource::Llm,
            concept_id: 0,
            mention_chunks: alloc::vec![1, 2],
        },
    ]
}

#[test]
fn kg_expansion_crosses_documents() {
    let ents = two_doc_entities();
    let csr = build_expansion(&ents, 4, KgMode::Det).unwrap();
    // Seed chunk 0 → entities C61, prostate → chunks 2 and 3.
    let hits = expand_seeds(&csr, 4, &[0], 4);
    assert!(hits.contains(&2), "C61 links 0→2");
    assert!(hits.contains(&3), "prostate links 0→3");
    assert!(!hits.contains(&0), "seed not repeated");
}

#[test]
fn kg_mode_det_excludes_llm_entities() {
    let ents = two_doc_entities();
    let det = build_expansion(&ents, 4, KgMode::Det).unwrap();
    let llm = build_expansion(&ents, 4, KgMode::Llm).unwrap();
    // In det mode chunk 1 has no entity links (llmonly excluded).
    assert!(expand_seeds(&det, 4, &[1], 4).is_empty());
    // In llm mode chunk 1 → llmonly → chunk 2.
    assert_eq!(expand_seeds(&llm, 4, &[1], 4), alloc::vec![2]);
}

#[test]
fn kg_expansion_ranking_prefers_stronger_links() {
    // Chunk 0 shares TWO entities with chunk 2, one with chunk 3.
    let ents = alloc::vec![
        Entity {
            label: "a".into(), kind: EntityKind::Term, source: EntitySource::Det,
            concept_id: 0, mention_chunks: alloc::vec![0, 2],
        },
        Entity {
            label: "b".into(), kind: EntityKind::Term, source: EntitySource::Det,
            concept_id: 0, mention_chunks: alloc::vec![0, 2],
        },
        Entity {
            label: "c".into(), kind: EntityKind::Term, source: EntitySource::Det,
            concept_id: 0, mention_chunks: alloc::vec![0, 3],
        },
    ];
    let csr = build_expansion(&ents, 4, KgMode::Det).unwrap();
    let hits = expand_seeds(&csr, 4, &[0], 1);
    assert_eq!(hits, alloc::vec![2], "2-entity link outranks 1-entity link");
}

#[test]
fn kg_expansion_no_panic_on_garbage_seeds() {
    let ents = two_doc_entities();
    let csr = build_expansion(&ents, 4, KgMode::Det).unwrap();
    let _ = expand_seeds(&csr, 4, &[99, 0, 99], 4);
    let empty = build_expansion(&[], 0, KgMode::Det).unwrap();
    assert!(expand_seeds(&empty, 0, &[0], 4).is_empty());
}
```

- [ ] **Step 2: Run to verify failure** — `cargo test-host --quiet kg_` → FAIL.

- [ ] **Step 3: Implement** — append to `rag_kg.rs`:

```rust
use super::graph;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KgError {
    Corrupt(&'static str),
    TooLarge,
    StoreMismatch,
}

const EXPANSION_LIMITS: graph::GraphLimits = graph::GraphLimits {
    max_nodes: 512,
    max_edges: 8192,
};

/// Build the expansion CSR: nodes = chunks then admitted entities.
/// Mention arcs first (bounded), then co-occurrence pairs by descending
/// weight (ties: lower pair first) until the arc budget is exhausted.
pub fn build_expansion(
    entities: &[Entity],
    chunk_count: u16,
    mode: KgMode,
) -> Result<graph::Csr, KgError> {
    // Admitted entity indices under the mode filter.
    let admitted: Vec<usize> = entities
        .iter()
        .enumerate()
        .filter(|(_, e)| mode == KgMode::Llm || e.source == EntitySource::Det)
        .map(|(i, _)| i)
        .collect();
    let node_count = chunk_count as u32 + admitted.len() as u32;
    let mut builder = graph::GraphBuilder::new(node_count);

    // Per-chunk mention lists, capped at MAX_MENTIONS_PER_CHUNK.
    let mut per_chunk: Vec<Vec<u32>> = Vec::new();
    per_chunk.resize(chunk_count as usize, Vec::new());
    for (ai, &ei) in admitted.iter().enumerate() {
        for &c in &entities[ei].mention_chunks {
            if let Some(list) = per_chunk.get_mut(c as usize) {
                if list.len() < MAX_MENTIONS_PER_CHUNK {
                    list.push(ai as u32);
                }
            }
        }
    }

    // Mention arcs (both directions), weight 1 per (chunk, entity).
    let mut arcs = 0usize;
    for (c, list) in per_chunk.iter().enumerate() {
        for &ai in list {
            let e_node = chunk_count as u32 + ai;
            builder
                .add_edge(c as u32, e_node, 1)
                .map_err(|_| KgError::TooLarge)?;
            builder
                .add_edge(e_node, c as u32, 1)
                .map_err(|_| KgError::TooLarge)?;
            arcs += 2;
        }
    }

    // Co-occurrence pair weights.
    let mut pairs: Vec<(u32, u32, u32)> = Vec::new(); // (ai, aj, weight)
    for list in &per_chunk {
        for x in 0..list.len() {
            for y in (x + 1)..list.len() {
                let (i, j) = if list[x] < list[y] {
                    (list[x], list[y])
                } else {
                    (list[y], list[x])
                };
                match pairs.iter_mut().find(|(a, b, _)| *a == i && *b == j) {
                    Some((_, _, w)) => *w += 1,
                    None => pairs.push((i, j, 1)),
                }
            }
        }
    }
    pairs.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
    for &(i, j, w) in pairs.iter() {
        if arcs + 2 > EXPANSION_LIMITS.max_edges as usize {
            break;
        }
        let a = chunk_count as u32 + i;
        let b = chunk_count as u32 + j;
        builder.add_edge(a, b, w).map_err(|_| KgError::TooLarge)?;
        builder.add_edge(b, a, w).map_err(|_| KgError::TooLarge)?;
        arcs += 2;
    }

    builder.freeze(EXPANSION_LIMITS).map_err(|_| KgError::TooLarge)
}

/// One entity hop from the seed chunks: chunk → entity → chunk, scored
/// by the sum over connecting entities of min(seed-arc, target-arc)
/// weight.  Seeds and out-of-range indices never appear in the result.
/// Returns up to `limit` chunks, best score first (ties: lower index).
pub fn expand_seeds(
    csr: &graph::Csr,
    chunk_count: u16,
    seeds: &[u16],
    limit: usize,
) -> Vec<u16> {
    let n = chunk_count as usize;
    let mut score: Vec<u32> = Vec::new();
    score.resize(n, 0);
    for &seed in seeds {
        if seed as usize >= n {
            continue;
        }
        let (ents, w1s) = csr.neighbor_weights(seed as u32);
        for k in 0..ents.len() {
            let e = ents[k];
            if (e as usize) < n {
                continue; // chunk-chunk arcs don't exist, but stay safe
            }
            let w1 = w1s[k];
            let (chs, w2s) = csr.neighbor_weights(e);
            for m in 0..chs.len() {
                let c = chs[m];
                if (c as usize) >= n {
                    continue; // entity-entity arc
                }
                if seeds.contains(&(c as u16)) {
                    continue;
                }
                score[c as usize] += core::cmp::min(w1, w2s[m]);
            }
        }
    }
    let mut ranked: Vec<u16> = (0..n as u16).filter(|&c| score[c as usize] > 0).collect();
    ranked.sort_by(|&a, &b| {
        score[b as usize]
            .cmp(&score[a as usize])
            .then(a.cmp(&b))
    });
    ranked.truncate(limit);
    ranked
}
```

- [ ] **Step 4: Verify** — `cargo test-host --quiet kg_` → 8 passed; kernel gate clean.

- [ ] **Step 5: Commit** — `git add -u && git commit -m "feat(kg): expansion graph + cross-document seed expansion"`

---

### Task 3: Save/load codec

**Files:**
- Modify: `src/kernel/rag_kg.rs` (append)
- Test: `tests/kernel_unit_tests.rs` (`mod kg_tests`)

**Interfaces:**
- Consumes: Tasks 1–2 types.
- Produces: `pub fn encode_kg(entities:&[Entity], mode:KgMode, chunk_count:u16, store_hash:u32) -> Vec<u8>`; `pub fn decode_kg(bytes:&[u8]) -> Result<(Vec<Entity>, KgMode, u16, u32), KgError>`.

- [ ] **Step 1: Write the failing tests** — append inside `mod kg_tests`:

```rust
#[test]
fn kg_codec_round_trips() {
    let ents = two_doc_entities();
    let bytes = encode_kg(&ents, KgMode::Llm, 4, 0xdead_beef);
    let (back, mode, chunks, hash) = decode_kg(&bytes).unwrap();
    assert_eq!(mode, KgMode::Llm);
    assert_eq!(chunks, 4);
    assert_eq!(hash, 0xdead_beef);
    assert_eq!(back.len(), ents.len());
    for (a, b) in back.iter().zip(ents.iter()) {
        assert_eq!(a.label, b.label);
        assert_eq!(a.kind, b.kind);
        assert_eq!(a.source, b.source);
        assert_eq!(a.concept_id, b.concept_id);
        assert_eq!(a.mention_chunks, b.mention_chunks);
    }
}

#[test]
fn kg_codec_rejects_corruption() {
    let ents = two_doc_entities();
    let good = encode_kg(&ents, KgMode::Det, 4, 1);
    // Bad magic.
    let mut bad = good.clone();
    bad[0] = b'X';
    assert!(matches!(decode_kg(&bad), Err(KgError::Corrupt(_))));
    // Truncations at every length never panic.
    for cut in 0..good.len() {
        let _ = decode_kg(&good[..cut]);
    }
    // Trailing garbage rejected.
    let mut long = good.clone();
    long.push(0);
    assert!(matches!(decode_kg(&long), Err(KgError::Corrupt(_))));
    // Mention index >= chunk_count rejected.
    let ents_bad = alloc::vec![Entity {
        label: "x".into(), kind: EntityKind::Term, source: EntitySource::Det,
        concept_id: 0, mention_chunks: alloc::vec![9],
    }];
    let enc = encode_kg(&ents_bad, KgMode::Det, 4, 1);
    assert!(matches!(decode_kg(&enc), Err(KgError::Corrupt(_))));
}
```

- [ ] **Step 2: Run to verify failure** — `cargo test-host --quiet kg_` → FAIL.

- [ ] **Step 3: Implement** — append to `rag_kg.rs` (wire format per Global Constraints; helpers `put_u16/put_u32/put_i64` LE and a bounds-checked `Reader` struct with `u8/u16/u32/i64/bytes` methods each returning `Result<_, KgError>`; kind/source encoded as u8 with exhaustive match both ways, unknown values → `Corrupt("bad kind")`/`Corrupt("bad source")`; `decode_kg` enforces every cap from Global Constraints and errors `Corrupt("trailing bytes")` when input remains).

- [ ] **Step 4: Verify** — `cargo test-host --quiet kg_` → 10 passed; kernel gate clean.

- [ ] **Step 5: Commit** — `git add -u && git commit -m "feat(kg): versioned save/load codec with store-hash guard"`

---

### Task 4: LLM reply parser + rag.rs glue

**Files:**
- Modify: `src/kernel/rag_kg.rs` (parser + merge, pure)
- Modify: `src/kernel/rag.rs` (singleton KG state, rebuild triggers, query_graph rewire, save/load/hash plumbing)
- Test: `tests/kernel_unit_tests.rs` (`mod kg_tests` — pure parts only)

**Interfaces:**
- Produces (pure): `pub fn parse_llm_entities(reply:&str, chunk:u16) -> Vec<Entity>` (lines → trimmed, lowercased, 4..=48 printable-ASCII, tagged LlmTerm/Llm, concept 0); `pub fn merge_entities(table:&mut Vec<Entity>, new:Vec<Entity>) -> usize` (dedupe by label — a new label matching ANY existing entity's label appends the mention instead; respects MAX_ENTITIES; returns number of genuinely new entities).
- Produces (glue, in rag.rs): `pub fn kg_rebuild()`, `pub fn kg_status(out:&mut …)`-style accessors as needed by Task 5, `pub fn kg_mode()/kg_set_mode(KgMode)`, `pub fn kg_store_hash() -> u32` (FNV-1a per spec), `pub fn kg_save() -> bool` / `pub fn kg_load() -> Result<(), &'static str>` (path `/etc/agentic/rag-kg.bin`, refuses count/hash mismatch), `pub fn kg_merge_llm(reply:&str, chunk:u16) -> usize`, `pub fn kg_entities_snapshot(...)` for `rag graph show/status`.
- `query_graph` KEEPS its signature; internally: hybrid seeds → `rag_kg::expand_seeds` over the current CSR (if any) → fill remaining slots with the existing same-document neighbor walk (current code becomes the fallback tier).

- [ ] **Step 1: Pure tests first** (parser + merge: well-formed 3-line reply; garbage/control bytes dropped; >48-char lines dropped; duplicate labels merge mentions not new entities; MAX_ENTITIES respected), run FAIL, implement, run PASS (12 kg_ tests total).
- [ ] **Step 2: Glue** — KG state singleton in rag.rs following the file's existing STORE pattern (acquire/release or a spin::Mutex — match the file, do NOT invent); rebuild triggers at the tail of `build_from_file`, `load_index`, `clear_index` (clear wipes entities too); validators struct built from `super::omop::*` fn pointers; `query_graph` rewire preserving the same-doc fallback and the empty-KG behavior. The rebuild uses chunk texts snapshotted under the store lock, then extraction OUTSIDE the lock (extraction is O(chunks×tokens); don't hold the store lock through it unless the existing pattern requires — match how `retrieve_context` handles locking).
- [ ] **Step 3: Verify** — `cargo test-host --quiet kg_` 12 passed; full `cargo test-host --quiet` green (rag host tests, if any exist, must stay green); kernel gate clean.
- [ ] **Step 4: Commit** — `git add -u && git commit -m "feat(kg): llm reply parser + rag glue (cross-doc query_graph)"`

---

### Task 5: CLI wiring (`rag graph …`)

**Files:**
- Modify: `src/kernel/cli.rs`

**Interfaces:**
- Consumes: rag glue accessors from Task 4; `kernel::llm_engine` local infer.
- Produces: `rag graph {status|show <x>|mode [det|llm]|extract|save|load}`.

- [ ] **Step 1:** Add `b"graph"` to `RAG_SUBCOMMANDS` (cli.rs ~1772) and the rag fuzzy-correction/help sites (mirror how other rag subcommands are registered; runtime help line gains `graph [status|show <x>|mode [det|llm]|extract|save|load]`).
- [ ] **Step 2:** Delegation tier: `rag graph extract` = Staged; all other `rag graph` = Advisory (find the rag arm of the tier function; add the sub-match following the `llm`/`dag` pattern).
- [ ] **Step 3:** Handler inside the rag command function: status (mode, counts by kind, edges, top-5 entities by mention count), show (lookup by label, print kind/source/concept/chunks+paths), mode (print/set + rebuild), save/load (distinct messages for StoreMismatch — `rag: kg is stale (store changed); re-extract or rebuild`), extract: iterate chunks 0..count; per chunk build the fixed prompt `"List up to 5 clinical entities (diseases, findings, medications, procedures) in this text, one per line, no numbering:\n<chunk text>"`; call the LOCAL engine (`kernel::llm_engine::infer` with max_tokens 48 and the CLI's standard timeout ticks — mirror how an existing local-only path invokes it, NOT the remote-routing console path); feed the reply through `kg_merge_llm`; print `rag: graph extract [i/N] +<new> entities`; poll for Ctrl-C between chunks the way other long CLI loops do (grep `drain_busy_console_input` usage in a loop). After the loop: rebuild, print totals, `note_agent_action(now, "rag-kg-extract", true, "cli")` — counts only.
- [ ] **Step 4:** Verify — kernel gate clean; full host suite green.
- [ ] **Step 5:** Commit — `git add -u && git commit -m "feat(kg): rag graph CLI — status/show/mode/extract/save/load"`
