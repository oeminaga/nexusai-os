//! Table-driven CRC32 (IEEE 802.3, poly 0xEDB88320, reflected) for the LLM
//! pack-verify path.
//!
//! Kept as a leaf module (no kernel imports) so it can be `#[path]`-mounted
//! by host tests for direct unit testing.
//!
//! Added 2026-08-27: `llm_engine::verify_pack_crc32` streamed the whole
//! 400–700 MB pack through a *bitwise* CRC loop (~8 ops/byte), which made
//! `llm planner verify` a multi-minute operation exactly when it was wanted
//! for post-retry diagnosis in the planner-babble hunt.  The table is
//! const-evaluated at compile time (no heap, no init ordering) and the
//! update is one lookup + shift + xor per byte.  Semantics are identical to
//! the bitwise reference — pinned by host tests against the "123456789"
//! check vector and a differential run against a bitwise oracle.

/// Byte-indexed CRC32 table, reflected polynomial 0xEDB88320.
static CRC32_TABLE: [u32; 256] = build_crc32_table();

const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

/// Advance a running CRC state over `data`.  Start from
/// `0xFFFF_FFFF` and complement once at the end (`!state`); the running
/// state is never complemented between calls so arbitrarily chunked streams
/// compose.
pub fn crc32_update(mut state: u32, data: &[u8]) -> u32 {
    for &byte in data {
        state = CRC32_TABLE[((state ^ u32::from(byte)) & 0xFF) as usize] ^ (state >> 8);
    }
    state
}

/// One-shot IEEE 802.3 CRC32 (same result as `crypto::crc32`).
pub fn crc32(data: &[u8]) -> u32 {
    !crc32_update(0xFFFF_FFFF, data)
}

/// Header offset of the pack body-CRC field: `reserved[0]` of the
/// `<8s20I` header, stamped by `tools/pack_llm_v2.py::pack_body_crc32`
/// (2026-11-08).
pub const PACK_CRC32_FIELD_OFF: usize = 72;

/// Shortest pack that carries the field (the v2 fixed header).
pub const PACK_CRC32_MIN_BYTES: usize = 88;

/// Verdict of [`check_pack_body_crc`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PackBodyCrc {
    Match,
    Mismatch {
        expected: u32,
        got: u32,
    },
    /// Unstamped field (older pack) or a buffer too short to carry it.
    NoReference,
}

/// CRC32 of a whole pack with the 4-byte CRC field read as zeros — the
/// packer's definition — computed WITHOUT writing to `pack` (2026-11-16):
/// the resident-pack integrity gate runs over the live weight window the
/// engine computes from, which must never be mutated in place.
pub fn pack_body_crc32(pack: &[u8]) -> u32 {
    let off = PACK_CRC32_FIELD_OFF;
    if pack.len() < off + 4 {
        return crc32(pack);
    }
    let mut state = crc32_update(0xFFFF_FFFF, &pack[..off]);
    state = crc32_update(state, &[0u8; 4]);
    state = crc32_update(state, &pack[off + 4..]);
    !state
}

/// Compare a pack's stamped body CRC with its contents.
pub fn check_pack_body_crc(pack: &[u8]) -> PackBodyCrc {
    let off = PACK_CRC32_FIELD_OFF;
    if pack.len() < PACK_CRC32_MIN_BYTES {
        return PackBodyCrc::NoReference;
    }
    let expected = u32::from_le_bytes([pack[off], pack[off + 1], pack[off + 2], pack[off + 3]]);
    if expected == 0 {
        return PackBodyCrc::NoReference;
    }
    let got = pack_body_crc32(pack);
    if got == expected {
        PackBodyCrc::Match
    } else {
        PackBodyCrc::Mismatch { expected, got }
    }
}
