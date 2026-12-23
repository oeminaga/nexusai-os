//! In-kernel GGUF reader for the LLM Track-2 path.
//!
//! Allowlist:
//!   - arch ∈ {llama, gemma2, phi3, qwen2}
//!   - quant: Q4_0 for weight tensors (transcoded exactly), plus Q4_1 and
//!     Q6_K (dequantize→requantize in `llm_gguf_pack` — they show up as
//!     `ffn_down` / `output.weight` / `token_embd.weight` in real Q4_0
//!     downloads); F32 for norm vectors. Everything else (Q5_K, Q8_0, …)
//!     is rejected.
//!   - tokenizer.ggml.model ∈ {llama, gpt2, qwen2}
//!
//! See spec §1b Track 2. Local execution keeps PHI on the device by construction;
//! there is NO runtime `validate_hipaa()` gate on this path. The feature
//! `llm-gguf-direct` is a build-time code-surface choice for operators who
//! prefer a smaller binary.

#![cfg(feature = "llm-gguf-direct")]
#![allow(dead_code)]

extern crate alloc;

use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use crate::kernel::llm_model_arch::{ActFn, ArchKind, ModelArch, NormKind, TokenizerKind};

pub const GGUF_MAGIC: &[u8; 4] = b"GGUF";
pub const GGUF_VERSION_SUPPORTED: u32 = 3;
pub const MAX_METADATA_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_TENSORS: u64 = 1024;
pub const MAX_NAME_BYTES: usize = 128;

pub const ALLOWED_ARCHES: &[&str] = &["llama", "gemma2", "phi3", "qwen2"];
pub const ALLOWED_QUANT_TYPE: u32 = 2; // GGML_TYPE_Q4_0
/// GGML_TYPE_F32. Accepted alongside Q4_0 in the tensor table because RMS-norm
/// tensors are stored unquantised in every real GGUF; the pack converter
/// (`llm_gguf_pack`) enforces the weight=Q4_0 / norm=F32 split per tensor.
pub const GGML_TYPE_F32: u32 = 0;
/// GGML_TYPE_Q4_1 — appears as `ffn_down.weight` in llama.cpp Q4_0 presets
/// (e.g. Llama 3.2). The pack converter dequantizes + requantizes it into
/// Q4_ROW32; the table parser only needs to not reject it.
pub const GGML_TYPE_Q4_1: u32 = 3;
/// GGML_TYPE_Q6_K — appears as `output.weight` (TinyLlama) and
/// `token_embd.weight` (Llama 3.2) in Q4_0 downloads. Same treatment as Q4_1.
pub const GGML_TYPE_Q6_K: u32 = 14;
pub const ALLOWED_TOKENIZER_MODELS: &[&str] = &["llama", "gpt2", "qwen2"];

#[derive(Debug, PartialEq, Eq)]
pub enum GgufError {
    BadMagic,
    UnsupportedVersion(u32),
    MetadataTooLarge(u64),
    TooManyTensors(u64),
    NameTooLong,
    UnsupportedArch(String),
    UnsupportedQuant(u32),
    UnsupportedTokenizer(String),
    Truncated,
    Alloc,
}

// ---------- Header ----------

pub struct GgufHeader {
    pub version: u32,
    pub tensor_count: u64,
    pub kv_count: u64,
}

pub fn parse_header(buf: &[u8]) -> Result<GgufHeader, GgufError> {
    if buf.len() < 24 {
        return Err(GgufError::Truncated);
    }
    if &buf[0..4] != GGUF_MAGIC {
        return Err(GgufError::BadMagic);
    }
    let version = u32::from_le_bytes(buf[4..8].try_into().unwrap());
    if version != GGUF_VERSION_SUPPORTED {
        return Err(GgufError::UnsupportedVersion(version));
    }
    let tensor_count = u64::from_le_bytes(buf[8..16].try_into().unwrap());
    let kv_count = u64::from_le_bytes(buf[16..24].try_into().unwrap());
    if tensor_count > MAX_TENSORS {
        return Err(GgufError::TooManyTensors(tensor_count));
    }
    // Approximate guard: each KV entry is at least 16 bytes (string_len + type
    // word + value). The real metadata size limit is also enforced byte-by-byte
    // during read_string.
    if kv_count > (MAX_METADATA_BYTES as u64 / 16) {
        return Err(GgufError::MetadataTooLarge(kv_count));
    }
    Ok(GgufHeader {
        version,
        tensor_count,
        kv_count,
    })
}

// ---------- Low-level GGUF value readers ----------

/// GGUF metadata value types (subset we support; see GGUF spec).
const GGUF_TYPE_U8: u32 = 0;
const GGUF_TYPE_I8: u32 = 1;
const GGUF_TYPE_U16: u32 = 2;
const GGUF_TYPE_I16: u32 = 3;
const GGUF_TYPE_U32: u32 = 4;
const GGUF_TYPE_I32: u32 = 5;
const GGUF_TYPE_F32: u32 = 6;
const GGUF_TYPE_BOOL: u32 = 7;
const GGUF_TYPE_STRING: u32 = 8;
const GGUF_TYPE_ARRAY: u32 = 9;
const GGUF_TYPE_U64: u32 = 10;
const GGUF_TYPE_I64: u32 = 11;
const GGUF_TYPE_F64: u32 = 12;

fn read_u32(buf: &[u8], p: &mut usize) -> Result<u32, GgufError> {
    if *p + 4 > buf.len() {
        return Err(GgufError::Truncated);
    }
    let v = u32::from_le_bytes(buf[*p..*p + 4].try_into().unwrap());
    *p += 4;
    Ok(v)
}

fn read_u64(buf: &[u8], p: &mut usize) -> Result<u64, GgufError> {
    if *p + 8 > buf.len() {
        return Err(GgufError::Truncated);
    }
    let v = u64::from_le_bytes(buf[*p..*p + 8].try_into().unwrap());
    *p += 8;
    Ok(v)
}

fn read_string(buf: &[u8], p: &mut usize) -> Result<String, GgufError> {
    let len = read_u64(buf, p)? as usize;
    if len > MAX_METADATA_BYTES {
        return Err(GgufError::MetadataTooLarge(len as u64));
    }
    if *p + len > buf.len() {
        return Err(GgufError::Truncated);
    }
    let s = core::str::from_utf8(&buf[*p..*p + len])
        .map_err(|_| GgufError::Truncated)?
        .to_owned();
    *p += len;
    Ok(s)
}

fn read_typed_string(buf: &[u8], p: &mut usize, ty: u32) -> Result<String, GgufError> {
    if ty != GGUF_TYPE_STRING {
        // For simplicity, only string typed values are converted to String;
        // mismatched types are a structural error since the allowlist keys
        // we care about (architecture, tokenizer.model) are spec'd as strings.
        return Err(GgufError::UnsupportedArch(alloc::format!(
            "type {} not string",
            ty
        )));
    }
    read_string(buf, p)
}

fn skip_value(buf: &[u8], p: &mut usize, ty: u32) -> Result<(), GgufError> {
    match ty {
        GGUF_TYPE_U8 | GGUF_TYPE_I8 | GGUF_TYPE_BOOL => {
            if *p + 1 > buf.len() {
                return Err(GgufError::Truncated);
            }
            *p += 1;
        }
        GGUF_TYPE_U16 | GGUF_TYPE_I16 => {
            if *p + 2 > buf.len() {
                return Err(GgufError::Truncated);
            }
            *p += 2;
        }
        GGUF_TYPE_U32 | GGUF_TYPE_I32 | GGUF_TYPE_F32 => {
            if *p + 4 > buf.len() {
                return Err(GgufError::Truncated);
            }
            *p += 4;
        }
        GGUF_TYPE_U64 | GGUF_TYPE_I64 | GGUF_TYPE_F64 => {
            if *p + 8 > buf.len() {
                return Err(GgufError::Truncated);
            }
            *p += 8;
        }
        GGUF_TYPE_STRING => {
            read_string(buf, p)?;
        }
        GGUF_TYPE_ARRAY => {
            let elem_ty = read_u32(buf, p)?;
            let count = read_u64(buf, p)? as usize;
            for _ in 0..count {
                skip_value(buf, p, elem_ty)?;
            }
        }
        _ => return Err(GgufError::Truncated),
    }
    if *p > buf.len() {
        return Err(GgufError::Truncated);
    }
    Ok(())
}

fn read_u32_value(buf: &[u8], p: &mut usize, ty: u32) -> Result<u32, GgufError> {
    match ty {
        GGUF_TYPE_U32 | GGUF_TYPE_I32 => read_u32(buf, p),
        GGUF_TYPE_U64 | GGUF_TYPE_I64 => Ok(read_u64(buf, p)? as u32),
        _ => {
            skip_value(buf, p, ty)?;
            Ok(0)
        }
    }
}

fn read_f32_value(buf: &[u8], p: &mut usize, ty: u32) -> Result<f32, GgufError> {
    match ty {
        GGUF_TYPE_F32 => {
            let v = read_u32(buf, p)?;
            Ok(f32::from_bits(v))
        }
        GGUF_TYPE_F64 => {
            let v = read_u64(buf, p)?;
            Ok(f64::from_bits(v) as f32)
        }
        _ => {
            skip_value(buf, p, ty)?;
            Ok(0.0)
        }
    }
}

// ---------- Metadata ----------

#[derive(Debug)]
pub struct GgufMetadata {
    pub arch: String,
    pub embedding_length: u32,
    pub head_count: u32,
    pub head_count_kv: u32,
    pub block_count: u32,
    pub context_length: u32,
    pub feed_forward_length: u32,
    pub rope_theta_x1000: u32,
    pub tokenizer_model: String,
    pub bos: u32,
    pub eos: u32,
    /// GGUF `general.alignment` — the tensor-data region starts at the end of
    /// the tensor table rounded up to this boundary. Defaults to 32 per the
    /// GGUF spec when the KV is absent.
    pub alignment: u32,
}

pub fn parse_metadata(buf: &[u8]) -> Result<GgufMetadata, GgufError> {
    parse_metadata_with_offset(buf).map(|(md, _)| md)
}

/// Parse the GGUF metadata block and return both the populated `GgufMetadata`
/// and the byte offset of the first byte *past* the last KV entry. The tensor
/// table immediately follows that offset on disk, so `parse_tensor_table`
/// uses this helper to find its starting point without re-parsing every
/// KV value.
pub fn parse_metadata_with_offset(buf: &[u8]) -> Result<(GgufMetadata, usize), GgufError> {
    let hdr = parse_header(buf)?;
    let mut p = 24_usize;
    let mut md = GgufMetadata {
        arch: String::new(),
        embedding_length: 0,
        head_count: 0,
        head_count_kv: 0,
        block_count: 0,
        context_length: 0,
        feed_forward_length: 0,
        rope_theta_x1000: 10_000_000,
        tokenizer_model: String::new(),
        bos: 1,
        eos: 2,
        alignment: 32,
    };
    for _ in 0..hdr.kv_count {
        let key = read_string(buf, &mut p)?;
        let value_type = read_u32(buf, &mut p)?;
        match key.as_str() {
            "general.architecture" => {
                md.arch = read_typed_string(buf, &mut p, value_type)?;
                if !ALLOWED_ARCHES.iter().any(|a| *a == md.arch) {
                    return Err(GgufError::UnsupportedArch(md.arch));
                }
            }
            "tokenizer.ggml.model" => {
                md.tokenizer_model = read_typed_string(buf, &mut p, value_type)?;
                // Validation deferred to end (allows the file to declare arch first).
            }
            // Generic numeric metadata — read into the right field, fall back
            // to skip. For simplicity, accept these keys for any arch.
            "llama.embedding_length"
            | "gemma2.embedding_length"
            | "phi3.embedding_length"
            | "qwen2.embedding_length" => {
                md.embedding_length = read_u32_value(buf, &mut p, value_type)?;
            }
            "llama.attention.head_count"
            | "gemma2.attention.head_count"
            | "phi3.attention.head_count"
            | "qwen2.attention.head_count" => {
                md.head_count = read_u32_value(buf, &mut p, value_type)?;
            }
            "llama.attention.head_count_kv"
            | "gemma2.attention.head_count_kv"
            | "phi3.attention.head_count_kv"
            | "qwen2.attention.head_count_kv" => {
                md.head_count_kv = read_u32_value(buf, &mut p, value_type)?;
            }
            "llama.block_count" | "gemma2.block_count" | "phi3.block_count"
            | "qwen2.block_count" => {
                md.block_count = read_u32_value(buf, &mut p, value_type)?;
            }
            "llama.context_length"
            | "gemma2.context_length"
            | "phi3.context_length"
            | "qwen2.context_length" => {
                md.context_length = read_u32_value(buf, &mut p, value_type)?;
            }
            "llama.feed_forward_length"
            | "gemma2.feed_forward_length"
            | "phi3.feed_forward_length"
            | "qwen2.feed_forward_length" => {
                md.feed_forward_length = read_u32_value(buf, &mut p, value_type)?;
            }
            "llama.rope.freq_base"
            | "gemma2.rope.freq_base"
            | "phi3.rope.freq_base"
            | "qwen2.rope.freq_base" => {
                let f = read_f32_value(buf, &mut p, value_type)?;
                md.rope_theta_x1000 = (f * 1000.0) as u32;
            }
            "tokenizer.ggml.bos_token_id" => {
                md.bos = read_u32_value(buf, &mut p, value_type)?;
            }
            "tokenizer.ggml.eos_token_id" => {
                md.eos = read_u32_value(buf, &mut p, value_type)?;
            }
            "general.alignment" => {
                md.alignment = read_u32_value(buf, &mut p, value_type)?;
            }
            _ => skip_value(buf, &mut p, value_type)?,
        }
    }
    if !ALLOWED_TOKENIZER_MODELS
        .iter()
        .any(|m| *m == md.tokenizer_model)
    {
        return Err(GgufError::UnsupportedTokenizer(md.tokenizer_model));
    }
    Ok((md, p))
}

// ---------- Tensor table ----------

/// One entry of the GGUF tensor table. Tensor data itself lives further into
/// the file at `data_offset` bytes past the start of the tensor-data region
/// (which follows the tensor table after an alignment-padded gap). We parse
/// only the table here; weight extraction is the caller's responsibility.
#[derive(Debug, PartialEq, Eq)]
pub struct GgufTensorEntry {
    pub name: String,
    pub n_dim: u32,
    /// Up to 4 dimensions per GGUF spec. Unused trailing slots are 0.
    pub shape: [u64; 4],
    pub ggml_type: u32,
    pub data_offset: u64,
}

/// Maximum tensor rank supported by GGUF (the on-disk format reserves room
/// for up to 4 dimensions per tensor).
const MAX_TENSOR_DIMS: u32 = 4;

/// Parse the tensor table that follows the metadata block. Re-runs the
/// header+metadata pass to find the starting byte offset, then reads
/// `tensor_count` entries. Each tensor entry is rejected if its name exceeds
/// `MAX_NAME_BYTES`, if its declared rank exceeds 4, or if its `ggml_type` is
/// outside the accepted set: Q4_0 (weights, transcoded exactly), Q4_1 / Q6_K
/// (weights, dequantize→requantize in `llm_gguf_pack`), and F32 (norm
/// vectors, stored unquantised in every real GGUF). Callers that extract
/// weights must re-check the per-tensor type for their role.
pub fn parse_tensor_table(buf: &[u8]) -> Result<Vec<GgufTensorEntry>, GgufError> {
    parse_tensor_table_with_offset(buf).map(|(entries, _)| entries)
}

/// Like `parse_tensor_table`, but also returns the byte offset of the first
/// byte *past* the last tensor-table entry. The tensor-data region starts at
/// that offset rounded up to the `general.alignment` boundary, so converters
/// need it to resolve each entry's `data_offset` into an absolute file offset.
pub fn parse_tensor_table_with_offset(
    buf: &[u8],
) -> Result<(Vec<GgufTensorEntry>, usize), GgufError> {
    let hdr = parse_header(buf)?;
    let (_md, mut p) = parse_metadata_with_offset(buf)?;

    let count_usize = hdr.tensor_count as usize;
    let mut out: Vec<GgufTensorEntry> = Vec::new();
    out.try_reserve_exact(count_usize)
        .map_err(|_| GgufError::Alloc)?;

    for _ in 0..hdr.tensor_count {
        // name (gguf_string): u64 len + UTF-8 bytes.
        let name_len = read_u64(buf, &mut p)? as usize;
        if name_len > MAX_NAME_BYTES {
            return Err(GgufError::NameTooLong);
        }
        if p + name_len > buf.len() {
            return Err(GgufError::Truncated);
        }
        let name = core::str::from_utf8(&buf[p..p + name_len])
            .map_err(|_| GgufError::Truncated)?
            .to_owned();
        p += name_len;

        // n_dim: u32 (spec: 1..=4)
        let n_dim = read_u32(buf, &mut p)?;
        if n_dim == 0 || n_dim > MAX_TENSOR_DIMS {
            return Err(GgufError::Truncated);
        }

        // shape: n_dim × u64. Unused trailing slots remain 0.
        let mut shape = [0_u64; 4];
        for i in 0..(n_dim as usize) {
            shape[i] = read_u64(buf, &mut p)?;
        }

        // ggml_type: u32 — F32 (norms), Q4_0 / Q4_1 / Q6_K (weights) only.
        let ggml_type = read_u32(buf, &mut p)?;
        if !matches!(
            ggml_type,
            GGML_TYPE_F32 | ALLOWED_QUANT_TYPE | GGML_TYPE_Q4_1 | GGML_TYPE_Q6_K
        ) {
            return Err(GgufError::UnsupportedQuant(ggml_type));
        }

        // data_offset: u64.
        let data_offset = read_u64(buf, &mut p)?;

        out.push(GgufTensorEntry {
            name,
            n_dim,
            shape,
            ggml_type,
            data_offset,
        });
    }
    Ok((out, p))
}

// ---------- Tokenizer KV arrays ----------

/// Tokenizer payload extracted from the GGUF metadata block. `parse_metadata`
/// deliberately skips these (potentially 100k+-entry) arrays; the pack
/// converter walks the KV block a second time via `parse_tokenizer_kv` to
/// collect them.
///
/// All fields default to empty when the corresponding KV is absent —
/// `tokenizer.ggml.scores`, `tokenizer.ggml.token_type`, and
/// `tokenizer.ggml.merges` are optional in the GGUF spec (SentencePiece
/// tokenizers carry no merges). `tokens` is effectively mandatory for any
/// downstream use; the converter rejects an empty table.
#[derive(Debug, Default, PartialEq)]
pub struct GgufTokenizerKv {
    /// `tokenizer.ggml.tokens` — piece text per token ID.
    pub tokens: Vec<String>,
    /// `tokenizer.ggml.scores` — BPE/SP piece scores (f32).
    pub scores: Vec<f32>,
    /// `tokenizer.ggml.token_type` — llama.cpp token kind per ID
    /// (1=NORMAL, 2=UNKNOWN, 3=CONTROL, 4=USER_DEFINED, 5=BYTE, 6=UNUSED).
    pub token_types: Vec<u32>,
    /// `tokenizer.ggml.merges` — raw merge rules, each `"left right"` where
    /// both sides are piece *text* (byte-level BPE never embeds a raw space
    /// in piece text, so the first space is always the separator).
    pub merges: Vec<String>,
}

/// Read a metadata value that must be an array of GGUF strings.
fn read_string_array(
    buf: &[u8],
    p: &mut usize,
    value_type: u32,
    key: &str,
) -> Result<Vec<String>, GgufError> {
    if value_type != GGUF_TYPE_ARRAY {
        return Err(GgufError::UnsupportedTokenizer(key.to_owned()));
    }
    let elem_ty = read_u32(buf, p)?;
    if elem_ty != GGUF_TYPE_STRING {
        return Err(GgufError::UnsupportedTokenizer(key.to_owned()));
    }
    let count = read_u64(buf, p)? as usize;
    // File-relative guard: each string element occupies at least 8 bytes
    // (u64 length prefix) on disk, so a count above buf.len()/8 can never
    // materialize. This replaces an earlier fixed MAX_METADATA_BYTES/8 cap
    // that rejected real models — Llama 3.2 ships ~280k merges, above the
    // old 131k-entry limit. The count still gates try_reserve below, so a
    // corrupt count in a huge file fails with Alloc rather than OOM-abort.
    if count > buf.len() / 8 {
        return Err(GgufError::MetadataTooLarge(count as u64));
    }
    let mut out: Vec<String> = Vec::new();
    out.try_reserve_exact(count).map_err(|_| GgufError::Alloc)?;
    for _ in 0..count {
        out.push(read_string(buf, p)?);
    }
    Ok(out)
}

/// Read a metadata value that must be an array of f32 (`...scores`).
fn read_f32_array(
    buf: &[u8],
    p: &mut usize,
    value_type: u32,
    key: &str,
) -> Result<Vec<f32>, GgufError> {
    if value_type != GGUF_TYPE_ARRAY {
        return Err(GgufError::UnsupportedTokenizer(key.to_owned()));
    }
    let elem_ty = read_u32(buf, p)?;
    if elem_ty != GGUF_TYPE_F32 {
        return Err(GgufError::UnsupportedTokenizer(key.to_owned()));
    }
    let count = read_u64(buf, p)? as usize;
    // File-relative guard (see read_string_array): each f32 element is
    // exactly 4 bytes on disk.
    if count > buf.len() / 4 {
        return Err(GgufError::MetadataTooLarge(count as u64));
    }
    let mut out: Vec<f32> = Vec::new();
    out.try_reserve_exact(count).map_err(|_| GgufError::Alloc)?;
    for _ in 0..count {
        out.push(f32::from_bits(read_u32(buf, p)?));
    }
    Ok(out)
}

/// Read a metadata value that must be an array of u32/i32 (`...token_type`).
fn read_u32_array(
    buf: &[u8],
    p: &mut usize,
    value_type: u32,
    key: &str,
) -> Result<Vec<u32>, GgufError> {
    if value_type != GGUF_TYPE_ARRAY {
        return Err(GgufError::UnsupportedTokenizer(key.to_owned()));
    }
    let elem_ty = read_u32(buf, p)?;
    if elem_ty != GGUF_TYPE_U32 && elem_ty != GGUF_TYPE_I32 {
        return Err(GgufError::UnsupportedTokenizer(key.to_owned()));
    }
    let count = read_u64(buf, p)? as usize;
    // File-relative guard (see read_string_array): each u32 element is
    // exactly 4 bytes on disk.
    if count > buf.len() / 4 {
        return Err(GgufError::MetadataTooLarge(count as u64));
    }
    let mut out: Vec<u32> = Vec::new();
    out.try_reserve_exact(count).map_err(|_| GgufError::Alloc)?;
    for _ in 0..count {
        out.push(read_u32(buf, p)?);
    }
    Ok(out)
}

/// Walk the metadata KV block and extract the tokenizer arrays
/// (`tokens` / `scores` / `token_type` / `merges`). Independent second pass
/// over the same bytes `parse_metadata` consumes — the KV walk is cheap
/// relative to the weight conversion that follows, and keeping the passes
/// separate avoids bloating `GgufMetadata` with 100k-entry arrays on code
/// paths that only need geometry.
pub fn parse_tokenizer_kv(buf: &[u8]) -> Result<GgufTokenizerKv, GgufError> {
    let hdr = parse_header(buf)?;
    let mut p = 24_usize;
    let mut out = GgufTokenizerKv::default();
    for _ in 0..hdr.kv_count {
        let key = read_string(buf, &mut p)?;
        let value_type = read_u32(buf, &mut p)?;
        match key.as_str() {
            "tokenizer.ggml.tokens" => {
                out.tokens = read_string_array(buf, &mut p, value_type, &key)?;
            }
            "tokenizer.ggml.scores" => {
                out.scores = read_f32_array(buf, &mut p, value_type, &key)?;
            }
            "tokenizer.ggml.token_type" => {
                out.token_types = read_u32_array(buf, &mut p, value_type, &key)?;
            }
            "tokenizer.ggml.merges" => {
                out.merges = read_string_array(buf, &mut p, value_type, &key)?;
            }
            _ => skip_value(buf, &mut p, value_type)?,
        }
    }
    Ok(out)
}

// ---------- Metadata → ModelArch translator ----------

/// Translate a parsed `GgufMetadata` block into the pack v2 `ModelArch`
/// descriptor used by the rest of the LLM stack. This is a pure function:
/// it does not validate the result — callers should run `arch.validate(...)`
/// once the dim/seq-len context is available.
///
/// Family-specific constants (SWA window, Gemma logit softcaps, etc.) match
/// the values baked into `tools/build_nxllm_pack.py` so that GGUF-loaded and
/// pack-v2-loaded versions of the same model produce byte-identical
/// `ModelArch` descriptors downstream.
pub fn metadata_to_model_arch(md: &GgufMetadata) -> ModelArch {
    let arch_kind = match md.arch.as_str() {
        "llama" => ArchKind::Llama,
        "gemma2" => ArchKind::Gemma2,
        "phi3" => ArchKind::Phi3,
        "qwen2" => ArchKind::Qwen2,
        // Unreachable in practice because `parse_metadata` already enforces
        // the arch allowlist. Defense-in-depth fallback to Llama.
        _ => ArchKind::Llama,
    };

    // Tuple is (act_fn, norm_kind, swa_window, swa_pattern, final_softcap_x1000,
    //          attn_softcap_x1000, tie_embeds).
    let (act_fn, norm_kind, swa_window, swa_pattern, final_softcap, attn_softcap, tie_embeds) =
        match arch_kind {
            ArchKind::Gemma2 => (
                ActFn::GeluTanh,
                NormKind::RmsnormGemma,
                4096_u32,
                0xAAAA_AAAA_u32,
                30_000_u32,
                50_000_u32,
                1_u32,
            ),
            ArchKind::Phi3 => (
                ActFn::Silu,
                NormKind::Rmsnorm,
                0_u32,
                0_u32,
                0_u32,
                0_u32,
                1_u32,
            ),
            // Qwen3 is unreachable like Olmoe below: on-device GGUF loading
            // does not allow "qwen3" (its QK-norm section is written
            // host-side by `tools/gguf_to_nxllm.py`).
            ArchKind::Qwen2 | ArchKind::Qwen3 => (
                ActFn::Silu,
                NormKind::Rmsnorm,
                0_u32,
                0_u32,
                0_u32,
                0_u32,
                1_u32,
            ),
            ArchKind::Llama => (
                ActFn::Silu,
                NormKind::Rmsnorm,
                0_u32,
                0_u32,
                0_u32,
                0_u32,
                0_u32,
            ),
            ArchKind::Gemma3 => (
                ActFn::GeluTanh,
                NormKind::RmsnormGemma,
                1024_u32,
                0xDF6D_B6DB_u32, // 5 local + 1 global, period 6
                0_u32,           // Gemma 3 dropped final_softcap on small variants
                0_u32,           // ...and attn_softcap (QK-norm replaces it)
                1_u32,
            ),
            // Unreachable: "bitnet" is not an allowed on-device GGUF arch
            // (packed host-side by `tools/pack_llm_v2.py`).
            ArchKind::BitNet => (
                ActFn::Relu2,
                NormKind::Rmsnorm,
                0_u32,
                0_u32,
                0_u32,
                0_u32,
                1_u32,
            ),
            // Unreachable: `parse_metadata`'s ALLOWED_ARCHES rejects "olmoe"
            // — MoE GGUF conversion is host-side only (`tools/gguf_to_nxllm.py`).
            ArchKind::Olmoe => (
                ActFn::Silu,
                NormKind::Rmsnorm,
                0_u32,
                0_u32,
                0_u32,
                0_u32,
                0_u32,
            ),
        };

    let tokenizer_kind = match md.tokenizer_model.as_str() {
        "llama" => match arch_kind {
            // Phi-3 uses the Llama-2 SentencePiece vocab; Gemma/Llama-1 fall
            // back to the Llama-1 SP variant. Distinguishing here lets the
            // tokenizer dispatch table downstream pick the right detokeniser.
            ArchKind::Phi3 => TokenizerKind::SpLlama2,
            _ => TokenizerKind::SpLlama1,
        },
        "gpt2" => TokenizerKind::HfBpeLlama3,
        "qwen2" => TokenizerKind::HfBpeQwen2,
        // Unreachable in practice — allowlist already enforced upstream.
        _ => TokenizerKind::SpLlama1,
    };

    let heads = md.head_count.max(1);
    let head_dim = md.embedding_length / heads;

    ModelArch {
        arch_kind: arch_kind as u32,
        act_fn: act_fn as u32,
        norm_kind: norm_kind as u32,
        rope_theta_x1000: md.rope_theta_x1000,
        rope_scaling_kind: 0,
        rope_scaling_factor_x1000: 0,
        swa_window,
        swa_pattern,
        tie_embeds,
        final_logit_softcap_x1000: final_softcap,
        attn_logit_softcap_x1000: attn_softcap,
        head_dim,
        // The GGUF file does not carry a `model_card_hash`; the pack-v2 builder
        // synthesises one from the model-card text. Callers that want a hash
        // here can populate it after the translator returns (e.g. from the
        // SHA-256 of the GGUF bytes), but the GGUF parser does not own that
        // contextual information.
        model_card_hash: 0,
        tokenizer_kind: tokenizer_kind as u32,
        // `vocab_size` is read from the `tokenizer.ggml.tokens` array length,
        // which is not currently captured in `GgufMetadata`. Set by the caller
        // once the tokenizer payload is parsed.
        vocab_size: 0,
        reserved: 0,
    }
}

// ---------- Test helpers ----------

#[cfg(test)]
pub mod test_helpers {
    use super::*;
    use alloc::vec::Vec;

    /// Build a minimal valid GGUF v3 file with the given architecture string.
    /// Used by host tests to exercise the arch allowlist and downstream
    /// rejection paths. Tokenizer is intentionally omitted; the parser should
    /// reach the tokenizer-model check with an empty `tokenizer_model`.
    pub fn build_minimal_gguf(arch: &str, _quant_label: &str) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(GGUF_MAGIC);
        buf.extend_from_slice(&GGUF_VERSION_SUPPORTED.to_le_bytes());
        buf.extend_from_slice(&0_u64.to_le_bytes()); // tensor_count = 0
        buf.extend_from_slice(&1_u64.to_le_bytes()); // kv_count = 1

        // KV[0]: general.architecture = arch
        let key = "general.architecture";
        buf.extend_from_slice(&(key.len() as u64).to_le_bytes());
        buf.extend_from_slice(key.as_bytes());
        buf.extend_from_slice(&GGUF_TYPE_STRING.to_le_bytes());
        buf.extend_from_slice(&(arch.len() as u64).to_le_bytes());
        buf.extend_from_slice(arch.as_bytes());

        buf
    }

    /// Placeholder for Task 17 — full quant-rejection test needs the tensor
    /// table parser. For now, returns a minimal GGUF that will reject via
    /// the tokenizer allowlist (empty tokenizer_model).
    pub fn build_minimal_gguf_with_quant_in_metadata(arch: &str, quant_name: &str) -> Vec<u8> {
        let _ = quant_name;
        build_minimal_gguf(arch, "")
    }

    /// Build a minimal valid GGUF v3 file with exactly one tensor entry.
    ///
    /// The file contains:
    ///   - header (1 tensor, 2 KVs)
    ///   - KV[0]: `general.architecture` (string) = `arch`
    ///   - KV[1]: `tokenizer.ggml.model` (string) = `tokenizer`
    ///   - tensor[0]: name = "test", n_dim = 1, shape = [32], ggml_type, data_offset = 0
    ///
    /// This is enough to exercise `parse_tensor_table` for both the happy
    /// path (`ggml_type = ALLOWED_QUANT_TYPE`) and the unsupported-quant
    /// rejection path (any other `ggml_type`).
    pub fn build_minimal_gguf_with_tensor(arch: &str, tokenizer: &str, ggml_type: u32) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(GGUF_MAGIC);
        buf.extend_from_slice(&GGUF_VERSION_SUPPORTED.to_le_bytes());
        buf.extend_from_slice(&1_u64.to_le_bytes()); // tensor_count = 1
        buf.extend_from_slice(&2_u64.to_le_bytes()); // kv_count = 2

        // KV[0]: general.architecture = arch (string)
        let k0 = "general.architecture";
        buf.extend_from_slice(&(k0.len() as u64).to_le_bytes());
        buf.extend_from_slice(k0.as_bytes());
        buf.extend_from_slice(&GGUF_TYPE_STRING.to_le_bytes());
        buf.extend_from_slice(&(arch.len() as u64).to_le_bytes());
        buf.extend_from_slice(arch.as_bytes());

        // KV[1]: tokenizer.ggml.model = tokenizer (string)
        let k1 = "tokenizer.ggml.model";
        buf.extend_from_slice(&(k1.len() as u64).to_le_bytes());
        buf.extend_from_slice(k1.as_bytes());
        buf.extend_from_slice(&GGUF_TYPE_STRING.to_le_bytes());
        buf.extend_from_slice(&(tokenizer.len() as u64).to_le_bytes());
        buf.extend_from_slice(tokenizer.as_bytes());

        // Tensor[0]: name = "test", n_dim = 1, shape = [32], ggml_type, data_offset = 0
        let name = "test";
        buf.extend_from_slice(&(name.len() as u64).to_le_bytes());
        buf.extend_from_slice(name.as_bytes());
        buf.extend_from_slice(&1_u32.to_le_bytes()); // n_dim
        buf.extend_from_slice(&32_u64.to_le_bytes()); // shape[0]
        buf.extend_from_slice(&ggml_type.to_le_bytes());
        buf.extend_from_slice(&0_u64.to_le_bytes()); // data_offset

        buf
    }
}
