# Q8 dense weight format — design

Date: 2026-11-15. Status: approved by the operator in session (short design).

## Intent

Dense models ship today as 4-bit packs (`Q4_ROW32`). The 0.5B planner model
loses visible accuracy at 4 bits: in a llama.cpp reference run with the
console's exact prompt, the Q4 build garbled anatomy and invented a statistic
that the Q8 build did not. Add an 8-bit dense format so a model can trade pack
size for accuracy, without giving up inference speed.

The operator's stated priority: **efficiency and fast inference**.

## Goals

- A dense pack type whose weights are 8-bit, loadable for any dense model.
- NPU decode speed and NPU staging memory equal to the Q4 pack of the same
  model (the NPU computes W8A8 either way).
- CPU paths (serial, pooled, rescue) correct and not slower than necessary.
- First shipped pack: Qwen2.5-0.5B Q8 (676 MB vs 429 MB).

## Non-goals

- Q8 for MoE expert stacks (they stay Q4 / Q2S / Q3S).
- On-device GGUF conversion of Q8_0 (`llm-gguf-direct`); host packer only.
- Mixed per-tensor formats inside one pack.
- int4 (W4A4) NPU modes for Q8 packs.

## Anti-goals

- A Q8 tensor reaching a Q4 kernel. Those kernels do not check the format
  today and would silently compute garbage; every one gets an explicit guard.
- Cached state crossing between a Q4 and a Q8 build of the same model.

## Constraints

- The pack header carries ONE quant value for the whole pack (`u32`).
- `matvec_q4` is called directly from the forward pass; Q8 must dispatch
  inside it (the Q2S/Q3S pattern), not around it.
- The packer dequantizes every GGUF tensor to f32 and requantizes; no GGUF
  block copy.
- NPU validation is board-only (QEMU has no NPU).
- KV snapshots key on `model_card_hash` = CRC32 of the family name.

## Approaches

1. **Q8 with per-32-weight block scales (llama.cpp Q8_0 numerics), stored
   row-wise as `[f32 scale x cols/32][int8 x cols]`** — chosen. Standard
   quantization, so results are comparable with the llama.cpp reference;
   contiguous int8 per row makes the CPU SDOT kernel a straight stream and NPU
   staging a per-row rescale-and-copy. 36 bytes per 32 weights.
2. **Per-row-scale int8 (the NPU's own weight format) in the pack.** Staging
   becomes a plain copy and the CPU twin is bit-identical to the NPU, but a
   single scale per row of up to 8960 columns loses resolution on rows with
   outliers, and it is a bespoke format with no reference to compare against.
   Rejected: accuracy is the reason for the feature.
3. **Keep Q4 and move the 0.5B to F16.** No new kernels for the embedding
   path, but F16 is not wired for body tensors, doubles memory traffic on the
   CPU paths and gains nothing on the NPU. Rejected.

## Design

Format (`QUANT_DENSE_Q8 = 4`, `TensorFormat::Q8_0`): every dense body tensor
(wq, wk, wv, wo, w1, w2, w3, untied classifier) is Q8. `row_bytes =
cols + 4 * (cols / 32)`; `cols` is a multiple of 32 as for Q4. Scale =
`max|w| / 127` per block, value = `round(w / scale)` clamped to [-127, 127].
The embedding keeps its existing selector (`arch.reserved`: Q4 or F16).
Family name gets a `-q8` suffix.

Step 1 — packer and CPU decode:
- `tools/pack_llm_v2.py`: `quantize_q8_rows` + reference decoder; dense
  quant option through `build_pack`; `tools/gguf_to_nxllm.py --dense-quant q8`;
  `make pack-qwen25-05b-q8` from the official Q8_0 GGUF.
- `src/kernel/llm_pack_header.rs`: accept quant 4.
- `src/kernel/llm_q8.rs` (pure leaf, host-tested): `row_bytes`, `dequant_row`,
  scalar dot, int8-input SDOT row dot (activation quantized once per matvec,
  per-32-block scales, as the fused Q2S path does).
- `src/kernel/llm_engine.rs`: `TensorFormat::Q8_0`, `q8_tensor_view`,
  `parse_pack` selection, a Q8 branch at the top of `matvec_q4` (pooled
  fan-out, then serial), arms in `dequantize_row` / `matvec`.
- Guards: `run_int8`, `run_int4*`, `run_q4`, both fused NPU entries, the SDOT
  and staging kernels refuse any format they do not implement.
- Verification: host golden round-trip (packer vs kernel decoder, bit-exact),
  SDOT vs scalar, QEMU chat on the 0.5B Q8 pack compared with llama.cpp.

Step 2 — NPU staging:
- Q8 arm in `stage_int8_parts` / `stage_pack_block` / `stage_colmax_resident`
  / `int8_smooth_restage_rows`: rescale each row's int8 values from block
  scales to one row scale (integer in, integer out; no f32 row buffer).
- Fused QKV and fused gate/up accept Q8. The CPU int8 twin and the batched
  NPU prefill read staged entries only and need no change.
- Verification: `llm npu-validate` and decode on the board.

Step 3 — batched CPU prefill for Q8 (the "tile" path), so the CPU fallback
does not prefill token by token. Until then `cpu_batched_gemm` and
`cpu_prefill_m` already decline non-Q4 tensors.

## Left to the builder

- NEON details of the Q8 SDOT kernel and the staging rescale.
- Whether the pooled Q8 fan-out reuses the Q4 tile splitter or its own.
- Test fixture sizes.

## Known unknown

On the board the NPU also quantizes activations to 8 bits; Q8 weights do not
change that. The measured Q8 gain is from a full-precision-activation
reference, so the on-board gain may be smaller. Measure after step 2.
