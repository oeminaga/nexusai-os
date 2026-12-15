# Q8 Dense Weight Format Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Load and run dense LLM packs whose body weights are 8-bit, at NPU speed equal to the 4-bit pack of the same model.

**Architecture:** A fourth pack-wide quant value selects `TensorFormat::Q8_0` for every dense body tensor. A pure leaf module (`llm_q8.rs`) owns the format's decode and dot kernels; `matvec_q4` dispatches to it the way it dispatches Q2S/Q3S. NPU staging gains a Q8 arm that rescales block-scaled int8 to row-scaled int8, after which the existing int8 NPU, CPU-twin and batched-prefill code runs unchanged.

**Tech Stack:** Rust `no_std` kernel (aarch64, NEON `sdot`), Python 3 + numpy packer, host tests via `cargo test-host`, QEMU harness under `tools/qemu_harness`.

**Spec:** `docs/superpowers/specs/2026-11-15-q8-dense-format-design.md`

## Global Constraints

- Quant value: `QUANT_DENSE_Q8 = 4` (pack header `u32`), `TensorFormat::Q8_0 = 4`.
- Row layout: `[f32 LE scale x cols/32][int8 x cols]`; `row_bytes = cols + 4 * (cols / 32)`; `cols % 32 == 0`.
- Quantizer: per 32-weight block, `scale = max|w| / 127` (0.0 for an all-zero block), `q = clamp(round_half_even(w / scale), -127, 127)`.
- Q8 applies to wq, wk, wv, wo, w1, w2, w3 and an untied classifier. The embedding keeps `arch.reserved` (0 = Q4, 1 = F16). MoE packs are out of scope: quant 4 on a MoE header is rejected.
- Family name carries a `-q8` suffix (KV snapshots key on its CRC32).
- No Q8 tensor may reach a kernel that does not implement it: unsupported format ⇒ the kernel returns its "not served" result, never computes.
- Operator priority: efficiency and fast inference. NPU tok/s and staging bytes for a Q8 pack must equal the Q4 pack of the same model.
- No hardcoded prompts or model knowledge in Rust; this change adds none.
- Testing loop: one focused test run per task; full host suite once at the end. `handbook_tests::corpus_fits_index_with_headroom` fails on main already and is not this plan's to fix.

## Review Focus

1. **A Q8 pack opened on a kernel path that only knows Q4** (int4 W4A4 mode on, SmoothQuant on, `llm-gguf-direct`): must fall back to a correct path or refuse, never read Q8 bytes as nibbles. Test in Task 3 (guards) and Task 5 (staging with smooth on).
2. **A block of all zeros or a single huge outlier**: scale 0.0 must dequantize to exact zeros (no NaN/inf); an outlier must saturate at ±127, not wrap. Test in Task 1 and Task 2.
3. **Truncated or mis-sized pack** (quant 4 but body sized for Q4): `parse_pack` must reject via the existing `offset != data_len` check, not read past the end. Test in Task 3.
4. **Switching between the Q4 and Q8 pack of the same model at the same disk slot**: KV snapshots and the prompt cache must not cross. Test in Task 3 (family hash differs).
5. **CPU fallback while NPU staging is latched off** (staging OOM, `npu offload off`, CPU rescue): Q8 decode must stay correct on `par_sdot`/`sdot`. Test in Task 4 (QEMU runs the CPU path end to end).

---

### Task 1: Packer — Q8 quantizer, dense quant option, pack target

**Files:**
- Modify: `tools/pack_llm_v2.py` (next to `quantize_q4_rows` ~346; `build_pack` ~587, quant constant ~780, section writes ~1021-1051)
- Modify: `tools/gguf_to_nxllm.py` (flags ~745, family suffix ~642)
- Modify: `Makefile` (after `pack-qwen25-05b` ~1717)
- Test: `tests/python/test_pack_llm_v2.py`
- Create: `tests/fixtures/q8/golden_q8.bin`, `golden_input.f32le`, `golden_dequant.f32le`, `golden_out.f32le` (written by the test helper, committed)

**Interfaces:**
- Produces: `QUANT_DENSE_Q8 = 4`; `quantize_q8_rows(matrix: np.ndarray, name: Optional[str] = None) -> bytes`; `dequantize_q8_rows(buf: bytes, rows: int, cols: int) -> np.ndarray`; `build_pack(..., dense_quant: str = "q4_0")` accepting `"q8"`; CLI `--dense-quant {q4_0,q8}`; Makefile vars `QWEN25_05B_Q8_GGUF`, `QWEN25_05B_Q8_PACK := $(STATE_DIR)/qwen25-05b-q8.nxllm`, targets `download-qwen25-05b-q8`, `pack-qwen25-05b-q8`.
- Fixture contract (consumed by Task 2): `golden_q8.bin` = 4 rows x 64 cols from `np.random.default_rng(8).standard_normal`, with row 1 block 0 all zeros and row 2 col 5 = 1000.0; `golden_input.f32le` = 64 f32; `golden_dequant.f32le` = 4x64 f32; `golden_out.f32le` = 4 f32 (`dequant @ input`, float64 accumulate, cast f32).

- [ ] **Step 1: Write the failing tests** in `tests/python/test_pack_llm_v2.py`

```python
def test_q8_rows_layout_and_roundtrip():
    rng = np.random.default_rng(8)
    m = rng.standard_normal((4, 64)).astype(np.float32)
    m[1, :32] = 0.0
    m[2, 5] = 1000.0
    buf = pack.quantize_q8_rows(m)
    assert len(buf) == 4 * (64 + 4 * 2)
    back = pack.dequantize_q8_rows(buf, 4, 64)
    assert np.all(back[1, :32] == 0.0) and np.isfinite(back).all()
    assert back[2, 5] == 1000.0                      # outlier sets the scale
    row0 = np.frombuffer(buf[:72], dtype=np.uint8)
    scales = row0[:8].view("<f4"); q = row0[8:].view(np.int8)
    assert np.allclose(scales[0], np.abs(m[0, :32]).max() / 127)
    assert q.min() >= -127 and q.max() <= 127
    assert np.abs(back[0] - m[0]).max() <= scales.max() / 2 + 1e-7

def test_q8_rejects_cols_not_multiple_of_32():
    with pytest.raises(ValueError):
        pack.quantize_q8_rows(np.zeros((2, 48), dtype=np.float32))

def test_build_pack_dense_q8_sets_quant_and_family(tiny_dense_model):
    blob = pack.build_pack(**tiny_dense_model, dense_quant="q8")
    assert pack.read_header(blob).quant == pack.QUANT_DENSE_Q8
    assert pack.read_header(blob).family.endswith("-q8")
```

Use the file's existing tiny-model fixture/helper and header reader under their real names; add `tiny_dense_model` only if no equivalent exists.

- [ ] **Step 2: Run to verify failure**

Run: `.venv/bin/python3 -m pytest tests/python/test_pack_llm_v2.py -k q8 -q`
Expected: FAIL, `module has no attribute 'quantize_q8_rows'`.

- [ ] **Step 3: Implement** `quantize_q8_rows`, `dequantize_q8_rows`, `QUANT_DENSE_Q8`, the `dense_quant` parameter (selects the row quantizer for wq/wk/wv/wo/w1/w2/w3/untied classifier and the header quant; raise `ValueError` when combined with a MoE build), `--dense-quant` in `gguf_to_nxllm.py` with the `-q8` family suffix, and the Makefile vars/targets. `QWEN25_05B_Q8_GGUF_URL` = `https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/main/qwen2.5-0.5b-instruct-q8_0.gguf`. Vectorize the quantizer with numpy (reshape to `(rows, cols//32, 32)`); `np.rint` is round-half-even.

- [ ] **Step 4: Write the fixtures** with a `--write-q8-fixtures` branch of the test module's helper (or a small `tools/gen_q8_fixtures.py` if the Q3S fixtures came from one), then run the tests.

Run: `.venv/bin/python3 -m pytest tests/python/test_pack_llm_v2.py -k q8 -q`
Expected: 3 passed.

- [ ] **Step 5: Build the real pack**

Run: `make download-qwen25-05b-q8 pack-qwen25-05b-q8`
Expected: `.state/qwen25-05b-q8.nxllm` exists, between 600 and 760 MB.

- [ ] **Step 6: Commit** — `tools: Q8 dense quantizer, --dense-quant q8, pack-qwen25-05b-q8`.

---

### Task 2: Kernel leaf — `llm_q8.rs`

**Files:**
- Create: `src/kernel/llm_q8.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod llm_q8;` next to `llm_q3s`)
- Test: `tests/kernel_unit_tests.rs` (mount with `#[path]` next to `kernel_llm_q3s`; new `mod llm_q8_tests`)

**Interfaces:**
- Consumes: the Task 1 fixtures.
- Produces:
  - `pub const Q8_BLOCK: usize = 32;`
  - `pub fn row_bytes(cols: usize) -> Option<usize>` — `None` unless `cols > 0 && cols % 32 == 0`.
  - `pub fn dequant_row(row: &[u8], cols: usize, out: &mut [f32]) -> bool`
  - `pub fn dot_row_scalar(row: &[u8], cols: usize, x: &[f32]) -> Option<f32>` — f32 reference.
  - `pub fn quantize_input(x: &[f32], q: &mut [i8], a_scales: &mut [f32])` — one scale per 32-element block of `x` (`max|x|/127`), same convention as the Q2S fused path.
  - `pub fn dot_row_int8_scalar(row: &[u8], cols: usize, q: &[i8], a_scales: &[f32]) -> Option<f32>`
  - `pub unsafe fn dot_row_int8_sdot(row: &[u8], cols: usize, q: &[i8], a_scales: &[f32]) -> f32` (`aarch64` + `dotprod`; bit-identical to the scalar int8 version)
  - `pub fn matvec_rows_int8(rows_bytes: &[u8], cols: usize, row_count: usize, q: &[i8], a_scales: &[f32], out: &mut [f32]) -> bool` — picks sdot when available.
  - `pub fn row_to_int8_rowscale(row: &[u8], cols: usize, dst: &mut [i8]) -> Option<f32>` — rescales to ONE row scale (`max over blocks of scale_b * max|q_b|`, `/127`), returns it; all-zero row returns `Some(0.0)` and zeros. Used by Task 5.
  - `pub fn q8_selftest() -> (f32, bool)`

- [ ] **Step 1: Write the failing tests** (`mod llm_q8_tests`)

```rust
#[test] fn row_bytes_is_cols_plus_block_scales() {
    assert_eq!(q8::row_bytes(64), Some(72));
    assert_eq!(q8::row_bytes(896), Some(896 + 4 * 28));
    assert_eq!(q8::row_bytes(48), None);
    assert_eq!(q8::row_bytes(0), None);
}
#[test] fn dequant_matches_packer_golden_bit_exact() { /* 4 rows of golden_q8.bin == golden_dequant.f32le, to_bits() */ }
#[test] fn zero_block_and_outlier_are_exact_and_finite() { /* row 1 cols 0..32 == 0.0; row 2 col 5 == 1000.0; all finite */ }
#[test] fn scalar_dot_matches_packer_golden_out() { /* |dot_row_scalar - golden_out[r]| <= 1e-4 * (1 + |golden|) */ }
#[test] fn int8_dot_tracks_the_f32_dot() { /* quantize_input then dot_row_int8_scalar: rel err <= 0.02 on rows 0 and 3 */ }
#[test] fn sdot_is_bit_identical_to_scalar_int8() { /* cfg(target_arch = "aarch64"): to_bits equal for all 4 rows */ }
#[test] fn rowscale_rescale_preserves_the_row() {
    /* dst[i] as f32 * scale within scale/2 + 1e-6 of dequant_row for rows 0,3;
       row 2 (outlier): dst[5] == 127; an all-zero 64-col row -> Some(0.0), dst all 0 */
}
#[test] fn short_or_misaligned_input_is_refused() { /* row slice 1 byte short -> dequant_row false, dots None, matvec false */ }
#[test] fn q8_selftest_passes_on_host() { assert!(q8::q8_selftest().1); }
```

- [ ] **Step 2: Run to verify failure**

Run: `cargo test-host --quiet --test kernel_unit_tests llm_q8`
Expected: FAIL to compile, `kernel_llm_q8` not found.

- [ ] **Step 3: Implement `llm_q8.rs`** as a pure leaf (no engine imports), mirroring `llm_q3s.rs`'s structure and safety comments. The int8 path computes, per block, `sdot(q_w, q_x)` as i32, then `acc += (sum as f32) * w_scale[b] * a_scales[b]`; fixed block order so scalar and SDOT agree bitwise.

- [ ] **Step 4: Run to verify pass**

Run: `cargo test-host --quiet --test kernel_unit_tests llm_q8`
Expected: 9 passed.

- [ ] **Step 5: Commit** — `llm: llm_q8 leaf — Q8 row decode, int8-input dot kernels, row-scale rescale`.

---

### Task 3: Engine — header, tensor views, CPU dispatch, format guards

**Files:**
- Modify: `src/kernel/llm_pack_header.rs` (quant constants ~56, acceptance ~246-254)
- Modify: `src/kernel/llm_engine.rs` (`TensorFormat` ~1791; views ~4978-5090; `matvec_q4` Q2S/Q3S branch ~7575; `dequantize_row` ~8807; `matvec` ~8868; `parse_pack` ~12599-12743; guards in `run_q4` ~9657, `run_fused_qkv_int8` ~9775, `run_fused_gate_up_int8` ~10163, `run_int8` ~10502, `run_int4_native_w4a4` ~11383, `run_int4` ~11513, `parallel_matvec_q4_sdot` ~6533, `matvec_q4_sdot_direct` ~6217; `cpu_prefill_m` ~13746 stays as is)
- Modify: `src/kernel/cli.rs` (register a `q8-selftest` verb next to `q3s-selftest` ~2740 and ~36909, including the verb-classifier table the Q3S verb appears in)
- Test: `tests/kernel_unit_tests.rs` (`pack_header_tests`, a new `q8_pack_tests`), `tests/real_modules.rs` only if `parse_pack` is exercised there today

**Interfaces:**
- Consumes: `llm_q8::{row_bytes, dequant_row, quantize_input, matvec_rows_int8, dot_row_scalar}`; a Q8 tiny pack built by the Task 1 packer (generate it in the test with the same helper the Q4 `llm_pack_smoke` test uses).
- Produces: `QUANT_DENSE_Q8: u32 = 4` in `llm_pack_header`; `TensorFormat::Q8_0 = 4`; `fn q8_tensor_view(...)` with the same parameters as `q4_tensor_view`; in `matvec_q4`, Q8 handled before the offload block: pooled fan-out over row ranges when the worker pool is live (counted as `MATVEC_PATH_PAR_SDOT`), else serial (`MATVEC_PATH_SDOT`). NPU entries return `false` for Q8 until Task 5.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn header_accepts_dense_q8_and_rejects_it_on_moe() {
    /* quant = 4 dense header parses with quant == QUANT_DENSE_Q8;
       the same header with MoE fields set is rejected */
}
#[test] fn q8_pack_decodes_like_its_q4_twin() {
    /* build the tiny model twice (q4_0, q8) from the SAME f32 weights;
       greedy-generate 8 tokens from each on the CPU path;
       per-step logits cosine similarity >= 0.99; Q8 run is deterministic across 2 runs */
}
#[test] fn q8_family_hash_differs_from_q4() { /* model_card_hash(q8) != model_card_hash(q4) */ }
#[test] fn q8_pack_with_q4_sized_body_is_rejected() { /* quant patched to 4 on a Q4 pack -> PackInvalid */ }
#[test] fn npu_and_q4_kernels_refuse_q8_tensors() {
    /* a QuantTensor{format: Q8_0} handed to matvec_q4_sdot_direct / parallel_matvec_q4_sdot returns Err,
       and the output buffer is untouched (pre-filled sentinel survives) */
}
```

If the host harness cannot drive `generate` (check how `llm_pack_smoke` does it), assert on `matvec_q4` outputs for each body tensor instead: Q8 result within 2% rel of the f32 reference.

- [ ] **Step 2: Run to verify failure**

Run: `cargo test-host --quiet --test kernel_unit_tests q8_pack`
Expected: FAIL (quant 4 rejected / `Q8_0` undefined).

- [ ] **Step 3: Implement.** Header: accept 4 only when the MoE descriptor is absent. Engine: add the variant and view; in `parse_pack` choose the body view from `header.quant` (one `dense_fmt` local, used for wq/wk/wv/wo/w1/w2/w3/untied classifier; router and MoE paths untouched); add the Q8 branch at the top of `matvec_q4` beside the Q2S/Q3S one, quantizing the input once per call into per-model scratch (reuse the buffers the fused Q2S path uses); add Q8 arms to `dequantize_row` and `matvec`; make every kernel listed under Files return its not-served value when `tensor.format` is not one it implements. CLI: `q8-selftest` prints `llm q8-selftest: PASS|FAIL rel=<x>`.

- [ ] **Step 4: Run to verify pass**

Run: `cargo test-host --quiet --test kernel_unit_tests q8_pack pack_header`
Expected: all pass, including the existing header tests.

- [ ] **Step 5: Bare-metal build gates**

Run: `cargo check --target aarch64-unknown-none --no-default-features --features board-orangepi-5b,mali-csf,board-local-llm,llm-runtime,agent-control,smp-secondary-tasks,npu-high-dram-model-heap` and `cargo check --target aarch64-unknown-none --features agentic-os,qemu-hvf,display-virtio-gpu`
Expected: `Finished` for both.

- [ ] **Step 6: Commit** — `llm: dense Q8 packs load and decode on the CPU paths; format guards on Q4/NPU kernels`.

---

### Task 4: QEMU end-to-end on the real 0.5B Q8 pack

**Files:**
- Create: `tools/qemu_harness/scenarios/llm_q8_dense.py`
- Modify: `Makefile` (target `test-llm-q8`, modelled on `test-llm-moe-q2s`: stage FS image, append `$(QWEN25_05B_Q8_PACK)` at LBA 65535, run the scenario under HVF)

**Interfaces:**
- Consumes: `.state/qwen25-05b-q8.nxllm` (Task 1), the engine from Task 3, harness `QemuConsole` / `qemu_virt_argv`.
- Produces: `make test-llm-q8`; env `NEXUSAI_LLM_Q8_DISK`.

- [ ] **Step 1: Write the scenario.** Boot, `llm enable`, `llm mode interactive`, register slot 0 at `disk-blob:65535`, select, open. Assert `llm status` shows `family=` ending `-q8`; `llm q8-selftest` prints PASS; `llm cache off`; ask the bare questions `what is the capital of France?` and `what is DNA?` twice each. Assert each answer is non-empty, identical across the two runs, the first contains `Paris`, the second contains `deoxyribonucleic` or `genetic`. Print `ms_per_tok` from `llm infer 32 hello` for the record (no assertion).

- [ ] **Step 2: Run it**

Run: `make test-llm-q8`
Expected: `test-llm-q8: PASS`. If the answers are incoherent, stop and debug Task 3 against the llama.cpp reference (`llama-completion -m <q8.gguf> -f <prompt> --temp 0`) before going on.

- [ ] **Step 3: Regression on the Q4 path**

Run: `make test-llm-cache`
Expected: PASS (dense Qwen 1.5B Q4 unchanged).

- [ ] **Step 4: Commit** — `tests: QEMU end-to-end scenario for the dense Q8 pack`.

---

### Task 5: NPU staging for Q8

**Files:**
- Modify: `src/kernel/llm_engine.rs` (`stage_pack_block` ~4068, `stage_colmax_resident` ~4137, `stage_int8_parts` ~4198, `int8_smooth_restage_rows` ~3964, the `int8_pack::pack_q4_row_native_*` call sites ~8948-9036; relax the Q8 guards from Task 3 in `run_int8`, `run_fused_qkv_int8`, `run_fused_gate_up_int8`; `npu_validate_live` needs no change)
- Modify: `src/kernel/llm_stage_pack.rs` (a Q8 row packer beside the Q4 one at ~85/~470)
- Test: `tests/kernel_unit_tests.rs` (`stage_pack_tests` ~65628, `int8_pack_crosscheck_tests` ~32490)

**Interfaces:**
- Consumes: `llm_q8::row_to_int8_rowscale`.
- Produces: `llm_stage_pack::pack_q8_row_native_scalar(row: &[u8], cols: usize, dst_row: &mut [i8] /* native tiled row */, ...) -> f32` with the same destination layout and return (row scale) as `pack_q4_row_native_scalar`; staging functions dispatch on `slice.format`. SmoothQuant on a Q8 tensor: dequantize the row to f32 and use the existing `pack_f32_row_native_scalar` (correct, slower, staging-only). int4 modes stay refused for Q8.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn q8_row_stages_to_the_same_native_layout_as_f32() {
    /* for the 4 golden rows: pack_q8_row_native_scalar == pack_f32_row_native_scalar(dequant_row(row))
       in scale (rel 1e-6) and bytes (max abs diff <= 1) */
}
#[test] fn staged_q8_matvec_matches_cpu_within_int8_noise() {
    /* stage_int8_parts on a Q8 slice, run the CPU int8 twin GEMV on the staged bytes,
       compare with llm_q8::dot_row_scalar: rel <= 0.07 (the documented int8 dispatch noise) */
}
#[test] fn int4_modes_still_refuse_q8() { /* run_int4 / run_int4_native_w4a4 return false for Q8_0 */ }
#[test] fn smooth_restage_on_q8_matches_f32_reference() { /* int8_smooth_restage_rows on Q8 == on the dequantized rows */ }
```

- [ ] **Step 2: Run to verify failure**

Run: `cargo test-host --quiet --test kernel_unit_tests stage_pack int8_pack`
Expected: the new tests FAIL (Q8 refused or misread).

- [ ] **Step 3: Implement** the Q8 row packer (integer rescale: `v = round(q * scale_b / row_scale)`, written straight into the native tiled row) and the format dispatch in the four staging functions; open the three NPU entry guards for Q8.

- [ ] **Step 4: Run to verify pass**

Run: `cargo test-host --quiet --test kernel_unit_tests stage_pack int8_pack q8`
Expected: all pass.

- [ ] **Step 5: Build gates** — the two `cargo check` commands from Task 3 Step 5; expected `Finished`.

- [ ] **Step 6: Board image wiring.** Add a Makefile switch `PLANNER_PACK ?= $(QWEN25_05B_PACK)` used wherever the 5B images append the planner pack, so `make image-orangepi-5b-moe-smp PLANNER_PACK=$(QWEN25_05B_Q8_PACK)` builds a board image with the Q8 planner. Extend the collision guards to use the chosen pack's size.

- [ ] **Step 7: Commit** — `llm: NPU int8 staging for dense Q8 tensors; fused QKV/FFN accept Q8`.

- [ ] **Step 8: Board verification (operator).** Flash the image from Step 6. On the board: `llm planner open`, `llm model select 1`, `llm open selected`, `llm npu-validate` (expect every shape `OK`), `llm infer 32 hello` (expect tok/s within 5% of the Q4 0.5B's 14.1), then the knowledge questions. Record the numbers in the commit that flips any default.

---

### Task 6: Batched CPU prefill for Q8

**Files:**
- Modify: `src/kernel/llm_q8.rs` (GEMM over M activations)
- Modify: `src/kernel/llm_engine.rs` (`cpu_batched_gemm` ~3583-3595, `cpu_prefill_m` ~13746)
- Test: `tests/kernel_unit_tests.rs` (`llm_q8_tests`, beside `q4_gemm_tests` ~71524)

**Interfaces:**
- Produces: `pub const GEMM_INT8_MAX_M: usize = 64;` `pub fn gemm_rows_int8_scalar(rows_bytes: &[u8], cols: usize, row_count: usize, q: &[i8] /* M x cols */, a_scales: &[f32] /* M x cols/32 */, m: usize, out: &mut [f32] /* row_count x M */) -> bool`; `pub unsafe fn gemm_rows_int8_sdot(...)` same signature; `cpu_batched_gemm` and `cpu_prefill_m` accept `Q8_0` with `row_bytes == llm_q8::row_bytes(cols)`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test] fn q8_gemm_equals_m_separate_matvecs_bitwise() { /* M = 1, 3, 8, 64: column j of out == matvec_rows_int8 with activation j, to_bits */ }
#[test] fn q8_gemm_refuses_m_zero_and_m_over_max() { /* m = 0 and m = 65 -> false, out untouched */ }
#[test] fn q8_sdot_gemm_is_bit_identical_to_scalar() { /* aarch64 only */ }
```

- [ ] **Step 2: Run to verify failure** — `cargo test-host --quiet --test kernel_unit_tests llm_q8` → FAIL (`gemm_rows_int8_scalar` undefined).

- [ ] **Step 3: Implement** the GEMM (weights-outer, activations-inner so each weight block is read once per M) and widen the two engine gates.

- [ ] **Step 4: Run to verify pass** — same command, all pass. Then `make test-llm-q8` and compare its printed prefill time with the Task 4 record: lower, answers byte-identical.

- [ ] **Step 5: Full host suite, once**

Run: `cargo test-host --quiet --no-fail-fast`
Expected: every target `ok` except the known `handbook_tests::corpus_fits_index_with_headroom`.

- [ ] **Step 6: Commit** — `llm: batched CPU prefill tiles for dense Q8`.
