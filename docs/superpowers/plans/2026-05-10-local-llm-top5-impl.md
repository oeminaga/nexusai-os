# Local LLM TOP‑5 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Extend the on‑device LLM runtime so a single hardened decoder executes the top‑5 small open instruction‑tuned models (Llama 3.2 1B, Qwen 2.5 1.5B, Gemma 2 2B, Phi‑3.5 Mini, TinyLlama 1.1B) via pack v2 + ModelArch dispatch, plus a feature‑gated in‑kernel GGUF reader (Q4_0 only).

**Architecture:** One decoder hot path branches on a 16‑u32 `ModelArch` descriptor in `.nxllm` v2 packs. v1 packs synthesize a default ModelArch (TinyLlama). Two model‑intake paths share the decoder: host `gguf_to_nxllm.py` (canonical) and feature‑gated `llm-gguf-direct` in‑kernel reader. **Q4 row‑32 is the only quant; no HIPAA gate on local inference.**

**Tech Stack:** Rust `no_std` (kernel), `libm` (math), `spin::Mutex`, Python 3 with numpy/safetensors/sentencepiece (host packers), `cargo test-host` (host‑target unit tests at `aarch64-apple-darwin`).

**Spec:** [docs/superpowers/specs/2026-05-10-local-llm-top5-design.md](../specs/2026-05-10-local-llm-top5-design.md)

**Build commands used in tests:**
- `cargo check 2>&1 | tail -1` — must end with "Finished dev"
- `cargo test-host` — alias for `cargo test --target aarch64-apple-darwin`. Currently 168 tests, target ~180 after this plan.

---

## Phase 1 — Pack v2 foundation (Tasks 1–4)

After this phase: `ModelArch` struct exists, parse_pack accepts v2 headers, v1 packs synthesize a default ModelArch and continue to load. Existing TinyLlama still passes its golden test byte‑for‑byte.

### Task 1: Add `ModelArch` struct and constants

**Files:**
- Modify: `src/kernel/llm_engine.rs:13-47` (constants block) and around `:127` (struct definitions)
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing test**

Append to `tests/kernel_unit_tests.rs`:

```rust
#[test]
fn model_arch_default_is_llama_tinyllama() {
    use llm_engine::{ModelArch, ArchKind, ActFn, NormKind, RopeScalingKind};
    let a = ModelArch::default_v1(64, 4); // dim=64, heads=4
    assert_eq!(a.arch_kind, ArchKind::Llama as u32);
    assert_eq!(a.act_fn, ActFn::Silu as u32);
    assert_eq!(a.norm_kind, NormKind::Rmsnorm as u32);
    assert_eq!(a.rope_theta_x1000, 10_000_000);
    assert_eq!(a.rope_scaling_kind, RopeScalingKind::None as u32);
    assert_eq!(a.swa_window, 0);
    assert_eq!(a.tie_embeds, 0);
    assert_eq!(a.final_logit_softcap_x1000, 0);
    assert_eq!(a.attn_logit_softcap_x1000, 0);
    assert_eq!(a.head_dim, 16);   // dim / heads
}

#[test]
fn model_arch_validate_rejects_unknown_arch_kind() {
    use llm_engine::{ModelArch, ModelArchValidationError};
    let mut a = ModelArch::default_v1(64, 4);
    a.arch_kind = 99;
    assert!(matches!(a.validate(64, 1024), Err(ModelArchValidationError::UnknownArch(99))));
}

#[test]
fn model_arch_validate_rejects_swa_larger_than_seq() {
    use llm_engine::ModelArch;
    let mut a = ModelArch::default_v1(64, 4);
    a.swa_window = 8192;
    assert!(a.validate(64, 4096).is_err());
}
```

- [ ] **Step 2: Run test to verify it fails**

```
cargo test-host model_arch_default_is_llama_tinyllama 2>&1 | tail -3
```

Expected: FAIL with "cannot find type/value `ModelArch`".

- [ ] **Step 3: Add the struct, enums, default + validate**

In `src/kernel/llm_engine.rs`, after the `EngineErrorCode` block (~line 87), add:

```rust
#[repr(u32)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum ArchKind {
    Llama = 1,
    Gemma2 = 2,
    Phi3 = 3,
    Qwen2 = 4,
}

#[repr(u32)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum ActFn {
    Silu = 1,
    GeluTanh = 2,
}

#[repr(u32)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum NormKind {
    Rmsnorm = 1,
    RmsnormGemma = 2,
}

#[repr(u32)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum RopeScalingKind {
    None = 0,
    Llama3 = 1,
    LongRope = 2,
}

#[repr(u32)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum TokenizerKind {
    SpLlama1 = 1,
    SpLlama2 = 2,
    SpGemma = 3,
    HfBpeLlama3 = 4,
    HfBpeQwen2 = 5,
}

pub const MODEL_ARCH_U32_COUNT: usize = 16;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ModelArch {
    pub arch_kind: u32,
    pub act_fn: u32,
    pub norm_kind: u32,
    pub rope_theta_x1000: u32,
    pub rope_scaling_kind: u32,
    pub rope_scaling_factor_x1000: u32,
    pub swa_window: u32,
    pub swa_pattern: u32,
    pub tie_embeds: u32,
    pub final_logit_softcap_x1000: u32,
    pub attn_logit_softcap_x1000: u32,
    pub head_dim: u32,
    pub model_card_hash: u32,
    pub tokenizer_kind: u32,
    pub vocab_size: u32,
    pub reserved: u32,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ModelArchValidationError {
    UnknownArch(u32),
    UnknownActFn(u32),
    UnknownNormKind(u32),
    UnknownRopeScaling(u32),
    UnknownTokenizerKind(u32),
    SwaWindowExceedsSeqLen { window: u32, seq_len: u32 },
    HeadDimMismatch { head_dim: u32, heads: u32, dim: u32 },
    ReservedNonZero,
}

impl ModelArch {
    pub const fn default_v1(dim: usize, heads: usize) -> Self {
        let head_dim = if heads == 0 { 0 } else { dim / heads };
        Self {
            arch_kind: ArchKind::Llama as u32,
            act_fn: ActFn::Silu as u32,
            norm_kind: NormKind::Rmsnorm as u32,
            rope_theta_x1000: 10_000_000,
            rope_scaling_kind: RopeScalingKind::None as u32,
            rope_scaling_factor_x1000: 0,
            swa_window: 0,
            swa_pattern: 0,
            tie_embeds: 0,
            final_logit_softcap_x1000: 0,
            attn_logit_softcap_x1000: 0,
            head_dim: head_dim as u32,
            model_card_hash: 0,
            tokenizer_kind: TokenizerKind::SpLlama1 as u32,
            vocab_size: 0,
            reserved: 0,
        }
    }

    pub fn validate(&self, dim: usize, seq_len: usize) -> Result<(), ModelArchValidationError> {
        if !matches!(self.arch_kind, 1 | 2 | 3 | 4) {
            return Err(ModelArchValidationError::UnknownArch(self.arch_kind));
        }
        if !matches!(self.act_fn, 1 | 2) {
            return Err(ModelArchValidationError::UnknownActFn(self.act_fn));
        }
        if !matches!(self.norm_kind, 1 | 2) {
            return Err(ModelArchValidationError::UnknownNormKind(self.norm_kind));
        }
        if !matches!(self.rope_scaling_kind, 0 | 1 | 2) {
            return Err(ModelArchValidationError::UnknownRopeScaling(self.rope_scaling_kind));
        }
        if !matches!(self.tokenizer_kind, 1 | 2 | 3 | 4 | 5) {
            return Err(ModelArchValidationError::UnknownTokenizerKind(self.tokenizer_kind));
        }
        if self.swa_window as usize > seq_len {
            return Err(ModelArchValidationError::SwaWindowExceedsSeqLen {
                window: self.swa_window,
                seq_len: seq_len as u32,
            });
        }
        // head_dim * heads must be >= dim (Phi-3.5: head_dim < dim/heads is OK; head_dim > dim/heads also OK)
        // We only insist that the projection space accommodates the model dim.
        if self.head_dim == 0 {
            return Err(ModelArchValidationError::HeadDimMismatch {
                head_dim: self.head_dim, heads: 0, dim: dim as u32,
            });
        }
        if self.reserved != 0 {
            return Err(ModelArchValidationError::ReservedNonZero);
        }
        Ok(())
    }
}
```

Re‑export at the top of `tests/kernel_unit_tests.rs` if needed by adjusting the `use crate::...` block.

- [ ] **Step 4: Run tests to verify they pass**

```
cargo test-host model_arch 2>&1 | tail -10
```

Expected: 3 tests pass.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): add ModelArch descriptor for pack v2 dispatch"
```

---

### Task 2: Add `apply_softcap` and `gelu_tanh` numerics helpers

**Files:**
- Modify: `src/kernel/llm_engine.rs` (add helpers near top of file after constants)
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing tests**

Append to `tests/kernel_unit_tests.rs`:

```rust
#[test]
fn gemma2_softcap_matches_reference() {
    use llm_engine::apply_softcap;
    // cap=30. Reference: y = 30 * tanh(x/30). Hand-computed in Python (max abs error < 1e-6).
    let mut xs = [0.0_f32, 1.0, -1.0, 5.0, -5.0, 30.0, -30.0, 60.0, -60.0, 100.0];
    let expected = [
        0.0_f32, 0.99963147, -0.99963147, 4.954088, -4.954088,
        22.844810, -22.844810, 28.722733, -28.722733, 29.851988,
    ];
    apply_softcap(&mut xs, 30.0);
    for (got, exp) in xs.iter().zip(expected.iter()) {
        assert!((got - exp).abs() < 1e-3, "got {got} expected {exp}");
    }
}

#[test]
fn gelu_tanh_matches_reference() {
    use llm_engine::gelu_tanh;
    // Reference values from torch.nn.functional.gelu(x, approximate="tanh")
    let cases = [
        (0.0_f32, 0.0_f32),
        (1.0, 0.84119),
        (-1.0, -0.15881),
        (2.0, 1.95459),
        (-2.0, -0.04540),
        (5.0, 5.0),
        (-5.0, -1.43e-9),
    ];
    for (x, exp) in cases {
        let y = gelu_tanh(x);
        assert!((y - exp).abs() < 1e-3, "x={x} got={y} exp={exp}");
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

```
cargo test-host -- gemma2_softcap_matches_reference gelu_tanh_matches_reference 2>&1 | tail -5
```

Expected: FAIL — `apply_softcap` / `gelu_tanh` not found.

- [ ] **Step 3: Add the helpers**

In `src/kernel/llm_engine.rs`, near the top (after the constants block):

```rust
#[inline]
pub fn apply_softcap(xs: &mut [f32], cap: f32) {
    if cap == 0.0 { return; }
    let inv = 1.0 / cap;
    for x in xs.iter_mut() {
        *x = cap * libm::tanhf(*x * inv);
    }
}

#[inline]
pub fn gelu_tanh(x: f32) -> f32 {
    // 0.5 * x * (1 + tanh(sqrt(2/π) * (x + 0.044715 * x^3)))
    const C: f32 = 0.7978845608_f32;
    let x3 = x * x * x;
    0.5 * x * (1.0 + libm::tanhf(C * (x + 0.044715 * x3)))
}
```

- [ ] **Step 4: Run tests to verify they pass**

```
cargo test-host -- gemma2_softcap gelu_tanh 2>&1 | tail -5
```

Expected: 2 tests pass.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): add apply_softcap and gelu_tanh helpers"
```

---

### Task 3: Bump pack version and parse v2 header

**Files:**
- Modify: `src/kernel/llm_engine.rs` — `PACK_VERSION` const, `parse_pack`
- Test: `tests/kernel_unit_tests.rs`

Locate the existing `parse_pack` function (search for `fn parse_pack`). It currently reads `HEADER_U32_COUNT = 20` u32 fields. We extend to optionally read the `ModelArch` block when `version == 2`.

- [ ] **Step 1: Write the failing tests**

Append to `tests/kernel_unit_tests.rs`:

```rust
#[test]
fn parse_pack_v1_synthesizes_default_model_arch() {
    use llm_engine::test_helpers;
    // Build a minimal v1 pack with only the standard 20-u32 header + tiny tokenizer + 1-layer Q4 weights.
    let pack = test_helpers::build_minimal_v1_pack();
    let arch = test_helpers::peek_model_arch(&pack);
    assert_eq!(arch.arch_kind, llm_engine::ArchKind::Llama as u32);
    assert_eq!(arch.tokenizer_kind, llm_engine::TokenizerKind::SpLlama1 as u32);
}

#[test]
fn parse_pack_v2_reads_model_arch_block() {
    use llm_engine::test_helpers;
    let pack = test_helpers::build_minimal_v2_pack(llm_engine::ModelArch {
        arch_kind: llm_engine::ArchKind::Gemma2 as u32,
        act_fn: llm_engine::ActFn::GeluTanh as u32,
        norm_kind: llm_engine::NormKind::RmsnormGemma as u32,
        swa_window: 4096,
        final_logit_softcap_x1000: 30_000,
        attn_logit_softcap_x1000: 50_000,
        ..llm_engine::ModelArch::default_v1(64, 4)
    });
    let arch = test_helpers::peek_model_arch(&pack);
    assert_eq!(arch.arch_kind, llm_engine::ArchKind::Gemma2 as u32);
    assert_eq!(arch.swa_window, 4096);
    assert_eq!(arch.final_logit_softcap_x1000, 30_000);
}
```

- [ ] **Step 2: Run to verify failure**

```
cargo test-host parse_pack_v 2>&1 | tail -5
```

Expected: FAIL — `test_helpers` module not found.

- [ ] **Step 3: Add `test_helpers` module + extend `parse_pack`**

> **Canonical `test_helpers` API** (used by all subsequent tasks — define once here, reuse everywhere):
> - `build_synthetic_pack_with_arch(arch: ModelArch) -> Vec<u8>` — 1‑layer, dim=8, hidden=16, vocab=32, seq=16, deterministic small weights. Splices the given `ModelArch` into a v2 header.
> - `build_minimal_v1_pack() -> Vec<u8>` — same shape but v1 header (no `ModelArch` block).
> - `build_minimal_v2_pack(arch: ModelArch) -> Vec<u8>` — v2 header, no real weights (header‑only inspection helper).
> - `peek_model_arch(pack: &[u8]) -> ModelArch` — reads the arch block (or default for v1).
> - `parse_pack_for_test(pack: &[u8]) -> Result<LoadedModel, EngineErrorCode>` — runs `parse_pack` and returns the result.
> - `forward_for_token(model: &LoadedModel, token_id: u32) -> Vec<f32>` — runs one decode step and returns the logits.
> - `forward_with_arch(arch: ModelArch) -> Vec<f32>` — composition of `build_synthetic_pack_with_arch` + `parse_pack_for_test` + `forward_for_token(_, 1)`.
> - `forward_with_arch_after_n_tokens(arch: ModelArch, n: usize) -> Vec<f32>` — same but feeds `n` tokens before the final logit read.
>
> All other tests in this plan call **only** these helpers. If a step shows a different name (e.g. `forward_one_token` in early drafts), use the canonical name above.


In `src/kernel/llm_engine.rs`:

a) Bump `PACK_VERSION`:

```rust
const PACK_VERSION_V1: u32 = 1;
const PACK_VERSION_V2: u32 = 2;
const PACK_VERSION_MAX: u32 = PACK_VERSION_V2;
```

(Replace the old `const PACK_VERSION: u32 = 1;`. Update its uses.)

b) In `parse_pack`, after reading the standard 20‑u32 header, branch:

```rust
let arch = if version == PACK_VERSION_V1 {
    ModelArch::default_v1(dim as usize, heads as usize)
} else if version == PACK_VERSION_V2 {
    // Read 16 more u32 starting at byte offset HEADER_U32_COUNT*4
    let off = HEADER_U32_COUNT * 4;
    if pack.len() < off + MODEL_ARCH_U32_COUNT * 4 {
        return Err(EngineErrorCode::ManifestInvalid);
    }
    let mut words = [0u32; MODEL_ARCH_U32_COUNT];
    for i in 0..MODEL_ARCH_U32_COUNT {
        let s = off + i * 4;
        words[i] = u32::from_le_bytes(pack[s..s + 4].try_into().unwrap());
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
        .map_err(|_| EngineErrorCode::ManifestInvalid)?;
    arch
} else {
    return Err(EngineErrorCode::ManifestInvalid);
};
```

c) Add a `pub mod test_helpers` module gated on `cfg(test)` or `cfg(feature = "host-test-helpers")` that builds tiny synthetic packs:

```rust
#[cfg(any(test, feature = "host-test-helpers"))]
pub mod test_helpers {
    use super::*;
    use alloc::vec::Vec;

    pub fn build_minimal_v1_pack() -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(PACK_MAGIC);
        write_header_u32(&mut p, &[
            PACK_VERSION_V1, ARCH_LLAMA, QUANT_Q4_ROW32,
            64,   // dim
            128,  // hidden_dim
            1,    // layers
            4,    // heads
            4,    // kv_heads
            32,   // vocab_size
            16,   // seq_len
            1, 2, 0,           // bos, eos, unk
            16,                // tokenizer_size_bytes (placeholder)
            16,                // tensors_offset (placeholder)
            16,                // tensors_size_bytes
            0, 0, 0, 0,        // reserved
        ]);
        // ... append minimal tokenizer + weights stubs (build via existing pack writer)
        p
    }

    pub fn build_minimal_v2_pack(arch: ModelArch) -> Vec<u8> {
        let mut p = build_minimal_v1_pack();
        // patch version to v2
        let v_off = PACK_MAGIC.len();
        p[v_off..v_off + 4].copy_from_slice(&PACK_VERSION_V2.to_le_bytes());
        // splice ModelArch block right after the v1 header
        let arch_off = PACK_MAGIC.len() + HEADER_U32_COUNT * 4;
        let mut block = [0u8; MODEL_ARCH_U32_COUNT * 4];
        let words = [
            arch.arch_kind, arch.act_fn, arch.norm_kind,
            arch.rope_theta_x1000, arch.rope_scaling_kind, arch.rope_scaling_factor_x1000,
            arch.swa_window, arch.swa_pattern, arch.tie_embeds,
            arch.final_logit_softcap_x1000, arch.attn_logit_softcap_x1000, arch.head_dim,
            arch.model_card_hash, arch.tokenizer_kind, arch.vocab_size, arch.reserved,
        ];
        for (i, w) in words.iter().enumerate() {
            block[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        p.splice(arch_off..arch_off, block.iter().copied());
        p
    }

    pub fn peek_model_arch(pack: &[u8]) -> ModelArch {
        let v_off = PACK_MAGIC.len();
        let version = u32::from_le_bytes(pack[v_off..v_off + 4].try_into().unwrap());
        let dim_off = PACK_MAGIC.len() + 3 * 4;       // 4th u32 in header
        let heads_off = PACK_MAGIC.len() + 6 * 4;     // 7th u32
        let dim = u32::from_le_bytes(pack[dim_off..dim_off + 4].try_into().unwrap());
        let heads = u32::from_le_bytes(pack[heads_off..heads_off + 4].try_into().unwrap());
        if version == PACK_VERSION_V1 {
            return ModelArch::default_v1(dim as usize, heads as usize);
        }
        let arch_off = PACK_MAGIC.len() + HEADER_U32_COUNT * 4;
        let mut words = [0u32; MODEL_ARCH_U32_COUNT];
        for i in 0..MODEL_ARCH_U32_COUNT {
            let s = arch_off + i * 4;
            words[i] = u32::from_le_bytes(pack[s..s + 4].try_into().unwrap());
        }
        ModelArch {
            arch_kind: words[0], act_fn: words[1], norm_kind: words[2],
            rope_theta_x1000: words[3], rope_scaling_kind: words[4],
            rope_scaling_factor_x1000: words[5], swa_window: words[6],
            swa_pattern: words[7], tie_embeds: words[8],
            final_logit_softcap_x1000: words[9], attn_logit_softcap_x1000: words[10],
            head_dim: words[11], model_card_hash: words[12],
            tokenizer_kind: words[13], vocab_size: words[14], reserved: words[15],
        }
    }

    fn write_header_u32(p: &mut Vec<u8>, words: &[u32]) {
        for w in words { p.extend_from_slice(&w.to_le_bytes()); }
    }
}
```

Note: the existing `parse_pack` already reads dim, heads, layers, seq_len, etc. — re‑use those locals. The v2 branch only adds the 16‑u32 read after the existing header.

- [ ] **Step 4: Run tests to verify pass**

```
cargo test-host parse_pack_v 2>&1 | tail -5
```

Expected: 2 tests pass.

- [ ] **Step 5: Verify TinyLlama golden still passes**

```
cargo test-host 2>&1 | tail -5
```

Expected: existing 168 tests pass + 2 new = 170 (or 173 with Task 1+2 already in).

- [ ] **Step 6: Commit**

```bash
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): parse pack v2 header with ModelArch block; v1 synthesizes default"
```

---

### Task 4: Store `ModelArch` in `LoadedModel`

**Files:**
- Modify: `src/kernel/llm_engine.rs` — extend `LoadedModel` struct, populate at load
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn loaded_model_carries_model_arch() {
    use llm_engine::test_helpers;
    let arch_in = llm_engine::ModelArch {
        arch_kind: llm_engine::ArchKind::Qwen2 as u32,
        tie_embeds: 1,
        ..llm_engine::ModelArch::default_v1(64, 4)
    };
    let pack = test_helpers::build_minimal_v2_pack(arch_in);
    let model = test_helpers::parse_pack_for_test(&pack).expect("parse");
    assert_eq!(model.arch().arch_kind, llm_engine::ArchKind::Qwen2 as u32);
    assert_eq!(model.arch().tie_embeds, 1);
}
```

- [ ] **Step 2: Run to verify failure**

```
cargo test-host loaded_model_carries_model_arch 2>&1 | tail -5
```

Expected: FAIL — `arch()` accessor not found.

- [ ] **Step 3: Add field + accessor**

In `LoadedModel` (near `:193`):

```rust
struct LoadedModel {
    manifest_path: String,
    family: String,
    pack: Box<[u8]>,
    config: LlamaConfig,
    arch: ModelArch,                  // NEW
    tokenizer: Tokenizer,
    weights: LlamaWeights,
    workspace: Workspace,
}

impl LoadedModel {
    pub fn arch(&self) -> &ModelArch { &self.arch }
}
```

In `parse_pack`, after the v1/v2 branch that produces `arch`, set `arch` in the returned `LoadedModel`.

Add `parse_pack_for_test` to `test_helpers` that exposes the resulting `LoadedModel` for inspection.

- [ ] **Step 4: Run tests**

```
cargo test-host 2>&1 | tail -3
```

Expected: existing tests + new ones pass.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): persist ModelArch on LoadedModel"
```

---

## Phase 2 — Numerics dispatch (Tasks 5–9)

After this phase: decoder branches on `arch.act_fn`, `arch.norm_kind`, `arch.swa_*`, `arch.*_softcap_x1000`, `arch.tie_embeds`. All current tests still pass (existing TinyLlama path is unchanged because `act_fn=Silu`, `norm_kind=Rmsnorm`, softcaps=0, swa=0).

### Task 5: Wire `apply_softcap` into attention scores and final logits

**Files:**
- Modify: `src/kernel/llm_engine.rs` — `forward_decode_step` (the existing decode hot path)
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Failing test**

```rust
#[test]
fn forward_applies_attn_and_final_softcap_when_set() {
    // Run two decode passes on synthetic 1-layer 8-dim weights:
    //   (A) softcaps disabled (current behaviour)
    //   (B) attn=50, final=30 — expect different logits
    let arch_a = llm_engine::ModelArch::default_v1(8, 2);
    let arch_b = llm_engine::ModelArch {
        attn_logit_softcap_x1000: 50_000,
        final_logit_softcap_x1000: 30_000,
        ..arch_a
    };
    let logits_a = llm_engine::test_helpers::forward_with_arch(arch_a);
    let logits_b = llm_engine::test_helpers::forward_with_arch(arch_b);
    let max_diff: f32 = logits_a.iter().zip(&logits_b)
        .map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(max_diff > 1e-4, "softcap should change logits, max_diff={max_diff}");
}
```

- [ ] **Step 2: Run, verify failure**

- [ ] **Step 3: Wire dispatch**

In `forward_decode_step` (the function that runs one decode step), find the attention‑scores loop. After computing scores into `att`, before the softmax, add:

```rust
if arch.attn_logit_softcap_x1000 != 0 {
    let cap = (arch.attn_logit_softcap_x1000 as f32) / 1000.0;
    apply_softcap(&mut att[..pos + 1], cap);
}
```

Find the final‑logits projection. After producing `logits` and before sampling, add:

```rust
if arch.final_logit_softcap_x1000 != 0 {
    let cap = (arch.final_logit_softcap_x1000 as f32) / 1000.0;
    apply_softcap(&mut logits, cap);
}
```

Pass `arch: &ModelArch` into `forward_decode_step` if not already; thread from `LoadedModel`.

- [ ] **Step 4: Run all tests, verify TinyLlama still byte‑equal**

```
cargo test-host 2>&1 | tail -5
```

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): apply attn+final softcap when ModelArch enables it"
```

---

### Task 6: Wire `gelu_tanh` into FFN dispatch

**Files:**
- Modify: `src/kernel/llm_engine.rs` — find the FFN block in `forward_decode_step` (search for `silu` or `swiglu`)

- [ ] **Step 1: Failing test**

```rust
#[test]
fn forward_uses_gelu_tanh_when_act_fn_is_gelu() {
    let arch_silu = llm_engine::ModelArch::default_v1(8, 2);
    let arch_gelu = llm_engine::ModelArch {
        act_fn: llm_engine::ActFn::GeluTanh as u32,
        ..arch_silu
    };
    let logits_silu = llm_engine::test_helpers::forward_with_arch(arch_silu);
    let logits_gelu = llm_engine::test_helpers::forward_with_arch(arch_gelu);
    let max_diff: f32 = logits_silu.iter().zip(&logits_gelu)
        .map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(max_diff > 1e-4, "act_fn switch should change FFN output");
}
```

- [ ] **Step 2: Verify failure**

- [ ] **Step 3: Implement dispatch**

Find the FFN code that does `hb[i] = silu(w1 @ x) * (w3 @ x)`. Replace the SiLU step with:

```rust
match arch.act_fn {
    x if x == ActFn::GeluTanh as u32 => {
        for i in 0..hidden_dim { hb[i] = gelu_tanh(hb[i]) * hb2[i]; }
    }
    _ => { // SiLU (default)
        for i in 0..hidden_dim { hb[i] = silu(hb[i]) * hb2[i]; }
    }
}
```

- [ ] **Step 4: Run tests**

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): dispatch FFN activation on ModelArch.act_fn"
```

---

### Task 7: Wire RMSNorm‑Gemma `(1 + w)` variant

**Files:**
- Modify: `src/kernel/llm_engine.rs` — `rmsnorm` helper or inline calls

- [ ] **Step 1: Failing test**

```rust
#[test]
fn rmsnorm_gemma_weight_plus_one() {
    use llm_engine::{rmsnorm_in_place, NormKind};
    let mut a = [1.0_f32, 2.0, 3.0, 4.0];
    let w = [0.1_f32, 0.2, 0.3, 0.4];
    let mut b = a;
    rmsnorm_in_place(&mut a, &w, NormKind::Rmsnorm);
    rmsnorm_in_place(&mut b, &w, NormKind::RmsnormGemma);
    // Gemma uses (1 + w), so b values are larger by ~ a * 1
    for i in 0..4 {
        assert!(b[i].abs() > a[i].abs(), "gemma should scale by 1+w (i={i}, a={}, b={})", a[i], b[i]);
    }
}
```

- [ ] **Step 2: Run, verify failure**

- [ ] **Step 3: Refactor / extend `rmsnorm` helper**

```rust
pub fn rmsnorm_in_place(x: &mut [f32], weight: &[f32], kind: NormKind) {
    let n = x.len();
    debug_assert_eq!(n, weight.len());
    let mut ss = 0.0_f32;
    for &v in x.iter() { ss += v * v; }
    ss = libm::sqrtf(ss / n as f32 + 1e-6);
    let inv = 1.0 / ss;
    match kind {
        NormKind::Rmsnorm => {
            for i in 0..n { x[i] = x[i] * inv * weight[i]; }
        }
        NormKind::RmsnormGemma => {
            for i in 0..n { x[i] = x[i] * inv * (1.0 + weight[i]); }
        }
    }
}
```

Replace existing inline rmsnorm calls in `forward_decode_step` with calls to `rmsnorm_in_place(..., NormKind::from_u32(arch.norm_kind))`. Add a `from_u32` helper on `NormKind`.

- [ ] **Step 4: Run tests; confirm TinyLlama still produces same output**

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): support RMSNorm Gemma variant via NormKind"
```

---

### Task 8: Wire SWA branch into attention score loop

**Files:**
- Modify: `src/kernel/llm_engine.rs` — attention loop

- [ ] **Step 1: Failing test**

```rust
#[test]
fn swa_reduces_to_full_when_window_ge_seq() {
    let arch_full = llm_engine::ModelArch::default_v1(8, 2);
    let arch_swa = llm_engine::ModelArch {
        swa_window: 16,            // >= seq_len (test pack is 16)
        swa_pattern: 0xFFFFFFFF,
        ..arch_full
    };
    let lf = llm_engine::test_helpers::forward_with_arch(arch_full);
    let ls = llm_engine::test_helpers::forward_with_arch(arch_swa);
    for i in 0..lf.len() {
        assert!((lf[i] - ls[i]).abs() < 1e-5, "swa with window>=seq should match full attention");
    }
}

#[test]
fn swa_with_small_window_changes_output() {
    let arch_full = llm_engine::ModelArch::default_v1(8, 2);
    let arch_swa = llm_engine::ModelArch {
        swa_window: 2,             // very narrow
        swa_pattern: 0xFFFFFFFF,
        ..arch_full
    };
    // Synthetic pack has seq_len=16; feed 8 tokens so SWA's 2-position window is < seq.
    let lf = llm_engine::test_helpers::forward_with_arch_after_n_tokens(arch_full, 8);
    let ls = llm_engine::test_helpers::forward_with_arch_after_n_tokens(arch_swa, 8);
    let max_diff: f32 = lf.iter().zip(&ls).map(|(a,b)| (a-b).abs()).fold(0.0, f32::max);
    assert!(max_diff > 1e-4, "narrow swa window should change output");
}
```

- [ ] **Step 2: Run, verify failure**

- [ ] **Step 3: Implement SWA**

In the attention score loop, change the lower bound:

```rust
let layer_uses_swa = arch.swa_window > 0
    && (arch.swa_pattern >> (layer_idx as u32 & 31)) & 1 == 1;
let lower = if layer_uses_swa {
    pos.saturating_sub(arch.swa_window as usize - 1)
} else { 0 };
for t in lower..=pos {
    // existing dot product q · k_t / sqrt(head_dim)
}
```

(The KV cache stays full‑length; this only narrows the score loop.)

- [ ] **Step 4: Run tests**

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): sliding-window attention dispatched by ModelArch"
```

---

### Task 9: Tied‑embeds aliasing

**Files:**
- Modify: `src/kernel/llm_engine.rs` — `parse_pack` (output proj omission); `forward_decode_step` (use embed table for output projection when tied)

- [ ] **Step 1: Failing test**

```rust
#[test]
fn tied_embed_uses_token_embedding_for_output() {
    let arch = llm_engine::ModelArch {
        tie_embeds: 1,
        ..llm_engine::ModelArch::default_v1(8, 2)
    };
    let pack = llm_engine::test_helpers::build_synthetic_pack_with_arch(arch);
    let model = llm_engine::test_helpers::parse_pack_for_test(&pack).expect("parse");
    // Engine should have classifier == None (output proj omitted on disk)
    assert!(model.classifier_is_tied());
}

#[test]
fn parse_pack_rejects_tied_with_explicit_classifier() {
    // Pack has tie_embeds=1 AND a separate classifier tensor present.
    // Build a tied pack and manually splice in a classifier tensor entry to force the conflict.
    let arch = llm_engine::ModelArch {
        tie_embeds: 1,
        ..llm_engine::ModelArch::default_v1(8, 2)
    };
    let pack = llm_engine::test_helpers::build_synthetic_pack_with_arch_and_explicit_classifier(arch);
    let err = llm_engine::test_helpers::parse_pack_for_test(&pack).unwrap_err();
    assert_eq!(err, llm_engine::EngineErrorCode::ManifestInvalid);
}
```

- [ ] **Step 2: Run, verify failure**

- [ ] **Step 3: Implement**

In `parse_pack`:
- After loading tensor table: if `arch.tie_embeds == 1` and a classifier tensor is present in the table → `Err(ManifestInvalid)`.
- If `arch.tie_embeds == 1` and absent: set `weights.classifier = None` (already an `Option<QuantTensor>`).

Add to `test_helpers`: `build_synthetic_pack_with_arch_and_explicit_classifier(arch)` — same as the canonical builder but always splices a `classifier` tensor entry, even when `tie_embeds == 1`. Used to drive the rejection test.

In the final‑logits projection inside `forward_decode_step`, when `weights.classifier.is_none()`, do the matvec against `weights.token_embedding` instead. The shape is identical (vocab × dim).

Add `classifier_is_tied()` accessor on `LoadedModel` for the test.

- [ ] **Step 4: Run tests**

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): tied output embeddings via ModelArch.tie_embeds"
```

---

## Phase 3 — Tokenizer (Tasks 10–14)

After this phase: SP path is config‑driven for 3 variants (Llama‑1, Llama‑2, Gemma‑256k); HF‑BPE path implemented for Llama 3.2 + Qwen 2.5.

### Task 10: Make SP tokenizer config‑driven

**Files:**
- Modify: `src/kernel/llm_engine.rs` — `Tokenizer` struct, encode path
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Failing test**

```rust
#[test]
fn sp_tokenizer_byte_fallback_emits_byte_pieces() {
    use llm_engine::test_helpers::build_sp_tokenizer_with_byte_fallback;
    let tok = build_sp_tokenizer_with_byte_fallback();
    // "ñ" is 0xC3 0xB1 — neither byte is a known piece, byte-fallback emits both
    let ids = tok.encode("ñ", /*add_bos=*/false);
    assert_eq!(ids.len(), 2);
    // Byte-fallback piece IDs are stored in single_byte_token[]
    assert_eq!(ids[0], tok.single_byte_token_id(0xC3));
    assert_eq!(ids[1], tok.single_byte_token_id(0xB1));
}
```

- [ ] **Step 2: Verify failure**

- [ ] **Step 3: Extend `Tokenizer`**

```rust
struct Tokenizer {
    kind: TokenizerKind,
    pieces: Vec<TokenPieceMeta>,
    pieces_index: hashbrown::HashMap<&'static [u8], u32>,  // built at load
    single_byte_token: [u32; 256],
    byte_fallback: bool,
    space_marker: &'static [u8],
    bos_token: u32,
    eos_token: u32,
    unk_token: u32,
    added_tokens: Vec<AddedToken>, // <= 64
}

#[derive(Clone)]
struct AddedToken { id: u32, bytes: Vec<u8> }
```

(Use `alloc::collections::BTreeMap` instead of `hashbrown` if `hashbrown` is not already a dep — confirm. If absent, add `hashbrown` to `Cargo.toml`. Keep `try_reserve_exact` discipline.)

Update `Tokenizer::encode` to:
1. Match longest‑prefix added tokens first (greedy scan).
2. Apply current piece‑merge greedy BPE.
3. On no match for a byte AND `byte_fallback == true`: emit `single_byte_token[byte]`.

Update `parse_pack` tokenizer section reader to populate the new fields based on `arch.tokenizer_kind`.

- [ ] **Step 4: Run tests**

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs Cargo.toml
git commit -m "feat(llm): config-driven SP tokenizer with byte-fallback + added tokens"
```

---

### Task 11: New `llm_tokenizer.rs` module — Unicode category tables

**Files:**
- Create: `src/kernel/llm_tokenizer.rs`
- Modify: `src/kernel/mod.rs` to add `pub mod llm_tokenizer;`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Failing test**

```rust
#[test]
fn unicode_category_classifies_ascii_correctly() {
    use llm_tokenizer::{codepoint_category, Cat};
    assert_eq!(codepoint_category(' '), Cat::Whitespace);
    assert_eq!(codepoint_category('\n'), Cat::Whitespace);
    assert_eq!(codepoint_category('a'), Cat::Letter);
    assert_eq!(codepoint_category('Z'), Cat::Letter);
    assert_eq!(codepoint_category('5'), Cat::Digit);
    assert_eq!(codepoint_category('!'), Cat::Other);
}

#[test]
fn unicode_category_classifies_cjk_as_letter() {
    use llm_tokenizer::{codepoint_category, Cat};
    assert_eq!(codepoint_category('中'), Cat::Letter);
    assert_eq!(codepoint_category('日'), Cat::Letter);
    assert_eq!(codepoint_category('한'), Cat::Letter);
}
```

- [ ] **Step 2: Verify failure**

- [ ] **Step 3: Create `src/kernel/llm_tokenizer.rs`**

```rust
//! Hand-coded HF-BPE tokenizer for Llama 3.2 and Qwen 2.5 pre-tokenization.
//!
//! No regex engine. Categorises codepoints into {Letter, Digit, Whitespace, Other}
//! via a small block table, then applies the union of the two models'
//! pre-tokenizer rules.

#![allow(dead_code)]

use alloc::vec::Vec;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Cat { Letter, Digit, Whitespace, Other }

/// Major Unicode blocks classified as Letter for our 2 target models.
/// Sourced from Unicode 15: Latin (basic + ext), Greek, Cyrillic, Armenian,
/// Hebrew, Arabic, Devanagari, ... CJK Unified, Hangul, Hiragana, Katakana, etc.
const LETTER_BLOCKS: &[(u32, u32)] = &[
    (0x0041, 0x005A),   // A-Z
    (0x0061, 0x007A),   // a-z
    (0x00C0, 0x00FF),   // Latin-1 supplement letters
    (0x0100, 0x024F),   // Latin Extended A/B
    (0x0370, 0x03FF),   // Greek
    (0x0400, 0x04FF),   // Cyrillic
    (0x0530, 0x058F),   // Armenian
    (0x0590, 0x05FF),   // Hebrew
    (0x0600, 0x06FF),   // Arabic
    (0x0900, 0x097F),   // Devanagari
    (0x3040, 0x309F),   // Hiragana
    (0x30A0, 0x30FF),   // Katakana
    (0x3400, 0x4DBF),   // CJK Unified Ideographs Extension A
    (0x4E00, 0x9FFF),   // CJK Unified Ideographs
    (0xAC00, 0xD7AF),   // Hangul Syllables
    (0xF900, 0xFAFF),   // CJK Compatibility Ideographs
    (0x20000, 0x2A6DF), // CJK Extension B
];

const DIGIT_BLOCKS: &[(u32, u32)] = &[
    (0x0030, 0x0039),   // 0-9
    (0x0660, 0x0669),   // Arabic-Indic digits
    (0x06F0, 0x06F9),   // Extended Arabic-Indic digits
    (0x0966, 0x096F),   // Devanagari digits
    (0xFF10, 0xFF19),   // Fullwidth digits
];

const WS_BLOCKS: &[(u32, u32)] = &[
    (0x0009, 0x000D),   // tab, lf, vt, ff, cr
    (0x0020, 0x0020),   // space
    (0x00A0, 0x00A0),   // nbsp
    (0x2000, 0x200A),   // various spaces
    (0x2028, 0x2029),   // line/para sep
    (0x202F, 0x202F),
    (0x205F, 0x205F),
    (0x3000, 0x3000),   // ideographic space
];

#[inline]
fn cp_in(cp: u32, ranges: &[(u32, u32)]) -> bool {
    ranges.iter().any(|&(lo, hi)| cp >= lo && cp <= hi)
}

#[inline]
pub fn codepoint_category(c: char) -> Cat {
    let cp = c as u32;
    if cp_in(cp, WS_BLOCKS) { return Cat::Whitespace; }
    if cp_in(cp, DIGIT_BLOCKS) { return Cat::Digit; }
    if cp_in(cp, LETTER_BLOCKS) { return Cat::Letter; }
    Cat::Other
}
```

Add to `src/kernel/mod.rs`:

```rust
pub mod llm_tokenizer;
```

- [ ] **Step 4: Run tests**

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_tokenizer.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm-tokenizer): unicode category tables for HF-BPE pre-tokenization"
```

---

### Task 12: HF‑BPE pre‑tokenizer (splitter)

**Files:**
- Modify: `src/kernel/llm_tokenizer.rs` — add `pre_tokenize_chunks`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Failing test**

```rust
#[test]
fn pre_tokenize_basic_splits() {
    use llm_tokenizer::pre_tokenize_chunks;
    let input = "Hello, world!";
    let chunks: Vec<&str> = pre_tokenize_chunks(input).collect();
    assert_eq!(chunks, vec!["Hello", ",", " world", "!"]);
}

#[test]
fn pre_tokenize_contractions() {
    use llm_tokenizer::pre_tokenize_chunks;
    let input = "I'll be there";
    let chunks: Vec<&str> = pre_tokenize_chunks(input).collect();
    assert_eq!(chunks, vec!["I", "'ll", " be", " there"]);
}

#[test]
fn pre_tokenize_digits_in_groups_of_three() {
    use llm_tokenizer::pre_tokenize_chunks;
    let input = "12345";
    let chunks: Vec<&str> = pre_tokenize_chunks(input).collect();
    assert_eq!(chunks, vec!["123", "45"]);
}

#[test]
fn pre_tokenize_whitespace_runs() {
    use llm_tokenizer::pre_tokenize_chunks;
    let input = "a   b\n\nc";
    let chunks: Vec<&str> = pre_tokenize_chunks(input).collect();
    assert_eq!(chunks, vec!["a", "  ", " b", "\n\n", "c"]);
}

#[test]
fn pre_tokenize_cjk() {
    use llm_tokenizer::pre_tokenize_chunks;
    let input = "你好world";
    let chunks: Vec<&str> = pre_tokenize_chunks(input).collect();
    assert_eq!(chunks, vec!["你好", "world"]);
}
```

- [ ] **Step 2: Verify failure**

- [ ] **Step 3: Implement `pre_tokenize_chunks`**

Add to `llm_tokenizer.rs`:

```rust
/// Iterator over the union pre-tokenization rule used by Llama 3.2 + Qwen 2.5.
///
/// Rules in priority order:
///   1. After `'`: `(?i:s|d|m|t|ll|ve|re)` (English contractions).
///   2. `[^\r\n\p{L}\p{N}]?\p{L}+` — optional non-letter/digit + letter run.
///   3. `\p{N}{1,3}` — 1–3 digits.
///   4. ` ?[^\s\p{L}\p{N}]+[\r\n]*` — punctuation runs, optionally space-prefixed.
///   5. `\s*[\r\n]+` — newline runs.
///   6. `\s+(?!\S)` — trailing whitespace.
///   7. `\s+` — fallback whitespace.
pub fn pre_tokenize_chunks(input: &str) -> impl Iterator<Item = &str> {
    PreTokenIter { src: input, pos: 0 }
}

struct PreTokenIter<'a> { src: &'a str, pos: usize }

impl<'a> Iterator for PreTokenIter<'a> {
    type Item = &'a str;
    fn next(&mut self) -> Option<&'a str> {
        let bytes = self.src.as_bytes();
        if self.pos >= bytes.len() { return None; }
        let start = self.pos;

        // Try contractions: ' followed by [sdmt] | ll | ve | re | d | m
        if bytes[self.pos] == b'\'' {
            let rest = &bytes[self.pos + 1..];
            for cand in &[b"ll" as &[u8], b"ve", b"re"] {
                if rest.len() >= 2 && rest[..2].eq_ignore_ascii_case(cand) {
                    self.pos += 1 + 2;
                    return Some(&self.src[start..self.pos]);
                }
            }
            if !rest.is_empty() && b"sdmt".contains(&rest[0].to_ascii_lowercase()) {
                self.pos += 2;
                return Some(&self.src[start..self.pos]);
            }
        }

        let (c0, w0) = next_char(bytes, self.pos);
        let cat0 = codepoint_category(c0);

        // Letter run, optionally with single leading non-letter/digit (typically space)
        if cat0 == Cat::Letter
           || (cat0 == Cat::Other && cat0 != Cat::Whitespace
               && peek_letter(bytes, self.pos + w0).is_some())
        {
            if cat0 != Cat::Letter { self.pos += w0; }
            while let Some((c, w)) = peek_char(bytes, self.pos) {
                if codepoint_category(c) == Cat::Letter { self.pos += w; } else { break; }
            }
            return Some(&self.src[start..self.pos]);
        }

        // Digit run, 1..3
        if cat0 == Cat::Digit {
            let mut count = 0;
            while count < 3 {
                if let Some((c, w)) = peek_char(bytes, self.pos) {
                    if codepoint_category(c) == Cat::Digit { self.pos += w; count += 1; }
                    else { break; }
                } else { break; }
            }
            return Some(&self.src[start..self.pos]);
        }

        // Newline runs (with optional leading whitespace, but not other newlines)
        if c0 == '\n' || c0 == '\r' {
            // Eat leading whitespace? — rule 5 is "\s*[\r\n]+", but we already consumed prefix in rule 7 below
            while let Some((c, w)) = peek_char(bytes, self.pos) {
                if c == '\n' || c == '\r' { self.pos += w; } else { break; }
            }
            return Some(&self.src[start..self.pos]);
        }

        // Punctuation run, optionally with single leading space
        if cat0 == Cat::Other {
            self.pos += w0;
            while let Some((c, w)) = peek_char(bytes, self.pos) {
                if codepoint_category(c) == Cat::Other && c != '\n' && c != '\r' {
                    self.pos += w;
                } else { break; }
            }
            // trailing newlines absorbed into this chunk per rule 4
            while let Some((c, w)) = peek_char(bytes, self.pos) {
                if c == '\n' || c == '\r' { self.pos += w; } else { break; }
            }
            return Some(&self.src[start..self.pos]);
        }

        // Space + letter run: " word"
        if cat0 == Cat::Whitespace {
            // Consume one whitespace, then if next is letter -> letter rule
            self.pos += w0;
            if let Some((c, _)) = peek_char(bytes, self.pos) {
                if codepoint_category(c) == Cat::Letter {
                    while let Some((c, w)) = peek_char(bytes, self.pos) {
                        if codepoint_category(c) == Cat::Letter { self.pos += w; } else { break; }
                    }
                    return Some(&self.src[start..self.pos]);
                }
                if codepoint_category(c) == Cat::Digit {
                    let mut count = 0;
                    while count < 3 {
                        if let Some((c, w)) = peek_char(bytes, self.pos) {
                            if codepoint_category(c) == Cat::Digit { self.pos += w; count += 1; }
                            else { break; }
                        } else { break; }
                    }
                    return Some(&self.src[start..self.pos]);
                }
            }
            // Run of whitespace
            while let Some((c, w)) = peek_char(bytes, self.pos) {
                if codepoint_category(c) == Cat::Whitespace { self.pos += w; } else { break; }
            }
            return Some(&self.src[start..self.pos]);
        }

        // Fallback: 1 char
        self.pos += w0;
        Some(&self.src[start..self.pos])
    }
}

fn next_char(bytes: &[u8], pos: usize) -> (char, usize) {
    let s = core::str::from_utf8(&bytes[pos..]).unwrap_or("");
    let c = s.chars().next().unwrap_or('\u{FFFD}');
    (c, c.len_utf8())
}
fn peek_char(bytes: &[u8], pos: usize) -> Option<(char, usize)> {
    if pos >= bytes.len() { return None; }
    Some(next_char(bytes, pos))
}
fn peek_letter(bytes: &[u8], pos: usize) -> Option<()> {
    let (c, _) = peek_char(bytes, pos)?;
    if codepoint_category(c) == Cat::Letter { Some(()) } else { None }
}
```

The implementation is approximate to the union rule; the tests above pin down the exact expected behaviour. **If any test fails, fix the iterator until all listed tests pass.** Use the HuggingFace `tokenizers` library Python output as the canonical reference for ambiguous cases.

- [ ] **Step 4: Run tests, debug until all 5 pass**

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_tokenizer.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm-tokenizer): HF-BPE pre-tokenization splitter"
```

---

### Task 13: HF‑BPE byte→unicode mapping + BPE merger

**Files:**
- Modify: `src/kernel/llm_tokenizer.rs` — add `bytes_to_unicode`, `bpe_merge`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Failing test**

```rust
#[test]
fn bpe_merger_picks_lowest_rank_first() {
    use llm_tokenizer::bpe_merge;
    // Three "tokens", merges: rank 0 = (1,2 -> 4), rank 1 = (4,3 -> 5)
    let mut tokens = vec![1_u32, 2, 3];
    let merges = vec![(1u32, 2u32, 4u32, 0u32), (4, 3, 5, 1)];
    bpe_merge(&mut tokens, &merges);
    assert_eq!(tokens, vec![5]);
}

#[test]
fn bytes_to_unicode_round_trip() {
    use llm_tokenizer::{bytes_to_unicode_char, unicode_char_to_byte};
    for b in 0_u8..=255 {
        let c = bytes_to_unicode_char(b);
        assert_eq!(unicode_char_to_byte(c), Some(b), "byte {} round-trips", b);
    }
}
```

- [ ] **Step 2: Verify failure**

- [ ] **Step 3: Implement**

Add to `llm_tokenizer.rs`:

```rust
/// GPT-2 byte→unicode mapping. 256 byte values map to 256 distinct printable codepoints.
/// Implementation: bytes 33..=126, 161..=172, 174..=255 map to themselves; the rest
/// (control chars, space) map sequentially to 256, 257, ... 287, 288.
pub fn bytes_to_unicode_char(b: u8) -> char {
    let mut n: u32 = 256;
    let mut out: Option<char> = None;
    let mut current = b as u32;
    let printable = |x: u32| {
        (x >= 33 && x <= 126) || (x >= 161 && x <= 172) || (x >= 174 && x <= 255)
    };
    if printable(current) {
        return char::from_u32(current).unwrap();
    }
    // Find this byte's mapping: enumerate non-printables in order
    for cand in 0_u32..=255 {
        if !printable(cand) {
            if cand == b as u32 {
                out = char::from_u32(n);
                break;
            }
            n += 1;
        }
    }
    out.unwrap_or('\u{FFFD}')
}

pub fn unicode_char_to_byte(c: char) -> Option<u8> {
    let cp = c as u32;
    let printable = |x: u32| {
        (x >= 33 && x <= 126) || (x >= 161 && x <= 172) || (x >= 174 && x <= 255)
    };
    if printable(cp) && cp <= 255 {
        return Some(cp as u8);
    }
    if cp >= 256 && cp <= 511 {
        let idx = cp - 256;
        let mut count = 0_u32;
        for cand in 0_u32..=255 {
            if !printable(cand) {
                if count == idx { return Some(cand as u8); }
                count += 1;
            }
        }
    }
    None
}

/// Apply BPE merges to a token sequence. `merges[i]` = (left, right, merged, rank).
/// Lowest rank wins. O(N * M) for short inputs; OK for kernel use since we operate
/// on pre-tokenized chunks (≤ ~64 tokens typical).
pub fn bpe_merge(tokens: &mut Vec<u32>, merges: &[(u32, u32, u32, u32)]) {
    loop {
        let mut best: Option<(usize, u32, u32)> = None; // (index, rank, merged_id)
        for i in 0..tokens.len().saturating_sub(1) {
            let pair = (tokens[i], tokens[i + 1]);
            for &(l, r, m, rank) in merges {
                if l == pair.0 && r == pair.1 {
                    if best.map_or(true, |(_, br, _)| rank < br) {
                        best = Some((i, rank, m));
                    }
                }
            }
        }
        if let Some((i, _, m)) = best {
            tokens[i] = m;
            tokens.remove(i + 1);
        } else { break; }
    }
}
```

(For larger merges tables, replace the inner `for &(l, r, m, rank) in merges` scan with a `BTreeMap<(u32,u32), (u32,u32)>` lookup. Add this map building in the loader, not here.)

- [ ] **Step 4: Run tests, debug**

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_tokenizer.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm-tokenizer): byte->unicode mapping and BPE merger"
```

---

### Task 14: Wire HF‑BPE encode into `Tokenizer::encode` dispatch

**Files:**
- Modify: `src/kernel/llm_engine.rs` — `Tokenizer::encode` reads `kind` and calls into `llm_tokenizer` for HF‑BPE families
- Modify: `src/kernel/llm_engine.rs` — `parse_pack` reads tokenizer section as either SP table or HF‑BPE vocab+merges based on `arch.tokenizer_kind`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Failing test**

```rust
#[test]
fn hf_bpe_encode_matches_reference() {
    use llm_engine::test_helpers::build_synthetic_hf_bpe_tokenizer;
    let tok = build_synthetic_hf_bpe_tokenizer();
    // tiny vocab: { 'a' = 0, 'b' = 1, 'ab' = 2 }, merge (0,1->2,rank=0)
    let ids = tok.encode("ab", false);
    assert_eq!(ids, vec![2]);
}
```

- [ ] **Step 2: Verify failure**

- [ ] **Step 3: Implement**

Update `Tokenizer::encode`:

```rust
pub fn encode(&self, input: &str, add_bos: bool) -> Vec<u32> {
    let mut out = Vec::new();
    if add_bos { out.push(self.bos_token); }
    match self.kind {
        TokenizerKind::SpLlama1 | TokenizerKind::SpLlama2 | TokenizerKind::SpGemma => {
            self.encode_sp(input, &mut out);
        }
        TokenizerKind::HfBpeLlama3 | TokenizerKind::HfBpeQwen2 => {
            self.encode_hf_bpe(input, &mut out);
        }
    }
    out
}

fn encode_hf_bpe(&self, input: &str, out: &mut Vec<u32>) {
    use crate::kernel::llm_tokenizer::{pre_tokenize_chunks, bytes_to_unicode_char, bpe_merge};
    for chunk in pre_tokenize_chunks(input) {
        // Map bytes -> unicode chars -> initial token ids via vocab
        let mut tokens: Vec<u32> = Vec::new();
        for b in chunk.as_bytes() {
            let c = bytes_to_unicode_char(*b);
            let mut buf = [0u8; 4];
            let s = c.encode_utf8(&mut buf);
            if let Some(&id) = self.bpe_vocab.get(s.as_bytes()) {
                tokens.push(id);
            } else if let Some(&id) = self.bpe_vocab.get(b"<unk>" as &[u8]) {
                tokens.push(id);
            }
        }
        bpe_merge(&mut tokens, &self.bpe_merges);
        out.extend_from_slice(&tokens);
    }
}
```

Add `bpe_vocab: BTreeMap<Vec<u8>, u32>` and `bpe_merges: Vec<(u32,u32,u32,u32)>` fields to `Tokenizer` (populated by parse_pack only when `kind` is HF‑BPE).

- [ ] **Step 4: Run tests**

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): HF-BPE encode dispatched on TokenizerKind"
```

---

## Phase 4 — GGUF Track 2 in‑kernel reader (Tasks 15–18)

After this phase: feature `llm-gguf-direct` (default on) enables loading raw Q4_0 GGUF files via the same decoder. Allowlist enforced.

### Task 15: Cargo feature flag and module skeleton

**Files:**
- Modify: `Cargo.toml` — add `llm-gguf-direct = []` to `[features]`, append to `default = [...]`
- Create: `src/kernel/llm_gguf.rs`
- Modify: `src/kernel/mod.rs` — gated `pub mod llm_gguf;`

- [ ] **Step 1: Add to Cargo.toml**

```toml
default = ["micropython", "video-vpu", "npu-rk3588", "npu-rk3588s", "llm-gguf-direct"]
# ...
llm-gguf-direct = []
```

- [ ] **Step 2: Create empty module**

`src/kernel/llm_gguf.rs`:

```rust
//! In-kernel GGUF reader for evaluation.
//! Allowlist: arch ∈ {llama, gemma2, phi3, qwen2}; quant = Q4_0 only;
//! tokenizer.ggml.model ∈ {llama, gpt2, qwen2}.
//! See spec §1b Track 2.

#![cfg(feature = "llm-gguf-direct")]

use alloc::string::String;
use alloc::vec::Vec;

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
```

In `src/kernel/mod.rs`:

```rust
#[cfg(feature = "llm-gguf-direct")]
pub mod llm_gguf;
```

- [ ] **Step 3: Verify build**

```
cargo check 2>&1 | tail -3
```

Expected: clean.

- [ ] **Step 4: Commit**

```bash
git add Cargo.toml src/kernel/llm_gguf.rs src/kernel/mod.rs
git commit -m "feat(llm-gguf): module skeleton behind llm-gguf-direct feature"
```

---

### Task 16: GGUF metadata parser with allowlist

**Files:**
- Modify: `src/kernel/llm_gguf.rs` — header parse + metadata KV reader
- Test: `tests/kernel_unit_tests.rs` (gated on feature)

- [ ] **Step 1: Failing test**

```rust
#[cfg(feature = "llm-gguf-direct")]
#[test]
fn gguf_rejects_metadata_over_2mib() {
    use llm_gguf::{parse_header, GgufError};
    let mut buf = vec![b'G', b'G', b'U', b'F'];
    buf.extend_from_slice(&3_u32.to_le_bytes());           // version
    buf.extend_from_slice(&0_u64.to_le_bytes());           // tensor_count
    buf.extend_from_slice(&(3 * 1024 * 1024_u64).to_le_bytes()); // kv_count = absurdly large
    let err = parse_header(&buf).unwrap_err();
    assert!(matches!(err, GgufError::MetadataTooLarge(_) | GgufError::TooManyTensors(_)));
}

#[cfg(feature = "llm-gguf-direct")]
#[test]
fn gguf_rejects_unsupported_arch() {
    use llm_gguf::{parse_metadata, GgufError};
    let buf = llm_gguf::test_helpers::build_minimal_gguf("falcon", "Q4_0");
    let err = parse_metadata(&buf).unwrap_err();
    assert!(matches!(err, GgufError::UnsupportedArch(s) if s == "falcon"));
}

#[cfg(feature = "llm-gguf-direct")]
#[test]
fn gguf_rejects_q5_k_quant() {
    use llm_gguf::{parse_metadata, GgufError};
    let buf = llm_gguf::test_helpers::build_minimal_gguf("llama", "Q5_K");
    let err = parse_metadata(&buf).unwrap_err();
    assert!(matches!(err, GgufError::UnsupportedQuant(_)));
}
```

- [ ] **Step 2: Verify failure**

- [ ] **Step 3: Implement parser**

In `src/kernel/llm_gguf.rs`:

```rust
const GGUF_MAGIC: &[u8; 4] = b"GGUF";
const GGUF_VERSION_SUPPORTED: u32 = 3;
const MAX_METADATA_BYTES: usize = 2 * 1024 * 1024;
const MAX_TENSORS: u64 = 1024;
const MAX_NAME_BYTES: usize = 128;

const ALLOWED_ARCHES: &[&str] = &["llama", "gemma2", "phi3", "qwen2"];
const ALLOWED_QUANT_TYPE: u32 = 2;     // GGML_TYPE_Q4_0
const ALLOWED_TOKENIZER_MODELS: &[&str] = &["llama", "gpt2", "qwen2"];

pub struct GgufHeader {
    pub version: u32,
    pub tensor_count: u64,
    pub kv_count: u64,
}

pub fn parse_header(buf: &[u8]) -> Result<GgufHeader, GgufError> {
    if buf.len() < 24 { return Err(GgufError::Truncated); }
    if &buf[0..4] != GGUF_MAGIC { return Err(GgufError::BadMagic); }
    let version = u32::from_le_bytes(buf[4..8].try_into().unwrap());
    if version != GGUF_VERSION_SUPPORTED {
        return Err(GgufError::UnsupportedVersion(version));
    }
    let tensor_count = u64::from_le_bytes(buf[8..16].try_into().unwrap());
    let kv_count = u64::from_le_bytes(buf[16..24].try_into().unwrap());
    if tensor_count > MAX_TENSORS {
        return Err(GgufError::TooManyTensors(tensor_count));
    }
    if kv_count > (MAX_METADATA_BYTES as u64 / 16) {
        // approximate: each KV entry ≥ 16 bytes
        return Err(GgufError::MetadataTooLarge(kv_count));
    }
    Ok(GgufHeader { version, tensor_count, kv_count })
}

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
}

pub fn parse_metadata(buf: &[u8]) -> Result<GgufMetadata, GgufError> {
    let hdr = parse_header(buf)?;
    let mut p = 24_usize;
    let mut md = GgufMetadata {
        arch: String::new(),
        embedding_length: 0, head_count: 0, head_count_kv: 0,
        block_count: 0, context_length: 0, feed_forward_length: 0,
        rope_theta_x1000: 10_000_000, tokenizer_model: String::new(),
        bos: 1, eos: 2,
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
            // ...other keys: read into md fields, skip unknown via skip_value()
            _ => skip_value(buf, &mut p, value_type)?,
        }
    }
    if !ALLOWED_TOKENIZER_MODELS.iter().any(|m| *m == md.tokenizer_model) {
        return Err(GgufError::UnsupportedTokenizer(md.tokenizer_model));
    }
    Ok(md)
}

// Helpers: read_string, read_u32, read_typed_string, skip_value — bound by buf.len()
// Each enforces NameTooLong, MetadataTooLarge, Truncated.
```

(Implement helpers; for the `skip_value` function, see GGUF spec value type table — supports U8/I8/U16/I16/U32/I32/U64/I64/F32/F64/Bool/String/Array.)

For tensor‑section quant type validation — extend with `parse_tensor_table` in Task 17.

Add `test_helpers` module with `build_minimal_gguf(arch, quant_str)` for the tests.

- [ ] **Step 4: Run tests**

```
cargo test-host --features llm-gguf-direct gguf_ 2>&1 | tail -10
```

Expected: 3 GGUF rejection tests pass.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_gguf.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm-gguf): metadata parser with arch/quant/tokenizer allowlist"
```

---

### Task 17: GGUF tensor table → in‑memory `ModelArch` + `LlamaWeights`

**Files:**
- Modify: `src/kernel/llm_gguf.rs` — `parse_tensor_table`, `assemble_loaded_model`
- Modify: `src/kernel/llm_engine.rs` — add `pub fn load_from_gguf(bytes: &[u8])` entry point that uses the same downstream code path as `parse_pack`

- [ ] **Step 1: Failing test**

```rust
#[cfg(feature = "llm-gguf-direct")]
#[test]
fn gguf_q4_synthetic_loads_and_decodes() {
    use llm_gguf::test_helpers::build_synthetic_gguf_q4_llama;
    let buf = build_synthetic_gguf_q4_llama();
    let model = llm_engine::load_from_gguf(&buf).expect("load");
    let logits = llm_engine::test_helpers::forward_for_token(&model, 1);
    assert!(logits.iter().all(|x| x.is_finite()));
    assert!(logits.iter().any(|&x| x != 0.0));
}
```

- [ ] **Step 2: Verify failure**

- [ ] **Step 3: Implement**

In `src/kernel/llm_gguf.rs`:

```rust
pub struct GgufTensorEntry {
    pub name: String,
    pub n_dim: u32,
    pub shape: [u64; 4],
    pub ggml_type: u32,
    pub data_offset: u64,
}

pub fn parse_tensor_table(buf: &[u8], hdr: &GgufHeader, p: &mut usize)
    -> Result<Vec<GgufTensorEntry>, GgufError>
{
    let mut out = Vec::new();
    out.try_reserve_exact(hdr.tensor_count as usize).map_err(|_| GgufError::Alloc)?;
    for _ in 0..hdr.tensor_count {
        let name = read_string(buf, p)?;
        if name.len() > MAX_NAME_BYTES { return Err(GgufError::NameTooLong); }
        let n_dim = read_u32(buf, p)?;
        let mut shape = [1_u64; 4];
        for i in 0..(n_dim as usize).min(4) { shape[i] = read_u64(buf, p)?; }
        let ggml_type = read_u32(buf, p)?;
        if ggml_type != ALLOWED_QUANT_TYPE {
            return Err(GgufError::UnsupportedQuant(ggml_type));
        }
        let data_offset = read_u64(buf, p)?;
        out.push(GgufTensorEntry { name, n_dim, shape, ggml_type, data_offset });
    }
    Ok(out)
}
```

In `src/kernel/llm_engine.rs`:

```rust
#[cfg(feature = "llm-gguf-direct")]
pub fn load_from_gguf(bytes: &[u8]) -> Result<(), EngineErrorCode> {
    use crate::kernel::llm_gguf;
    use crate::kernel::audit::{AUDIT_LOG, AuditEntry, AuditAction, AuditResult};

    // Audit attempt
    let data_hash = crc32(&bytes[..bytes.len().min(4096)]);
    let md = llm_gguf::parse_metadata(bytes).map_err(|e| {
        AUDIT_LOG.log(AuditEntry { /* ... DataRead, llm_gguf_load, Failure */ });
        gguf_to_engine_err(e)
    })?;

    let arch = gguf_metadata_to_model_arch(&md);
    let weights = gguf_assemble_weights(bytes, &md)?;
    install_loaded_model(/*manifest_path*/ "<gguf>", "<gguf>", arch, weights)?;
    AUDIT_LOG.log(AuditEntry { /* DataRead, llm_gguf_load, Success */ });
    Ok(())
}
```

The `gguf_metadata_to_model_arch` translates GGUF metadata fields (head_count, head_count_kv, embedding_length, rope_theta) into a `ModelArch`. For Gemma 2: also set softcaps to 30/50, swa_window=4096, swa_pattern=0xAAAAAAAA, norm_kind=RmsnormGemma, act_fn=GeluTanh.

- [ ] **Step 4: Run tests**

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_gguf.rs src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm-gguf): assemble ModelArch+weights from Q4_0 GGUF; share decoder"
```

---

### Task 18: `gguf-blob:LBA` URI handling

**Files:**
- Modify: `src/kernel/llm_runtime.rs` — recognise `gguf-blob:` prefix in `load_manifest_path` and stream into `load_from_gguf`
- Modify: `src/kernel/llm_engine.rs` — expose blob loader

- [ ] **Step 1: Failing test**

```rust
#[cfg(feature = "llm-gguf-direct")]
#[test]
fn gguf_blob_uri_parsed() {
    use llm_runtime::parse_gguf_blob_lba;
    assert_eq!(parse_gguf_blob_lba("gguf-blob:65535"), Some(65535));
    assert_eq!(parse_gguf_blob_lba("disk-blob:65535"), None);
}
```

- [ ] **Step 2: Verify failure**

- [ ] **Step 3: Implement parser symmetrical to `parse_disk_blob_lba`**

In `src/kernel/llm_runtime.rs`:

```rust
pub const GGUF_BLOB_PATH_PREFIX: &str = "gguf-blob:";

#[cfg(feature = "llm-gguf-direct")]
pub fn parse_gguf_blob_lba(path: &str) -> Option<u64> {
    path.strip_prefix(GGUF_BLOB_PATH_PREFIX)?.parse::<u64>().ok()
}
```

In the load path: branch on `gguf-blob:` URI, read the leading sector for size header (write a `GGUF_BLOB_HEADER_MAGIC = b"NXGGUFBLOB.."` mirror of the existing pack blob format), stream the bytes, then call `llm_engine::load_from_gguf`.

- [ ] **Step 4: Run tests**

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_runtime.rs src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm-gguf): gguf-blob:LBA URI streams raw GGUF from disk"
```

---

## Phase 5 — Memory, storage, audit (Tasks 19–21)

### Task 19: Bump default memory budget; expose `model_card_hash` in status

**Files:**
- Modify: `src/kernel/llm_runtime.rs:11` — `DEFAULT_MEMORY_BUDGET_BYTES`
- Modify: `src/kernel/llm_engine.rs` — `EngineStatus` adds `model_card_hash`, `arch_kind`, `tokenizer_kind`, `swa_window`

- [ ] **Step 1: Failing test**

```rust
#[test]
fn engine_status_reports_model_card_hash_and_arch() {
    use llm_engine::test_helpers;
    let arch = llm_engine::ModelArch {
        model_card_hash: 0xDEAD_BEEF,
        arch_kind: llm_engine::ArchKind::Gemma2 as u32,
        tokenizer_kind: llm_engine::TokenizerKind::SpGemma as u32,
        swa_window: 4096,
        ..llm_engine::ModelArch::default_v1(64, 4)
    };
    test_helpers::install_arch_for_status(arch);
    let st = llm_engine::status();
    assert_eq!(st.model_card_hash, 0xDEAD_BEEF);
    assert_eq!(st.arch_kind, llm_engine::ArchKind::Gemma2 as u32);
    assert_eq!(st.tokenizer_kind, llm_engine::TokenizerKind::SpGemma as u32);
    assert_eq!(st.swa_window, 4096);
}
```

- [ ] **Step 2: Verify failure**

- [ ] **Step 3: Implement**

```rust
// llm_runtime.rs
pub const DEFAULT_MEMORY_BUDGET_BYTES: u64 = 256 * 1024 * 1024;   // was 96
```

```rust
// llm_engine.rs: extend EngineStatus
pub struct EngineStatus {
    // ...existing
    pub arch_kind: u32,
    pub tokenizer_kind: u32,
    pub swa_window: u32,
    pub model_card_hash: u32,
}
```

In the function that builds `EngineStatus`, populate from `model.arch()`. Emit zeros when no model is loaded.

- [ ] **Step 4: Run tests**

- [ ] **Step 5: Commit**

```bash
git add src/kernel/llm_runtime.rs src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): expose ModelArch fields in EngineStatus; bump memory budget to 256 MiB"
```

---

### Task 20: Extend `llm status` CLI output

**Files:**
- Modify: `src/kernel/cli.rs` — find `llm status` handler, add new lines

- [ ] **Step 1: Locate handler**

```bash
grep -n "llm status\|fn cmd_llm_status\|llm_runtime::status\|llm_engine::status" src/kernel/cli.rs
```

- [ ] **Step 2: Add lines** to print `arch`, `tokenizer`, `swa`, `model_card_hash`. Use the same `Write!` macro pattern as existing fields. Map `arch_kind`/`tokenizer_kind` u32 enums to readable strings via small helper.

```rust
fn arch_label(k: u32) -> &'static str {
    match k {
        1 => "llama",
        2 => "gemma2",
        3 => "phi3",
        4 => "qwen2",
        _ => "unknown",
    }
}
fn tokenizer_label(k: u32) -> &'static str {
    match k {
        1 => "SP_LLAMA1", 2 => "SP_LLAMA2", 3 => "SP_GEMMA",
        4 => "HF_BPE_LLAMA3", 5 => "HF_BPE_QWEN2",
        _ => "unknown",
    }
}
```

- [ ] **Step 3: Build, smoke‑test**

```
cargo check 2>&1 | tail -3
```

- [ ] **Step 4: Commit**

```bash
git add src/kernel/cli.rs
git commit -m "feat(cli): llm status prints arch, tokenizer, swa, model_card_hash"
```

---

### Task 21: New audit resources `llm_gguf_load`, `llm_gguf_reject`

**Files:**
- Modify: `src/kernel/audit.rs` — extend the `WHITELISTED_RESOURCES` static
- Modify: `src/kernel/llm_gguf.rs` / `llm_engine.rs` — emit the new resources

- [ ] **Step 1: Locate whitelist**

```bash
grep -n "WHITELISTED_RESOURCES\|whitelisted_resource" src/kernel/audit.rs
```

- [ ] **Step 2: Add 2 entries**, run cargo check.

- [ ] **Step 3: Verify the existing GGUF audit calls in Task 17 use the new whitelisted strings.**

- [ ] **Step 4: Commit**

```bash
git add src/kernel/audit.rs
git commit -m "feat(audit): whitelist llm_gguf_load and llm_gguf_reject resources"
```

---

## Phase 6 — Host packer + GGUF→nxllm tool (Tasks 22–25)

### Task 22: Rename packer to `pack_llm_v2.py` and emit v2 header

**Files:**
- Rename: `tools/pack_llama_q4.py` → `tools/pack_llm_v2.py`
- Create: `tools/pack_llama_q4.py` (deprecation shim)
- Test: `tests/python/test_pack_llm_v2.py` (new)

- [ ] **Step 1: Failing test**

`tests/python/test_pack_llm_v2.py`:

```python
import subprocess, json, struct, pathlib
import numpy as np
from safetensors.numpy import save_file
import sentencepiece as spm

def _write_minimal_inputs(tmp: pathlib.Path):
    cfg = tmp / "config.json"
    cfg.write_text(json.dumps({
        "hidden_size": 64, "intermediate_size": 128, "num_hidden_layers": 1,
        "num_attention_heads": 4, "num_key_value_heads": 4, "vocab_size": 32,
        "max_position_embeddings": 16, "rope_theta": 10000,
    }))
    rng = np.random.default_rng(0)
    tensors = {
        "model.embed_tokens.weight": rng.standard_normal((32, 64)).astype(np.float32),
        "model.layers.0.self_attn.q_proj.weight": rng.standard_normal((64, 64)).astype(np.float32),
        "model.layers.0.self_attn.k_proj.weight": rng.standard_normal((64, 64)).astype(np.float32),
        "model.layers.0.self_attn.v_proj.weight": rng.standard_normal((64, 64)).astype(np.float32),
        "model.layers.0.self_attn.o_proj.weight": rng.standard_normal((64, 64)).astype(np.float32),
        "model.layers.0.mlp.gate_proj.weight": rng.standard_normal((128, 64)).astype(np.float32),
        "model.layers.0.mlp.up_proj.weight": rng.standard_normal((128, 64)).astype(np.float32),
        "model.layers.0.mlp.down_proj.weight": rng.standard_normal((64, 128)).astype(np.float32),
        "model.layers.0.input_layernorm.weight": np.ones(64, dtype=np.float32),
        "model.layers.0.post_attention_layernorm.weight": np.ones(64, dtype=np.float32),
        "model.norm.weight": np.ones(64, dtype=np.float32),
        "lm_head.weight": rng.standard_normal((32, 64)).astype(np.float32),
    }
    save_file(tensors, str(tmp / "model.safetensors"))
    # Train a 32-token SP model on a 1-line corpus
    corpus = tmp / "corpus.txt"
    corpus.write_text("hello world from nexusai os")
    spm.SentencePieceTrainer.train(
        input=str(corpus), model_prefix=str(tmp / "tokenizer"),
        vocab_size=32, character_coverage=1.0, model_type="bpe",
        bos_id=1, eos_id=2, unk_id=0, pad_id=-1)
    return cfg

def test_pack_llm_v2_writes_v2_header(tmp_path):
    cfg = _write_minimal_inputs(tmp_path)
    out = tmp_path / "out"
    subprocess.run([
        "python3", "tools/pack_llm_v2.py",
        "--config", str(cfg),
        "--tokenizer-model", str(tmp_path / "tokenizer.model"),
        "--safetensors", str(tmp_path / "model.safetensors"),
        "--host-out-dir", str(out),
        "--edge-dir", "/models/test",
        "--family", "test-q4",
        "--arch", "llama",
    ], check=True)
    manifest = (out / "manifest.000.bin").read_bytes()
    assert manifest[:8] == b"NXLLMPK1"
    version = struct.unpack("<I", manifest[8:12])[0]
    assert version == 2
```

- [ ] **Step 2: Run, verify failure** (pack_llm_v2.py doesn't exist yet)

- [ ] **Step 3: Rename + extend**

```bash
git mv tools/pack_llama_q4.py tools/pack_llm_v2.py
```

In `tools/pack_llm_v2.py`:
- Add CLI flag `--arch {llama,gemma2,phi3,qwen2}` (required).
- Bump `PACK_VERSION` const from 1 to 2.
- After the existing 20‑u32 header, write 16 more u32 forming the `ModelArch` block.
- Default `ModelArch` field values per arch are in a Python dict at the top of the file.
- Write `model_card_hash` = `crc32(family_name)`.

Create `tools/pack_llama_q4.py` as a 5‑line shim:

```python
#!/usr/bin/env python3
"""Deprecated. Use pack_llm_v2.py."""
import sys, subprocess, pathlib
print("WARN: pack_llama_q4.py is deprecated; forwarding to pack_llm_v2.py", file=sys.stderr)
here = pathlib.Path(__file__).parent
sys.exit(subprocess.run(["python3", str(here / "pack_llm_v2.py"), *sys.argv[1:]]).returncode)
```

- [ ] **Step 4: Run test**

```
pytest tests/python/test_pack_llm_v2.py -v
```

- [ ] **Step 5: Run full Python test suite to confirm no breakage**

```
pytest tests/python/ 2>&1 | tail -5
```

- [ ] **Step 6: Commit**

```bash
git add tools/pack_llm_v2.py tools/pack_llama_q4.py tests/python/test_pack_llm_v2.py
git commit -m "feat(packer): pack_llm_v2.py emits v2 header with ModelArch block"
```

---

### Task 23: Tied‑embeds + tokenizer section emission per arch

**Files:**
- Modify: `tools/pack_llm_v2.py`

- [ ] **Step 1: Failing test**

```python
def test_pack_omits_classifier_when_tie_embeds_set(tmp_path):
    # Same fixture as Task 22 but pass --tie-embeds and verify pack size shrinks
    # by exactly the size of one Q4 row-32 tensor (vocab × dim / 8 bytes + scales).
    cfg = _write_minimal_inputs(tmp_path)
    out_untied = tmp_path / "out_untied"
    out_tied = tmp_path / "out_tied"
    base_args = [
        "python3", "tools/pack_llm_v2.py", "--config", str(cfg),
        "--tokenizer-model", str(tmp_path / "tokenizer.model"),
        "--safetensors", str(tmp_path / "model.safetensors"),
        "--edge-dir", "/models/test", "--family", "test-q4", "--arch", "llama",
    ]
    subprocess.run(base_args + ["--host-out-dir", str(out_untied)], check=True)
    subprocess.run(base_args + ["--host-out-dir", str(out_tied), "--tie-embeds"], check=True)
    sz_untied = sum(p.stat().st_size for p in out_untied.glob("manifest.*.bin"))
    sz_tied = sum(p.stat().st_size for p in out_tied.glob("manifest.*.bin"))
    expected_classifier_bytes = 32 * 64 // 2 + (32 * 64 // 32) * 4   # Q4 packed + scales
    assert sz_untied - sz_tied >= expected_classifier_bytes - 64
```

- [ ] **Step 2–4: Implement**

In `pack_llm_v2.py`:
- When packing Phi‑3.5, Qwen 2.5 1.5B, Gemma 2 → omit the `classifier` tensor; verify the `lm_head.weight` is byte‑identical to `model.embed_tokens.weight`.
- HF‑BPE tokenizer section: emit `tokenizer_kind` (u32) + vocab table + merges table for Llama 3.2 / Qwen 2.5 instead of the SP piece table.

- [ ] **Step 5: Commit**

```bash
git add tools/pack_llm_v2.py tests/python/test_pack_llm_v2.py
git commit -m "feat(packer): tied embeds and HF-BPE tokenizer section emission"
```

---

### Task 24: New `tools/gguf_to_nxllm.py`

**Files:**
- Create: `tools/gguf_to_nxllm.py`
- Create: `tests/python/test_gguf_to_nxllm.py`

- [ ] **Step 1: Failing test**

```python
import struct, subprocess, pathlib

def _write_synthetic_gguf_q4_llama(path: pathlib.Path):
    # Minimal GGUF v3 with arch=llama, quant=Q4_0, tokenizer=llama, 1-layer, dim=64.
    # Layout: magic(4) | version(4) | tensor_count(8) | kv_count(8) | KVs... | tensors_meta | data
    buf = bytearray(b"GGUF")
    buf += struct.pack("<I", 3)
    buf += struct.pack("<Q", 0)             # tensor_count placeholder; fill in build_fixtures.py
    buf += struct.pack("<Q", 0)             # kv_count placeholder
    # ... full layout produced by tests/fixtures/llm/build_fixtures.py (Task 26)
    path.write_bytes(buf)

def test_gguf_to_nxllm_round_trip(tmp_path):
    src = tmp_path / "in.gguf"
    _write_synthetic_gguf_q4_llama(src)
    out = tmp_path / "edge.nxllm"
    subprocess.run([
        "python3", "tools/gguf_to_nxllm.py", str(src),
        "--arch", "llama", "--out", str(out),
    ], check=True)
    data = out.read_bytes()
    assert data[:8] == b"NXLLMPK1"
    version = struct.unpack("<I", data[8:12])[0]
    assert version == 2
    # Audit sidecar exists
    assert (out.with_suffix(".audit.json")).exists()
```

Defer the full synthetic GGUF construction to Task 26's `build_fixtures.py`; this test imports from there once that module exists.

- [ ] **Step 2–4: Implement**

`gguf_to_nxllm.py`:
- Read GGUF metadata via `gguf` Python library (or hand‑rolled parser).
- Dequantize Q4_0/Q4_K/Q5_K/Q8_0/F16 → F32 → re‑quantize to Q4 row‑32 using helper from `pack_llm_v2.py`.
- Build args dict equivalent to HF `config.json` and call into `pack_llm_v2.py`'s `pack(...)` function.
- Write `.audit.json` sidecar with `gguf_sha256` + `tool_version`.

- [ ] **Step 5: Commit**

```bash
git add tools/gguf_to_nxllm.py tests/python/test_gguf_to_nxllm.py
git commit -m "feat(packer): gguf_to_nxllm.py converts GGUF to canonical .nxllm v2"
```

---

### Task 25: `--gguf` flag for `append_pack_to_image.py`

**Files:**
- Modify: `tools/append_pack_to_image.py`
- Test: `tests/python/test_kernel_scripts.py` (extend)

- [ ] **Step 1: Failing test** — extend `tests/python/test_kernel_scripts.py`:

```python
def test_append_pack_to_image_gguf_flag(tmp_path):
    img = tmp_path / "disk.img"
    img.write_bytes(b"\x00" * (1024 * 1024))
    blob = tmp_path / "in.gguf"
    blob.write_bytes(b"GGUF" + b"\x00" * 1020)
    subprocess.run([
        "python3", "tools/append_pack_to_image.py",
        "--image", str(img), "--lba", "1024",
        "--blob", str(blob), "--gguf",
    ], check=True)
    out = img.read_bytes()
    sector = out[1024 * 512 : 1024 * 512 + 512]
    assert sector[:11] == b"NXGGUFBLOB\x00"
    assert struct.unpack("<Q", sector[16:24])[0] == 1024
```

- [ ] **Step 2–4: Implement** — write `NXGGUFBLOB` magic at offset 0, four reserved bytes, then `u64 size_le` of the GGUF body at offset 16, padded with zeros out to 512 bytes. The GGUF bytes follow at `start_lba + 1`.

- [ ] **Step 5: Commit**

```bash
git add tools/append_pack_to_image.py tests/python/test_kernel_scripts.py
git commit -m "feat(staging): append GGUF blob with NXGGUFBLOB header"
```

---

## Phase 7 — Tests + fixtures (Tasks 26–29)

### Task 26: Generate 5 toy fixtures

**Files:**
- Create: `tests/fixtures/llm/{tinyllama,llama32,gemma2,phi35,qwen25}/{model.nxllm,reference_logits.json}`
- Create: `tests/fixtures/llm/build_fixtures.py` (host script — committed but only re‑run when configs change)

- [ ] **Step 1: Write `build_fixtures.py`**

Each fixture: 1 layer, dim=8, hidden=16, vocab=32, seq=16, deterministic weights via `np.random.default_rng(seed=k)` per arch (k=1..5). Output:

- `model.nxllm` — packed via `pack_llm_v2.py` with the matching `--arch`
- `reference_logits.json` — JSON list of logits for token id 1, computed by a tiny PyTorch implementation that mirrors the per‑arch numerics (in same script)

- [ ] **Step 2: Run script, commit fixtures**

```bash
python3 tests/fixtures/llm/build_fixtures.py
git add tests/fixtures/llm/
git commit -m "test(llm): toy 1-layer fixtures + reference logits for 5 arches"
```

---

### Task 27: 5 e2e per‑family golden tests

**Files:**
- Modify: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Add 5 tests**

```rust
fn read_fixture(arch: &str) -> (Vec<u8>, Vec<f32>) {
    let pack = std::fs::read(
        format!("tests/fixtures/llm/{arch}/model.nxllm")).unwrap();
    let json = std::fs::read_to_string(
        format!("tests/fixtures/llm/{arch}/reference_logits.json")).unwrap();
    let refs: Vec<f32> = serde_json::from_str(&json).unwrap();
    (pack, refs)
}

macro_rules! family_golden {
    ($name:ident, $arch:literal) => {
        #[test]
        fn $name() {
            let (pack, refs) = read_fixture($arch);
            let model = llm_engine::test_helpers::parse_pack_for_test(&pack).expect("parse");
            let logits = llm_engine::test_helpers::forward_for_token(&model, 1);
            for (i, (g, r)) in logits.iter().zip(refs.iter()).enumerate() {
                assert!((g - r).abs() < 1e-3, "{} logits[{}] g={} r={}", $arch, i, g, r);
            }
        }
    };
}

family_golden!(tinyllama_golden, "tinyllama");
family_golden!(llama32_golden, "llama32");
family_golden!(gemma2_golden, "gemma2");
family_golden!(phi35_golden, "phi35");
family_golden!(qwen25_golden, "qwen25");
```

(Add `serde_json = "1"` as a dev‑dependency under `[dev-dependencies]` if not present.)

- [ ] **Step 2: Run**

```
cargo test-host -- tinyllama_golden llama32_golden gemma2_golden phi35_golden qwen25_golden 2>&1 | tail -10
```

Expected: 5 pass.

- [ ] **Step 3: Commit**

```bash
git add tests/kernel_unit_tests.rs Cargo.toml
git commit -m "test(llm): 5 per-family e2e golden tests"
```

---

### Task 28: GGUF Track‑2 happy‑path + reject tests

**Files:**
- Modify: `tests/kernel_unit_tests.rs`
- Add: `tests/fixtures/llm/gguf/{q4_0_llama.gguf, q5_k_llama.gguf, falcon_q4.gguf}` (small synthetic)

Already partially covered by Task 16/17 unit tests. Add e2e:

- [ ] **Step 1: Tests**

```rust
#[cfg(feature = "llm-gguf-direct")]
#[test]
fn gguf_track2_q4_synthetic_loads_and_logits_match_v2() {
    // Convert the tinyllama fixture to a Q4_0 GGUF (pre-built by build_fixtures.py),
    // then load via load_from_gguf and compare logits to the .nxllm v2 reference.
    let gguf_bytes = std::fs::read("tests/fixtures/llm/tinyllama/model.gguf").unwrap();
    llm_engine::load_from_gguf(&gguf_bytes).expect("load");
    let logits = llm_engine::test_helpers::current_forward_for_token(1);
    let refs: Vec<f32> = serde_json::from_str(
        &std::fs::read_to_string(
            "tests/fixtures/llm/tinyllama/reference_logits.json").unwrap()
    ).unwrap();
    for (g, r) in logits.iter().zip(&refs) {
        assert!((g - r).abs() < 1e-3, "g={g} r={r}");
    }
}
```

- [ ] **Step 2: Run**

```
cargo test-host --features llm-gguf-direct gguf_track2 2>&1 | tail -5
```

- [ ] **Step 3: Commit**

```bash
git add tests/kernel_unit_tests.rs tests/fixtures/llm/
git commit -m "test(llm-gguf): track-2 e2e equivalence to .nxllm v2"
```

---

### Task 29: Final integration and cleanup

- [ ] **Step 1: Full test sweep**

```bash
cargo check 2>&1 | tail -3
cargo test-host 2>&1 | tail -5
cargo test-host --features llm-gguf-direct 2>&1 | tail -5
```

Expected:
- `cargo check`: clean (0 errors)
- `cargo test-host`: ~180 tests pass (was 168)
- `cargo test-host --features llm-gguf-direct`: +5 GGUF tests = ~185

- [ ] **Step 2: Update memory**

Append to `/path/to/.claude/projects/-Users-oeminaga-OS/memory/MEMORY.md` a one‑line entry:

```markdown
- [Local LLM TOP-5 (2026-05-10)](local_llm_top5_2026_05.md) — pack v2 + ModelArch, GGUF dual-track (Q4_0 only), HF-BPE tokenizer for Llama 3.2 / Qwen 2.5
```

Create `memory/local_llm_top5_2026_05.md` with a brief summary of files touched and the dispatch points.

- [ ] **Step 3: Update llm-runtime.md doc**

In `docs/architecture/llm-runtime.md`, replace section "Selected Model" with a short table of the 5 supported families and the new pack v2 header layout. Mention the GGUF Track 1/2 paths.

- [ ] **Step 4: Final commit**

```bash
git add docs/architecture/llm-runtime.md
git commit -m "docs(llm): document TOP-5 model support and pack v2"
```

---

## Acceptance criteria (mirrors spec §Acceptance)

- [ ] All 5 family golden tests pass on host target.
- [ ] Existing TinyLlama golden test passes byte‑for‑byte (v1 backward compat).
- [ ] `cargo check` clean.
- [ ] `cargo test-host` green; `cargo test-host --features llm-gguf-direct` green.
- [ ] `llm status` shows `arch`, `tokenizer`, `swa`, `model_card_hash`.
- [ ] `gguf_to_nxllm.py` produces a `.nxllm` v2 byte‑equivalent to direct `pack_llm_v2.py` output for the same model weights (test_gguf_to_nxllm).
- [ ] No `validate_hipaa()` calls in `llm_engine.rs`, `llm_runtime.rs`, `llm_gguf.rs`, `llm_workers.rs`.
