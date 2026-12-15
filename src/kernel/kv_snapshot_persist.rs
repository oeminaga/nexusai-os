//! On-disk format for the LLM planner's warm-prefix KV-cache snapshot
//! (board-measured 2026-10-12: the ~670-token stable-prefix forward pass
//! costs ~140s at real board throughput, paid again every reboot without
//! this). Pure leaf module: no filesystem, no `cpufeatures::crc32c` call —
//! both are injected so this stays host-testable and so the format can't
//! accidentally depend on anything that isn't deterministic across boots.
//!
//! Validity is NOT just "does the file parse" — a stale-but-parseable
//! snapshot from a different model build or a different compute backend
//! (NPU int8 vs CPU f32) would silently feed wrong K/V rows into live
//! decode (same staleness class that burned rag.rs's handbook persistence,
//! 2026-09-06 incident — see `HANDBOOK_PATH_PREFIX` in handbook.rs). Four
//! fields must ALL match before a restore is accepted: `model_card_hash`,
//! `manifest_path`, `backend_tag`, and a SHA-256 of the actual token ids (not
//! the old RAM-only cache's weak FNV-1a-64 mix) — see
//! docs/superpowers/specs/2026-10-12-persistent-kv-snapshot-design.md §3.
use alloc::string::String;
use alloc::vec::Vec;

pub const MAGIC: [u8; 4] = *b"KVS1";
/// `KVS1` plus a SHA-256 of the prefix TEXT after `token_sha256` (2026-11-03).
/// With it a booting kernel can adopt the stored token ids for that text
/// instead of BPE-tokenizing the system prompt again: the ids already sit in
/// the file next to the K/V vectors, and the text hash proves they belong to
/// the prompt the kernel is about to send.  `KVS1` files still parse (no text
/// hash, so their ids are never adopted).
pub const MAGIC2: [u8; 4] = *b"KVS2";
const MAX_PATH_LEN: usize = 4096;
const MAX_TOKENS: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotKey {
    pub model_card_hash: u32,
    pub manifest_path: String,
    pub backend_tag: u8,
    pub token_sha256: [u8; 32],
}

#[derive(Debug, PartialEq, Eq)]
pub enum PersistError {
    Truncated,
    BadMagic,
    PathTooLong,
    TooManyTokens,
    CrcMismatch,
    KeyMismatch(&'static str),
    /// The decoded kv payload could not be allocated (2026-10-12 final
    /// review I1): a snapshot is tens of MiB, parsed on a heap whose
    /// staging OOM latch has tripped in production (2026-07-04,
    /// 2026-10-02) — the infallible allocator would abort the kernel for
    /// what is only an optional warm-start, so this fails soft instead.
    Oom,
}

pub fn token_sha256(tokens: &[u32]) -> [u8; 32] {
    let mut bytes = Vec::with_capacity(tokens.len() * 4);
    for &t in tokens {
        bytes.extend_from_slice(&t.to_le_bytes());
    }
    crate::kernel::crypto::sha256(&bytes)
}

/// The tokenizer fingerprint [`prefix_binding_sha256`] binds ids to: epoch,
/// tokenizer kind, vocab size and BOS id, all little-endian u32 but the kind
/// byte.  `vocab_size` arrives as the engine's `usize`; packing its native
/// 8-byte `to_le_bytes()` into the 4-byte field panicked `llm planner open`
/// (QEMU seed bake 2026-11-03), so it is narrowed here, saturating.
pub fn tokenizer_fingerprint(epoch: u32, kind: u8, vocab_size: usize, bos: u32) -> [u8; 13] {
    let mut fp = [0u8; 13];
    fp[..4].copy_from_slice(&epoch.to_le_bytes());
    fp[4] = kind;
    let vocab = u32::try_from(vocab_size).unwrap_or(u32::MAX);
    fp[5..9].copy_from_slice(&vocab.to_le_bytes());
    fp[9..13].copy_from_slice(&bos.to_le_bytes());
    fp
}

/// The `KVS2` binding between stored ids and what produced them: SHA-256 of
/// a domain tag, the TOKENIZER fingerprint (2026-11-03 review: ids from a
/// kernel whose tokenizer encodes differently, or from a seed an older
/// kernel baked, must never be adopted) and the prefix text.
pub fn prefix_binding_sha256(tokenizer_fingerprint: &[u8], text: &[u8]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(20 + tokenizer_fingerprint.len() + text.len());
    buf.extend_from_slice(b"NXKV-PREFIX-IDS\0");
    buf.extend_from_slice(
        &u32::try_from(tokenizer_fingerprint.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    buf.extend_from_slice(tokenizer_fingerprint);
    buf.extend_from_slice(text);
    crate::kernel::crypto::sha256(&buf)
}

/// May stored token ids stand in for tokenizing `prefix_text` with the
/// tokenizer `tokenizer_fingerprint` names?  Only when the snapshot recorded
/// a binding (`KVS2`) and it is exactly this one: a changed prompt, another
/// tokenizer, or a `KVS1` file all tokenize.
pub fn adoptable(
    stored_binding: Option<&[u8; 32]>,
    tokenizer_fingerprint: &[u8],
    prefix_text: &[u8],
) -> bool {
    stored_binding
        .is_some_and(|sha| *sha == prefix_binding_sha256(tokenizer_fingerprint, prefix_text))
}

/// Exact serialized length (kept beside the writer so callers sizing a
/// buffer cannot drift from the field order).
pub fn serialized_len(path_len: usize, n_tokens: usize, kv_elems: usize, with_text: bool) -> usize {
    4 // magic
        + 4 // model_card_hash
        + 1 // backend_tag
        + 2 // path length prefix
        + path_len
        + 4 // token count
        + 32 // token_sha256
        + if with_text { 32 } else { 0 } // prefix_text_sha256 (KVS2)
        + 4 // crc32c
        + n_tokens * 4
        + kv_elems * 4
}

/// `KVS2`: `serialize` plus the prefix text hash.
pub fn serialize_with_text(
    key: &SnapshotKey,
    prefix_text_sha256: &[u8; 32],
    tokens: &[u32],
    kv: &[f32],
    crc32c: &dyn Fn(&[u8]) -> u32,
    out: &mut Vec<u8>,
) {
    serialize_inner(key, Some(prefix_text_sha256), tokens, kv, crc32c, out);
}

pub fn serialize(
    key: &SnapshotKey,
    tokens: &[u32],
    kv: &[f32],
    crc32c: &dyn Fn(&[u8]) -> u32,
    out: &mut Vec<u8>,
) {
    serialize_inner(key, None, tokens, kv, crc32c, out);
}

fn serialize_inner(
    key: &SnapshotKey,
    text_sha256: Option<&[u8; 32]>,
    tokens: &[u32],
    kv: &[f32],
    crc32c: &dyn Fn(&[u8]) -> u32,
    out: &mut Vec<u8>,
) {
    out.extend_from_slice(if text_sha256.is_some() {
        &MAGIC2
    } else {
        &MAGIC
    });
    out.extend_from_slice(&key.model_card_hash.to_le_bytes());
    out.push(key.backend_tag);
    let path_bytes = key.manifest_path.as_bytes();
    // `as u16` truncates silently; `fs` path limits keep this unreachable
    // today, but a future violation must fail loudly in debug builds
    // rather than write a length prefix that desyncs `parse()` (M6).
    debug_assert!(
        u16::try_from(path_bytes.len()).is_ok(),
        "manifest_path exceeds u16 serialization limit"
    );
    out.extend_from_slice(&(path_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(path_bytes);
    out.extend_from_slice(&(tokens.len() as u32).to_le_bytes());
    out.extend_from_slice(&key.token_sha256);
    if let Some(text) = text_sha256 {
        out.extend_from_slice(text);
    }
    // CRC placeholder (2026-10-12 review): the kv bytes are written
    // directly into `out` below instead of into a separate `kv_bytes`
    // Vec, so there is nothing to checksum until after they land here.
    // Reserve the 4-byte field now and patch it once `out` holds the
    // real kv bytes — on-disk layout (and therefore `parse()`) is
    // unchanged: the crc field still precedes `tokens`, which still
    // precedes the kv bytes.
    let crc_offset = out.len();
    out.extend_from_slice(&0u32.to_le_bytes());
    for &t in tokens {
        out.extend_from_slice(&t.to_le_bytes());
    }
    let kv_start = out.len();
    for &f in kv {
        out.extend_from_slice(&f.to_le_bytes());
    }
    let crc = crc32c(&out[kv_start..]);
    out[crc_offset..crc_offset + 4].copy_from_slice(&crc.to_le_bytes());
}

#[derive(Debug, PartialEq)]
pub struct Parsed {
    pub key: SnapshotKey,
    pub tokens: Vec<u32>,
    pub kv: Vec<f32>,
    /// `KVS2` only: SHA-256 of the prefix text the `tokens` encode.
    pub text_sha256: Option<[u8; 32]>,
}

fn take<'a>(buf: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8], PersistError> {
    let end = pos.checked_add(n).ok_or(PersistError::Truncated)?;
    let slice = buf.get(*pos..end).ok_or(PersistError::Truncated)?;
    *pos = end;
    Ok(slice)
}

fn take_u16(buf: &[u8], pos: &mut usize) -> Result<u16, PersistError> {
    Ok(u16::from_le_bytes(take(buf, pos, 2)?.try_into().unwrap()))
}

fn take_u32(buf: &[u8], pos: &mut usize) -> Result<u32, PersistError> {
    Ok(u32::from_le_bytes(take(buf, pos, 4)?.try_into().unwrap()))
}

pub fn parse(buf: &[u8], crc32c: &dyn Fn(&[u8]) -> u32) -> Result<Parsed, PersistError> {
    let mut pos = 0usize;
    let magic = take(buf, &mut pos, 4)?;
    let has_text = if magic == MAGIC {
        false
    } else if magic == MAGIC2 {
        true
    } else {
        return Err(PersistError::BadMagic);
    };
    let model_card_hash = take_u32(buf, &mut pos)?;
    let backend_tag = *take(buf, &mut pos, 1)?
        .first()
        .ok_or(PersistError::Truncated)?;
    let path_len = take_u16(buf, &mut pos)? as usize;
    if path_len > MAX_PATH_LEN {
        return Err(PersistError::PathTooLong);
    }
    let path_bytes = take(buf, &mut pos, path_len)?;
    let manifest_path =
        String::from_utf8(path_bytes.to_vec()).map_err(|_| PersistError::Truncated)?;
    let token_count = take_u32(buf, &mut pos)? as usize;
    if token_count > MAX_TOKENS {
        return Err(PersistError::TooManyTokens);
    }
    let token_sha256: [u8; 32] = take(buf, &mut pos, 32)?.try_into().unwrap();
    let text_sha256: Option<[u8; 32]> = if has_text {
        Some(take(buf, &mut pos, 32)?.try_into().unwrap())
    } else {
        None
    };
    let kv_crc32c = take_u32(buf, &mut pos)?;
    let token_bytes = take(buf, &mut pos, token_count * 4)?;
    let mut tokens = Vec::with_capacity(token_count);
    for chunk in token_bytes.chunks_exact(4) {
        tokens.push(u32::from_le_bytes(chunk.try_into().unwrap()));
    }
    let kv_bytes = &buf[pos..];
    if !kv_bytes.len().is_multiple_of(4) {
        return Err(PersistError::Truncated);
    }
    if crc32c(kv_bytes) != kv_crc32c {
        return Err(PersistError::CrcMismatch);
    }
    // Fallible reservation (final review I1): the kv payload is the bulk
    // of the file (~37 MiB at the 670-token/1.5B board measurement), so an
    // infallible `Vec::with_capacity` here would turn heap pressure into a
    // kernel abort instead of a clean "no restore, warm normally".
    let mut kv: Vec<f32> = Vec::new();
    if kv.try_reserve_exact(kv_bytes.len() / 4).is_err() {
        return Err(PersistError::Oom);
    }
    for chunk in kv_bytes.chunks_exact(4) {
        kv.push(f32::from_le_bytes(chunk.try_into().unwrap()));
    }
    Ok(Parsed {
        key: SnapshotKey {
            model_card_hash,
            manifest_path,
            backend_tag,
            token_sha256,
        },
        tokens,
        kv,
        text_sha256,
    })
}

/// Backend tag of a snapshot generated on a host (Mac QEMU+HVF `kv-host-seed`
/// build); mirrors `llm_engine::HOST_SEED_BACKEND_TAG`.
pub const HOST_SEED_BACKEND_TAG: u8 = 0x80;

/// `validate_key` that also accepts a HOST-SEEDED snapshot in place of an
/// own-path one (operator-approved 2026-10-29): when the persisted tag is
/// [`HOST_SEED_BACKEND_TAG`] only the numeric-path pin is relaxed - model-card
/// hash, manifest path and token SHA-256 must still match exactly.
pub fn validate_key_accepting_host_seed(
    current: &SnapshotKey,
    persisted: &SnapshotKey,
) -> Result<(), PersistError> {
    if persisted.backend_tag == HOST_SEED_BACKEND_TAG {
        let relaxed = SnapshotKey {
            model_card_hash: current.model_card_hash,
            manifest_path: current.manifest_path.clone(),
            backend_tag: HOST_SEED_BACKEND_TAG,
            token_sha256: current.token_sha256,
        };
        return validate_key(&relaxed, persisted);
    }
    validate_key(current, persisted)
}

pub fn validate_key(current: &SnapshotKey, persisted: &SnapshotKey) -> Result<(), PersistError> {
    if current.model_card_hash != persisted.model_card_hash {
        return Err(PersistError::KeyMismatch("model_card_hash"));
    }
    if current.manifest_path != persisted.manifest_path {
        return Err(PersistError::KeyMismatch("manifest_path"));
    }
    if current.backend_tag != persisted.backend_tag {
        return Err(PersistError::KeyMismatch("backend_tag"));
    }
    if current.token_sha256 != persisted.token_sha256 {
        return Err(PersistError::KeyMismatch("token_sha256"));
    }
    Ok(())
}
