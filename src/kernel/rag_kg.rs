//! RAG knowledge-graph core: entity extraction, expansion graph, codec.
//!
//! PURE module — only `alloc`/`core` + the sibling `graph` module.  No
//! rag STORE access, no fs, no LLM calls, no statics, no unsafe, no
//! recursion, no panics from public API.  The glue in `rag.rs` owns the
//! singleton state; `cli.rs` owns commands and the LLM extract loop.
//! Spec: docs/superpowers/specs/2026-08-22-rag-knowledge-graph-design.md

use alloc::string::String;
use alloc::vec::Vec;

use super::graph;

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
    "able", "about", "after", "also", "and", "are", "been", "before", "being", "both", "does",
    "each", "for", "from", "have", "here", "into", "just", "like", "made", "more", "most", "much",
    "not", "only", "other", "over", "same", "some", "such", "than", "that", "the", "their", "them",
    "then", "there", "these", "they", "this", "very", "was", "were", "when", "which", "will",
    "with", "would", "your",
];

fn is_stop_word(w: &str) -> bool {
    STOP_WORDS.contains(&w)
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
            (1..=4).contains(&tail.len()) && tail.iter().all(u8::is_ascii_alphanumeric)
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
/// through SNOMED → `RxNorm` → CPT, first hit wins), then recurring terms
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
            if let Some((_, cs, _)) = terms.iter_mut().find(|(w, _, _)| *w == word) {
                push_mention(cs, chunk);
            } else {
                terms.push((word, alloc::vec![chunk], seen_order));
                seen_order += 1;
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

/// Parse an LLM reply into candidate entities: one per line, trimmed and
/// ASCII-lowercased, kept only when 4..=48 bytes of printable ASCII (32..=126)
/// remain (control bytes / oversize lines drop the whole line). Every
/// surviving entity is tagged `LlmTerm`/`Llm` with `concept_id` 0 and a
/// single mention at `chunk`.
pub fn parse_llm_entities(reply: &str, chunk: u16) -> Vec<Entity> {
    let mut out = Vec::new();
    for line in reply.lines() {
        let trimmed = line.trim();
        if !(4..=48).contains(&trimmed.len()) {
            continue;
        }
        if !trimmed.bytes().all(|b| (32..=126).contains(&b)) {
            continue;
        }
        let mut label = String::new();
        for b in trimmed.bytes() {
            label.push(b.to_ascii_lowercase() as char);
        }
        out.push(Entity {
            label,
            kind: EntityKind::LlmTerm,
            source: EntitySource::Llm,
            concept_id: 0,
            mention_chunks: alloc::vec![chunk],
        });
    }
    out
}

/// Merge freshly parsed entities into `table`: a `new` entity whose label
/// matches ANY existing entity's label (regardless of kind) appends its
/// mentions to that entity instead of creating a duplicate. Genuinely new
/// labels are appended unless `table` is already at `MAX_ENTITIES`. Returns
/// the number of entities actually added to `table`.
pub fn merge_entities(table: &mut Vec<Entity>, new: Vec<Entity>) -> usize {
    let mut added = 0usize;
    for entity in new {
        if let Some(existing) = table.iter_mut().find(|e| e.label == entity.label) {
            for &c in &entity.mention_chunks {
                push_mention(&mut existing.mention_chunks, c);
            }
            continue;
        }
        if table.len() >= MAX_ENTITIES {
            continue;
        }
        table.push(entity);
        added += 1;
    }
    added
}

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
    // Reject before the quadratic pair pass — freeze() would catch it, but only after the expensive work.
    if chunk_count as usize + admitted.len() > EXPANSION_LIMITS.max_nodes as usize {
        return Err(KgError::TooLarge);
    }
    let node_count = u32::from(chunk_count) + admitted.len() as u32;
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
            let e_node = u32::from(chunk_count) + ai;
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
    for &(i, j, w) in &pairs {
        if arcs + 2 > EXPANSION_LIMITS.max_edges as usize {
            break;
        }
        let a = u32::from(chunk_count) + i;
        let b = u32::from(chunk_count) + j;
        builder.add_edge(a, b, w).map_err(|_| KgError::TooLarge)?;
        builder.add_edge(b, a, w).map_err(|_| KgError::TooLarge)?;
        arcs += 2;
    }

    builder
        .freeze(EXPANSION_LIMITS)
        .map_err(|_| KgError::TooLarge)
}

/// One entity hop from the seed chunks: chunk → entity → chunk, scored
/// by the sum over connecting entities of min(seed-arc, target-arc)
/// weight.  Seeds and out-of-range indices never appear in the result.
/// Returns up to `limit` chunks, best score first (ties: lower index).
pub fn expand_seeds(csr: &graph::Csr, chunk_count: u16, seeds: &[u16], limit: usize) -> Vec<u16> {
    let n = chunk_count as usize;
    let mut score: Vec<u32> = alloc::vec![0; n];
    for &seed in seeds {
        if seed as usize >= n {
            continue;
        }
        let (ents, w1s) = csr.neighbor_weights(u32::from(seed));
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
    ranked.sort_by(|&a, &b| score[b as usize].cmp(&score[a as usize]).then(a.cmp(&b)));
    ranked.truncate(limit);
    ranked
}

// ========== Codec: save/load with versioning and store-hash guard ==========

/// Helper: append u16 LE to buffer.
fn put_u16(buf: &mut Vec<u8>, v: u16) {
    buf.push((v & 0xff) as u8);
    buf.push(((v >> 8) & 0xff) as u8);
}

/// Helper: append u32 LE to buffer.
fn put_u32(buf: &mut Vec<u8>, v: u32) {
    buf.push((v & 0xff) as u8);
    buf.push(((v >> 8) & 0xff) as u8);
    buf.push(((v >> 16) & 0xff) as u8);
    buf.push(((v >> 24) & 0xff) as u8);
}

/// Helper: append i64 LE to buffer.
fn put_i64(buf: &mut Vec<u8>, v: i64) {
    for i in 0..8 {
        buf.push(((v >> (i * 8)) & 0xff) as u8);
    }
}

/// Bounds-checked reader for wire format.
struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Reader { b, i: 0 }
    }

    fn u8(&mut self) -> Result<u8, KgError> {
        if self.i >= self.b.len() {
            return Err(KgError::Corrupt("truncated"));
        }
        let v = self.b[self.i];
        self.i += 1;
        Ok(v)
    }

    fn u16(&mut self) -> Result<u16, KgError> {
        let lo = u16::from(self.u8()?);
        let hi = u16::from(self.u8()?);
        Ok(lo | (hi << 8))
    }

    fn u32(&mut self) -> Result<u32, KgError> {
        let lo = u32::from(self.u16()?);
        let hi = u32::from(self.u16()?);
        Ok(lo | (hi << 16))
    }

    fn i64(&mut self) -> Result<i64, KgError> {
        let mut v: i64 = 0;
        for i in 0..8 {
            let b = i64::from(self.u8()?);
            v |= b << (i * 8);
        }
        Ok(v)
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], KgError> {
        if self.i + n > self.b.len() {
            return Err(KgError::Corrupt("truncated"));
        }
        let result = &self.b[self.i..self.i + n];
        self.i += n;
        Ok(result)
    }

    fn remaining(&self) -> usize {
        self.b.len() - self.i
    }
}

/// Encode entities to binary wire format with version and store hash.
/// Labels truncated to 48 bytes, mention lists to 128 entries (defensive caps).
pub fn encode_kg(entities: &[Entity], mode: KgMode, chunk_count: u16, store_hash: u32) -> Vec<u8> {
    let mut buf = Vec::new();

    // Magic + version + mode header.
    buf.extend_from_slice(b"RAGK");
    buf.push(1); // version
    let mode_byte = match mode {
        KgMode::Det => 0u8,
        KgMode::Llm => 1u8,
    };
    buf.push(mode_byte);

    // Entity and chunk counts.
    let entity_count = core::cmp::min(entities.len(), 256) as u16;
    put_u16(&mut buf, entity_count);
    put_u16(&mut buf, chunk_count);

    // Store hash guard.
    put_u32(&mut buf, store_hash);

    // Per entity.
    for entity in &entities[0..entity_count as usize] {
        let kind_byte = match entity.kind {
            EntityKind::Loinc => 0u8,
            EntityKind::Icd10 => 1u8,
            EntityKind::Snomed => 2u8,
            EntityKind::RxNorm => 3u8,
            EntityKind::Cpt => 4u8,
            EntityKind::Term => 5u8,
            EntityKind::LlmTerm => 6u8,
        };
        buf.push(kind_byte);

        let source_byte = match entity.source {
            EntitySource::Det => 0u8,
            EntitySource::Llm => 1u8,
        };
        buf.push(source_byte);

        put_i64(&mut buf, entity.concept_id);

        let label_bytes = entity.label.as_bytes();
        let label_len = core::cmp::min(label_bytes.len(), 48);
        buf.push(label_len as u8);
        buf.extend_from_slice(&label_bytes[0..label_len]);

        let mention_count = core::cmp::min(entity.mention_chunks.len(), 128) as u8;
        buf.push(mention_count);
        for &chunk in &entity.mention_chunks[0..mention_count as usize] {
            put_u16(&mut buf, chunk);
        }
    }

    buf
}

/// Decode binary wire format to entities, mode, `chunk_count`, and store hash.
/// Enforces all validation constraints from spec and errors on corruption or truncation.
pub fn decode_kg(bytes: &[u8]) -> Result<(Vec<Entity>, KgMode, u16, u32), KgError> {
    let mut r = Reader::new(bytes);

    // Magic + version.
    let magic = r.bytes(4)?;
    if magic != b"RAGK" {
        return Err(KgError::Corrupt("bad magic"));
    }
    let version = r.u8()?;
    if version != 1 {
        return Err(KgError::Corrupt("bad version"));
    }

    // Mode.
    let mode_byte = r.u8()?;
    let mode = match mode_byte {
        0 => KgMode::Det,
        1 => KgMode::Llm,
        _ => return Err(KgError::Corrupt("bad mode")),
    };

    // Entity and chunk counts.
    let entity_count = r.u16()?;
    if entity_count > 256 {
        return Err(KgError::Corrupt("too many entities"));
    }
    let chunk_count = r.u16()?;

    // Store hash.
    let store_hash = r.u32()?;

    // Per entity.
    let mut entities = Vec::new();
    for _ in 0..entity_count {
        // Kind.
        let kind_byte = r.u8()?;
        let kind = match kind_byte {
            0 => EntityKind::Loinc,
            1 => EntityKind::Icd10,
            2 => EntityKind::Snomed,
            3 => EntityKind::RxNorm,
            4 => EntityKind::Cpt,
            5 => EntityKind::Term,
            6 => EntityKind::LlmTerm,
            _ => return Err(KgError::Corrupt("bad kind")),
        };

        // Source.
        let source_byte = r.u8()?;
        let source = match source_byte {
            0 => EntitySource::Det,
            1 => EntitySource::Llm,
            _ => return Err(KgError::Corrupt("bad source")),
        };

        // Concept ID.
        let concept_id = r.i64()?;

        // Label: must be 1-48 bytes of printable ASCII.
        let label_len = r.u8()? as usize;
        if label_len == 0 || label_len > 48 {
            return Err(KgError::Corrupt("bad label"));
        }
        let label_bytes = r.bytes(label_len)?;
        for &b in label_bytes {
            if !(32..=126).contains(&b) {
                return Err(KgError::Corrupt("bad label"));
            }
        }
        let label = String::from_utf8_lossy(label_bytes).into_owned();

        // Mentions: must be <= 128 and all < chunk_count.
        let mention_count = r.u8()? as usize;
        if mention_count > 128 {
            return Err(KgError::Corrupt("bad mentions"));
        }
        let mut mention_chunks = Vec::new();
        for _ in 0..mention_count {
            let chunk = r.u16()?;
            if chunk >= chunk_count {
                return Err(KgError::Corrupt("bad mentions"));
            }
            mention_chunks.push(chunk);
        }

        entities.push(Entity {
            label,
            kind,
            source,
            concept_id,
            mention_chunks,
        });
    }

    // Reject trailing bytes.
    if r.remaining() > 0 {
        return Err(KgError::Corrupt("trailing bytes"));
    }

    Ok((entities, mode, chunk_count, store_hash))
}
