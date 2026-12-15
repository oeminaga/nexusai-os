# CNN Conv→Regcmd Encoder (Option 3) — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.
>
> **R&D WARNING:** This is the hardest NPU track. We are writing our own RKNPU2 INT8 convolution regcmd encoder from scratch — no open project does this (mtx512 is matmul-only; Rocket/Teflon is CNN but a different submit path). The early tasks are **reverse-engineering spikes whose deliverable is a numerically-verified fact**, not fabricated register values. Do NOT invent register offsets; derive each from the mtx512/rk3588-npu reference and prove it byte-equal or numerically-equal before building on it.

**Goal:** Run a quantized (INT8) convolutional neural network's conv layers on the RK3588 NPU by generating the regcmd instruction stream ourselves, host-side, and executing it through a generalized in-kernel submit path.

**Architecture:** Mirror the proven INT8 matvec pipeline one level up. Host: a new generator emits per-conv-layer regcmd blobs (analogous to `tools/rknpu_int8_gen`). Build: `build.rs` bakes them. Kernel: generalize `rknpu::job::submit_and_wait` from single-task/3-fixed-address-patches to **multi-task + a patch table**, add an im2col-free direct-conv dispatch, and route ONNX `Conv` ops to it. Fidelity is gated at every layer against a NumPy/ggml reference before any hardware run.

**Tech Stack:** C (vendored mtx512 + new conv encoder, GPL-isolated like `tools/rknpu_int8_gen`), Python (geometry enumeration + NumPy reference), Rust kernel (`aarch64-unknown-none`), RK3588 RKNPU2.

## Global Constraints

- **INT8 only.** Conv weights/activations are w8a8 (`RKNN_INT8_MM_INT8_TO_INT32`, mode 2). Q4/INT4 stays blocked on the unpublished precision constant — out of scope.
- Reference source of truth: `mtx512/rk3588-npu` (GPL-3.0) `npu_hw.h` + `matmul_int8.c`, plus the rockchip-linux `drivers/rknpu` kernel for register semantics. Port + verify, never guess (CLAUDE.md "use existing resources" rule).
- GPL isolation: new C generator lives under `tools/rknpu_conv_gen/` with its own SPDX `GPL-3.0` headers, never linked into the kernel — it emits data blobs only.
- Work on `main`; cargo fmt before commit; host tests `cargo test-host`; bare-metal `cargo check`.
- Regcmd blobs bake **absolute** DMA addresses (memory `rknpu_regcmd_absolute_addresses_2026_05_31`): every blob is a TEMPLATE; the kernel patches a copy before submit. The patch set for conv is larger than matmul's 3 — it is a table.
- LLM-on-NPU validation (`2026-06-30-llm-on-npu-hardware-validation.md`) runs FIRST and must pass; it de-risks the shared `submit_and_wait` path this plan generalizes.

---

### Task 1: Capture a golden matmul regcmd as the encoder's correctness anchor

**Files:**
- Create: `tools/rknpu_conv_gen/golden/matmul_2048x2048_int8.json` (rows, cols, byte-array of the known-good regcmd produced by `tools/rknpu_int8_gen`)
- Create: `tools/rknpu_conv_gen/README.md`
- Test: `tools/rknpu_conv_gen/test_golden.py`

**Interfaces:**
- Produces: a frozen byte-exact reference regcmd that later conv tasks diff against to confirm the shared register-programming prologue/epilogue is unchanged.

- [ ] **Step 1: Write the failing test**

```python
def test_golden_matmul_regcmd_loads_and_is_112_ops():
    blob = load_golden("matmul_2048x2048_int8.json")
    assert len(blob) % 8 == 0          # 64-bit NPUOP entries
    assert len(blob) // 8 == 112       # mtx512 INT8 matmul op count
```

- [ ] **Step 2: Run, verify it fails**

Run: `python3 tools/rknpu_conv_gen/test_golden.py`
Expected: FAIL (golden file missing).

- [ ] **Step 3: Generate and freeze the golden**

Run `tools/rknpu_int8_gen/rknpu_int8_gen 2048 2048 /tmp/g.rknnblob`, load its bytes, write them into `matmul_2048x2048_int8.json` with metadata.

- [ ] **Step 4: Run, verify pass**

Run: `python3 tools/rknpu_conv_gen/test_golden.py`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add tools/rknpu_conv_gen/
git commit -m "feat(rknpu-conv): freeze golden int8 matmul regcmd as encoder anchor"
```

---

### Task 2: Decode the mtx512 regcmd into a typed NPUOP table (reverse-engineering spike)

**Files:**
- Create: `tools/rknpu_conv_gen/npuop.py` (NPUOP struct: `(target, addr, value)` decode per `npu_hw.h` `NPUOP` macro)
- Test: `tools/rknpu_conv_gen/test_npuop.py`

**Interfaces:**
- Produces: `decode_regcmd(bytes) -> list[NpuOp]` and `encode_regcmd(list[NpuOp]) -> bytes` that round-trip byte-exact on the golden.

- [ ] **Step 1: Write the failing round-trip test**

```python
def test_decode_encode_roundtrip_is_byte_exact():
    blob = load_golden("matmul_2048x2048_int8.json")
    ops = decode_regcmd(blob)
    assert encode_regcmd(ops) == blob

def test_known_address_fields_match_int8_offsets():
    # The kernel patches input@170, weight@242, output@458 (npu.rs).
    blob = load_golden("matmul_2048x2048_int8.json")
    ops = decode_regcmd(blob)
    # byte offset -> op index = off // 8; value field is at op*8+? per NPUOP layout
    assert addr_field_byte_offset(ops, role="input")  == 170
    assert addr_field_byte_offset(ops, role="weight") == 242
    assert addr_field_byte_offset(ops, role="output") == 458
```

- [ ] **Step 2: Run, verify fails.** `python3 tools/rknpu_conv_gen/test_npuop.py` → FAIL.

- [ ] **Step 3: Implement `decode_regcmd`/`encode_regcmd`** by porting the `NPUOP(target, addr, value)` bit layout from `npu_hw.h:168` verbatim. Map each op's `addr` to a register name from the reference header. Identify which ops carry the input/weight/output absolute addresses by matching the three known byte offsets.

- [ ] **Step 4: Run, verify pass.** Expected: PASS (round-trip byte-exact; the three offsets confirm our decode aligns with the kernel's patch points).

- [ ] **Step 5: Commit.**

---

### Task 3: Enumerate the conv→NPU register semantics (reverse-engineering spike)

**Files:**
- Create: `tools/rknpu_conv_gen/conv_regs.md` (documented mapping: which inner compute registers set conv kernel H/W, stride, pad, dilation, in/out channels, feature-map dims — sourced from rockchip-linux `rknpu` + mtx512 headers)
- Test: `tools/rknpu_conv_gen/test_conv_regs.py`

**Interfaces:**
- Produces: `CONV_REG_LAYOUT` dict mapping each conv parameter to `(register_addr, encoding)`. This is the crux deliverable; everything downstream depends on it being correct.

- [ ] **Step 1: Write the failing test** that asserts the layout covers the minimum conv parameter set:

```python
REQUIRED = {"kernel_h","kernel_w","stride_h","stride_w","pad_h","pad_w",
            "in_ch","out_ch","in_h","in_w","out_h","out_w",
            "input_addr","weight_addr","bias_addr","output_addr"}
def test_conv_reg_layout_is_complete():
    assert REQUIRED <= set(CONV_REG_LAYOUT.keys())
```

- [ ] **Step 2: Run, verify fails.** → FAIL.

- [ ] **Step 3: Populate `CONV_REG_LAYOUT`** strictly from the reference (cite header + line per entry in `conv_regs.md`). **Where the reference does not document a register, STOP and record it as an open blocker in `conv_regs.md` — do not fabricate.** A conv that the reference can't fully describe cannot be encoded yet; narrow the first target to a conv shape the reference fully covers (likely 1×1 stride-1, which is mathematically a matmul and reuses the most from Task 2).

- [ ] **Step 4: Run, verify pass.** → PASS (or, if blockers found, the test is marked xfail with the documented missing registers — this is a legitimate spike outcome that gates Task 4).

- [ ] **Step 5: Commit.**

---

### Task 4: Encode a 1×1 stride-1 conv (the matmul-equivalent base case)

**Files:**
- Create: `tools/rknpu_conv_gen/conv_encode.py` (`encode_conv_1x1(in_ch, out_ch, hw) -> bytes`)
- Test: `tools/rknpu_conv_gen/test_conv_encode.py`

**Interfaces:**
- Consumes: `CONV_REG_LAYOUT` (Task 3), `encode_regcmd` (Task 2).
- Produces: `encode_conv_1x1(...) -> bytes` — a regcmd whose math is identical to an `out_ch × in_ch` matmul applied at every spatial position.

- [ ] **Step 1: Write the failing equivalence test**

A 1×1 conv over a 1×1 feature map IS the golden matmul. Assert byte-equivalence to anchor correctness:

```python
def test_1x1_conv_over_1x1_map_equals_matmul_golden():
    blob = encode_conv_1x1(in_ch=2048, out_ch=2048, hw=1)
    assert decode_regcmd(blob)[:N_PROLOGUE] == decode_regcmd(load_golden(...))[:N_PROLOGUE]
    # full math equivalence checked numerically in Step 4 via the emulator
```

- [ ] **Step 2: Run, verify fails.** → FAIL.

- [ ] **Step 3: Implement `encode_conv_1x1`** by composing the prologue/epilogue from Task 2 with conv-parameter registers from Task 3 set to the 1×1 stride-1 degenerate case.

- [ ] **Step 4: Numerical equivalence via a host emulator.** Add `tools/rknpu_conv_gen/emulate.py` that interprets the decoded ops over NumPy int8 arrays and computes the int32 output. Assert it matches `numpy` reference conv within 0 ULP (integer math is exact):

```python
def test_emulated_1x1_conv_matches_numpy():
    w = randint_i8(out_ch, in_ch); x = randint_i8(in_ch, hw*hw)
    got = emulate(encode_conv_1x1(in_ch,out_ch,hw), w, x)
    assert (got == numpy_conv1x1(w, x)).all()
```

- [ ] **Step 5: Run, verify pass; commit.**

---

### Task 5: Generalize to KxK stride/pad conv

**Files:**
- Modify: `tools/rknpu_conv_gen/conv_encode.py` (`encode_conv(spec: ConvSpec) -> bytes`)
- Test: `tools/rknpu_conv_gen/test_conv_encode.py`

**Interfaces:**
- Produces: `encode_conv(ConvSpec{kh,kw,sh,sw,ph,pw,in_ch,out_ch,in_h,in_w}) -> bytes`.

- [ ] **Step 1: Write failing tests** for 3×3 stride-1 pad-1 and 3×3 stride-2 pad-1, each asserting `emulate(...) == numpy_conv(...)` exactly.
- [ ] **Step 2: Run, verify fails.**
- [ ] **Step 3: Implement** weight-tiling for KxK (port mtx512's tiled layout, extended for the kernel window) and set stride/pad/dilation registers.
- [ ] **Step 4: Run, verify pass** for both shapes.
- [ ] **Step 5: Commit.**

---

### Task 6: Geometry manifest + build wiring

**Files:**
- Create: `tools/rknpu_conv_geometries.json` (per-layer conv shapes of the first target model)
- Create: Makefile target `gen-rknpu-conv-blobs` (mirror `gen-rknpu-int8-blobs`)
- Modify: `build.rs` (scan `assets/rknpu_conv/*.convblob`; emit a `lookup_rknpu2_conv_regcmd` table + a coverage report mirroring the matvec one)
- Test: `tests/kernel_unit_tests.rs` (lookup test mirroring `rknpu_int8_lookup_tests`)

**Interfaces:**
- Produces: `npu::lookup_rknpu2_conv_regcmd(spec) -> Option<&'static [u8]>` and `rknpu2_conv_blob_count()`.

- [ ] **Step 1: Write the failing lookup test** asserting an exact `ConvSpec` returns `Some` and a mismatched one returns `None`.
- [ ] **Step 2: Run, verify fails** (`cargo test-host`).
- [ ] **Step 3: Implement** the generator target + `build.rs` scan + `lookup_rknpu2_conv_regcmd`.
- [ ] **Step 4: Run `make gen-rknpu-conv-blobs`**, then `cargo test-host` → PASS; `cargo check` → Finished.
- [ ] **Step 5: Commit.**

---

### Task 7: Generalize `submit_and_wait` to multi-task + address patch table

**Files:**
- Modify: `src/drivers/rknpu/job.rs` (add `submit_and_wait_multi(base, regcmd, regcmd_pa, patches: &[(usize,u32)], task_number, input_pa, max_wait_iters)`)
- Modify: `src/drivers/npu.rs` (conv dispatch builds the patch table from the blob's offset metadata)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `lookup_rknpu2_conv_regcmd` (Task 6).
- Produces: `submit_and_wait_multi(...) -> Result<u32, ()>`; preserves the existing single-task `submit_and_wait` (refactor it to call the multi path with `patches=[input,weight,output]`, `task_number=1` — and re-run the LLM host tests to prove no regression).

- [ ] **Step 1: Write failing host tests:** (a) `patch_table_applies_all_offsets` — given a scratch regcmd and N `(offset,pa)` pairs, every LE32 is written and bounds-checked; (b) `single_task_regression` — the refactored single-task wrapper produces the identical register-write sequence the current `submit_and_wait` does (capture writes via a mock MMIO sink).
- [ ] **Step 2: Run, verify fails.**
- [ ] **Step 3: Implement** `submit_and_wait_multi` (per-task `regcfg_amount`, ping-pong when `task_number>1`, patch-table loop reusing `patch_le32`), and refactor `submit_and_wait` to delegate.
- [ ] **Step 4: Run `cargo test-host`** (incl. existing `rknpu_int8_*` tests) → PASS; `cargo check` → Finished.
- [ ] **Step 5: Commit.**

---

### Task 8: Route ONNX `Conv` to the NPU conv path with CPU fallback

**Files:**
- Modify: `src/kernel/onnx.rs` (`run_model_bytes`: when an op is `Conv`/`QLinearConv` and `lookup_rknpu2_conv_regcmd` hits, dispatch via the conv path; else CPU fallback)
- Modify: `src/kernel/cli.rs` (extend `npu` stats with `conv_offloads=` / `conv_fallbacks=`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: Task 6 lookup, Task 7 dispatch.
- Produces: conv offload counters surfaced in the `npu` verb.

- [ ] **Step 1: Write failing host test** `conv_with_bundled_geometry_dispatches_not_fallback` (stub backend records a dispatch attempt) and `conv_without_blob_falls_back_to_cpu`.
- [ ] **Step 2: Run, verify fails.**
- [ ] **Step 3: Implement** the routing + counters.
- [ ] **Step 4: Run `cargo test-host`** → PASS; `cargo check` → Finished.
- [ ] **Step 5: Commit.**

---

### Task 9: End-to-end host fidelity smoke for one conv model

**Files:**
- Create: `tools/conv_fidelity_smoke.py` (run the target model's conv stack in NumPy int8 reference vs the encoder+emulator; assert exact int32 match, then dequant RMSE under threshold)
- Modify: Makefile (`smoke-conv` target, mirror `smoke-llm`)

- [ ] **Step 1: Write the failing smoke** asserting per-layer exact int32 equality across the model's conv layers.
- [ ] **Step 2: Run `make smoke-conv`, verify fails** (encoder gaps surface here).
- [ ] **Step 3: Fix** encoder/emulator until every conv layer matches.
- [ ] **Step 4: Run `make smoke-conv`, verify pass; commit.**

---

### Task 10 (HARDWARE — Orange Pi 5B): On-silicon conv validation

> Gated on the LLM-on-NPU validation plan passing first (shared `submit_and_wait` proven on hardware).

- [ ] **Step 1:** `make image-orangepi-5b` (now bundling conv blobs), flash, boot.
- [ ] **Step 2:** Run a single bundled conv via a new `npu conv-selftest` verb (mirror `npu selftest` from the LLM plan, Task 1) → expect `dispatched=true fault=false` and output matching the host emulator for fixed input.
- [ ] **Step 3:** Run the full conv model; confirm `conv_offloads` climbs and output matches the host reference within tolerance.
- [ ] **Step 4:** Record results; update memory `imaging_on_npu_2026_06_30.md` with the on-silicon conv status.
- [ ] **Step 5: Commit** the status update.

---

## Self-Review

- **Coverage:** anchor (T1), decode (T2), conv register semantics (T3), 1×1 base (T4), KxK (T5), build/lookup (T6), multi-task+patch-table engine (T7), ONNX routing (T8), host fidelity (T9), hardware (T10). Matches the Option-3 "write our own conv→regcmd encoder" decision and the engine generalization identified earlier.
- **R&D honesty:** Tasks 2–3 are spikes; their unknowns are *derived and verified byte/numerically-equal against the mtx512 reference*, never fabricated. Task 3 explicitly permits an xfail/blocker outcome that narrows scope to reference-covered conv shapes — the correct response to an undocumented register, not a guess.
- **No placeholders:** every code step shows the test/assertion; hardware steps (T10) are measured.
- **Type consistency:** `ConvSpec`, `encode_conv`, `lookup_rknpu2_conv_regcmd`, `submit_and_wait_multi`, `rknpu2_conv_blob_count` used consistently across T5–T10.
- **Risk:** Task 3 is the make-or-break. If the reference doesn't document enough of the conv register set, Option 3 stalls there — that is the known cost of choosing the from-scratch encoder over capture. This plan surfaces that failure early (T3) rather than after building downstream.
