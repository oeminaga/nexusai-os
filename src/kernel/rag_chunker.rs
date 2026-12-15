//! Pure chunk-splitting + lexical-embedding core shared by the in-kernel RAG
//! engine (`src/kernel/rag.rs`) and the build script (`build.rs`, which packs
//! the precomputed handbook index blob `handbook_index.bin`).
//!
//! Pure-leaf module (the `par_slot.rs` / `llm_stage_pack.rs` pattern):
//! core-only, no alloc, no spin, no `crate::` imports — so the SAME file
//! compiles inside the `no_std` kernel and inside the std `build.rs` via
//! `#[path]` inclusion.  No crate-level attributes on purpose: the file is
//! consumed as a module by both crates.
//!
//! 2026-10-26: boot-time handbook indexing moved to build time.  The chunker
//! and embedder here are bit-exact with the pre-refactor `rag.rs` code they
//! were moved out of; `rag::load_precomputed_handbook` guards blob/image
//! skew with [`source_hash_fold`] over the live handbook sources.

// ── Tunables (moved unchanged from rag.rs) ────────────────────────────────────

/// Maximum bytes of text stored per chunk.
pub const CHUNK_TEXT_LEN: usize = 256;
/// Overlap between successive chunks (bytes shared at the boundary).
pub const CHUNK_OVERLAP: usize = 48;
/// Dimensions of the deterministic hashed embedding attached to each chunk.
pub const VECTOR_DIM: usize = 24;
/// Maximum byte length of a single query term.
pub const TERM_MAX_LEN: usize = 32;
/// Weight of a whole-token feature in the hashed embedding.
pub const TOKEN_WEIGHT: i16 = 4;
/// Weight of a character n-gram feature in the hashed embedding.
pub const NGRAM_WEIGHT: i16 = 1;
/// Character n-gram length used for sub-token features.
pub const CHAR_NGRAM_LEN: usize = 3;

// ── Precomputed handbook blob format (writer: build.rs, loader: rag.rs) ──────

/// Blob magic: "RAGH" (RAG Handbook).
pub const BLOB_MAGIC: [u8; 4] = *b"RAGH";
/// Blob format version.
pub const BLOB_VERSION: u8 = 1;
/// Fixed path field width per record (matches `rag.rs` `CHUNK_PATH_LEN`).
pub const BLOB_PATH_LEN: usize = 64;
/// Header: magic(4) + version(1) + count u16 BE(2) + `source_hash` u32 BE(4).
pub const BLOB_HEADER_SIZE: usize = 4 + 1 + 2 + 4;
/// Per-chunk record: `path_len`(1) + path(64) + `text_len` u16 BE(2) +
/// text(256) + vector(24 × i16 BE = 48) + `vector_norm` u16 BE(2) = 373 bytes.
pub const BLOB_RECORD_SIZE: usize = 1 + BLOB_PATH_LEN + 2 + CHUNK_TEXT_LEN + VECTOR_DIM * 2 + 2;

/// FNV-1a prime (`0x01000193`).
const FNV_PRIME: u32 = 0x0100_0193;

/// FNV-1a offset basis (`0x811c9dc5`) for the blob source hash.
pub const SOURCE_HASH_BASIS: u32 = 0x811c_9dc5;

/// Fold one source document into the running FNV-1a source hash:
/// `path` bytes, a single `0x00` separator, then `body` bytes (case-sensitive,
/// unlike [`stable_hash`] — this is an exact-content skew guard, not a
/// retrieval feature).  Apply in canonical document order starting from
/// [`SOURCE_HASH_BASIS`]; the final value goes into the blob header and is
/// recomputed by the kernel loader from the live compiled-in sources.
pub fn source_hash_fold(mut h: u32, path: &[u8], body: &[u8]) -> u32 {
    for &b in path {
        h ^= u32::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h = h.wrapping_mul(FNV_PRIME); // the 0x00 separator (h ^= 0)
    for &b in body {
        h ^= u32::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// Total serialized size of a blob holding `count` chunk records.
pub const fn blob_size(count: usize) -> usize {
    BLOB_HEADER_SIZE + count * BLOB_RECORD_SIZE
}

// ── Byte helpers / embedder (moved unchanged from rag.rs) ────────────────────

// `inline(always)` is deliberate on these two byte predicates: they sit in
// the embedder's per-byte hot loop (moved verbatim from rag.rs).
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn to_lower(b: u8) -> u8 {
    b.to_ascii_lowercase()
}

#[allow(clippy::inline_always)]
#[inline(always)]
pub fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub fn stable_hash(bytes: &[u8]) -> u32 {
    let mut value = SOURCE_HASH_BASIS;
    for &b in bytes {
        value ^= u32::from(to_lower(b));
        value = value.wrapping_mul(FNV_PRIME);
    }
    value
}

pub fn add_vector_feature(vector: &mut [i16; VECTOR_DIM], feature: &[u8], weight: i16) {
    if feature.is_empty() {
        return;
    }
    let hash = stable_hash(feature);
    let slot = (hash as usize) % VECTOR_DIM;
    let delta = if (hash & 1) == 0 { weight } else { -weight };
    vector[slot] = vector[slot].saturating_add(delta);
}

pub fn embed_token(token: &[u8], vector: &mut [i16; VECTOR_DIM]) {
    if token.len() < 2 {
        return;
    }
    add_vector_feature(vector, token, TOKEN_WEIGHT);
    if token.len() >= CHAR_NGRAM_LEN {
        for start in 0..=token.len() - CHAR_NGRAM_LEN {
            add_vector_feature(vector, &token[start..start + CHAR_NGRAM_LEN], NGRAM_WEIGHT);
        }
    }
}

pub fn embed_bytes(input: &[u8], vector: &mut [i16; VECTOR_DIM]) -> u16 {
    for item in vector.iter_mut() {
        *item = 0;
    }

    let mut token = [0u8; TERM_MAX_LEN];
    let mut token_len = 0usize;
    for &b in input {
        if is_token_byte(b) {
            if token_len < TERM_MAX_LEN {
                token[token_len] = to_lower(b);
                token_len += 1;
            }
        } else if token_len > 0 {
            embed_token(&token[..token_len], vector);
            token_len = 0;
        }
    }
    if token_len > 0 {
        embed_token(&token[..token_len], vector);
    }

    let mut norm = 0u16;
    for &value in vector.iter() {
        norm = norm.saturating_add(value.unsigned_abs());
    }
    norm
}

// ── Chunk splitting ───────────────────────────────────────────────────────────

/// Pull-style splitter over one document body.  Each `next_span` returns the
/// `(start, end)` byte span of the next chunk; spans advance with
/// `CHUNK_OVERLAP` bytes of shared context at word boundaries, except at
/// Markdown-heading boundaries which split clean (no overlap).
///
/// Heading-aligned split (2026-09-06): when a Markdown heading starts inside
/// the back half of the window, split THERE and skip the overlap —
/// section-aligned chunks are self-contained for direct-answer display, and
/// heading keywords live inside the chunk they describe, which sharpens
/// retrieval ranking.  Fixed-window splits left passages starting mid-word
/// ("oops too, it is the model/sampling") on the board console.
pub struct ChunkSpans<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ChunkSpans<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Next `(start, end)` span, or `None` when the document is exhausted.
    pub fn next_span(&mut self) -> Option<(usize, usize)> {
        if self.pos >= self.data.len() {
            return None;
        }
        let data = self.data;
        let pos = self.pos;
        let raw_end = (pos + CHUNK_TEXT_LEN).min(data.len());
        let mut split = raw_end;
        let mut at_heading = false;
        if raw_end < data.len() {
            let boundary = pos + CHUNK_TEXT_LEN / 2;
            let mut k = boundary;
            while k + 2 < raw_end {
                if data[k] == b'\n' && data[k + 1] == b'#' {
                    split = k + 1;
                    at_heading = true;
                    break;
                }
                k += 1;
            }
            if !at_heading {
                let mut k = raw_end;
                while k > boundary {
                    k -= 1;
                    let b = data[k];
                    if b == b' ' || b == b'\n' || b == b'\r' || b == b'\t' {
                        split = k;
                        break;
                    }
                }
            }
        }

        if split >= data.len() {
            self.pos = data.len();
        } else {
            let next = if at_heading {
                split
            } else {
                split.saturating_sub(CHUNK_OVERLAP)
            };
            self.pos = if next > pos { next } else { split + 1 };
        }
        Some((pos, split))
    }
}

// ── Blob serialization (writer side; used by build.rs) ───────────────────────

/// One chunk record to serialize into the precomputed handbook blob.
pub struct ChunkRecord<'a> {
    pub path: &'a [u8],
    pub text: &'a [u8],
    pub vector: [i16; VECTOR_DIM],
    pub vector_norm: u16,
}

/// Build a record for one chunk span: path is truncated to `BLOB_PATH_LEN`,
/// text to `CHUNK_TEXT_LEN`, and the embedding is computed from the stored
/// (truncated) text — exactly what the kernel's `refresh_chunk_derived` does.
pub fn record_for_chunk<'a>(path: &'a [u8], text: &'a [u8]) -> ChunkRecord<'a> {
    let text = &text[..text.len().min(CHUNK_TEXT_LEN)];
    let mut vector = [0i16; VECTOR_DIM];
    let vector_norm = embed_bytes(text, &mut vector);
    ChunkRecord {
        path: &path[..path.len().min(BLOB_PATH_LEN)],
        text,
        vector,
        vector_norm,
    }
}

/// Serialize `source_hash` + `records` into `out` (caller-provided, no
/// alloc).  Path/text are clamped to the fixed field widths (matching what
/// the kernel loader accepts).  Returns the number of bytes written, or
/// `None` when `out` is too small or the record count exceeds the u16
/// header field.
pub fn write_blob(out: &mut [u8], source_hash: u32, records: &[ChunkRecord]) -> Option<usize> {
    let count = u16::try_from(records.len()).ok()?;
    let total = blob_size(records.len());
    if out.len() < total {
        return None;
    }
    out[0..4].copy_from_slice(&BLOB_MAGIC);
    out[4] = BLOB_VERSION;
    out[5..7].copy_from_slice(&count.to_be_bytes());
    out[7..11].copy_from_slice(&source_hash.to_be_bytes());
    let mut pos = BLOB_HEADER_SIZE;
    for rec in records {
        let path = &rec.path[..rec.path.len().min(BLOB_PATH_LEN)];
        out[pos] = u8::try_from(path.len()).unwrap_or(u8::MAX);
        pos += 1;
        out[pos..pos + BLOB_PATH_LEN].fill(0);
        out[pos..pos + path.len()].copy_from_slice(path);
        pos += BLOB_PATH_LEN;
        let text = &rec.text[..rec.text.len().min(CHUNK_TEXT_LEN)];
        let text_len = u16::try_from(text.len()).unwrap_or(u16::MAX);
        out[pos..pos + 2].copy_from_slice(&text_len.to_be_bytes());
        pos += 2;
        out[pos..pos + CHUNK_TEXT_LEN].fill(0);
        out[pos..pos + text.len()].copy_from_slice(text);
        pos += CHUNK_TEXT_LEN;
        for &v in &rec.vector {
            out[pos..pos + 2].copy_from_slice(&v.to_be_bytes());
            pos += 2;
        }
        out[pos..pos + 2].copy_from_slice(&rec.vector_norm.to_be_bytes());
        pos += 2;
    }
    Some(pos)
}
