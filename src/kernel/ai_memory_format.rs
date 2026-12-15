//! On-disk wire format for the AI memory KV store.
//!
//! Kept as a **leaf module** (no kernel imports) so it can be
//! `#[path]`-mounted by host tests and exercised under
//! `cargo test --target aarch64-apple-darwin`.  The mutating /
//! crypto / FS-touching code lives in `ai_memory.rs` and depends on
//! this module for the bit-stable serialise / deserialise.
//!
//! Wire format (decrypted plaintext that `ai_memory::commit` later
//! seals with AES-256-GCM):
//!
//! ```text
//! magic     u32   "AIMEM" packed little-endian  (PLAINTEXT_MAGIC)
//! version   u32   1                              (PLAINTEXT_VERSION)
//! count     u32   number of entries (≤ MAX_ENTRIES_TOTAL)
//! per entry:
//!   user_id        u32
//!   created_tick   u32
//!   updated_tick   u32
//!   phi            u8       (0 = non-PHI, anything else = PHI)
//!   key_len        u16      (1..=MAX_KEY_BYTES)
//!   key bytes      utf-8
//!   value_len      u32      (0..=MAX_VALUE_BYTES)
//!   value bytes
//! ```
//!
//! Any layout change MUST bump `PLAINTEXT_VERSION` and the
//! `deserialize_plaintext` decoder MUST keep a branch for the old
//! version — there are persisted blobs on user disks and we cannot
//! lose them silently.

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;

/// Maximum length of a memory key in bytes (UTF-8 encoded).  Keys use
/// a `"namespace::name"` convention by convention; not enforced.
pub const MAX_KEY_BYTES: usize = 128;
/// Maximum payload size for a single memory value.
pub const MAX_VALUE_BYTES: usize = 64 * 1024;
/// Cap on total entries across all users.
pub const MAX_ENTRIES_TOTAL: usize = 8192;
/// Cap on entries one user may own.
pub const MAX_ENTRIES_PER_USER: usize = 1024;

/// Magic at the start of the plaintext: ASCII "AIME" packed LE.  The
/// trailing 'M' that completes "AIMEM" is intentionally elided —
/// older readers only need 4 magic bytes and the version field
/// distinguishes future schemas.
pub const PLAINTEXT_MAGIC: u32 = 0x4D45_4D41;
/// Current wire-format version.  Bump when the per-entry layout changes.
pub const PLAINTEXT_VERSION: u32 = 1;

/// Errors that surface from the format layer or the parent
/// `ai_memory` module.  Defined here so the leaf format module can
/// return them without pulling in kernel deps.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AiMemoryError {
    /// Caller is not allowed to perform the requested operation.
    PermissionDenied,
    /// `phi = true` requested but HIPAA mode is not active.
    HipaaNotReady,
    /// Key longer than `MAX_KEY_BYTES` or empty.
    KeyTooLarge,
    /// Value longer than `MAX_VALUE_BYTES`.
    ValueTooLarge,
    /// Total or per-user cap reached.
    StoreFull,
    /// AES-256-GCM (encrypt or decrypt) failed.
    CryptoFailed,
    /// Persistence layer failed.
    PersistenceFailed,
    /// On-disk blob format is malformed.
    StoreCorrupt,
}

/// One memory entry in its decoded form.  `pub` so the parent module
/// can build and read entries through this struct.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Entry {
    pub user_id: u32,
    /// Owner-scoped key, e.g. `"user_pref::editor_theme"`.
    pub key: String,
    pub value: Vec<u8>,
    /// `true` when the entry contains Protected Health Information.
    pub phi: bool,
    /// Audit monotonic tick at first write.
    pub created_tick: u32,
    /// Audit monotonic tick at last mutation.
    pub updated_tick: u32,
}

/// Pack a list of entries into the canonical little-endian byte
/// stream consumed by `deserialize_plaintext`.  Output length is
/// deterministic given the input — round-tripping through
/// deserialize → serialize is bit-stable, which the host tests pin.
pub fn serialize_plaintext(entries: &[Entry]) -> Vec<u8> {
    let mut buf: Vec<u8> = Vec::with_capacity(64 + entries.len() * 256);
    buf.extend_from_slice(&PLAINTEXT_MAGIC.to_le_bytes());
    buf.extend_from_slice(&PLAINTEXT_VERSION.to_le_bytes());
    buf.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for e in entries {
        buf.extend_from_slice(&e.user_id.to_le_bytes());
        buf.extend_from_slice(&e.created_tick.to_le_bytes());
        buf.extend_from_slice(&e.updated_tick.to_le_bytes());
        buf.push(u8::from(e.phi));
        let kb = e.key.as_bytes();
        buf.extend_from_slice(&(kb.len() as u16).to_le_bytes());
        buf.extend_from_slice(kb);
        buf.extend_from_slice(&(e.value.len() as u32).to_le_bytes());
        buf.extend_from_slice(&e.value);
    }
    buf
}

/// Decode the canonical byte stream back into a `Vec<Entry>`.  Every
/// length field is bounds-checked against the cap constants AND the
/// remaining buffer before any allocation, so a malicious blob cannot
/// trigger OOM by claiming a multi-GB `value_len`.  Any mismatch
/// surfaces as `AiMemoryError::StoreCorrupt`.
pub fn deserialize_plaintext(data: &[u8]) -> Result<Vec<Entry>, AiMemoryError> {
    if data.len() < 12 {
        return Err(AiMemoryError::StoreCorrupt);
    }
    let magic = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    if magic != PLAINTEXT_MAGIC {
        return Err(AiMemoryError::StoreCorrupt);
    }
    let version = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    if version != PLAINTEXT_VERSION {
        return Err(AiMemoryError::StoreCorrupt);
    }
    let count = u32::from_le_bytes([data[8], data[9], data[10], data[11]]) as usize;
    if count > MAX_ENTRIES_TOTAL {
        return Err(AiMemoryError::StoreCorrupt);
    }
    let mut pos = 12usize;
    let mut out: Vec<Entry> = Vec::with_capacity(count);
    for _ in 0..count {
        if pos + 4 + 4 + 4 + 1 + 2 > data.len() {
            return Err(AiMemoryError::StoreCorrupt);
        }
        let user_id = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        pos += 4;
        let created_tick =
            u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        pos += 4;
        let updated_tick =
            u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        pos += 4;
        let phi = data[pos] != 0;
        pos += 1;
        let key_len = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if key_len == 0 || key_len > MAX_KEY_BYTES || pos + key_len + 4 > data.len() {
            return Err(AiMemoryError::StoreCorrupt);
        }
        let key = match core::str::from_utf8(&data[pos..pos + key_len]) {
            Ok(s) => String::from(s),
            Err(_) => return Err(AiMemoryError::StoreCorrupt),
        };
        pos += key_len;
        let value_len =
            u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        pos += 4;
        if value_len > MAX_VALUE_BYTES || pos + value_len > data.len() {
            return Err(AiMemoryError::StoreCorrupt);
        }
        let value = data[pos..pos + value_len].to_vec();
        pos += value_len;
        out.push(Entry {
            user_id,
            key,
            value,
            phi,
            created_tick,
            updated_tick,
        });
    }
    Ok(out)
}
