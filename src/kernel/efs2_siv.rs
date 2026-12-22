//! EFS2 on-disk format v6: the metadata keystream derivation (pure leaf,
//! 2026-11-26, owner decision 1 — fix P-1 by MIGRATION, never by
//! reformatting a user's volume).  Used by BOTH the encrypt and the decrypt
//! path in `fs.rs`, mirrored byte for byte by `tools/stage_nexusai_fs_image.py`
//! (`efs2_siv_params`), host-tested from this real module.
//!
//! # Why (P-1, efs2-review.md)
//! Format v5 `XORed` every metadata sector with raw `ChaCha20` under ONE constant
//! nonce (`EFS2Meta`) and a POSITIONAL block counter `(first_index + sector) *
//! 8 + block`, where the superblock used `first_index = 0` and log slot `s`
//! used `first_index = 1 + s` although a record is 8 sectors.  So slot `s`
//! sector `k` shared keystream with slot `s+d` sector `k-d` and with superblock
//! sectors 1-7, and records are mostly zero padding: the keystream for a
//! neighbour's first sector (type, inode, parent, NAME, size, the start of
//! inline file data) was on disk in clear.  Also no write generation entered
//! the nonce, so a slot rewritten after a log wrap (or after a torn write)
//! reused its keystream over a different plaintext.
//!
//! # v6 derivation: SIV (synthetic IV — the generic Rogaway-Shrimpton 2006
//! DAE composition of a PRF-derived IV and a stream cipher, here
//! HMAC-SHA256 + `ChaCha20`; NOT RFC 5297, which is S2V/AES-CMAC + AES-CTR),
//! not positional counters
//! Every metadata write (superblock sector 0, one 4 KiB log record) is
//! `tag = HMAC-SHA256(hmac_key, label || plaintext)` stored IN CLEAR in front
//! of the ciphertext, and the plaintext is encrypted with `ChaCha20` under
//!
//! ```text
//! nonce   = domain << 56 | le_u64(tag[0..8])  & (2^56 - 1)     (64-bit word 14..15)
//! counter = (le_u64(tag[8..16]) & (2^58 - 1)) << 6  + block    (64-bit word 12..13)
//! block   = 0 .. 63   (a stream is at most 64 x 64 B = 4 KiB)
//! ```
//!
//! * The HMAC key and the `ChaCha` key are different keys (labels
//!   `nexusai-efs2-hmac-v1` / `nexusai-efs2-key-v1`), and HMAC-SHA256 is a
//!   PRF, so the 114-bit IV is a pseudo-random function of the plaintext —
//!   which includes the record's generation, seq and slot-determining fields
//!   (and, since 2026-11-27, the volume id and slot the record is bound to —
//!   in the MAC input, not in this module), and the superblock's generation,
//!   flags and volume id.  Two DIFFERENT plaintexts get
//!   the same `(nonce, counter)` window only if their 114 IV bits collide:
//!   probability <= q^2 / 2^115 for q metadata writes under one key (q = 2^40,
//!   a trillion writes, gives < 2^-35).  Windows are 64-block aligned, so two
//!   different IVs never overlap partially.  This uniqueness is
//!   PROBABILISTIC (the bound above, plus HMAC's PRF advantage), not
//!   guaranteed.  The SAME plaintext written twice (an idempotent superblock
//!   rewrite, a re-landed record) gets the same IV and the same ciphertext:
//!   that reveals equality (deterministic encryption), never keystream.
//! * There is therefore NO bound on generations, slots or superblock
//!   rewrites for keystream uniqueness: torn-write retries, log wraps,
//!   `try_previous_generation` re-runs and superblock flag rewrites all change
//!   the plaintext (or repeat it exactly).  The u32 generation still wraps
//!   for REPLAY purposes after 2^32 log wraps (pre-existing, never reached:
//!   2^32 x a 16 MiB minimum log), which this format does not change.
//! * Domains: `DOMAIN_RECORD` 0x52 and `DOMAIN_SUPERBLOCK` 0x53 in the top
//!   nonce byte.  The data area keeps nonce `EFS2Data` and v5 metadata used
//!   `EFS2Meta` — both have top byte 0x45 — so no v6 metadata block can share
//!   a keystream block with the data area or with any v5 metadata block.
//!   (Data-extent in-place rewrite reuse is NOT changed here; it is
//!   documented in SECURITY.md / UCF DP-001 and goes to the AEAD work.)
//! * The tag is the integrity check as well: the reader takes the IV from the
//!   stored tag, decrypts, recomputes the HMAC over the WHOLE plaintext
//!   (padding included) and compares in constant time.  A changed tag gives a
//!   different keystream and fails the HMAC.
//!
//! Nothing here touches the disk or a key: the caller supplies the `ChaCha20`
//! block function.

/// Top nonce byte of a log record's stream.
pub const DOMAIN_RECORD: u8 = 0x52;
/// Top nonce byte of the superblock's stream.
pub const DOMAIN_SUPERBLOCK: u8 = 0x53;
/// HMAC label for a v6 log record (prepended to the 4064-byte body).
pub const MAC_LABEL_RECORD: &[u8] = b"EFS2-RC6";
/// HMAC label for the v6 superblock (prepended to prefix || body).
pub const MAC_LABEL_SUPERBLOCK: &[u8] = b"EFS2-SB6";
/// Low IV bits carried in the nonce word / the counter word.
pub const IV_NONCE_BITS: u32 = 56;
pub const IV_COUNTER_BITS: u32 = 58;
/// 64-byte `ChaCha` blocks per stream (4 KiB).
pub const BLOCKS_PER_STREAM: u64 = 64;

/// `(nonce, first counter)` of the stream for `tag` in `domain`.
pub fn stream_params(domain: u8, tag: &[u8; 32]) -> (u64, u64) {
    let mut a = [0u8; 8];
    a.copy_from_slice(&tag[0..8]);
    let mut b = [0u8; 8];
    b.copy_from_slice(&tag[8..16]);
    let nonce = (u64::from(domain) << IV_NONCE_BITS)
        | (u64::from_le_bytes(a) & ((1u64 << IV_NONCE_BITS) - 1));
    let counter = (u64::from_le_bytes(b) & ((1u64 << IV_COUNTER_BITS) - 1)) << 6;
    (nonce, counter)
}

/// XOR `buf` (at most `BLOCKS_PER_STREAM * 64` bytes) with the stream for
/// `tag` in `domain`.  `block(counter, nonce)` returns one `ChaCha20` block.
/// Self-inverse.  Returns false (buf untouched) when `buf` is too long.
pub fn xor_stream(
    domain: u8,
    tag: &[u8; 32],
    buf: &mut [u8],
    block: impl FnMut(u64, u64) -> [u8; 64],
) -> bool {
    xor_meta(MetaStream::V6 { domain, tag }, buf, block)
}

/// The v5 (flawed) `ChaCha` block counter of byte `byte_off` of a metadata
/// write at `first_index` (superblock 0, log slot `s` -> `1 + s`).  Used to
/// read v5 (the migration source), to WRITE v5 while the migration is
/// deferred by OTA probation (see [`MetaStream`]), and by the tests that
/// demonstrate the overlap.
pub const fn v5_counter(first_index: u64, byte_off: usize) -> u64 {
    (first_index + (byte_off / 512) as u64) * 8 + ((byte_off % 512) / 64) as u64
}

/// The single v5 metadata nonce ("`EFS2Meta`", top byte 0x45) — v5's only
/// nonce for the superblock and every log record.
pub const V5_META_NONCE: u64 = 0x4546_5332_4D65_7461;

/// Which formula one metadata write's keystream comes from (2026-11-26,
/// owner decision R1: the v5 -> v6 migration waits until the running image
/// is CONFIRMED, so a v6 kernel on an OTA probation boot keeps writing a
/// valid v5 volume the previous slot's older kernel can still mount — a
/// pre-c5acdf3f kernel formats any volume it cannot read).  One code path,
/// two formulas: `fs.rs` routes every metadata en/decryption through
/// [`xor_meta`] with the stream of the volume's on-disk format.  The v5
/// formula keeps its P-1 flaw by construction — that is the price of
/// rollback safety, and it is paid only while the migration is deferred.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MetaStream<'a> {
    /// Format v5: nonce [`V5_META_NONCE`], positional counter
    /// [`v5_counter`] from `first_index` (superblock 0, slot `s` -> 1 + s).
    V5 { first_index: u64 },
    /// Format v6: SIV stream of `tag` in `domain` ([`stream_params`]).
    V6 { domain: u8, tag: &'a [u8; 32] },
}

/// XOR `buf` (at most 4 KiB — one superblock or one log record) with the
/// metadata keystream `stream`.  `block(counter, nonce)` returns one
/// `ChaCha20` block.  Self-inverse.  Returns false (buf untouched) when `buf`
/// is too long.  For V5 this is byte-identical to `fs.rs`'s
/// `crypt_sectors(META_NONCE, first_index, buf)` on whole sectors (the
/// pre-v6 writer), and also defined on a partial sector (the 8-byte
/// superblock prefix).
pub fn xor_meta(
    stream: MetaStream<'_>,
    buf: &mut [u8],
    mut block: impl FnMut(u64, u64) -> [u8; 64],
) -> bool {
    if buf.len() as u64 > BLOCKS_PER_STREAM * 64 {
        return false;
    }
    for (i, chunk) in buf.chunks_mut(64).enumerate() {
        let ks = match stream {
            MetaStream::V5 { first_index } => block(v5_counter(first_index, i * 64), V5_META_NONCE),
            MetaStream::V6 { domain, tag } => {
                let (nonce, counter) = stream_params(domain, tag);
                block(counter + i as u64, nonce)
            }
        };
        for (b, k) in chunk.iter_mut().zip(ks.iter()) {
            *b ^= k;
        }
    }
    true
}
