//! `.nxtts` pack header/directory parsing — leaf module, zero kernel
//! dependencies, host-testable. Layout (all LE):
//!   [0..8)  magic "NXTTSPK1"
//!   [8..12) `sample_rate`  [12..16) `phoneme_count`
//!   [16..20) `hidden_dim`  [20..24) `tensor_count`
//!   [24..28) `dir_offset`  [28..32) `data_offset`
//! Directory: `tensor_count` × 40-byte entries at `dir_offset`:
//!   [0..4) fnv1a(name) [4] rank [5..8) pad
//!   [8..24) dims[4] u32  [24..32) offset u64  [32..40) `byte_len` u64
//! Tensor data: f16 LE, 64-byte aligned, offsets relative to `data_offset`.

pub const TTS_PACK_MAGIC: &[u8; 8] = b"NXTTSPK1";
pub const HEADER_BYTES: usize = 32;
pub const TENSOR_ENTRY_BYTES: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TtsPackError {
    TooShort,
    BadMagic,
    BadField,
}

#[derive(Debug, Clone, Copy)]
pub struct TtsPackHeader {
    pub sample_rate: u32,
    pub phoneme_count: u32,
    pub hidden_dim: u32,
    pub tensor_count: u32,
    pub dir_offset: u32,
    pub data_offset: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct TensorEntry {
    pub name_hash: u32,
    pub rank: u8,
    pub dims: [u32; 4],
    pub offset: u64,
    pub byte_len: u64,
}

fn u32le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn u64le(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}

pub fn fnv1a(name: &[u8]) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for &c in name {
        h ^= u32::from(c);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

pub fn parse_tts_header(bytes: &[u8]) -> Result<TtsPackHeader, TtsPackError> {
    if bytes.len() < HEADER_BYTES {
        return Err(TtsPackError::TooShort);
    }
    if &bytes[..8] != TTS_PACK_MAGIC {
        return Err(TtsPackError::BadMagic);
    }
    let h = TtsPackHeader {
        sample_rate: u32le(bytes, 8),
        phoneme_count: u32le(bytes, 12),
        hidden_dim: u32le(bytes, 16),
        tensor_count: u32le(bytes, 20),
        dir_offset: u32le(bytes, 24),
        data_offset: u32le(bytes, 28),
    };
    if h.sample_rate == 0 || h.tensor_count == 0 || h.dir_offset < HEADER_BYTES as u32 {
        return Err(TtsPackError::BadField);
    }
    Ok(h)
}

pub fn parse_tensor_entry(bytes: &[u8]) -> Result<TensorEntry, TtsPackError> {
    if bytes.len() < TENSOR_ENTRY_BYTES {
        return Err(TtsPackError::TooShort);
    }
    let rank = bytes[4];
    if rank == 0 || rank > 4 {
        return Err(TtsPackError::BadField);
    }
    Ok(TensorEntry {
        name_hash: u32le(bytes, 0),
        rank,
        dims: [
            u32le(bytes, 8),
            u32le(bytes, 12),
            u32le(bytes, 16),
            u32le(bytes, 20),
        ],
        offset: u64le(bytes, 24),
        byte_len: u64le(bytes, 32),
    })
}
