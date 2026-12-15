//! `.nxstt` speech-to-text pack header/directory parsing (2026-12-01) — leaf
//! module, zero kernel dependencies, host-tested in `tests/stt_tests.rs`.
//! Written by `tools/pack_whisper.py`; shape copied from `tts_pack_header.rs`
//! so both voice packs follow one convention. Layout (all LE):
//!   [0..8)   magic "NXSTTPK1"
//!   [8..12)  n_mels        [12..16) d_model      [16..20) n_enc_layers
//!   [20..24) n_dec_layers  [24..28) n_heads      [28..32) n_vocab
//!   [32..36) tensor_count  [36..40) dir_offset   [40..44) data_offset
//!   [44..48) vocab_offset  [48..52) vocab_bytes
//! Directory: `tensor_count` x 40-byte entries at `dir_offset`:
//!   [0..4) fnv1a32(name) [4] rank [5] dtype (0 = f16, 1 = f32) [6..8) pad
//!   [8..24) dims[4] u32  [24..32) offset u64  [32..40) `byte_len` u64
//! Tensor names are the Hugging Face names without the leading `model.`.
//! Tensor data 64-byte aligned, offsets relative to `data_offset`.
//! Vocab: `n_vocab` entries in id order, each u16 length + byte-level BPE
//! token text (GPT-2 byte-to-unicode form, UTF-8).

pub const STT_PACK_MAGIC: &[u8; 8] = b"NXSTTPK1";
pub const HEADER_BYTES: usize = 52;
pub const TENSOR_ENTRY_BYTES: usize = 40;
pub const DTYPE_F16: u8 = 0;
pub const DTYPE_F32: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SttPackError {
    TooShort,
    BadMagic,
    BadField,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SttPackHeader {
    pub n_mels: u32,
    pub d_model: u32,
    pub n_enc_layers: u32,
    pub n_dec_layers: u32,
    pub n_heads: u32,
    pub n_vocab: u32,
    pub tensor_count: u32,
    pub dir_offset: u32,
    pub data_offset: u32,
    pub vocab_offset: u32,
    pub vocab_bytes: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TensorEntry {
    pub name_hash: u32,
    pub rank: u8,
    pub dtype: u8,
    pub dims: [u32; 4],
    pub offset: u64,
    pub byte_len: u64,
}

impl TensorEntry {
    /// Element count, `None` on overflow (dims are untrusted pack bytes;
    /// final review 2026-12-01: a plain product panicked in dev builds and
    /// wrapped to a false match in release).
    pub fn elements(&self) -> Option<usize> {
        self.dims[..usize::from(self.rank.min(4))]
            .iter()
            .try_fold(1usize, |acc, &d| acc.checked_mul(d as usize))
    }
}

#[must_use]
pub fn fnv1a32(s: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in s {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from(u32_at(b, o)) | (u64::from(u32_at(b, o + 4)) << 32)
}

/// Parse and bounds-check the header, directory and vocab region against
/// `b.len()`. Every later offset read is in bounds once this returns `Ok`.
pub fn parse_header(b: &[u8]) -> Result<SttPackHeader, SttPackError> {
    if b.len() < HEADER_BYTES {
        return Err(SttPackError::TooShort);
    }
    if &b[0..8] != STT_PACK_MAGIC {
        return Err(SttPackError::BadMagic);
    }
    let f = |i: usize| u32_at(b, 8 + 4 * i);
    let h = SttPackHeader {
        n_mels: f(0),
        d_model: f(1),
        n_enc_layers: f(2),
        n_dec_layers: f(3),
        n_heads: f(4),
        n_vocab: f(5),
        tensor_count: f(6),
        dir_offset: f(7),
        data_offset: f(8),
        vocab_offset: f(9),
        vocab_bytes: f(10),
    };
    let len = b.len() as u64;
    let dir_end = u64::from(h.dir_offset) + u64::from(h.tensor_count) * TENSOR_ENTRY_BYTES as u64;
    let vocab_end = u64::from(h.vocab_offset) + u64::from(h.vocab_bytes);
    if h.d_model == 0
        || h.n_heads == 0
        || h.d_model % h.n_heads != 0
        || h.n_mels == 0
        || h.n_vocab == 0
        || dir_end > len
        || u64::from(h.data_offset) > len
        || vocab_end > len
    {
        return Err(SttPackError::BadField);
    }
    for i in 0..h.tensor_count as usize {
        let e = entry_at(b, h.dir_offset as usize + i * TENSOR_ENTRY_BYTES);
        let elem = if e.dtype == DTYPE_F32 { 4u64 } else { 2u64 };
        let end = u64::from(h.data_offset)
            .checked_add(e.offset)
            .and_then(|v| v.checked_add(e.byte_len));
        if e.rank == 0
            || e.rank > 4
            || e.dtype > DTYPE_F32
            || end.map_or(true, |v| v > len)
            || e.elements().and_then(|n| (n as u64).checked_mul(elem)) != Some(e.byte_len)
        {
            return Err(SttPackError::BadField);
        }
    }
    Ok(h)
}

fn entry_at(b: &[u8], o: usize) -> TensorEntry {
    TensorEntry {
        name_hash: u32_at(b, o),
        rank: b[o + 4],
        dtype: b[o + 5],
        dims: [
            u32_at(b, o + 8),
            u32_at(b, o + 12),
            u32_at(b, o + 16),
            u32_at(b, o + 20),
        ],
        offset: u64_at(b, o + 24),
        byte_len: u64_at(b, o + 32),
    }
}

/// Look a tensor up by its (prefix-less) Hugging Face name. `b` must have
/// passed `parse_header`.
#[must_use]
pub fn find_tensor(b: &[u8], h: &SttPackHeader, name: &str) -> Option<TensorEntry> {
    let want = fnv1a32(name.as_bytes());
    (0..h.tensor_count as usize)
        .map(|i| entry_at(b, h.dir_offset as usize + i * TENSOR_ENTRY_BYTES))
        .find(|e| e.name_hash == want)
}

/// The tensor's bytes inside the pack.
#[must_use]
pub fn tensor_bytes<'a>(b: &'a [u8], h: &SttPackHeader, e: &TensorEntry) -> &'a [u8] {
    let s = h.data_offset as usize + e.offset as usize;
    &b[s..s + e.byte_len as usize]
}
