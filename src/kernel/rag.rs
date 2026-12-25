//! In-kernel RAG (Retrieval-Augmented Generation).
//!
//! Maintains a fixed-size in-memory chunk store built from files on the kernel
//! filesystem. Retrieval uses hybrid keyword + hashed-vector scoring
//! (integer arithmetic, no floats, `no_std`), with same-document chunk adjacency
//! links used as a lightweight graph expansion layer during context assembly.
//! Persistence uses /etc/agentic/rag-index.bin.
//!
//! CLI surface (wired in cli.rs):
//!   rag status                — chunk count + path
//!   rag build <path>          — index a file from the kernel filesystem
//!   rag query <terms>         — display top-K matching excerpts
//!   rag answer <question>     — augmented LLM answer using retrieved context
//!   rag save                  — persist index to FS
//!   rag load                  — restore index from FS
//!   rag clear                 — wipe in-memory index

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

use crate::kernel::fs;
use crate::kernel::handbook_data;
use crate::kernel::omop;
use crate::kernel::rag_chunker::{self, embed_bytes, to_lower, ChunkSpans};
use crate::kernel::rag_kg;

// The chunking/embedding core (splitter, embedder, tunables, handbook blob
// format) lives in the pure leaf `rag_chunker` so build.rs can pack the
// precomputed handbook index with bit-identical logic (2026-10-26).  The
// previously-public constants stay reachable through `rag::` re-exports.
pub use crate::kernel::rag_chunker::{CHUNK_TEXT_LEN, TERM_MAX_LEN, VECTOR_DIM};

// ── Public constants ──────────────────────────────────────────────────────────

pub const RAG_INDEX_PATH: &str = "/etc/agentic/rag-index.bin";
/// On-disk path for the knowledge-graph entity table + expansion mode.
pub const RAG_KG_PATH: &str = "/etc/agentic/rag-kg.bin";
/// Maximum chunks held in the in-memory store.  1024 since 2026-09-11: the
/// compiled-in operator handbook (`kernel::handbook::OPERATOR_HANDBOOK_BODY`,
/// ~64 KiB → ~310 chunks) plus the on-device handbook topics (~100 chunks)
/// must still leave the majority of the store for user `rag build` content.
/// Raised to 1280 on 2026-10-12 (controller ruling): HANDBOOK.md grew to
/// ~67 KiB and the `zero-trust` + `fault-response` topics pushed the
/// worst-case handbook footprint past half of 1024, which would have
/// squeezed device-indexed `rag build` content.  Growing the store was
/// chosen over trimming handbook text — the `RagChunk` array costs ~450 B per
/// chunk, so 1280 ≈ 576 KiB of BSS (+~116 KiB), trivial against QEMU's
/// default 4 GiB and the multi-GiB RK3588 boards.
/// Raised to 1536 on 2026-11-17, same ruling: HANDBOOK.md reached ~88 KiB
/// (users, USB export, medical demos, `MoE` streaming) and the real chunker
/// output hit 699 chunks, past half of 1280 (the 208-byte estimate in the
/// host test said 678 — the chunker breaks at line boundaries, so it
/// undercounts).  1536 ≈ 691 KiB of BSS (+~115 KiB).  The saved-index
/// format is unchanged (u16 count, clamped to `MAX_CHUNKS` on load).
/// Raised to 2048 on 2026-12-23 (owner decision): the handbook stood at
/// exactly half of 1536, so features since 2026-12-06 were left out of
/// HANDBOOK.md and topic text was cut to make room.  2048 ≈ 922 KiB of BSS
/// (+~230 KiB); the handbook may now use up to 1024 chunks.
pub const MAX_CHUNKS: usize = 2048;
/// Maximum results returned by a single query.
pub const MAX_TOP_K: usize = 6;

// ── Private constants ─────────────────────────────────────────────────────────

const CHUNK_PATH_LEN: usize = 64;
/// A single graph hop expands to adjacent chunks from the same source path.
const GRAPH_HOPS: usize = 1;
/// Maximum number of whitespace-separated query terms.
const MAX_QUERY_TERMS: usize = 16;
/// Maximum bytes read from a single file during `build_from_file`.
const FILE_READ_MAX: usize = 10 * 1024;

const INVALID_CHUNK_LINK: u16 = u16::MAX;

// Serialisation constants.
const INDEX_MAGIC: [u8; 4] = *b"RAGX";
const INDEX_VERSION: u8 = 1;
/// Header: magic(4) + version(1) + count(2) = 7 bytes.
const INDEX_HEADER_SIZE: usize = 7;
/// Per-chunk wire size: `path_len(1)` + path(64) + `text_len(2)` + text(256) = 323 bytes.
const CHUNK_SERIAL_SIZE: usize = 1 + CHUNK_PATH_LEN + 2 + CHUNK_TEXT_LEN;

const RAG_E_INVALID_ARG: i32 = -1;
const RAG_E_BUFFER_TOO_SMALL: i32 = -10;
const RAG_E_NOT_FOUND: i32 = -11;

/// Path prefix of the compiled-in handbook chunks.  Handbook content ships
/// IN the kernel image, so persisting its chunks is a pure staleness
/// channel — board 2026-09-06: a `rag save` from an older build restored
/// outdated handbook text at boot and shadowed the current content
/// (including a doc example that hijacked a medical question).  Both
/// `save_index` and `load_index` skip these chunks; the boot hook
/// re-indexes the handbook from the running binary every time.
pub const HANDBOOK_PATH_PREFIX: &[u8] = b"/handbook/";

// ── Chunk type ────────────────────────────────────────────────────────────────

#[derive(Copy, Clone)]
struct RagChunk {
    text: [u8; CHUNK_TEXT_LEN],
    text_len: u16,
    path: [u8; CHUNK_PATH_LEN],
    path_len: u8,
    vector: [i16; VECTOR_DIM],
    vector_norm: u16,
    prev_same_path: u16,
    next_same_path: u16,
    /// Never persisted (see `HANDBOOK_PATH_PREFIX)`: rebuilt from the kernel
    /// image at boot instead of restored from a potentially stale save.
    ephemeral: bool,
    /// Put in by a script (2026-12-24): a reset of the interpreter takes it
    /// out again, see `forget_script_chunks`.
    by_script: bool,
}

impl RagChunk {
    const fn empty() -> Self {
        Self {
            text: [0u8; CHUNK_TEXT_LEN],
            text_len: 0,
            path: [0u8; CHUNK_PATH_LEN],
            path_len: 0,
            vector: [0i16; VECTOR_DIM],
            vector_norm: 0,
            prev_same_path: INVALID_CHUNK_LINK,
            next_same_path: INVALID_CHUNK_LINK,
            ephemeral: false,
            by_script: false,
        }
    }
}

// ── Global store (spinlock-protected) ─────────────────────────────────────────

struct RagStore {
    lock: AtomicBool,
    count: UnsafeCell<usize>,
    chunks: UnsafeCell<[RagChunk; MAX_CHUNKS]>,
}

// Safety: all UnsafeCell fields are only accessed with the spinlock held (acquire/release in this impl's callers).
unsafe impl Sync for RagStore {}

impl RagStore {
    const fn new() -> Self {
        Self {
            lock: AtomicBool::new(false),
            count: UnsafeCell::new(0),
            chunks: UnsafeCell::new([RagChunk::empty(); MAX_CHUNKS]),
        }
    }

    #[inline]
    fn acquire(&self) {
        while self
            .lock
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    #[inline]
    fn release(&self) {
        self.lock.store(false, Ordering::Release);
    }
}

static STORE: RagStore = RagStore::new();

// ── Byte helpers ──────────────────────────────────────────────────────────────
//
// `to_lower`/`is_token_byte`/`stable_hash`/`add_vector_feature`/`embed_token`/
// `embed_bytes` moved to the pure leaf `rag_chunker` (2026-10-26) so build.rs
// packs the precomputed handbook blob with the identical embedder; the two
// still used here are imported above.

fn same_path(left: &RagChunk, right: &RagChunk) -> bool {
    let left_len = left.path_len as usize;
    let right_len = right.path_len as usize;
    left_len == right_len && left.path[..left_len] == right.path[..right_len]
}

fn refresh_chunk_derived(chunk: &mut RagChunk) {
    chunk.vector_norm = embed_bytes(&chunk.text[..chunk.text_len as usize], &mut chunk.vector);
    chunk.prev_same_path = INVALID_CHUNK_LINK;
    chunk.next_same_path = INVALID_CHUNK_LINK;
}

fn rebuild_derived_locked(count: usize, chunks: &mut [RagChunk; MAX_CHUNKS]) {
    let count = count.min(MAX_CHUNKS);
    for item in chunks.iter_mut().take(count) {
        refresh_chunk_derived(item);
    }
    for i in 1..count {
        if same_path(&chunks[i - 1], &chunks[i]) {
            chunks[i - 1].next_same_path = i as u16;
            chunks[i].prev_same_path = (i - 1) as u16;
        }
    }
}

fn vector_similarity(query_vector: &[i16; VECTOR_DIM], query_norm: u16, chunk: &RagChunk) -> u32 {
    if query_norm == 0 || chunk.vector_norm == 0 {
        return 0;
    }

    let mut dot = 0i32;
    for (i, item) in query_vector.iter().enumerate().take(VECTOR_DIM) {
        dot += i32::from(*item) * i32::from(chunk.vector[i]);
    }
    if dot <= 0 {
        return 0;
    }

    let denom = u32::from(query_norm)
        .saturating_add(u32::from(chunk.vector_norm))
        .max(1);
    (dot as u32).saturating_mul(384) / denom
}

// ── Tokenisation ─────────────────────────────────────────────────────────────

/// Question stopwords excluded from scoring.  Board incident 2026-10-27:
/// `handbook ask "how to configure the agent"` surfaced the network.md
/// CONNECT-proxy chunk instead of /handbook/agent.md because `to` and `the`
/// scored as substring hits inside "auto"/everywhere and inflated the
/// distinct-term coverage boost.  Mirrors the witness list in
/// `console_predicates::question_shares_keyword` — keep the two in step.
const QUERY_STOPWORDS: &[&[u8]] = &[
    b"what", b"when", b"where", b"which", b"who", b"whom", b"whose", b"why", b"how", b"does",
    b"do", b"is", b"are", b"was", b"were", b"the", b"and", b"can", b"could", b"would", b"should",
    b"please", b"tell", b"about", b"with", b"from", b"this", b"that", b"there", b"their", b"to",
    b"your", b"you", b"for", b"not", b"all", b"any", b"an", b"of", b"in", b"on", b"i",
];

fn is_query_stopword(term: &[u8]) -> bool {
    QUERY_STOPWORDS.contains(&term)
}

/// Split `input` into up to `MAX_QUERY_TERMS` whitespace-separated tokens,
/// lowercasing each one in place. Returns the number of tokens found.
/// Stopwords and tokens shorter than 2 bytes are skipped; 2-byte content
/// terms (e.g. `ai`) survive — substring noise from them is handled by the
/// token-boundary requirement in `count_occurrences`, not here.
fn tokenize(
    input: &[u8],
    out_terms: &mut [[u8; TERM_MAX_LEN]; MAX_QUERY_TERMS],
    out_lens: &mut [usize; MAX_QUERY_TERMS],
) -> usize {
    let mut count = 0usize;
    let mut i = 0usize;
    while i < input.len() && count < MAX_QUERY_TERMS {
        while i < input.len()
            && (input[i] == b' ' || input[i] == b'\t' || input[i] == b'\n' || input[i] == b'\r')
        {
            i += 1;
        }
        if i >= input.len() {
            break;
        }
        let start = i;
        while i < input.len()
            && input[i] != b' '
            && input[i] != b'\t'
            && input[i] != b'\n'
            && input[i] != b'\r'
        {
            i += 1;
        }
        let len = (i - start).min(TERM_MAX_LEN);
        if len >= 2 {
            for j in 0..len {
                out_terms[count][j] = to_lower(input[start + j]);
            }
            if is_query_stopword(&out_terms[count][..len]) {
                continue;
            }
            out_lens[count] = len;
            count += 1;
        }
    }
    count
}

/// Count non-overlapping occurrences of `needle` in `haystack`
/// (case-insensitive ASCII comparison).  A match must start at a token
/// boundary — offset 0 or right after a non-alphanumeric byte — while the
/// suffix may run on: `configure` still matches "configured" (crude prefix
/// stemming) but `ai` no longer matches "fails" and `to` no longer matches
/// "auto" (2026-10-27 board incident: the network.md proxy chunk beat
/// /handbook/agent.md for "how to configure the AI agent" on exactly that
/// substring noise).
fn count_occurrences(haystack: &[u8], needle: &[u8]) -> u32 {
    if needle.is_empty() || haystack.len() < needle.len() {
        return 0;
    }
    let mut count = 0u32;
    let mut i = 0usize;
    while i + needle.len() <= haystack.len() {
        let boundary = i == 0 || !haystack[i - 1].is_ascii_alphanumeric();
        let mut matched = boundary;
        if matched {
            for j in 0..needle.len() {
                if to_lower(haystack[i + j]) != needle[j] {
                    matched = false;
                    break;
                }
            }
        }
        if matched {
            count += 1;
            i += needle.len();
        } else {
            i += 1;
        }
    }
    count
}

// ── Indexing ──────────────────────────────────────────────────────────────────

/// Split `data` into overlapping ~CHUNK_TEXT_LEN-byte segments at word
/// boundaries and add each as a chunk labelled `path_label`.
pub fn index_bytes(path_label: &[u8], data: &[u8]) {
    index_bytes_impl(path_label, data, false, false);
}

/// Like [`index_bytes`] but the chunks are never persisted — used by the
/// compiled-in handbook, which re-indexes from the kernel image at boot.
pub fn index_bytes_ephemeral(path_label: &[u8], data: &[u8]) {
    index_bytes_impl(path_label, data, true, false);
}

fn index_bytes_impl(path_label: &[u8], data: &[u8], ephemeral: bool, by_script: bool) {
    if data.is_empty() {
        return;
    }
    let path_len = path_label.len().min(CHUNK_PATH_LEN) as u8;
    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    unsafe {
        let count = &mut *STORE.count.get();
        let chunks = &mut *STORE.chunks.get();
        // Splitting itself lives in the pure leaf `rag_chunker::ChunkSpans`
        // (2026-10-26) so build.rs chunks the handbook bit-identically for
        // the precomputed index blob; only the store mutation stays here.
        let mut spans = ChunkSpans::new(data);
        let mut last_same_path: Option<usize> = None;
        while let Some((start, end)) = spans.next_span() {
            if *count >= MAX_CHUNKS {
                break;
            }
            let current_idx = *count;
            let text_len = u16::try_from((end - start).min(CHUNK_TEXT_LEN)).unwrap_or(u16::MAX);
            {
                let chunk = &mut chunks[current_idx];
                *chunk = RagChunk::empty();
                chunk.text[..text_len as usize]
                    .copy_from_slice(&data[start..start + text_len as usize]);
                chunk.text_len = text_len;
                chunk.path[..path_len as usize].copy_from_slice(&path_label[..path_len as usize]);
                chunk.path_len = path_len;
                chunk.ephemeral = ephemeral;
                chunk.by_script = by_script;
                refresh_chunk_derived(chunk);
            }
            if let Some(prev_idx) = last_same_path {
                chunks[prev_idx].next_same_path = current_idx as u16;
                chunks[current_idx].prev_same_path = prev_idx as u16;
            }
            last_same_path = Some(current_idx);
            *count += 1;
        }
    }
    STORE.release();
}

/// Read `path` from the kernel filesystem and add its content to the index.
/// Returns `true` when at least one new chunk was inserted.
pub fn build_from_file(path: &str) -> bool {
    // Python reaches this without a console gate (`fs acl`, 2026-12-25).
    if !crate::kernel::fs_acl::read_allowed(path) {
        return false;
    }
    let mut buf = [0u8; FILE_READ_MAX];
    match fs::read_file_path(path, &mut buf) {
        Ok(0) | Err(_) => false,
        Ok(n) => {
            let before = chunk_count();
            index_bytes(path.as_bytes(), &buf[..n]);
            let grew = chunk_count() > before;
            if grew {
                kg_rebuild();
            }
            grew
        }
    }
}

// ── Scoring ───────────────────────────────────────────────────────────────────

fn score_chunk(
    chunk: &RagChunk,
    terms: &[[u8; TERM_MAX_LEN]; MAX_QUERY_TERMS],
    term_lens: &[usize; MAX_QUERY_TERMS],
    term_count: usize,
    query_vector: &[i16; VECTOR_DIM],
    query_norm: u16,
) -> u32 {
    let text = &chunk.text[..chunk.text_len as usize];
    let mut keyword_total = 0u32;
    let mut distinct_terms = 0u32;
    let norm = u32::from(chunk.text_len).max(1);
    for t in 0..term_count {
        if term_lens[t] == 0 {
            continue;
        }
        let needle = &terms[t][..term_lens[t]];
        let hits = count_occurrences(text, needle);
        if hits > 0 {
            distinct_terms += 1;
            let contrib = hits
                .saturating_mul(256)
                .saturating_mul(CHUNK_TEXT_LEN as u32)
                / norm;
            keyword_total = keyword_total.saturating_add(contrib);
        }
    }
    // Term-coverage boost (2026-09-06): a chunk matching MORE DISTINCT query
    // terms beats one repeating a single term — "how to verify a model"
    // must rank the `llm verify` passage over generic command lists that
    // merely repeat "model".  distinct==1 keeps the historical score.
    let vector_total = vector_similarity(query_vector, query_norm, chunk);
    let raw = keyword_total
        .saturating_mul(4)
        .saturating_mul(distinct_terms.max(1))
        .saturating_add(vector_total);
    // Handbook demotion (2026-09-11): once the operator HANDBOOK.md was
    // compiled in, the compiled-in corpus (~430 chunks) crowded user
    // `rag build` docs out of the top-K — a generic board query returned
    // 5/6 handbook hits.  Demote /handbook/ chunks by 25% so user content
    // wins near-ties while the handbook still answers questions only it
    // covers.  Marginal 1-3 point handbook hits divide to 0 and drop out
    // entirely (desired).  Uniform across `handbook search` candidates
    // (all /handbook/), so relative order there is unchanged.
    if chunk.path[..chunk.path_len as usize].starts_with(HANDBOOK_PATH_PREFIX) {
        raw.saturating_mul(3) / 4
    } else {
        raw
    }
}

// ── Retrieval ─────────────────────────────────────────────────────────────────

/// Retrieve indices of the top-`k` chunks that best match `query_bytes`.
/// `k` is clamped to `MAX_TOP_K`. Returns the number of results written.
pub fn query(query_bytes: &[u8], k: usize, out: &mut [usize; MAX_TOP_K]) -> usize {
    let mut terms = [[0u8; TERM_MAX_LEN]; MAX_QUERY_TERMS];
    let mut term_lens = [0usize; MAX_QUERY_TERMS];
    let term_count = tokenize(query_bytes, &mut terms, &mut term_lens);
    if term_count == 0 {
        return 0;
    }
    let mut query_vector = [0i16; VECTOR_DIM];
    let query_norm = embed_bytes(query_bytes, &mut query_vector);
    let k = k.min(MAX_TOP_K);
    let mut scores = [0u32; MAX_TOP_K];
    let mut n_out = 0usize;

    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    let n_out = unsafe {
        let count = *STORE.count.get();
        let chunks = &*STORE.chunks.get();
        for (i, item) in chunks.iter().enumerate().take(count) {
            let sc = score_chunk(
                item,
                &terms,
                &term_lens,
                term_count,
                &query_vector,
                query_norm,
            );
            if sc == 0 {
                continue;
            }
            if n_out < k {
                out[n_out] = i;
                scores[n_out] = sc;
                n_out += 1;
                let mut j = n_out - 1;
                while j > 0 && scores[j] > scores[j - 1] {
                    scores.swap(j, j - 1);
                    out.swap(j, j - 1);
                    j -= 1;
                }
            } else if sc > scores[k - 1] {
                out[k - 1] = i;
                scores[k - 1] = sc;
                let mut j = k - 1;
                while j > 0 && scores[j] > scores[j - 1] {
                    scores.swap(j, j - 1);
                    out.swap(j, j - 1);
                    j -= 1;
                }
            }
        }
        n_out
    };
    STORE.release();
    n_out
}

fn push_unique_index(out: &mut [usize; MAX_TOP_K], n_out: &mut usize, limit: usize, idx: usize) {
    if *n_out >= limit || out[..*n_out].contains(&idx) {
        return;
    }
    out[*n_out] = idx;
    *n_out += 1;
}

/// Retrieve hybrid matches expanded with same-document graph neighbors.
pub fn query_graph(query_bytes: &[u8], k: usize, out: &mut [usize; MAX_TOP_K]) -> usize {
    let limit = k.min(MAX_TOP_K);
    let mut seeds = [0usize; MAX_TOP_K];
    let seed_count = query(query_bytes, limit, &mut seeds);
    if seed_count == 0 {
        return 0;
    }

    let mut n_out = 0usize;
    for &idx in &seeds[..seed_count] {
        push_unique_index(out, &mut n_out, limit, idx);
    }
    if n_out >= limit {
        return n_out;
    }

    // Tier 2: knowledge-graph expansion (one entity hop), if a graph exists.
    // Empty/absent KG ⇒ this is a no-op and behavior is identical to today.
    {
        let kg_seeds: Vec<u16> = seeds[..seed_count].iter().map(|&i| i as u16).collect();
        let g = KG.lock();
        if let Some(csr) = &g.csr {
            let expanded = rag_kg::expand_seeds(csr, g.chunk_count, &kg_seeds, limit - n_out);
            drop(g);
            for c in expanded {
                push_unique_index(out, &mut n_out, limit, c as usize);
            }
        }
    }
    if n_out >= limit {
        return n_out;
    }

    // Tier 3 (fallback): same-document prev/next adjacency walk.
    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    unsafe {
        let count = *STORE.count.get();
        let chunks = &*STORE.chunks.get();
        for &seed in &seeds[..seed_count] {
            if seed >= count || n_out >= limit {
                break;
            }

            let mut prev = chunks[seed].prev_same_path;
            let mut hops = 0usize;
            while prev != INVALID_CHUNK_LINK && hops < GRAPH_HOPS && n_out < limit {
                push_unique_index(out, &mut n_out, limit, prev as usize);
                prev = chunks[prev as usize].prev_same_path;
                hops += 1;
            }

            let mut next = chunks[seed].next_same_path;
            let mut hops = 0usize;
            while next != INVALID_CHUNK_LINK && hops < GRAPH_HOPS && n_out < limit {
                push_unique_index(out, &mut n_out, limit, next as usize);
                next = chunks[next as usize].next_same_path;
                hops += 1;
            }
        }
    }
    STORE.release();
    n_out
}

/// Retrieve context text for `query_bytes` (top-`k` chunks joined by `\n`)
/// into `out`. Returns the number of bytes written.
pub fn retrieve_context(query_bytes: &[u8], k: usize, out: &mut [u8]) -> usize {
    let mut indices = [0usize; MAX_TOP_K];
    let n = query_graph(query_bytes, k, &mut indices);
    if n == 0 {
        return 0;
    }
    let mut pos = 0usize;
    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    unsafe {
        let chunks = &*STORE.chunks.get();
        for &idx in &indices[..n] {
            let chunk = &chunks[idx];
            let text_len = chunk.text_len as usize;
            if pos + text_len + 1 > out.len() {
                break;
            }
            out[pos..pos + text_len].copy_from_slice(&chunk.text[..text_len]);
            pos += text_len;
            out[pos] = b'\n';
            pos += 1;
        }
    }
    STORE.release();
    pos
}

/// Copy the path label of chunk `idx` into `out`. Returns bytes written.
pub fn chunk_path(idx: usize, out: &mut [u8]) -> usize {
    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    let n = unsafe {
        let count = *STORE.count.get();
        if idx >= count {
            0
        } else {
            let chunks = &*STORE.chunks.get();
            let chunk = &chunks[idx];
            let len = chunk.path_len as usize;
            let copy = len.min(out.len());
            out[..copy].copy_from_slice(&chunk.path[..copy]);
            copy
        }
    };
    STORE.release();
    n
}

/// Copy the text of chunk `idx` into `out`. Returns bytes written.
pub fn chunk_text(idx: usize, out: &mut [u8]) -> usize {
    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    let n = unsafe {
        let count = *STORE.count.get();
        if idx >= count {
            0
        } else {
            let chunks = &*STORE.chunks.get();
            let chunk = &chunks[idx];
            let len = chunk.text_len as usize;
            let copy = len.min(out.len());
            out[..copy].copy_from_slice(&chunk.text[..copy]);
            copy
        }
    };
    STORE.release();
    n
}

// ── Persistence ───────────────────────────────────────────────────────────────

/// Serialise the in-memory index to `/etc/agentic/rag-index.bin`.
/// Handbook chunks are NEVER written: they are rebuilt from the kernel
/// image at boot (see `HANDBOOK_PATH_PREFIX`), so persisting them only
/// risks restoring stale text over a newer build.
///
/// For the operator: what a script put in stays out, or a planted document
/// would come back at every boot (2026-12-24).  `rag.save()` of a script
/// writes its own chunks too.
pub fn save_index() -> bool {
    save_index_of(false)
}

fn save_index_of(scripts_too: bool) -> bool {
    let mut buf: Vec<u8> = Vec::with_capacity(INDEX_HEADER_SIZE + MAX_CHUNKS * CHUNK_SERIAL_SIZE);

    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    unsafe {
        let count = *STORE.count.get();
        let chunks = &*STORE.chunks.get();
        let is_persistable = |c: &RagChunk| {
            !(c.ephemeral
                || c.by_script && !scripts_too
                || c.path_len as usize >= HANDBOOK_PATH_PREFIX.len()
                    && c.path[..HANDBOOK_PATH_PREFIX.len()] == *HANDBOOK_PATH_PREFIX)
        };
        let saved = (0..count.min(MAX_CHUNKS))
            .filter(|&i| is_persistable(&chunks[i]))
            .count();
        buf.extend_from_slice(&INDEX_MAGIC);
        buf.push(INDEX_VERSION);
        let count16 = saved as u16;
        buf.push((count16 >> 8) as u8);
        buf.push(count16 as u8);
        for item in chunks.iter().take(count.min(MAX_CHUNKS)) {
            let c = item;
            if !is_persistable(c) {
                continue;
            }
            buf.push(c.path_len);
            buf.extend_from_slice(&c.path);
            buf.push((c.text_len >> 8) as u8);
            buf.push(c.text_len as u8);
            buf.extend_from_slice(&c.text);
        }
    }
    STORE.release();

    fs::upsert_file_path(RAG_INDEX_PATH, &buf).is_ok()
}

/// Restore the index from `/etc/agentic/rag-index.bin`.
pub fn load_index() -> bool {
    if !matches!(fs::resolve_path(RAG_INDEX_PATH), Ok(Some(_))) {
        return false;
    }

    let max_size = INDEX_HEADER_SIZE + MAX_CHUNKS * CHUNK_SERIAL_SIZE;
    let mut buf: Vec<u8> = alloc::vec![0; max_size];

    let Ok(n) = fs::read_file_path(RAG_INDEX_PATH, &mut buf) else {
        return false;
    };
    if n < INDEX_HEADER_SIZE {
        return false;
    }
    if buf[0..4] != INDEX_MAGIC {
        return false;
    }
    if buf[4] != INDEX_VERSION {
        return false;
    }

    let count = (((buf[5] as usize) << 8) | buf[6] as usize).min(MAX_CHUNKS);
    let needed = INDEX_HEADER_SIZE + count * CHUNK_SERIAL_SIZE;
    if n < needed {
        return false;
    }

    let mut pos = INDEX_HEADER_SIZE;
    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    unsafe {
        let store_count = &mut *STORE.count.get();
        let chunks = &mut *STORE.chunks.get();
        let mut out_idx = 0usize;
        for _ in 0..count {
            let path_len = buf[pos].min(CHUNK_PATH_LEN as u8);
            pos += 1;
            let path: [u8; CHUNK_PATH_LEN] = buf[pos..pos + CHUNK_PATH_LEN].try_into().unwrap();
            pos += CHUNK_PATH_LEN;
            let text_len =
                ((u16::from(buf[pos]) << 8) | u16::from(buf[pos + 1])).min(CHUNK_TEXT_LEN as u16);
            pos += 2;
            let text: [u8; CHUNK_TEXT_LEN] = buf[pos..pos + CHUNK_TEXT_LEN].try_into().unwrap();
            pos += CHUNK_TEXT_LEN;
            // Never restore handbook chunks, even from saves written before
            // the ephemeral flag existed — the kernel image is the only
            // source of truth for handbook text (HANDBOOK_PATH_PREFIX).
            if path_len as usize >= HANDBOOK_PATH_PREFIX.len()
                && path[..HANDBOOK_PATH_PREFIX.len()] == *HANDBOOK_PATH_PREFIX
            {
                continue;
            }
            if out_idx >= MAX_CHUNKS {
                break;
            }
            let chunk = &mut chunks[out_idx];
            *chunk = RagChunk::empty();
            // Clamp the on-disk length fields to the backing-array capacity.
            // They are later used to slice the fixed `path`/`text` arrays
            // (e.g. `chunk.text[..chunk.text_len]`), so an out-of-range value
            // from a corrupted or hostile index file would cause an OOB slice
            // panic on the next derive/boot.  (`index_bytes` already clamps
            // these on write; `load_index` was the outlier that did not.)
            chunk.path_len = path_len;
            chunk.path = path;
            chunk.text_len = text_len;
            chunk.text = text;
            out_idx += 1;
        }
        *store_count = out_idx;
        SCRIPT_REPLACED_INDEX.store(false, Ordering::Release);
        rebuild_derived_locked(*store_count, chunks);
    }
    STORE.release();
    kg_rebuild();
    true
}

/// Wipe the in-memory index (does not touch the on-disk file). Also wipes
/// the knowledge-graph entity table + expansion graph and resets the
/// expansion mode to `Det`.
pub fn clear_index() {
    SCRIPT_REPLACED_INDEX.store(false, Ordering::Release);
    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    unsafe {
        *STORE.count.get() = 0;
    }
    STORE.release();
    kg_clear();
}

/// A script emptied or reloaded the index: the operator's content is gone
/// from RAM.
static SCRIPT_REPLACED_INDEX: AtomicBool = AtomicBool::new(false);

/// Take out what scripts indexed (interpreter reset, 2026-12-24, app medical
/// access): a planted document must not answer a later app's question, and an
/// app's text must not answer a later script's.  The operator's chunks and
/// the handbook stay.
///
/// `true` = a script had emptied or reloaded the index as a whole, and it is
/// now empty: the caller loads the saved index and the handbook again.
///
/// The operator then loses more than the script's: "as a whole" includes
/// what the operator indexed AFTER the script's clear or load and did not
/// save.  Loading replaces the index, so keeping those chunks would need a
/// merge with the saved ones (left as it is, review 2026-12-24).
///
/// The knowledge graph is made again from the texts that stay: links the
/// language model had added to it are lost, the operator's too.
///
/// What a script stored with `rag.save()` is in the saved index file, like
/// any file it wrote; that is not undone here.
pub fn forget_script_chunks() -> bool {
    let replaced = SCRIPT_REPLACED_INDEX.swap(false, Ordering::AcqRel);
    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    let removed = unsafe {
        let count = &mut *STORE.count.get();
        let chunks = &mut *STORE.chunks.get();
        let old = *count;
        let mut kept = 0usize;
        for i in 0..old {
            if replaced || chunks[i].by_script {
                continue;
            }
            if kept != i {
                chunks[kept] = chunks[i];
            }
            kept += 1;
        }
        for c in &mut chunks[kept..old] {
            *c = RagChunk::empty();
        }
        if kept != old {
            // Links are indices.  The embeddings moved with their chunks.
            for i in 0..kept {
                chunks[i].prev_same_path = INVALID_CHUNK_LINK;
                chunks[i].next_same_path = INVALID_CHUNK_LINK;
                if i > 0 && same_path(&chunks[i - 1], &chunks[i]) {
                    chunks[i - 1].next_same_path = u16::try_from(i).unwrap_or(INVALID_CHUNK_LINK);
                    chunks[i].prev_same_path = u16::try_from(i - 1).unwrap_or(INVALID_CHUNK_LINK);
                }
            }
        }
        *count = kept;
        old - kept
    };
    STORE.release();
    if replaced {
        kg_clear();
    } else if removed > 0 {
        // The graph names chunks by index and holds words of their texts.
        kg_rebuild();
    }
    replaced
}

/// Return the number of chunks currently in the in-memory index.
pub fn chunk_count() -> usize {
    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    let n = unsafe { *STORE.count.get() };
    STORE.release();
    n
}

/// True when at least one chunk carries a path starting with `prefix`.
/// Used by the handbook boot hook to test for ITS OWN chunks rather than
/// "any chunks" — a restored user index must not suppress the handbook
/// re-index (2026-09-06 stale-save incident).
pub fn has_path_prefix(prefix: &[u8]) -> bool {
    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    let found = unsafe {
        let count = *STORE.count.get();
        let chunks = &*STORE.chunks.get();
        (0..count).any(|i| {
            let c = &chunks[i];
            c.path_len as usize >= prefix.len() && c.path[..prefix.len()] == *prefix
        })
    };
    STORE.release();
    found
}

/// Copy the hashed embedding of chunk `idx` into `out` (first
/// `min(out.len(), VECTOR_DIM)` lanes written). Returns lanes written.
/// Primarily for the host parity test that compares the precomputed blob
/// against live indexing.
pub fn chunk_vector(idx: usize, out: &mut [i16]) -> usize {
    STORE.acquire();
    // SAFETY: STORE is held (acquire above, release below); the UnsafeCell
    // fields are only dereferenced under this lock anywhere in the module.
    let n = unsafe {
        let count = *STORE.count.get();
        if idx >= count {
            0
        } else {
            let chunks = &*STORE.chunks.get();
            let copy = out.len().min(VECTOR_DIM);
            out[..copy].copy_from_slice(&chunks[idx].vector[..copy]);
            copy
        }
    };
    STORE.release();
    n
}

// ── Precomputed handbook blob (build-time index) ─────────────────────────────
//
// 2026-10-26: `handbook::ensure_indexed` used to chunk + embed every topic
// and HANDBOOK.md at each boot.  That work is deterministic, so build.rs now
// runs the SAME pure splitter/embedder (`rag_chunker`) over the SAME sources
// (`handbook_data`) and ships the result as `handbook_index.bin` inside the
// kernel image; boot bulk-loads it here.  The header's FNV-1a source hash is
// recomputed from the live compiled-in sources, so a blob that does not match
// the running binary is rejected and the caller falls back to live indexing —
// skew can never serve stale handbook text (the 2026-09-06 stale-save
// incident class).

/// Expected source hash for the precomputed handbook blob, recomputed from
/// the live `handbook_data` sources in canonical order.
fn handbook_source_hash() -> u32 {
    let mut h = rag_chunker::SOURCE_HASH_BASIS;
    handbook_data::for_each_source_doc(|path, body| {
        h = rag_chunker::source_hash_fold(h, path.as_bytes(), body.as_bytes());
    });
    h
}

/// Bulk-load the build-time precomputed handbook index blob
/// (`handbook::HANDBOOK_INDEX_BLOB`) into the store.  The records are
/// appended at the current store end with `ephemeral = true` (never
/// persisted, like live-indexed handbook chunks) and same-path adjacency
/// links are rebuilt.  Validates magic, version, count against `MAX_CHUNKS`
/// and store headroom, per-record length fields, and the source hash against
/// the live compiled-in handbook.  Returns `false` on ANY validation
/// failure with the store untouched — the caller then falls back to live
/// indexing, so a bad blob can never break boot.
pub fn load_precomputed_handbook(blob: &[u8]) -> bool {
    if blob.len() < rag_chunker::BLOB_HEADER_SIZE {
        return false;
    }
    if blob[0..4] != rag_chunker::BLOB_MAGIC {
        return false;
    }
    if blob[4] != rag_chunker::BLOB_VERSION {
        return false;
    }
    let count = (usize::from(blob[5]) << 8) | usize::from(blob[6]);
    if count > MAX_CHUNKS {
        return false;
    }
    let needed = rag_chunker::BLOB_HEADER_SIZE + count * rag_chunker::BLOB_RECORD_SIZE;
    if blob.len() < needed {
        return false;
    }
    let blob_hash = u32::from_be_bytes([blob[7], blob[8], blob[9], blob[10]]);
    if blob_hash != handbook_source_hash() {
        return false;
    }
    // Validate every record's length fields BEFORE touching the store, so a
    // malformed blob leaves the index untouched (the bool contract).
    for i in 0..count {
        let rec = rag_chunker::BLOB_HEADER_SIZE + i * rag_chunker::BLOB_RECORD_SIZE;
        let path_len = usize::from(blob[rec]);
        let text_len_pos = rec + 1 + rag_chunker::BLOB_PATH_LEN;
        let text_len = (usize::from(blob[text_len_pos]) << 8) | usize::from(blob[text_len_pos + 1]);
        if path_len > rag_chunker::BLOB_PATH_LEN || text_len > CHUNK_TEXT_LEN {
            return false;
        }
    }

    STORE.acquire();
    // SAFETY: STORE is held (acquire above, release below); the UnsafeCell
    // fields are only dereferenced under this lock anywhere in the module.
    let loaded = unsafe {
        let store_count = &mut *STORE.count.get();
        let chunks = &mut *STORE.chunks.get();
        if *store_count + count > MAX_CHUNKS {
            false
        } else {
            for i in 0..count {
                let rec = rag_chunker::BLOB_HEADER_SIZE + i * rag_chunker::BLOB_RECORD_SIZE;
                let mut pos = rec;
                let path_len = usize::from(blob[pos]);
                pos += 1;
                let path = &blob[pos..pos + rag_chunker::BLOB_PATH_LEN];
                pos += rag_chunker::BLOB_PATH_LEN;
                let text_len = usize::from(u16::from_be_bytes([blob[pos], blob[pos + 1]]));
                pos += 2;
                let text = &blob[pos..pos + CHUNK_TEXT_LEN];
                pos += CHUNK_TEXT_LEN;
                let chunk = &mut chunks[*store_count + i];
                *chunk = RagChunk::empty();
                // Both length fields were validated against the fixed field
                // widths above, so these conversions cannot fail.
                chunk.path_len = u8::try_from(path_len).expect("validated <= BLOB_PATH_LEN");
                chunk.path[..path_len].copy_from_slice(&path[..path_len]);
                chunk.text_len = u16::try_from(text_len).expect("validated <= CHUNK_TEXT_LEN");
                chunk.text[..text_len].copy_from_slice(&text[..text_len]);
                for lane in &mut chunk.vector {
                    *lane = i16::from_be_bytes([blob[pos], blob[pos + 1]]);
                    pos += 2;
                }
                chunk.vector_norm = u16::from_be_bytes([blob[pos], blob[pos + 1]]);
                chunk.ephemeral = true;
            }
            *store_count += count;
            // Rebuild same-path adjacency links across the whole store (the
            // appended range was zero-initialised above; pre-existing links
            // are consistent, so the pass is idempotent).  Vectors are NOT
            // re-embedded — they came from the blob bit-identically.
            let total = *store_count;
            for i in 1..total {
                if same_path(&chunks[i - 1], &chunks[i]) {
                    // count <= MAX_CHUNKS (2048) << u16::MAX, so these fit.
                    chunks[i - 1].next_same_path = u16::try_from(i).expect("count <= MAX_CHUNKS");
                    chunks[i].prev_same_path = u16::try_from(i - 1).expect("count <= MAX_CHUNKS");
                }
            }
            true
        }
    };
    STORE.release();
    loaded
}

// ── Knowledge graph (rag_kg glue) ───────────────────────────────────────────
//
// State lives behind a `spin::Mutex`, matching the precedent set by
// `agent_runtime::AGENT_RT` — unlike `STORE` (a fixed-size array behind a
// hand-rolled spinlock, chosen for its FFI-friendly `#[repr]`-free plain
// arrays), the KG state holds heap types (`Vec<Entity>`, `Option<Csr>`)
// that a `Mutex<T>` models directly without reaching for `UnsafeCell`.

struct KgState {
    entities: Vec<rag_kg::Entity>,
    mode: rag_kg::KgMode,
    csr: Option<crate::kernel::graph::Csr>,
    chunk_count: u16,
}

impl KgState {
    const fn new() -> Self {
        Self {
            entities: Vec::new(),
            mode: rag_kg::KgMode::Det,
            csr: None,
            chunk_count: 0,
        }
    }
}

static KG: Mutex<KgState> = Mutex::new(KgState::new());

fn kg_validators() -> rag_kg::CodeValidators {
    rag_kg::CodeValidators {
        loinc: omop::loinc_to_concept_id,
        icd10: omop::icd10cm_to_concept_id,
        snomed: omop::snomed_condition_to_concept_id,
        rxnorm: omop::rxnorm_to_concept_id,
        cpt: omop::cpt_to_concept_id,
    }
}

fn kg_rebuild_csr_locked(state: &mut KgState) {
    state.csr = rag_kg::build_expansion(&state.entities, state.chunk_count, state.mode).ok();
}

/// Recompute the deterministic entity table (and expansion graph) from the
/// current chunk store. Chunk texts are snapshotted as owned `String`s under
/// the `STORE` lock, then `extract_det` runs *outside* that lock (extraction
/// is O(chunks × tokens); holding the spinlock through it would stall every
/// other RAG reader/writer for the duration).
pub fn kg_rebuild() {
    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    let texts: Vec<String> = unsafe {
        let count = *STORE.count.get();
        let chunks = &*STORE.chunks.get();
        (0..count)
            .map(|i| {
                let c = &chunks[i];
                String::from_utf8_lossy(&c.text[..c.text_len as usize]).into_owned()
            })
            .collect()
    };
    STORE.release();

    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let entities = rag_kg::extract_det(&refs, &kg_validators());

    let mut g = KG.lock();
    g.entities = entities;
    g.chunk_count = refs.len().min(u16::MAX as usize) as u16;
    kg_rebuild_csr_locked(&mut g);
}

/// Wipe the knowledge-graph entity table and expansion graph, resetting the
/// expansion mode to `Det`. Does not touch the chunk store.
pub fn kg_clear() {
    let mut g = KG.lock();
    g.entities = Vec::new();
    g.csr = None;
    g.chunk_count = 0;
    g.mode = rag_kg::KgMode::Det;
}

/// Current expansion filter (`Det` admits only deterministic entities;
/// `Llm` admits everything).
pub fn kg_mode() -> rag_kg::KgMode {
    KG.lock().mode
}

/// Change the expansion filter and rebuild the expansion graph under it
/// (no re-extraction — the entity table itself is unchanged).
pub fn kg_set_mode(mode: rag_kg::KgMode) {
    let mut g = KG.lock();
    g.mode = mode;
    kg_rebuild_csr_locked(&mut g);
}

/// Number of entities currently in the knowledge-graph table.
pub fn kg_entity_count() -> usize {
    KG.lock().entities.len()
}

/// Whether an expansion graph is currently built (empty KG ⇒ `false`).
pub fn kg_graph_ready() -> bool {
    KG.lock().csr.is_some()
}

/// Owned clone of the current entity table, for `rag graph show`/`status`.
pub fn kg_entities_snapshot() -> Vec<rag_kg::Entity> {
    KG.lock().entities.clone()
}

/// Number of edges in the current expansion graph (0 when not built).
pub fn kg_edge_count() -> usize {
    KG.lock()
        .csr
        .as_ref()
        .map_or(0, |c| c.edge_count() as usize)
}

/// FNV-1a (offset basis `0x811c9dc5`, prime `0x01000193`) over every live
/// chunk's `(path_len, path, text_len, text)` in index order. Used as the
/// staleness guard between the KG file and the live chunk store.
pub fn kg_store_hash() -> u32 {
    fn fold(mut h: u32, bytes: &[u8]) -> u32 {
        for &b in bytes {
            h ^= u32::from(b);
            h = h.wrapping_mul(16_777_619);
        }
        h
    }

    let mut h = 0x811c_9dc5_u32;
    STORE.acquire();
    // Safety: the RagStore spinlock is held (acquire above); count/chunks are only touched under it.
    unsafe {
        let count = *STORE.count.get();
        let chunks = &*STORE.chunks.get();
        for item in chunks.iter().take(count) {
            let c = item;
            h = fold(h, &[c.path_len]);
            h = fold(h, &c.path[..c.path_len as usize]);
            h = fold(h, &c.text_len.to_le_bytes());
            h = fold(h, &c.text[..c.text_len as usize]);
        }
    }
    STORE.release();
    h
}

/// Persist the entity table + mode to `/etc/agentic/rag-kg.bin`, guarded by
/// the current store hash.
pub fn kg_save() -> bool {
    let (entities, mode, chunk_count) = {
        let g = KG.lock();
        (g.entities.clone(), g.mode, g.chunk_count)
    };
    let hash = kg_store_hash();
    let bytes = rag_kg::encode_kg(&entities, mode, chunk_count, hash);
    fs::upsert_file_path(RAG_KG_PATH, &bytes).is_ok()
}

/// Maximum encoded size of a KG file: header + `MAX_ENTITIES` worst-case
/// entities (`kind+source+concept_id+label_len+label+mention_count+128` mentions).
const KG_MAX_ENTITY_BYTES: usize = 1 + 1 + 8 + 1 + 48 + 1 + 128 * 2;
const KG_MAX_FILE_SIZE: usize = 4 + 1 + 1 + 2 + 2 + 4 + rag_kg::MAX_ENTITIES * KG_MAX_ENTITY_BYTES;

/// Restore the entity table + mode from `/etc/agentic/rag-kg.bin`. Refuses a
/// file whose chunk count or store hash no longer matches the live chunk
/// store (`"stale"`), distinct from a malformed file (`"corrupt"`) or an
/// unreadable/missing one (`"read"`).
pub fn kg_load() -> Result<(), &'static str> {
    if !matches!(fs::resolve_path(RAG_KG_PATH), Ok(Some(_))) {
        return Err("read");
    }
    let mut buf: Vec<u8> = alloc::vec![0; KG_MAX_FILE_SIZE];
    let n = fs::read_file_path(RAG_KG_PATH, &mut buf).map_err(|_| "read")?;

    let (entities, mode, file_chunk_count, store_hash) =
        rag_kg::decode_kg(&buf[..n]).map_err(|_| "corrupt")?;
    if file_chunk_count as usize != chunk_count() || store_hash != kg_store_hash() {
        return Err("stale");
    }

    let mut g = KG.lock();
    g.entities = entities;
    g.mode = mode;
    g.chunk_count = file_chunk_count;
    kg_rebuild_csr_locked(&mut g);
    Ok(())
}

/// Parse an LLM reply into candidate entities anchored at `chunk` and merge
/// them into the live table, then rebuild the expansion graph. Returns the
/// number of genuinely new entities added.
pub fn kg_merge_llm(reply: &str, chunk: u16) -> usize {
    let new = rag_kg::parse_llm_entities(reply, chunk);
    let mut g = KG.lock();
    let added = rag_kg::merge_entities(&mut g.entities, new);
    kg_rebuild_csr_locked(&mut g);
    added
}

/// Same as `kg_merge_llm`, but skips the CSR rebuild. For batch callers
/// (e.g. `rag graph extract`, which merges one chunk's entities at a time)
/// that want a single rebuild after the whole batch instead of one per
/// merge — pair with `kg_rebuild_csr()` once the batch is done.
pub fn kg_merge_llm_no_rebuild(reply: &str, chunk: u16) -> usize {
    let new = rag_kg::parse_llm_entities(reply, chunk);
    let mut g = KG.lock();
    rag_kg::merge_entities(&mut g.entities, new)
}

/// Rebuild the expansion graph (CSR) from the current entity table and
/// mode, without touching entities or mode. Public counterpart to the
/// locked `kg_rebuild_csr_locked` helper, for callers that just merged
/// entities via `kg_merge_llm_no_rebuild` and need to rebuild once.
pub fn kg_rebuild_csr() {
    let mut g = KG.lock();
    kg_rebuild_csr_locked(&mut g);
}

/// FFI: index raw text bytes under `path_ptr[0..path_len]`.
/// Returns the number of new chunks inserted, or a negative error code.
///
/// # Safety
/// `path_ptr` must point to `path_len` valid bytes. `data_ptr` must point to
/// `data_len` valid bytes when `data_len > 0`.
#[no_mangle]
pub unsafe extern "C" fn nexusai_rag_index_text(
    path_ptr: *const u8,
    path_len: u32,
    data_ptr: *const u8,
    data_len: u32,
) -> i32 {
    if path_ptr.is_null() || path_len == 0 || (data_len > 0 && data_ptr.is_null()) {
        return RAG_E_INVALID_ARG;
    }
    // Safety: caller contract — path_ptr/path_len name a valid read-only
    // buffer (null/empty checked above).
    let path = unsafe { core::slice::from_raw_parts(path_ptr, path_len as usize) };
    let data = if data_len == 0 {
        &[][..]
    } else {
        // Safety: caller contract — data_ptr/data_len likewise (non-null
        // when data_len > 0, checked above).
        unsafe { core::slice::from_raw_parts(data_ptr, data_len as usize) }
    };
    let before = chunk_count();
    index_bytes_impl(path, data, false, true);
    (chunk_count().saturating_sub(before)) as i32
}

unsafe fn ffi_query_common(
    query_ptr: *const u8,
    query_len: u32,
    k: u32,
    out_ptr: *mut u32,
    out_cap: u32,
    out_len: *mut u32,
    graph: bool,
) -> i32 {
    if query_ptr.is_null() || out_ptr.is_null() || out_len.is_null() {
        return RAG_E_INVALID_ARG;
    }
    // Safety: caller contract — query_ptr/query_len name a valid read-only
    // buffer (null checked above).
    let query_bytes = unsafe { core::slice::from_raw_parts(query_ptr, query_len as usize) };
    let mut indices = [0usize; MAX_TOP_K];
    let count = if graph {
        query_graph(query_bytes, k as usize, &mut indices)
    } else {
        query(query_bytes, k as usize, &mut indices)
    };
    // Safety: out_len is non-null/writable (checked above); out_ptr names
    // out_cap writable u32s and count <= out_cap is checked before writes.
    unsafe { *out_len = count as u32 };
    if count > out_cap as usize {
        return RAG_E_BUFFER_TOO_SMALL;
    }
    // Safety: out_ptr contract as above.
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, out_cap as usize) };
    for i in 0..count {
        out[i] = indices[i] as u32;
    }
    0
}

/// FFI: query the hybrid RAG index.
///
/// # Safety
/// `query_ptr` must point to `query_len` valid bytes. `out_ptr` must point to
/// `out_cap` writable `u32` items. `out_len` must point to writable memory.
#[no_mangle]
pub unsafe extern "C" fn nexusai_rag_query(
    query_ptr: *const u8,
    query_len: u32,
    k: u32,
    out_ptr: *mut u32,
    out_cap: u32,
    out_len: *mut u32,
) -> i32 {
    // Safety: forwards this fn's documented # Safety contract.
    unsafe { ffi_query_common(query_ptr, query_len, k, out_ptr, out_cap, out_len, false) }
}

/// FFI: query the hybrid RAG index with same-document graph expansion.
///
/// # Safety
/// `query_ptr` must point to `query_len` valid bytes. `out_ptr` must point to
/// `out_cap` writable `u32` items. `out_len` must point to writable memory.
#[no_mangle]
pub unsafe extern "C" fn nexusai_rag_query_graph(
    query_ptr: *const u8,
    query_len: u32,
    k: u32,
    out_ptr: *mut u32,
    out_cap: u32,
    out_len: *mut u32,
) -> i32 {
    // Safety: forwards this fn's documented # Safety contract.
    unsafe { ffi_query_common(query_ptr, query_len, k, out_ptr, out_cap, out_len, true) }
}

unsafe fn ffi_chunk_copy(
    idx: u32,
    out_ptr: *mut u8,
    out_cap: u32,
    out_len: *mut u32,
    path: bool,
) -> i32 {
    if out_ptr.is_null() || out_len.is_null() {
        return RAG_E_INVALID_ARG;
    }
    let idx = idx as usize;
    if idx >= chunk_count() {
        // Safety: out_len is non-null (checked above) and writable per the
        // caller contract.
        unsafe { *out_len = 0 };
        return RAG_E_NOT_FOUND;
    }

    let mut buf = [0u8; CHUNK_TEXT_LEN];
    let needed = if path {
        chunk_path(idx, &mut buf[..CHUNK_PATH_LEN])
    } else {
        chunk_text(idx, &mut buf)
    };
    // Safety: out_len/out_ptr contracts; needed <= out_cap checked before
    // the copy.
    unsafe { *out_len = needed as u32 };
    if needed > out_cap as usize {
        return RAG_E_BUFFER_TOO_SMALL;
    }
    // Safety: out_ptr names out_cap >= needed writable bytes.
    let out = unsafe { core::slice::from_raw_parts_mut(out_ptr, needed) };
    out.copy_from_slice(&buf[..needed]);
    0
}

/// FFI: copy a chunk path label into `out_ptr`.
///
/// # Safety
/// `out_ptr` must point to `out_cap` writable bytes. `out_len` must point to
/// writable memory.
#[no_mangle]
pub unsafe extern "C" fn nexusai_rag_chunk_path(
    idx: u32,
    out_ptr: *mut u8,
    out_cap: u32,
    out_len: *mut u32,
) -> i32 {
    // Safety: forwards this fn's documented # Safety contract.
    unsafe { ffi_chunk_copy(idx, out_ptr, out_cap, out_len, true) }
}

/// FFI: copy chunk text into `out_ptr`.
///
/// # Safety
/// `out_ptr` must point to `out_cap` writable bytes. `out_len` must point to
/// writable memory.
#[no_mangle]
pub unsafe extern "C" fn nexusai_rag_chunk_text(
    idx: u32,
    out_ptr: *mut u8,
    out_cap: u32,
    out_len: *mut u32,
) -> i32 {
    // Safety: forwards this fn's documented # Safety contract.
    unsafe { ffi_chunk_copy(idx, out_ptr, out_cap, out_len, false) }
}

/// FFI: clear the in-memory RAG index.
#[no_mangle]
pub unsafe extern "C" fn nexusai_rag_clear() {
    clear_index();
    SCRIPT_REPLACED_INDEX.store(true, Ordering::Release);
}

/// FFI: current chunk count in the RAG index.
#[no_mangle]
pub unsafe extern "C" fn nexusai_rag_count() -> u32 {
    chunk_count() as u32
}

/// FFI: persist the in-memory RAG index to disk. Returns 1 on success, 0 on failure.
#[no_mangle]
pub unsafe extern "C" fn nexusai_rag_save() -> i32 {
    i32::from(save_index_of(true))
}

/// FFI: restore the persisted RAG index from disk. Returns 1 on success, 0 on failure.
#[no_mangle]
pub unsafe extern "C" fn nexusai_rag_load() -> i32 {
    let ok = load_index();
    if ok {
        SCRIPT_REPLACED_INDEX.store(true, Ordering::Release);
    }
    i32::from(ok)
}
