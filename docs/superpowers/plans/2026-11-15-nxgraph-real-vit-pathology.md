# NXGraph Real ViT Support and Pathology Groundwork Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make NXGraph compile and execute a true multi-token Vision Transformer with int8 weights and activations, prove it with real CNN/ViT tests, and measure quantization quality of pathology foundation models (Hibou-B, Prov-GigaPath) on the Mac through the real kernel executor.

**Architecture:** Additive NXGraph v1 opcodes (batched MatMul, activation×activation MatMul, Const, exact GELU) plus parse-time arena reuse in the pure executor. Two numeric families kept strictly apart: the unchanged float-activation `CpuBackend`, and the int8 family (`Int8CpuBackend` on the host, `NxNpuBackend` on the board, which runs M>1 through `int8_gemm.rs`). Host Python tools export timm models to ONNX and compare kernel-executor embeddings with the float model.

**Tech Stack:** Rust 1.95 `no_std` (pure modules host-mounted in `tests/kernel_unit_tests.rs`), Python 3 with numpy/onnx/onnxruntime in `.venv`, optional torch/timm in `.venv-ml`, QEMU expect.

**Spec:** `docs/superpowers/specs/2026-11-15-nxgraph-real-vit-pathology-design.md`

## Global Constraints

- Read `AGENTS.md` first. Work on branch `feat/nxgraph-real-vit` in a git worktree outside the repo's `.worktrees/`; the main checkout is shared with other sessions. Commit per task on that branch; do not push or merge without the operator's word.
- `src/kernel/nxgraph.rs` stays pure: `alloc`/`core`/`libm` only, no `unsafe`, no statics, no panics from the public API.
- Format `VERSION` stays 1. An older kernel must reject new models, never mis-run them.
- Tensor rank ≤ 4.
- No existing fixture golden, `ai nxgraph selftest` result for `mlp_tiny`, or LLM numeric path may change. `CpuBackend` behaviour is frozen.
- A run never mixes numeric families.
- Committed fixtures are built with `onnx.helper` + numpy only; goldens for new fixtures come from onnxruntime float.
- No model weights or gated artefacts are committed. No model list in Rust literals.
- Fixture seeds and weights are not tuned to make a gate pass; a miss is reported.
- Host tests run with `cargo test --locked --target host-tuple --test kernel_unit_tests <filter>`. One focused test per task; the full suite runs once, in Task 9.
- Comments follow the repo style: dated, explain why.

## Review Focus

1. A black or blank tile gives all-zero activation rows: the int8 quantiser must return scale 1.0 and the output must be finite, not NaN. (Task 4)
2. An existing M=1 model must produce bit-identical output after arena reuse, including when an op's output span reuses a dead tensor's span. (Task 2)
3. A hand-crafted file with zero or overflowing dims in the new ops must be a parse error, never a panic or an out-of-bounds read. (Tasks 1, 3)
4. A model whose peak arena exceeds the cap must fail with `NxError::Budget` and a console line that says so, not an allocation failure. (Task 2)
5. An export containing an unsupported op (Swin windowing, dynamic shapes) must stop the compiler with the ONNX op name and leave no `.nxgraph` file behind. (Task 5)

---

### Task 1: Batched `OP_MATMUL` and the batched backend hook

**Files:**
- Modify: `src/kernel/nxgraph.rs` (`NxBackend`, `validate_op` MatMul arm, `exec_op` MatMul arm)
- Test: `tests/kernel_unit_tests.rs` (module holding the `nx_*` tests, near line 50232)

**Interfaces:**
- Produces, on `trait NxBackend`:
  ```rust
  /// x: m × k_orig row-major. out: m × orig_rows row-major.
  /// false ⇒ the executor recomputes ALL m rows on the float reference
  /// path and discards anything written to `out`.
  fn gemm_int8(&mut self, w: &[i8], scales: &[f32], rows: u32, cols: u32,
               orig_rows: u32, k_orig: u32, m: u32, x: &[f32], out: &mut [f32]) -> bool
  ```
  Default: call `matvec_int8` per row; return false as soon as any row is declined.
- MatMul shape rule: input rank r with dims `[d0..d(r-2), K]`, output same dims with K → N (`orig_rows`); `m` = product of leading dims. `m == 1` takes the existing path unchanged (`matvec_int8` offer, then `cpu_matvec_int8`).

- [ ] **Step 1: Write the failing tests**, building op records by hand with the helpers the neighbouring `nx_*` tests use:
  - `nx_matmul_batched_equals_per_row`: weight 32×32 from `Lcg`, input dims `[5, 32]`; output of one batched run equals, bit for bit, five M=1 runs of the same weight on each row (`CpuBackend`).
  - `nx_matmul_batched_bad_shapes_rejected`: output dims not equal to input dims with K→N, a leading dim of 0, and K ≠ weight `k_orig` each give `Err(NxError::BadShape)`.
- [ ] **Step 2: Run** `cargo test --locked --target host-tuple --test kernel_unit_tests nx_matmul_batched` — expect FAIL (parse rejects the batched shape).
- [ ] **Step 3: Implement** the hook, the validation rule and the executor arm. Bias is added per row.
- [ ] **Step 4: Run** the same command — PASS. Also run filter `nx_fixture` — PASS (existing goldens untouched).
- [ ] **Step 5: Commit** `nxgraph: batched MatMul and gemm_int8 backend hook`.

### Task 2: Arena reuse

**Files:**
- Modify: `src/kernel/nxgraph.rs` (`NxModel::parse`, offset assignment), `src/kernel/cli.rs` (`run_ai_nxgraph_run` parse-failure message)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: `NxModel::parse` assigns offsets with reuse; `pub fn parse_no_reuse(bytes: &[u8]) -> Result<NxModel, NxError>` keeps one span per tensor; `pub fn arena_len(&self) -> usize` (f32 count actually allocated). `MAX_ARENA_F32` is checked against `arena_len`.
- Rule: a tensor is live from the op that writes it to the last op that reads it; the graph input and graph output are live for the whole run; an op's output span must not overlap any of that op's inputs. A tensor never written and never the graph input keeps its own span.

- [ ] **Step 1: Write the failing tests:**
  - `nx_arena_reuse_same_output_smaller_peak`: for each of the four committed fixtures, `parse` and `parse_no_reuse` give bit-identical outputs; for `cnn_tiny`, `arena_len()` under `parse` is strictly smaller.
  - `nx_arena_reuse_output_never_aliases_inputs`: a hand-built chain `a → Transpose → b → Add(b, a) → c` gives the same output under both parsers.
  - `nx_arena_peak_over_budget_is_budget_error`: a hand-built model with two simultaneously live tensors whose sum exceeds `MAX_ARENA_F32` gives `Err(NxError::Budget)`; the same two tensors made sequentially dead/live parse successfully.
- [ ] **Step 2: Run** filter `nx_arena` — FAIL (`parse_no_reuse` undefined).
- [ ] **Step 3: Implement.** Greedy first-fit over a free list of `(offset, len)` spans, in op order; deterministic. `ai nxgraph run` distinguishes `Budget` and prints `ai nxgraph run: model needs more activation memory than the arena cap`.
- [ ] **Step 4: Run** filters `nx_arena` and `nx_fixture` — PASS.
- [ ] **Step 5: Commit** `nxgraph: parse-time arena reuse, cap applies to peak`.

### Task 3: `OP_MATMUL_DYN`, `OP_CONST`, exact GELU

**Files:**
- Modify: `src/kernel/nxgraph.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: `pub const OP_MATMUL_DYN: u32 = 23;` — `n_inputs == 2`, `weight_idx == NO_WEIGHT`, `A[..., M, K]`, `B[..., K, N]`, equal rank ≥ 2 and equal leading dims, output `[..., M, N]`, f32.
- `pub const OP_CONST: u32 = 24;` — `n_inputs == 0`, `weight_idx` names a kind-0 weight whose element count equals the output tensor's.
- `OP_GELU`: `attrs[0] == 0` tanh form (unchanged), `== 1` exact `0.5·x·(1 + erff(x·0.70710678))`, anything else `BadOp`.

- [ ] **Step 1: Write the failing tests:**
  - `nx_matmul_dyn_matches_reference`: A `[1,2,3,4]`, B `[1,2,4,5]` from `Lcg`; output equals a triple-loop reference written in the test, within 1e-6.
  - `nx_const_materialises_weight`: output equals the weight's f32 data exactly; then `Add(const, x)` works.
  - `nx_gelu_exact_values`: `attrs[0]=1` on `[-3,-1,0,1,3]` gives `[-0.004049, -0.158655, 0.0, 0.841345, 2.995950]` within 1e-5; `attrs[0]=0` still gives the tanh values the existing test pins.
  - `nx_new_ops_reject_malformed`: DYN with K mismatch or unequal leading dims → `BadShape`; DYN with a weight → `BadOp`; CONST with an int8 weight → `BadWeight`; CONST with a length mismatch → `BadShape`; CONST with one input → `BadOp`; GELU `attrs[0]=2` → `BadOp`; any dim of 0 → `BadShape`.
- [ ] **Step 2: Run** filters `nx_matmul_dyn`, `nx_const`, `nx_gelu_exact`, `nx_new_ops` — FAIL.
- [ ] **Step 3: Implement** constants, `validate_op` arms (arity table gains 0 for CONST, 2 for DYN) and `exec_op` arms. DYN writes through `scratch`.
- [ ] **Step 4: Run** the same filters — PASS.
- [ ] **Step 5: Commit** `nxgraph: MatMulDyn, Const and exact GELU (additive v1 opcodes 23/24)`.

### Task 4: `Int8CpuBackend`, the host twin of the board

**Files:**
- Create: `src/kernel/int8_sym_quant.rs` (pure leaf; add `pub mod` in `src/kernel/mod.rs` and a `#[path]` mount beside `nxgraph` in `tests/kernel_unit_tests.rs`)
- Modify: `src/kernel/nxgraph.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces in the leaf: `pub fn quantize_symmetric_int8(xs: &[f32], q_out: &mut [i8]) -> f32` — scale `max|x| / 127`, all-zero input → scale 1.0, round half away from zero via `(v ± 0.5) as i32`, clamp ±127. Same contract as the scalar reference in `drivers::npu::int8_quant` (`src/drivers/npu.rs` ~line 11151), which is NOT modified.
- Produces in `nxgraph.rs`:
  ```rust
  /// Exact-i32 W8A8 over row-major padded weights; per row t:
  /// out[t][r] = (acc as f32 * a_scale[t]) * scales[r], r < orig_rows.
  pub fn gemm_int8_rowmajor(w: &[i8], scales: &[f32], cols: u32, orig_rows: u32,
                            k_orig: u32, m: u32, x: &[f32], xq: &mut Vec<i8>, out: &mut [f32])
  #[derive(Default)] pub struct Int8CpuBackend { /* scratch */ }
  ```
  `Int8CpuBackend` serves both `matvec_int8` (as m = 1) and `gemm_int8`, always returning true.

- [ ] **Step 1: Write the failing tests:**
  - `int8_sym_quant_contract`: `[0.0; 8]` → scale 1.0, all zeros; `[1.0, -1.0, 0.5, 0.0039]` → `[127, -127, 64, 0]`, scale `1/127`; `[1.0, 2.5/127.0]` → second code is 3 (a half rounds away from zero).
  - `nx_int8_backend_batched_equals_per_row`: same setup as Task 1, with `Int8CpuBackend`; bit-identical.
  - `nx_int8_backend_zero_rows_finite`: a `[4, 32]` input whose rows 1 and 3 are all zero gives finite outputs, and rows 1 and 3 equal the bias exactly.
  - `nx_int8_backend_serves_conv`: `cnn_tiny` under `Int8CpuBackend` meets `assert_golden` loosened to cosine ≥ 0.999 (add `fn cosine(a: &[f32], b: &[f32]) -> f32` to the test module).
- [ ] **Step 2: Run** filters `int8_sym_quant`, `nx_int8_backend` — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the same filters — PASS.
- [ ] **Step 5: Commit** `nxgraph: Int8CpuBackend (W8A8 host twin) and pure symmetric quantiser leaf`.

### Task 5: Compiler support

**Files:**
- Modify: `tools/onnx_to_nxgraph.py`
- Test: `tests/python/test_onnx_to_nxgraph_vit.py` (new; run with `.venv/bin/python3 -m pytest tests/python/test_onnx_to_nxgraph_vit.py -q`)

**Interfaces:**
- Consumes: opcodes and attrs from Tasks 1 and 3.
- Produces: `OP_MATMUL_DYN = 23`, `OP_CONST = 24`; `compile_model` prints a line `peak_arena_f32=<n>` computed with the Task 2 rule; self-check `execute()` implements the new ops and rounds half away from zero (`np.sign(v) * np.floor(np.abs(v) + 0.5)`) wherever it used `np.rint` for activation quantisation.
- Lowering rules:
  - `MatMul`/`Gemm` with a constant weight and any leading dims → batched `OP_MATMUL` (the `_vec_len` restriction is removed).
  - `MatMul` with two activation inputs → `OP_MATMUL_DYN`.
  - `Add`/`Sub`/`Mul`/`Div`/`Concat` with a constant operand → `OP_CONST` feeding the existing op. The constant is first broadcast to a shape the kernel's existing rules accept (same shape, scalar, or last-dim vector).
  - `Gelu` with `approximate="tanh"` → `attrs[0]=0`; otherwise `attrs[0]=1`. New pass `fuse_erf_gelu(nodes, inits)` rewrites `Mul(Mul(x, Add(Erf(Div(x, √2)), 1)), 0.5)` in either multiplication order to exact GELU.
  - `Split` into equal parts on one axis → one `OP_SLICE` per output. `Gather` with a constant scalar index → `OP_SLICE` + `OP_RESHAPE`.
  - `Softmax` stays last-axis only. Everything else unknown stays a `CompileError` naming the op.
- The output file is written only after lowering and self-check succeed (write to a temp path, then rename).

- [ ] **Step 1: Write the failing tests**, each building a small ONNX graph with `onnx.helper`:
  - `test_batched_matmul_compiles_and_selfchecks`: `[5,32]` → MatMul(const 32×16) → `[5,16]`.
  - `test_attention_block_compiles`: tokens `[1,5,32]` → QKV linears → Reshape/Transpose to `[1,2,5,16]` → MatMul(q, kᵀ) → Mul(const scale) → Softmax → MatMul(attn, v) → Transpose/Reshape → `[1,5,32]`; compiled op list contains two `OP_MATMUL_DYN`; self-check passes.
  - `test_const_operands`: Concat(const cls `[1,1,32]`, x `[1,4,32]`) then Add(const pos `[1,5,32]`).
  - `test_gelu_forms`: ONNX `Gelu` (no attribute) and the Erf pattern both emit `OP_GELU` with `attrs[0] == 1`.
  - `test_split_and_gather`.
  - `test_unsupported_op_names_op_and_writes_nothing`: a graph containing `Einsum` raises `CompileError` whose text contains `Einsum`, and the output path does not exist afterwards.
  - `test_emulation_rounds_half_away`: activation `[1.0, 2.5/127]` quantises to `[127, 3]`.
- [ ] **Step 2: Run** the pytest command — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the pytest command and `make test-nxgraph-fidelity` — PASS (existing fixtures still self-check; if the rounding change moves an existing fixture's reported error, record the old and new numbers in the commit message).
- [ ] **Step 5: Commit** `onnx_to_nxgraph: batched/dynamic matmul, const operands, exact GELU, split/gather`.

### Task 6: Real tiny fixtures and golden tests

**Files:**
- Modify: `tests/fixtures/nxgraph/make_fixtures.py`, `tests/nxgraph_fidelity_smoke.py`, `tests/kernel_unit_tests.rs`
- Create (generated, committed): `tests/fixtures/nxgraph/vit_real_tiny/*`, `tests/fixtures/nxgraph/cnn_real_tiny/*`

**Interfaces:**
- Consumes: Tasks 1–5.
- Produces: `build_vit_real_tiny(dir_)` (seed 5005) and `build_cnn_real_tiny(dir_)` (seed 6006); each directory holds `<name>.onnx`, `<name>.nxgraph`, `<name>.geometries.json`, `input.f32le`, `expected.f32le`, `meta.json`, where `expected.f32le` is onnxruntime's float output for `input.f32le`.
- `vit_real_tiny`: input `[1,3,28,28]`; Conv 3→64, k14 s14 → 4 patches; class token + position embedding; 2 blocks, 2 heads, pre-norm. Block 1 MLP: Linear 64→256, exact GELU, Linear 256→64. Block 2 MLP: SwiGLU (Linear 64→256, split in two, SiLU(a)·b, Linear 128→64) and LayerScale (Mul by a constant 64-vector) on both residual branches. Final LayerNorm; output is the class token, `[1,64]`.
- `cnn_real_tiny`: input `[1,3,16,16]`; Conv 3→16 k3 p1 + BatchNorm + ReLU; MaxPool 2×2; residual block (Conv 16→32 k3 s2 p1 + BN + ReLU, Conv 32→32 k3 p1 + BN, shortcut Conv 16→32 k1 s2 + BN, Add, ReLU); GlobalAveragePool; Flatten; Gemm 32→8; output `[1,8]`.

- [ ] **Step 1: Write the failing kernel tests:**
  - `nx_fixture_cnn_real_tiny_golden` and `nx_fixture_vit_real_tiny_golden`: `run_fixture` (existing gate, `CpuBackend`).
  - `nx_fixture_real_tiny_int8_cosine`: both fixtures under `Int8CpuBackend`, `cosine(out, expected) >= 0.999`.
  Add `vit_real_tiny`, `cnn_real_tiny` and `ext_tiny` to `FIXTURES` in the fidelity smoke test. Add a comment on `nx_fixture_vit_tiny_golden` and in `build_vit_tiny`'s docstring: it is an MLP block, the true ViT is `vit_real_tiny`.
- [ ] **Step 2: Run** filter `nx_fixture_` — FAIL (fixture files missing).
- [ ] **Step 3: Implement** the two builders and run `.venv/bin/python3 tests/fixtures/nxgraph/make_fixtures.py`. Confirm `git status` shows no change to the four existing fixture directories' `.nxgraph`/`expected.f32le`; if regeneration changes them, restore them and make the script regenerate only named fixtures.
- [ ] **Step 4: Run** filter `nx_fixture_` and `make test-nxgraph-fidelity` — PASS. If a gate misses, stop and report the measured error and cosine; do not change seeds.
- [ ] **Step 5: Commit** `nxgraph: true tiny ViT and ResNet-style fixtures with onnxruntime goldens`.

### Task 7: Board backend for M>1 and the QEMU gate

**Files:**
- Modify: `src/kernel/nxgraph_npu.rs`, `src/kernel/cli.rs` (`run_ai_nxgraph_selftest`), `test_nxgraph.expect`
- Create: `assets/nxgraph/vit_real_tiny.nxgraph`, `assets/nxgraph/vit_real_tiny_input.f32le`, `assets/nxgraph/vit_real_tiny_expected.f32le` (copies of the Task 6 fixture files)

**Interfaces:**
- Consumes: `gemm_int8` hook, `gemm_int8_rowmajor`, `int8_sym_quant::quantize_symmetric_int8`, and `kernel::int8_gemm::{GemmShape, gemm_native_scalar, gemm_native_sdot}`.
- Produces: `NxNpuBackend` overrides `gemm_int8`: for `m > 1` it quantises each row with `npu::int8_quant::quantize_symmetric_int8`, then runs `int8_gemm` over the staged native-tiled buffer (`gemm_native_sdot` when `cpufeatures::has_dotprod()`, else `gemm_native_scalar`); if the weight is not staged it calls `gemm_int8_rowmajor`. It always returns true for `m > 1` and never dispatches those rows to the NPU. New counter exposed as `pub fn gemm_rows(&self) -> u32`.
- `pub fn run_selftest_vit() -> Result<NxSelftestResult, nxgraph::NxError>`: runs the baked model with `NxNpuBackend`; `pass` = cosine against the baked golden ≥ 0.999 AND the leaf quantiser equals `npu::int8_quant::quantize_symmetric_int8` code-for-code and scale-for-scale on the baked input. `max_rel_milli` carries `1000 − round(cosine·1000)`.
- Console: `ai nxgraph selftest` prints a second line beginning `nxgraph selftest vit:` in the same field style as the first, ending in `PASS` or `FAIL`.

- [ ] **Step 1: Extend `test_nxgraph.expect`** to require, after the existing match, a line matching `nxgraph selftest vit: .*npu_matvecs=[1-9].* PASS`.
- [ ] **Step 2: Run** `make test-nxgraph` — FAIL on the new line.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `make test-nxgraph` — PASS. Run `cargo build --target aarch64-unknown-none --features board-orangepi-5b` — builds.
- [ ] **Step 5: Commit** `nxgraph_npu: M>1 through the CPU int8 twin; ViT selftest in the QEMU gate`.

### Task 8: Full-shape tier and the host runner for real models

**Files:**
- Create: `tests/nxgraph_fullshape.py`
- Modify: `Makefile` (target `test-nxgraph-fullshape`, in `.PHONY`, with a `##` help string), `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: `make test-nxgraph-fullshape` — generates, in a temp directory, seeded random-weight ViT-B/16 (224², 12 blocks, width 768, 12 heads, exact GELU) and ResNet-18 (224²) ONNX files with `onnx.helper`, compiles each, asserts self-check success and `peak_arena_f32 <= 8388608`.
- Produces: `#[test] #[ignore] fn nx_real_model_from_env()` — reads `NXGRAPH_MODEL` (path), `NXGRAPH_INPUT_DIR`, `NXGRAPH_OUT_DIR`, `NXGRAPH_BACKEND` (`int8` default, or `cpu`); for every `*.f32le` in the input directory writes `<stem>.out.f32le` and prints `<stem> us=<elapsed>`. Fails if the model does not parse or an input has the wrong length.

- [ ] **Step 1: Write** `tests/nxgraph_fullshape.py` and the Makefile target.
- [ ] **Step 2: Run** `make test-nxgraph-fullshape` — PASS for both shapes. If ViT-B's peak exceeds the cap or a limit (`MAX_TENSORS`, `MAX_OPS`, `MAX_WEIGHTS`) is hit, raise the limit in `nxgraph.rs` with a dated comment giving the measured need, and note it in the commit.
- [ ] **Step 3: Implement** `nx_real_model_from_env`; point it at the generated ViT-B with one input file: `NXGRAPH_MODEL=… NXGRAPH_INPUT_DIR=… NXGRAPH_OUT_DIR=… cargo test --locked --release --target host-tuple --test kernel_unit_tests nx_real_model_from_env -- --ignored --nocapture` — an output file appears whose cosine against the compiler's float execution is ≥ 0.99 (check with a three-line numpy snippet).
- [ ] **Step 4: Commit** `nxgraph: full-shape ViT-B/ResNet-18 tier and env-driven real-model host runner`.

### Task 9: Pathology tools, real-model runs, docs, full suite

**Files:**
- Create: `tools/pathology_models.json`, `tools/pathology_export.py`, `tools/nxgraph_quant_report.py`, `tools/pathology_requirements.txt`
- Modify: `Makefile` (target `pathology-env` creating `.venv-ml` from the requirements file), `.gitignore` (`.venv-ml/`, `.state/pathology/`), `docs/npu/nxgraph.md`, `AGENTS.md`

**Interfaces:**
- `tools/pathology_models.json`: `{"models": [{"name", "hf_id", "backbone", "input_size", "mean", "std", "embedding", "embed_dim", "licence", "gated", "status", "verified": null | {"date", "cosine_mean", "cosine_min", "tiles"}}]}`. `embedding` ∈ `cls`, `cls+mean_patch`. `status` ∈ `candidate`, `verified`. Entries: Prov-GigaPath, H-optimus-0, H0-mini, UNI, UNI2-h, Virchow, Virchow2, Hibou-B, Hibou-L, Phikon, Phikon-v2, CONCH (vision tower), Lunit DINO ViT-S, CTransPath. Every field is taken from the model card at writing time; a field the card does not state is `null`, never a guess.
- `tools/pathology_export.py <name> --out .state/pathology/<name>/ [--tiles <dir>]` (run with `.venv-ml/bin/python3`): loads via timm/`huggingface_hub`, wraps the model so the embedding rule is inside the graph, exports ONNX opset 17 at fixed `1×3×224×224` (or the entry's `input_size`), runs `onnxsim`-free constant folding only through the compiler, and writes `inputs/<stem>.f32le` (preprocessed tiles, or one seeded-noise tensor named `noise0`) and `float/<stem>.f32le` (onnxruntime float embeddings).
- `tools/nxgraph_quant_report.py --dir .state/pathology/<name>/`: compiles the ONNX, runs `nx_real_model_from_env` with `NXGRAPH_BACKEND=int8` as a subprocess, and prints per-tile cosine, mean, minimum, seconds per tile on the host, then the compiler's per-matmul RMSE table under the heading `diagnostic only (compiler emulation)`. With only `noise0` it prints `SMOKE CHECK ON NOISE — not a quality figure`.

- Note (2026-11-15): `tools/pathology_models.json` already exists, written from the model cards with every entry `candidate`; its field names (`params`, `preprocess`, `layers`, `load`, `use_terms`, `source`, `notes`) are authoritative over the sketch above. Models whose `load` is a `transformers` call (Hibou, Phikon) export through `transformers`, not timm; Hibou needs `trust_remote_code`, so read the repository's model code before running it.
- Licence check before Step 3: the GigaPath card calls any deployed use out of scope and H0-mini forbids sharing distilled derivatives. The runs here are a local research measurement; record that in the `verified` block's notes.

- [ ] **Step 1: Write** the two tools (the JSON exists), the requirements file and the Makefile target. `make lint-agentic` is not involved; run `python3 -m json.tool tools/pathology_models.json` — valid.
- [ ] **Step 2: Run** `make pathology-env`, then export and report Hibou-B (if its card does not confirm an open licence and a plain timm load, use `vit_base_patch16_224.augreg_in21k` and say so). Record the printed figures.
- [ ] **Step 3: Run** export and report for Prov-GigaPath (needs `huggingface-cli login` by the operator and accepted terms on the model page). Record the figures, or the exact compiler error / limit that stops it. Do not weaken a limit beyond what Task 8's rule allows without recording the measured need.
- [ ] **Step 4: Update** `tools/pathology_models.json` `verified` blocks for whatever ran; update `docs/npu/nxgraph.md` (opcode table rows 23/24, GELU attr, batched MatMul contract, arena reuse, the three backends and two families, fixtures list) and the `AGENTS.md` testing list (`test-nxgraph-fullshape`, the new fixtures, `pathology-env`).
- [ ] **Step 5: Run the full gates once:** `cargo fmt --check`; `cargo test --locked --target host-tuple --tests`; `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness`; `make test-nxgraph`; `make test-nxgraph-fidelity`; `make test-nxgraph-fullshape`; `python3 tools/ci/check_tree_hygiene.py`. Expected: all pass, except the failures recorded as pre-existing on main (the planner-prompt and rknpu tests); list any other failure with its output.
- [ ] **Step 6: Commit** `pathology: model list, timm export, kernel-executor quant report; nxgraph docs`.
