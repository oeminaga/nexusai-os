# Local LLM execution — TOP‑5 model support

**Status:** approved 2026-05-10 (sections 1, 1b, 2). Sections 3–4 are pragmatic defaults that follow from the architecture; flagged inline.

## Goal

Extend the existing on‑device LLM runtime so a single hardened code path executes the top‑5 small open‑source instruction‑tuned models on this AArch64 medical edge device:

| # | Model | Params | Arch deltas vs. current TinyLlama |
|---|-------|-------:|-----------------------------------|
| 1 | Llama 3.2 1B Instruct | 1.23B | RoPE θ=500k + Llama3 scaling, BPE‑128k tokenizer |
| 2 | Qwen 2.5 1.5B Instruct | 1.54B | BPE‑151k tokenizer, tied embeddings |
| 3 | Gemma 2 2B IT | 2.6B | RMSNorm×(1+w), GELU‑tanh FFN, SWA every other layer (window=4096), attn softcap=50, final softcap=30, SP‑256k tokenizer, tied embeds |
| 4 | Phi‑3.5 Mini Instruct | 3.82B | tied embeds, head_dim ≠ dim/heads, LongRoPE scaling, SP tokenizer |
| 5 | TinyLlama 1.1B Chat | 1.10B | none — current path |

Constraints (operator policy, captured in memory):

- **Local execution = HIPAA‑compliant by construction.** No `validate_hipaa()` gates on local inference paths.
- **Q4 row‑32 only.** Single quant primitive, single NPU matvec kernel. Other source quants are re‑quantized at host pack time. Q5/Q6/k‑quants rejected on the in‑kernel path.
- **One decoder.** All five archs feed a single decode hot path that branches on a `ModelArch` descriptor.

## Non‑goals

- k‑quant matvec kernel (separate NPU primitive design, deferred).
- On‑device GGUF write path. `.nxllm` v2 stays the on‑device canonical authoring format.
- Runtime that downloads models. Models arrive via the existing pack/manifest staging or as raw GGUF on the disk blob.

## Section 1 — Pack v2 + `ModelArch` descriptor

### Header

`PACK_VERSION` bumps from 1 to 2. v2 packs append a fixed‑size `ModelArch` block after the existing `HEADER_U32_COUNT = 20` u32 fields. v1 packs continue to load with a default `ModelArch` synthesized in‑memory (Llama‑1 / TinyLlama).

### `ModelArch` (16 × u32)

| Field | Encoding | Examples |
|---|---|---|
| `arch_kind` | enum | `LLAMA=1, GEMMA2=2, PHI3=3, QWEN2=4` |
| `act_fn` | enum | `SILU=1, GELU_TANH=2` |
| `norm_kind` | enum | `RMSNORM=1, RMSNORM_GEMMA=2` |
| `rope_theta_x1000` | u32 | `10_000_000`, `500_000`, `1_000_000` |
| `rope_scaling_kind` | enum | `NONE=0, LLAMA3=1, LONGROPE=2` |
| `rope_scaling_factor_x1000` | u32 | `8_000` |
| `swa_window` | u32 | `4096` (Gemma 2), `0` = full attention |
| `swa_pattern` | u32 (bitmask) | `0xAAAAAAAA` = every other layer |
| `tie_embeds` | bool‑u32 | `1` for Phi‑3.5, Qwen 2.5 1.5B, Gemma 2 |
| `final_logit_softcap_x1000` | u32 | `30_000` (Gemma 2); 0 = off |
| `attn_logit_softcap_x1000` | u32 | `50_000` (Gemma 2); 0 = off |
| `head_dim` | u32 | `96` (Phi‑3.5); validates `head_dim * heads >= dim` |
| `model_card_hash` | u32 | crc32 of canonical model‑card string for audit binding |
| `tokenizer_kind` | enum | (see §2) |
| `vocab_size` | u32 | sanity‑check against tokenizer section |
| `reserved` | u32 | must be 0 |

Float‑valued fields use `_x1000` integer encoding to keep the header `repr(u32)` and avoid IEEE‑754 / endian pitfalls in the parser.

### Decoder dispatch

A single `ModelArch` Rust struct in `llm_engine.rs`. `parse_pack` validates enum ranges and `swa_window <= seq_len`. The decode hot path adds three small helpers (`apply_softcap`, `gelu_tanh`, `apply_norm`) invoked only when the relevant `ModelArch` field is non‑zero — zero overhead for the existing TinyLlama path.

### v1 compatibility

If `header.version == 1`, synthesize:

```
ModelArch { arch_kind=LLAMA, act_fn=SILU, norm_kind=RMSNORM,
            rope_theta_x1000=10_000_000, rope_scaling_kind=NONE,
            swa_window=0, tie_embeds=0, *_softcap=0,
            head_dim = dim/heads, ...other = 0 }
```

Existing TinyLlama pack on disk continues to work with no re‑pack.

## Section 1b — GGUF support (two tracks)

Both tracks allowed in HIPAA mode (local execution). No runtime HIPAA gate.

### Track 1 — host `gguf_to_nxllm.py`

```
gguf_to_nxllm.py  in.gguf  --arch llama|gemma2|phi3|qwen2  --out edge.nxllm
```

- Parses GGUF metadata, fills the v2 `ModelArch` block deterministically.
- **Re‑quantizes any source quant (Q4_0 / Q4_K_M / Q5_K / Q8_0 / F16) to canonical Q4 row‑32.**
- Extracts the GGUF tokenizer into the v2 tokenizer section.
- Records `source.gguf_sha256` + `source.tool_version` in a sidecar `.audit.json`; binds the SHA into `model_card_hash` in the v2 header.
- Audit on device load: existing `AuditAction::DataRead, resource = "llm_pack_load"` path.

Use case: signed fleet deployments, reproducible per‑model audit binding.

### Track 2 — in‑kernel GGUF reader

Behind Cargo feature `llm-gguf-direct` (default **on**, can be turned off for smaller code surface). **No runtime HIPAA gate.** New file: `src/kernel/llm_gguf.rs`, ~600 LOC.

Allowlists:

| Restriction | Rationale |
|---|---|
| Quant: **Q4_0 only** | Maps directly to existing NPU row‑32 primitive. k‑quants and Q5/Q6/Q8 rejected with `PackInvalid`. |
| Arch: `general.architecture ∈ {llama, gemma2, phi3, qwen2}` | TOP‑5 list. |
| Sizes: metadata ≤ 2 MiB, tensor count ≤ 1024, name ≤ 128 B, all `try_reserve_exact` | Bound the parser. |
| Tokenizer: `tokenizer.ggml.model ∈ {llama, gpt2, qwen2}` | Maps to existing SP / HF‑BPE paths. |

Internally constructs the same in‑memory `ModelArch` + tensor table as v2. **No second decoder path exists.**

Audit:
- Load OK: `AuditAction::DataRead, resource = "llm_gguf_load", data_hash = crc32(file_first_4kb)`
- Reject: `AuditResult::Failure` with `EngineErrorCode` reason
- Inference itself audits identically to today

## Section 2 — Tokenizer + numerics

### Tokenizer kinds

```
SP_LLAMA1     = 1   // TinyLlama
SP_LLAMA2     = 2   // Phi-3.5
SP_GEMMA      = 3   // Gemma 2 (vocab 256k)
HF_BPE_LLAMA3 = 4   // Llama 3.2 (vocab 128k)
HF_BPE_QWEN2  = 5   // Qwen 2.5 (vocab 152k)
```

Pack tokenizer section v2:

```
u32 tokenizer_kind
u32 vocab_size
u32 added_tokens_count   // <= 64 chat-template specials, matched first
u32 byte_fallback        // 0/1
// SP path: piece table {offset,length,score} + piece bytes
// HF-BPE path: vocab table (id -> bytes) + merges table (rank -> (l,r,merged))
```

### SentencePiece path (extends current ~80 LOC)

- Existing greedy‑merge SP tokenizer becomes config‑driven (space marker, byte‑fallback rule, normalization).
- Large‑vocab support: piece table moves from flat scan to hash‑indexed lookup, built once at load with `try_reserve_exact(vocab_size)`.
- `byte_fallback=true` emits `<0xNN>` pieces when no merge applies.

### HF‑BPE path (new ~150 LOC)

Hand‑coded splitter + BPE merger — no regex engine.

1. **UTF‑8 walk → codepoint category** (`Letter`, `Digit`, `Whitespace`, `Other`) via 256‑byte ASCII fast‑path table + ~1 KB Unicode block table.
2. **Splitter** applies the union of Llama 3.2 + Qwen 2.5 pre‑tok rules:
   - English contractions `(?i:[sdmt]|ll|ve|re|d|m)` after `'`
   - `[^\r\n\p{L}\p{N}]?\p{L}+`
   - `\p{N}{1,3}`
   - ` ?[^\s\p{L}\p{N}]+[\r\n]*`
   - `\s*[\r\n]+`, `\s+(?!\S)`, `\s+`
3. **GPT‑2 bytes→unicode mapping** (256 → printable codepoints).
4. **BPE merge** via `BinaryHeap` priority queue (smallest rank wins).
5. **Special tokens** (≤ 64 entries) matched as longest‑prefix **before** BPE.

All input‑derived sizes via `try_reserve_exact`. Operates on `&[u8]` slices into the chunk buffer — no string copies in the merge loop.

### Numerics deltas

| Op | Llama 3.2 / TinyLlama | Gemma 2 | Phi‑3.5 | Qwen 2.5 |
|---|---|---|---|---|
| Norm | RMSNorm | **RMSNorm × (1 + w)** | RMSNorm | RMSNorm |
| FFN | SiLU | **GELU‑tanh** | SiLU | SiLU |
| Attention | full causal | **SWA every other**, w=4096, **attn softcap=50** | full causal | full causal |
| Final logits | none | **softcap=30** | none | none |
| RoPE θ | 10k / 500k | 10k | 10k (LongRoPE) | 10k (1M long‑ctx) |
| Tied embeds | no | yes | yes | yes |

New helpers:

```rust
fn apply_softcap(xs: &mut [f32], cap: f32) {
    for x in xs.iter_mut() { *x = cap * libm::tanhf(*x / cap); }
}
fn gelu_tanh(x: f32) -> f32 {
    let c = 0.7978845608_f32;            // sqrt(2/π)
    0.5 * x * (1.0 + libm::tanhf(c * (x + 0.044715 * x * x * x)))
}
```

**SWA:** score loop's lower bound becomes `max(0, pos - swa_window + 1)` for layers with `(swa_pattern >> layer) & 1 == 1`. KV cache stays full‑length; only one integer compare per query position.

**Tied embeds:** packer omits the output projection tensor when `tie_embeds == 1`; engine aliases `output_proj_ptr = embed_tokens_ptr`. `parse_pack` rejects `tie_embeds == 1` with an explicit output proj tensor present.

### Numerics tests (host target)

In [tests/kernel_unit_tests.rs](tests/kernel_unit_tests.rs):

1. `gemma2_softcap_matches_reference` — 64 logits through `apply_softcap(30.0)`, max abs error < 1e‑6
2. `gelu_tanh_matches_reference` — 32 sample points, max abs error < 1e‑6
3. `swa_reduces_to_full_when_window_ge_seq` — SWA with `window = seq_len` ≡ full attention
4. `rmsnorm_gemma_weight_plus_one` — input × (1 + w) / rms
5. `tied_embed_pointer_aliasing` — output proj pointer == embed tokens pointer

Plus 5 per‑family **end‑to‑end golden** fixtures (1‑layer / 8‑dim toy models, ~200 KB each in `tests/fixtures/llm/`). Each: pack → `parse_pack` → 4 decode steps → compare logits to a Python reference.

## Section 3 — Memory, storage, NPU offload

### Memory budget

- `DEFAULT_MEMORY_BUDGET_BYTES` ([llm_runtime.rs:11](src/kernel/llm_runtime.rs#L11)) raised from 96 MiB to **256 MiB** (large enough for Phi‑3.5 Q4 ≈ 2.2 GB after the disk‑blob path streams; small enough not to displace medical imaging buffers — see existing `memory_budget_ok` saturating arithmetic in `llm_npu_hardening_2026_05.md`).
- Phi‑3.5 needs operator opt‑in to a higher budget via `llm config memory_budget_mb 2400`. The engine refuses load with `MemoryBudgetExceeded` otherwise — same code path as today.
- KV cache budget unchanged (32 MiB default, configurable).

### Storage

- `disk-blob:LBA` URI continues to handle `.nxllm` v2 packs > 16 MiB FS cap.
- New URI `gguf-blob:LBA` for raw GGUF placed via the existing append helper. Track 2 reads from this LBA.
- `tools/append_pack_to_image.py` gains `--gguf` flag to write the GGUF magic + size header at start sector (mirrors current `BLOB_HEADER_MAGIC` pattern).

### NPU offload

- Existing Q4 row‑32 primitive unchanged. All four arches use the same offload path.
- Larger matrices (Phi‑3.5 has dim=3072) trigger the existing tile loop in `llm_workers.rs` — already handles arbitrary row counts via `MatvecCtx`. No new primitive needed.
- `llm_workers.rs::failed: AtomicBool` propagation (from May 2026 hardening) covers the new bigger‑model regime. Confirmed by the existing `parallel_for` tile fallback test.

## Section 4 — Host packer + CLI + audit + tests

### Host packer

- Rename `tools/pack_llama_q4.py` → `tools/pack_llm_v2.py`. Old name remains as a shim that prints a deprecation note and forwards.
- Adds `--arch {llama|gemma2|phi3|qwen2}` flag (auto‑detected from `config.json` if present).
- Writes v2 header with the new `ModelArch` block.
- Tokenizer section: emits SP table for SP‑family models, vocab+merges table for HF‑BPE families.
- Tied embeds: omit output proj when applicable.

New tool: `tools/gguf_to_nxllm.py` (Track 1) — wraps `pack_llm_v2.py` after dequantizing GGUF source.

New tests:
- `tests/python/test_pack_llm_v2.py` — round‑trip per arch on the 5 toy fixtures.
- `tests/python/test_gguf_to_nxllm.py` — synthetic GGUF in, canonical `.nxllm` out, byte‑identical to direct `pack_llm_v2` output.

### CLI surface

Existing `llm` CLI unchanged in shape; `llm status` output extended:

```
llm status
  available: true        loaded: true        family: gemma-2-2b-it-q4
  arch: gemma2           tokenizer: SP_GEMMA   tied_embeds: yes
  vocab: 256000          context: 4096         swa: every-other w=4096
  pack_bytes: 1.6 GiB    memory_budget: 2400 MiB
  npu_backend: vendor    last_offload: hardware    npu_ok: 217  cpu_fallback: 0
  model_card_hash: 0xab12cd34
```

`llm model register` gains an optional `--arch` override for raw GGUF blob registration; if absent, the engine sniffs from the GGUF metadata at load time.

### Audit

- Existing audit resources unchanged: `llm_inference`, `llm_pack_load`.
- New: `llm_gguf_load` for Track 2 successful loads; `llm_gguf_reject` for parser rejections (with `EngineErrorCode` label).
- `model_card_hash` exposed in `EngineStatus` and surfaced in `llm status` so an operator can verify which exact model card the device is running.

### Test additions summary

| Test | Purpose |
|------|---------|
| 5 numerics goldens (§2) | per‑op correctness |
| 5 e2e family fixtures (§2) | per‑arch dispatch |
| `test_pack_llm_v2.py` | host packer round‑trip |
| `test_gguf_to_nxllm.py` | Track 1 byte‑equivalence |
| `gguf_direct_q4_loads_synthetic` | Track 2 happy path |
| `gguf_direct_rejects_q5k` | Track 2 reject path |
| `gguf_direct_rejects_unsupported_arch` | Track 2 reject path |

Target: `cargo test-host` passes ≥ existing 168 + ~12 new = ~180. Existing TinyLlama golden test must still pass byte‑for‑byte.

## File touch list (informational, finalized in the impl plan)

- `src/kernel/llm_engine.rs` — `ModelArch` struct, parse_pack v2, decoder dispatch, helpers
- `src/kernel/llm_runtime.rs` — memory budget bump, family field, status fields
- `src/kernel/llm_gguf.rs` (new) — Track 2 reader behind `llm-gguf-direct`
- `src/kernel/cli.rs` — `llm status` extended fields
- `src/kernel/python.rs` — FFI surface unchanged (no new Python entry points)
- `src/kernel/audit.rs` — no new variants (re‑use `DataRead`)
- `tools/pack_llm_v2.py` (renamed) — v2 header + tokenizer + tied embeds
- `tools/gguf_to_nxllm.py` (new)
- `tools/append_pack_to_image.py` — `--gguf` flag
- `tests/kernel_unit_tests.rs` — 5 numerics goldens + 5 e2e family + 3 GGUF tests
- `tests/fixtures/llm/{llama,gemma2,phi3,qwen2,tinyllama}/*` — toy fixtures
- `tests/python/test_pack_llm_v2.py`, `tests/python/test_gguf_to_nxllm.py`
- `Cargo.toml` — `llm-gguf-direct` feature default‑on; `libm` already present

## Acceptance

- All 5 TOP‑5 models load and decode at least 16 tokens on the host‑target test harness using their tiny golden fixtures.
- TinyLlama on existing v1 pack continues to load and decode byte‑for‑byte identically.
- `cargo check` clean; `cargo test-host` green.
- HIPAA audit posture documented in [memory/feedback_local_llm_hipaa.md](../../../.claude/projects/-Users-oeminaga-OS/memory/feedback_local_llm_hipaa.md): no `validate_hipaa()` gates on local inference paths.
