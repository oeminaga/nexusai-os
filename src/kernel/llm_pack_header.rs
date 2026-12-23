//! Header parsing for `.nxllm` pack format (v1 + v2).
//!
//! Leaf module with no kernel-internal runtime imports — path-mountable by
//! host-side unit tests (see `tests/kernel_unit_tests.rs`).
//!
//! Wire layout:
//!
//!   v1 (88 bytes):
//!     [`PACK_MAGIC` 8B][version u32][`arch_id` u32][quant u32]
//!     [dim u32][hidden_dim u32][layers u32][heads u32][`kv_heads` u32]
//!     [`vocab_size` u32][seq_len u32]
//!     [bos u32][eos u32][unk u32][shared_classifier u32]
//!     [`piece_count` u32][max_piece_bytes u32]
//!     [reserved x 4 u32]
//!
//!   v2 (152 bytes): v1 header followed by a 16-u32 `ModelArch` block.
//!
//!   v3 (variable): v2 header followed by a hash-verified model-card name
//!   section.
//!
//!   v4 (variable): v3 header followed by a 16-byte `MoE` block (see
//!   [`MoeHeader`]).  `expert_count == 0` keeps the pack dense; a nonzero
//!   count turns the FFN sections after the norms into router + per-expert
//!   tensors (`parse_pack` consumes them only for `MoE` archs).
//!
//! v1 packs continue to load — the parser synthesises a default Llama
//! `ModelArch` so downstream code (Task 4+) can treat v1 and v2 uniformly.

#![allow(dead_code)]

extern crate alloc;

// Host tests `#[path]`-mount this file directly. A shim in
// `tests/kernel_unit_tests.rs` (`mod kernel::llm_model_arch`) re-exports the
// path-mounted `kernel_llm_model_arch` under the same `crate::kernel::...`
// path used by the production kernel build, so a single import works for both.
use crate::kernel::llm_model_arch::{ModelArch, MODEL_ARCH_U32_COUNT};

pub const PACK_MAGIC: &[u8; 8] = b"NXLLMPK1";
pub const PACK_VERSION_V1: u32 = 1;
pub const PACK_VERSION_V2: u32 = 2;
/// v3 (2026-08-23): a MODEL CARD name section follows the `ModelArch` block —
/// `u32 name_len` + UTF-8 name (≤ `MODEL_CARD_NAME_MAX`), zero-padded to a
/// 4-byte boundary.  `ModelArch::model_card_hash` has always been
/// crc32(name); v3 packs are verified against it at parse time so the
/// label can never desync from what the packer hashed.
pub const PACK_VERSION_V3: u32 = 3;
/// v4 (2026-11-06): a 16-byte `MoE` block ([`MoeHeader`], 4 × u32) follows the
/// v3 model-card name section.  `expert_count == 0` is a dense pack; nonzero
/// declares a block-sparse `MoE` (first arch: OLMoE-1B-7B) whose FFN weight
/// sections are router + stacked per-expert tensors instead of dense w1/w2/w3.
pub const PACK_VERSION_V4: u32 = 4;
pub const PACK_VERSION_MAX: u32 = PACK_VERSION_V4;
pub const MODEL_CARD_NAME_MAX: usize = 64;
pub const ARCH_LLAMA: u32 = 1;
pub const QUANT_Q4_ROW32: u32 = 1;
/// `MoE` mixed pack (2026-11-07): every dense section is `Q4_0` row-32; the `MoE`
/// expert stacks (gate/down/up) are Q2S 2-bit superblocks (`llm_q2s`).
/// Valid only on pack v4 with a `MoE` header — the engine's `parse_pack`
/// rejects the combination otherwise.
pub const QUANT_MOE_Q2S: u32 = 2;
/// `MoE` mixed pack (2026-11-11): expert stacks are Q3S 3-bit superblocks
/// (`llm_q3s`) — half the Q2S quant error, still RAM-resident on the 8 GB
/// board (pack ~3.1 GiB).  Same v4 + MoE-header restriction.
pub const QUANT_MOE_Q3S: u32 = 3;
/// Dense Q8 pack (2026-11-15): every dense body tensor (wq/wk/wv/wo,
/// w1/w2/w3, an untied classifier) is 8-bit with one f32 scale per 32
/// weights (`llm_q8`); the embedding follows `ModelArch.reserved` (2 = Q8).
/// Dense models only — refused on a pack that carries a `MoE` header.
pub const QUANT_DENSE_Q8: u32 = 4;
/// Dense ternary pack (2026-12-23): the body tensors (wq/wk/wv/wo, w1/w2/w3)
/// are 2-bit -1/0/+1 rows with one f32 scale each (`llm_ternary`).  Only for
/// models TRAINED ternary.  The embedding stays Q8 or F16
/// (`ModelArch.reserved`) and an untied classifier is Q8.  Dense only.
pub const QUANT_DENSE_T2: u32 = 5;
/// Identity of a pack for everything cached ACROSS loads — KV snapshots, KV
/// prefix blocks, the prompt cache.  It is the model-card hash, with the
/// weight encoding mixed in for the dense-Q8 family (2026-11-15).
///
/// Why: the card hash is crc32 of the family NAME, and a Q4 and a Q8 build
/// of one model can share a name (explicit `--family`, a GGUF without
/// `general.name`, a name truncated at 64 bytes).  Cached K/V rows from one
/// encoding must never be adopted by the other.
///
/// Every pack that existed before Q8 (dense Q4 / `MoE`, embedding Q4 or F16)
/// keeps `model_card_hash` unchanged, so persisted snapshots and host-baked
/// KV seeds stay valid.
pub fn pack_identity_hash(model_card_hash: u32, quant: u32, embed_format: u32) -> u32 {
    let q8_body = quant == QUANT_DENSE_Q8;
    let q8_embed = embed_format == 2;
    if quant == QUANT_DENSE_T2 {
        // Tags 9..=12: clear of the Q4/Q8 ones below (at most 8).
        return model_card_hash ^ 0x9E37_79B9u32.wrapping_mul(9 + embed_format.min(3));
    }
    if !q8_body && !q8_embed {
        return model_card_hash;
    }
    // Distinct non-zero tags for (body, embedding); the multiplier is odd,
    // so the mixed-in word is never zero and never collides across tags.
    let tag = 1 + u32::from(q8_body) * 4 + embed_format.min(3);
    model_card_hash ^ 0x9E37_79B9u32.wrapping_mul(tag)
}

pub const HEADER_U32_COUNT: usize = 20;
pub const HEADER_BYTES_V1: usize = PACK_MAGIC.len() + HEADER_U32_COUNT * 4; // 88
pub const HEADER_BYTES_V2: usize = HEADER_BYTES_V1 + MODEL_ARCH_U32_COUNT * 4; // 152

/// Number of `u32` words in the v4 `MoE` block.
pub const MOE_HEADER_U32_COUNT: usize = 4;
/// v4 `MoE` block size in bytes.
pub const MOE_HEADER_BYTES: usize = MOE_HEADER_U32_COUNT * 4; // 16

// Compile-time guards against accidental constant drift.
const _: () = assert!(HEADER_BYTES_V1 == 88, "v1 header size mismatch");
const _: () = assert!(HEADER_BYTES_V2 == 152, "v2 header size mismatch");
const _: () = assert!(MOE_HEADER_BYTES == 16, "MoE block size mismatch");

/// v4 `MoE` block — Mixtral-style block-sparse routing parameters.
///
/// Wire layout (16 bytes, immediately after the v3 model-card name section):
/// `[expert_count u32][expert_used u32][flags u32][reserved u32]`.
///
/// `flags` bit 0 = `norm_topk_prob`: when set, the selected experts' routing
/// weights are renormalized to sum to 1 (Qwen-MoE style); when clear, the raw
/// softmax weights are used as-is (OLMoE-1B-7B, Mixtral — llama.cpp
/// `norm_w=false`).  A dense pack carries all zeros.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct MoeHeader {
    /// Total experts per `MoE` layer (OLMoE-1B-7B: 64).  0 = dense model.
    pub expert_count: u32,
    /// Experts run per token (OLMoE-1B-7B: 8).
    pub expert_used: u32,
    /// Bit 0 = `norm_topk_prob`.  Other bits reserved, must be 0.
    pub flags: u32,
    pub reserved: u32,
}

impl MoeHeader {
    /// All-zero dense marker.
    pub const DENSE: Self = Self {
        expert_count: 0,
        expert_used: 0,
        flags: 0,
        reserved: 0,
    };

    /// Bit 0 of `flags`: renormalize the selected routing weights to sum 1.
    pub fn norm_topk_prob(&self) -> bool {
        self.flags & 1 != 0
    }

    /// Reject malformed blocks.  Dense (all-zero) is always valid; a nonzero
    /// `expert_count` requires `1 <= expert_used <= expert_count` and zero
    /// reserved/unknown-flag bits so a corrupt pack fails fast at parse
    /// instead of mis-routing every token.
    pub fn validate(&self) -> Result<(), HeaderParseError> {
        if self.expert_count == 0 {
            if self.expert_used != 0 || self.flags != 0 || self.reserved != 0 {
                return Err(HeaderParseError::InvalidMoeHeader);
            }
            return Ok(());
        }
        // `llm_moe::route_topk` tracks the used-set in a fixed 256-entry
        // bitmap; anything larger is rejected here so the router never has
        // to fail mid-decode.
        if self.expert_count > 256
            || self.expert_used == 0
            || self.expert_used > self.expert_count
            || self.flags & !1 != 0
            || self.reserved != 0
        {
            return Err(HeaderParseError::InvalidMoeHeader);
        }
        Ok(())
    }

    /// True when this pack carries routed experts (block-sparse FFN).
    pub fn is_moe(&self) -> bool {
        self.expert_count > 0
    }
}

/// Parsed `.nxllm` header — fields are decoded in wire order, plus a
/// synthesised `ModelArch` for v1 packs and the byte count consumed.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PackHeader {
    pub version: u32,
    /// Legacy "arch" header word — currently always `ARCH_LLAMA` (1). Pack v2
    /// uses the richer `ModelArch::arch_kind` for family dispatch.
    pub arch_id: u32,
    pub quant: u32,
    pub dim: u32,
    pub hidden_dim: u32,
    pub layers: u32,
    pub heads: u32,
    pub kv_heads: u32,
    pub vocab_size: u32,
    pub seq_len: u32,
    pub bos_token: u32,
    pub eos_token: u32,
    pub unk_token: u32,
    pub shared_classifier: u32,
    pub piece_count: u32,
    pub max_piece_bytes: u32,
    pub reserved: [u32; 4],
    /// Default for v1, decoded from the pack for v2.
    pub model_arch: ModelArch,
    /// Bytes consumed by the header (88 for v1, 152 for v2, variable for
    /// v3 — 156 + padded name). The pack continuation (piece table, weight
    /// tensors) starts at this offset.
    pub header_bytes: usize,
    /// v3 model-card name (family label), hash-verified; empty for v1/v2.
    pub family_name: [u8; MODEL_CARD_NAME_MAX],
    pub family_name_len: u8,
    /// v4 `MoE` block; `MoeHeader::DENSE` (all zero) for v1..v3 packs.
    pub moe: MoeHeader,
}

impl PackHeader {
    /// The hash-verified model-card family label (v3+), None for v1/v2
    /// packs (callers fall back to signature derivation).
    pub fn family_name(&self) -> Option<&str> {
        if self.family_name_len == 0 {
            return None;
        }
        core::str::from_utf8(&self.family_name[..self.family_name_len as usize]).ok()
    }
}

/// Local CRC32 (IEEE 802.3, matches `zlib.crc32` and `kernel::crypto::crc32`)
/// so this file stays free of kernel imports for host-side `#[path]` mounting.
fn crc32_local(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum HeaderParseError {
    TooSmall,
    BadMagic,
    UnsupportedVersion(u32),
    UnsupportedArch(u32),
    UnsupportedQuant(u32),
    /// `dim == 0`, `heads == 0`, `kv_heads == 0`, `dim % heads != 0`, or
    /// `heads % kv_heads != 0`. Cross-field consistency the parser owns.
    InvalidGeometry,
    /// `ModelArch::validate` rejected the v2 descriptor block.
    InvalidModelArch,
    /// v3 model-card name section malformed, or its crc32 does not match
    /// `model_card_hash` (label/hash desync — refuse rather than mislabel).
    BadModelCard,
    /// v4 `MoE` block failed `MoeHeader::validate` (dense-but-nonzero,
    /// `expert_used` out of range, or reserved/unknown flag bits set).
    InvalidMoeHeader,
}

pub fn parse_pack_header(data: &[u8]) -> Result<PackHeader, HeaderParseError> {
    if data.len() < HEADER_BYTES_V1 {
        return Err(HeaderParseError::TooSmall);
    }
    if &data[..PACK_MAGIC.len()] != PACK_MAGIC {
        return Err(HeaderParseError::BadMagic);
    }

    let mut off = PACK_MAGIC.len();
    let mut next_u32 = || {
        let b: [u8; 4] = data[off..off + 4].try_into().unwrap();
        off += 4;
        u32::from_le_bytes(b)
    };

    let version = next_u32();
    let arch_id = next_u32();
    let quant = next_u32();
    if version > PACK_VERSION_MAX {
        return Err(HeaderParseError::UnsupportedVersion(version));
    }
    if arch_id != ARCH_LLAMA {
        return Err(HeaderParseError::UnsupportedArch(arch_id));
    }
    if quant != QUANT_Q4_ROW32
        && quant != QUANT_MOE_Q2S
        && quant != QUANT_MOE_Q3S
        && quant != QUANT_DENSE_Q8
        && quant != QUANT_DENSE_T2
    {
        return Err(HeaderParseError::UnsupportedQuant(quant));
    }

    let dim = next_u32();
    let hidden_dim = next_u32();
    let layers = next_u32();
    let heads = next_u32();
    let kv_heads = next_u32();
    let vocab_size = next_u32();
    let seq_len = next_u32();
    let bos_token = next_u32();
    let eos_token = next_u32();
    let unk_token = next_u32();
    let shared_classifier = next_u32();
    let piece_count = next_u32();
    let max_piece_bytes = next_u32();
    let reserved = [next_u32(), next_u32(), next_u32(), next_u32()];

    if dim == 0 || heads == 0 || kv_heads == 0 || dim % heads != 0 || heads % kv_heads != 0 {
        return Err(HeaderParseError::InvalidGeometry);
    }

    let (model_arch, header_bytes) = if version == PACK_VERSION_V1 {
        (
            ModelArch::default_v1(dim as usize, heads as usize),
            HEADER_BYTES_V1,
        )
    } else {
        // v2: read the 16-u32 `ModelArch` block immediately after the standard
        // header. We've already bumped `off` past byte 88, so the next 16
        // u32 reads land on the ModelArch slots.
        if data.len() < HEADER_BYTES_V2 {
            return Err(HeaderParseError::TooSmall);
        }
        let mut words = [0u32; MODEL_ARCH_U32_COUNT];
        for w in &mut words {
            *w = next_u32();
        }
        let arch = ModelArch {
            arch_kind: words[0],
            act_fn: words[1],
            norm_kind: words[2],
            rope_theta_x1000: words[3],
            rope_scaling_kind: words[4],
            rope_scaling_factor_x1000: words[5],
            swa_window: words[6],
            swa_pattern: words[7],
            tie_embeds: words[8],
            final_logit_softcap_x1000: words[9],
            attn_logit_softcap_x1000: words[10],
            head_dim: words[11],
            model_card_hash: words[12],
            tokenizer_kind: words[13],
            vocab_size: words[14],
            reserved: words[15],
        };
        arch.validate(dim as usize, seq_len as usize)
            .map_err(|_| HeaderParseError::InvalidModelArch)?;
        (arch, HEADER_BYTES_V2)
    };

    // v3: hash-verified model-card name section after the ModelArch block.
    let mut family_name = [0u8; MODEL_CARD_NAME_MAX];
    let mut family_name_len = 0u8;
    let mut header_bytes = header_bytes;
    if version >= PACK_VERSION_V3 {
        if data.len() < header_bytes + 4 {
            return Err(HeaderParseError::TooSmall);
        }
        let name_len = next_u32() as usize;
        if name_len == 0 || name_len > MODEL_CARD_NAME_MAX {
            return Err(HeaderParseError::BadModelCard);
        }
        let padded = (name_len + 3) & !3;
        if data.len() < header_bytes + 4 + padded {
            return Err(HeaderParseError::TooSmall);
        }
        let name = &data[header_bytes + 4..header_bytes + 4 + name_len];
        if crc32_local(name) != model_arch.model_card_hash || core::str::from_utf8(name).is_err() {
            return Err(HeaderParseError::BadModelCard);
        }
        family_name[..name_len].copy_from_slice(name);
        family_name_len = name_len as u8;
        header_bytes += 4 + padded;
    }

    // v4: MoE block after the model-card name.  Dense packs (and every
    // pre-v4 pack) decode as `MoeHeader::DENSE`; the FFN weight-section
    // interpretation downstream keys off `moe.is_moe()`, never off the arch
    // kind alone, so a dense Olmoe-architecture probe pack still parses.
    // NOTE: `off` is NOT positioned here — the v3 name section advanced
    // `header_bytes` past the name but left `off` right after `name_len`.
    let mut moe = MoeHeader::DENSE;
    if version >= PACK_VERSION_V4 {
        if data.len() < header_bytes + MOE_HEADER_BYTES {
            return Err(HeaderParseError::TooSmall);
        }
        let mut w = header_bytes;
        let mut moe_u32 = || {
            let b: [u8; 4] = data[w..w + 4].try_into().unwrap();
            w += 4;
            u32::from_le_bytes(b)
        };
        moe = MoeHeader {
            expert_count: moe_u32(),
            expert_used: moe_u32(),
            flags: moe_u32(),
            reserved: moe_u32(),
        };
        moe.validate()?;
        header_bytes += MOE_HEADER_BYTES;
    }
    // Dense Q8 has no expert-stack format: a MoE pack claiming it is
    // malformed (its expert sections could only be misread).
    if matches!(quant, QUANT_DENSE_Q8 | QUANT_DENSE_T2) && moe.is_moe() {
        return Err(HeaderParseError::InvalidMoeHeader);
    }

    Ok(PackHeader {
        version,
        arch_id,
        quant,
        dim,
        hidden_dim,
        layers,
        heads,
        kv_heads,
        vocab_size,
        seq_len,
        bos_token,
        eos_token,
        unk_token,
        shared_classifier,
        piece_count,
        max_piece_bytes,
        reserved,
        model_arch,
        header_bytes,
        family_name,
        family_name_len,
        moe,
    })
}

/// Build a minimal v1 header (88 bytes) into `out`. Test helper used by
/// host-side unit tests in `tests/kernel_unit_tests.rs`.
#[cfg(test)]
pub fn write_minimal_v1_header(
    out: &mut alloc::vec::Vec<u8>,
    dim: u32,
    hidden_dim: u32,
    layers: u32,
    heads: u32,
    kv_heads: u32,
    vocab_size: u32,
    seq_len: u32,
    piece_count: u32,
) {
    out.extend_from_slice(PACK_MAGIC);
    let words = [
        PACK_VERSION_V1,
        ARCH_LLAMA,
        QUANT_Q4_ROW32,
        dim,
        hidden_dim,
        layers,
        heads,
        kv_heads,
        vocab_size,
        seq_len,
        1, // bos
        2, // eos
        0, // unk
        0, // shared_classifier
        piece_count,
        0, // max_piece_bytes
        0,
        0,
        0,
        0, // reserved x 4
    ];
    for w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
}

/// Build a minimal v2 header (152 bytes) into `out` with the given
/// `ModelArch` block.
#[cfg(test)]
pub fn write_minimal_v2_header(
    out: &mut alloc::vec::Vec<u8>,
    dim: u32,
    hidden_dim: u32,
    layers: u32,
    heads: u32,
    kv_heads: u32,
    vocab_size: u32,
    seq_len: u32,
    piece_count: u32,
    arch: &ModelArch,
) {
    out.extend_from_slice(PACK_MAGIC);
    let words = [
        PACK_VERSION_V2,
        ARCH_LLAMA,
        QUANT_Q4_ROW32,
        dim,
        hidden_dim,
        layers,
        heads,
        kv_heads,
        vocab_size,
        seq_len,
        1, // bos
        2, // eos
        0, // unk
        0, // shared_classifier
        piece_count,
        0, // max_piece_bytes
        0,
        0,
        0,
        0, // reserved x 4
    ];
    for w in words {
        out.extend_from_slice(&w.to_le_bytes());
    }
    let arch_words = [
        arch.arch_kind,
        arch.act_fn,
        arch.norm_kind,
        arch.rope_theta_x1000,
        arch.rope_scaling_kind,
        arch.rope_scaling_factor_x1000,
        arch.swa_window,
        arch.swa_pattern,
        arch.tie_embeds,
        arch.final_logit_softcap_x1000,
        arch.attn_logit_softcap_x1000,
        arch.head_dim,
        arch.model_card_hash,
        arch.tokenizer_kind,
        arch.vocab_size,
        arch.reserved,
    ];
    for w in arch_words {
        out.extend_from_slice(&w.to_le_bytes());
    }
}

/// Build a v4 header (v2 block + v3 model-card name + 16-byte MoE block)
/// into `out`. Test helper used by host-side unit tests.
#[cfg(test)]
pub fn write_minimal_v4_header(
    out: &mut alloc::vec::Vec<u8>,
    dim: u32,
    hidden_dim: u32,
    layers: u32,
    heads: u32,
    kv_heads: u32,
    vocab_size: u32,
    seq_len: u32,
    piece_count: u32,
    arch: &ModelArch,
    family_name: &str,
    moe: &MoeHeader,
) {
    write_minimal_v2_header(
        out,
        dim,
        hidden_dim,
        layers,
        heads,
        kv_heads,
        vocab_size,
        seq_len,
        piece_count,
        arch,
    );
    // Patch the version word (byte offset 8, right after the magic) from
    // v2 to v4 — the rest of the v2 layout is unchanged.
    out[PACK_MAGIC.len()..PACK_MAGIC.len() + 4].copy_from_slice(&PACK_VERSION_V4.to_le_bytes());
    let name = family_name.as_bytes();
    out.extend_from_slice(&(name.len() as u32).to_le_bytes());
    out.extend_from_slice(name);
    let pad = (4 + name.len()).next_multiple_of(4) - (4 + name.len());
    out.extend_from_slice(&[0u8; 3][..pad]);
    out.extend_from_slice(&moe.expert_count.to_le_bytes());
    out.extend_from_slice(&moe.expert_used.to_le_bytes());
    out.extend_from_slice(&moe.flags.to_le_bytes());
    out.extend_from_slice(&moe.reserved.to_le_bytes());
}
