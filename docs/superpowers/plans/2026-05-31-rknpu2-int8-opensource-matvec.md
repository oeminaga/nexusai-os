# RKNPU2 INT8 Open-Source Matvec — Implementation Plan (Phases A+B)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give NexusAI a fully open-source INT8 (mode 2) RKNPU2 matvec path for the Orange Pi 5 — a host build tool that *generates* regcmd blobs from open code (no closed `librknnrt.so`, no per-blob hardware capture) plus the kernel-side int8 dispatch + quant math, all host-buildable and host-testable today.

**Architecture:** Vendor mtx512/rk3588-npu's GPL-3.0 INT8 regcmd generator as a standalone **host tool** (kernel bundles only the emitted bytes → GPL-3 never links into the kernel). Add a kernel int8 (w8a8) matvec dispatcher that reuses the existing `submit_and_wait`. Phases C (hardware validation) + D (LLM hot-path wiring) are a separate follow-on plan that needs an Orange Pi 5.

**Tech Stack:** Rust (no_std kernel, `aarch64-unknown-none`; host tests on `aarch64-apple-darwin` via `cargo test-host`), C (vendored mtx512 generator, host-compiled), Python/Make (blob pipeline driver), `build.rs` codegen.

**Spec:** `docs/superpowers/specs/2026-05-31-rknpu2-int8-opensource-matvec-design.md`

**Testing convention (IMPORTANT):** `tests/kernel_unit_tests.rs` **cannot import the `[[bin]]` kernel crate**, so it follows a *local-mirror* pattern — each test reimplements the algorithm locally and pins reference values (see `mod rknpu_port_tests`'s `pc_data_amount` mirror at `tests/kernel_unit_tests.rs:14291`, and the `RknpuRegcmdBlob` mirror in `rknpu_stub_blob_tests`). For every math/logic task below: write the local mirror + pinned reference values in the test module, AND implement the byte-identical function in the kernel module, with a `// mirror of <test>/<kernel> — keep in sync` comment on both. The "fail first" step = the mirror/reference values don't exist yet.

**Ground-truth references (read before starting):**
- `src/drivers/rknpu/job.rs` — `submit_and_wait`, `regcfg_amount = regcmd.len()/4`, `pc_data_amount` math.
- `src/drivers/npu.rs:2513` `RknpuRegcmdBlob`; `:2579` `lookup_rknpu2_matvec_regcmd`; `:2613` `rknpu_run_llm_q4_matvec`; `:296` `LLM_Q4_FP16_PRECISION`; `:172` `TensorPrecision::DEFAULT` (int8×int8→int8); `:308` `LlmQ4MatVecRequest`.
- `build.rs:311` `generate_rknpu2_matvec_blobs` (parses `<R>x<C>x<B>_m<mode>.rknnblob`).
- `tools/rknpu_geometries.json` (current mode-10 set), `tools/rknpu_compile_matvec.py` (closed-runtime capture path — left intact).
- `tests/kernel_unit_tests.rs:14280` `mod rknpu_port_tests` (test style; `pc_data_amount` pinning).
- mtx512 upstream: `https://github.com/mtx512/rk3588-npu` (default branch **main**), files `include/npu_hw.h`, `include/npu_cna.h`, `include/npu_dpu.h`, `include/npu_matmul.h`, `src/npu_matmul.c`, `tests/matmul_int8.c`.

---

## Task 1: Pin the regcmd wire convention (resolve the factor-of-2 risk)

The generator emits N **64-bit** NPUOP words; `job.rs` computes `regcfg_amount = regcmd.len()/4` (32-bit words). mtx512's own test uses `regcfg_amount = 104` *ops*. A 104-op stream is 832 bytes → `len()/4 = 208 ≠ 104`. Establish the correct unit against the GPL source and pin it, because a wrong value silently hangs the NPU (DONE never fires).

**Files:**
- Reference (read-only, fetch): `rockchip-linux/kernel develop-6.6 drivers/rknpu/rknpu_job.c` (`rknpu_job_subcore_commit_pc`).
- Modify (only if investigation proves it wrong): `src/drivers/rknpu/job.rs:78`
- Test: `tests/kernel_unit_tests.rs` (`mod rknpu_port_tests`)

- [ ] **Step 1: Fetch and read the GPL reference.** Fetch `rknpu_job.c` (WebFetch the raw GitHub URL for `rockchip-linux/kernel` branch `develop-6.6`, path `drivers/rknpu/rknpu_job.c`) and locate `rknpu_job_subcore_commit_pc`. Determine the **unit of `regcfg_amount`**: is it the count of 64-bit register-command entries, or 32-bit words? Also confirm how `task->regcmd_data` length relates to `regcfg_amount`. Record the finding verbatim (quote the lines) in a comment block you will paste into the test.

- [ ] **Step 2: Write the pinning test** capturing the resolved convention. Add to `mod rknpu_port_tests`:

```rust
    /// Pins the regcmd wire convention discovered from GPL rknpu_job.c
    /// (rknpu_job_subcore_commit_pc). The generator emits 64-bit NPUOP
    /// words; this is the bytes→regcfg_amount conversion the kernel must
    /// use so PC_DATA_AMOUNT matches what the PC unit fetches.
    /// <PASTE the quoted GPL lines from Step 1 here>
    fn regcfg_amount_from_bytes(regcmd_len_bytes: usize) -> u32 {
        // RESOLVE in Step 1: divisor is 8 (64-bit ops) per GPL source.
        (regcmd_len_bytes / 8) as u32
    }

    #[test]
    fn regcfg_amount_counts_64bit_ops_not_32bit_words() {
        // mtx512 emits 104 ops → 104*8 = 832 bytes → regcfg_amount = 104.
        assert_eq!(regcfg_amount_from_bytes(832), 104);
        // PC_DATA_AMOUNT for 104 ops (scale=4): (104+4+4-1)/4 - 1 = 26.
        assert_eq!(pc_data_amount(regcfg_amount_from_bytes(832)), 26);
    }
```

- [ ] **Step 3: Run it to confirm it fails against current code** (proving the bug). The current `job.rs` uses `len()/4`; this test encodes `len()/8`. Run: `cargo test-host regcfg_amount_counts_64bit_ops -- --nocapture`. Expected: the assertions hold for the *test's* local helper, but they document the divergence from `job.rs`. (If Step 1 instead proves `/4` is correct, set the divisor to 4, delete the `*8` assumption, and skip Step 4.)

- [ ] **Step 4: Fix `job.rs` to match the resolved convention.** In `src/drivers/rknpu/job.rs`, change `let regcfg_amount: u32 = (regcmd.len() / 4) as u32;` to the resolved divisor (`/ 8` if Step 1 confirmed 64-bit ops), updating the adjacent comment to cite the GPL line. If Step 1 proved `/4` correct, leave it and document why.

- [ ] **Step 5: Run the rknpu test module.** Run: `cargo test-host rknpu_port_tests`. Expected: PASS (all existing + new tests).

- [ ] **Step 6: Commit.**

```bash
git add src/drivers/rknpu/job.rs tests/kernel_unit_tests.rs
git commit -m "fix(rknpu): pin regcmd regcfg_amount to 64-bit op count per GPL rknpu_job.c"
```

---

## Task 2: Vendor the mtx512 INT8 generator (GPL-3 isolated, host-only)

**Files:**
- Create: `tools/rknpu_int8_gen/vendor/npu_hw.h`, `npu_cna.h`, `npu_dpu.h`, `npu_matmul.h`, `npu_matmul.c` (fetched verbatim from upstream)
- Create: `tools/rknpu_int8_gen/LICENSE` (GPL-3.0 text), `tools/rknpu_int8_gen/PROVENANCE.md`

- [ ] **Step 1: Fetch the upstream sources verbatim.** From `https://raw.githubusercontent.com/mtx512/rk3588-npu/main/<path>` fetch `include/npu_hw.h`, `include/npu_cna.h`, `include/npu_dpu.h`, `include/npu_matmul.h`, `src/npu_matmul.c` into `tools/rknpu_int8_gen/vendor/`. **Do NOT fetch `src/npu_interface.c`** (DRM/ioctl submission — NexusAI replaces it with `submit_and_wait`). Record the exact upstream commit SHA (via `gh api repos/mtx512/rk3588-npu/commits/main --jq .sha`).

- [ ] **Step 2: Write `PROVENANCE.md`** documenting: upstream repo URL, commit SHA, files vendored, files deliberately excluded (`npu_interface.c` and its DRM dependency), license (GPL-3.0), and the rule: *this subtree is a host build tool only; the kernel bundles emitted bytes, never links this code.* Copy the upstream `LICENSE` into `tools/rknpu_int8_gen/LICENSE`.

- [ ] **Step 3: Verify the vendored generator references no closed runtime.** Run: `grep -rIl "rknn\|librknn\|/dev/dri\|DRM_IOCTL" tools/rknpu_int8_gen/vendor/`. Expected: **no matches** (the DRM-dependent file was excluded; `npu_matmul.c` is self-contained). If `npu_matmul.c` includes a DRM header, replace that include with a minimal local shim header declaring only the structs `gen_matmul_task` consumes (no ioctl).

- [ ] **Step 4: Commit.**

```bash
git add tools/rknpu_int8_gen/
git commit -m "vendor(rknpu): import mtx512 GPL-3 INT8 regcmd generator (host tool, DRM stripped)"
```

---

## Task 3: Standalone host generator binary → mode-2 `.rknnblob`

**Files:**
- Create: `tools/rknpu_int8_gen/main.c` (CLI: rows cols out-path → writes regcmd bytes)
- Create: `tools/rknpu_int8_gen/Makefile` (host `cc` build → `rknpu_int8_gen` binary)

- [ ] **Step 1: Write `main.c`** that parses `argv` = `<rows> <cols> <out.rknnblob>`, allocates the `npu_cna_core_task` descriptor, calls `gen_matmul_task` configured for INT8 via `gen_matmul_int8` (precision enum `int8=0` per `npu_hw.h`), then serialises the `ops[]` array (each a `uint64_t` NPUOP word) to the output file in **little-endian** byte order. The byte count MUST equal `num_ops * 8` so `regcfg_amount` (Task 1) is consistent. Print `num_ops` and `bytes` to stderr.

```c
/* tools/rknpu_int8_gen/main.c — host tool, GPL-3 (see LICENSE/PROVENANCE).
 * Emits the raw INT8 (mode 2) regcmd byte stream for one matvec shape. */
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include "vendor/npu_hw.h"
#include "vendor/npu_matmul.h"

int main(int argc, char **argv) {
    if (argc != 4) { fprintf(stderr, "usage: %s rows cols out.rknnblob\n", argv[0]); return 2; }
    uint32_t rows = (uint32_t)strtoul(argv[1], NULL, 10);
    uint32_t cols = (uint32_t)strtoul(argv[2], NULL, 10);
    /* Build the int8 descriptor + ops[] exactly as mtx512's int8 test does.
     * gen_matmul_int8 fills the matmul_params_t / descriptors; gen_matmul_task
     * packs ops[]. Adapt the call to the vendored signatures (see
     * vendor/npu_matmul.h + tests/matmul_int8.c upstream for the exact args). */
    uint64_t ops[128];
    int num_ops = gen_matmul_int8_regcmd(ops, rows, cols); /* thin wrapper added in Step 2 */
    FILE *f = fopen(argv[3], "wb");
    if (!f) { perror("fopen"); return 1; }
    for (int i = 0; i < num_ops; i++) {
        uint8_t le[8];
        for (int b = 0; b < 8; b++) le[b] = (uint8_t)(ops[i] >> (8*b));
        if (fwrite(le, 1, 8, f) != 8) { perror("fwrite"); fclose(f); return 1; }
    }
    fclose(f);
    fprintf(stderr, "wrote %s: num_ops=%d bytes=%d\n", argv[3], num_ops, num_ops*8);
    return 0;
}
```

- [ ] **Step 2: Add a thin `gen_matmul_int8_regcmd` wrapper** in `tools/rknpu_int8_gen/wrapper.c` (+ prototype in a local `wrapper.h`) that calls the vendored `gen_matmul_int8` / `gen_matmul_task` with the INT8 descriptor and copies the resulting `ops[]` into the caller's buffer, returning the op count. Base the exact descriptor field values on upstream `tests/matmul_int8.c` (read it; replicate its `gen_matmul_int8` setup). Do not invent register values — mirror the test.

- [ ] **Step 3: Write the `Makefile`.**

```make
# tools/rknpu_int8_gen/Makefile
CC ?= cc
CFLAGS ?= -O2 -Wall -Ivendor
rknpu_int8_gen: main.c wrapper.c vendor/npu_matmul.c
	$(CC) $(CFLAGS) -o $@ main.c wrapper.c vendor/npu_matmul.c -lm
clean:
	rm -f rknpu_int8_gen
```

- [ ] **Step 4: Build and smoke-run.** Run: `make -C tools/rknpu_int8_gen && tools/rknpu_int8_gen/rknpu_int8_gen 2048 2048 /tmp/2048x2048x2048_m2.rknnblob`. Expected: stderr prints `num_ops=... bytes=...` and the file exists with `bytes == num_ops*8`. Verify: `test $(stat -f%z /tmp/2048x2048x2048_m2.rknnblob) -eq $((104*8))` (adjust op count to the actual `num_ops` printed).

- [ ] **Step 5: Commit.**

```bash
git add tools/rknpu_int8_gen/main.c tools/rknpu_int8_gen/wrapper.c tools/rknpu_int8_gen/wrapper.h tools/rknpu_int8_gen/Makefile
git commit -m "feat(rknpu): host INT8 regcmd generator binary (mode 2 .rknnblob)"
```

---

## Task 4: Generator self-validation (no hardware)

Prove the generator is faithful before trusting its blobs: (a) the INT8 weight pack/descramble round-trip is identity; (b) the emitted regcmd is byte-identical to upstream mtx512 output for its known test geometry.

**Files:**
- Create: `tools/rknpu_int8_gen/selftest.c`
- Modify: `tools/rknpu_int8_gen/Makefile` (add `selftest` target)

- [ ] **Step 1: Write `selftest.c`** with two checks. Check A: fill a `K×N` int8 weight matrix with a known pattern, run upstream `weight_int8` scatter into native `(N/32,K/32,32,32)` layout, then descramble back and `assert` element-wise equality. Check B: call `gen_matmul_int8_regcmd` for the upstream test geometry (the shape in `tests/matmul_int8.c`) and compare the emitted bytes to a committed golden file `tools/rknpu_int8_gen/testdata/<geom>_m2.golden` (generate the golden once from the freshly-built tool and eyeball `num_ops` against mtx512's 108-op structure). Exit non-zero on any mismatch.

- [ ] **Step 2: Add the Makefile target.**

```make
selftest: selftest.c wrapper.c vendor/npu_matmul.c
	$(CC) $(CFLAGS) -o $@ selftest.c wrapper.c vendor/npu_matmul.c -lm
	./selftest
```

- [ ] **Step 3: Generate the golden + run selftest.** Run: `make -C tools/rknpu_int8_gen selftest`. Expected: prints `pack round-trip OK` and `regcmd golden OK`, exit 0.

- [ ] **Step 4: Commit** (include the golden testdata).

```bash
git add tools/rknpu_int8_gen/selftest.c tools/rknpu_int8_gen/testdata/ tools/rknpu_int8_gen/Makefile
git commit -m "test(rknpu): INT8 generator self-validation (pack round-trip + regcmd golden)"
```

---

## Task 5: INT8 geometry set + blob-generation Make target

**Files:**
- Create: `tools/rknpu_int8_geometries.json` (mode-2 shapes)
- Modify: `Makefile` (root) — add `gen-rknpu-int8-blobs`
- Verify: `build.rs:311` picks up `*_m2.rknnblob`

- [ ] **Step 1: Author `tools/rknpu_int8_geometries.json`.** Mirror the per-model matmul shapes in `tools/rknpu_geometries.json`, but with `"mode": 2` and **int8 `row_bytes = cols`** (1 byte/int8 element; the lookup uses this only as a geometry discriminator). Example (tinyllama-1.1b):

```json
{
  "_doc": "INT8 (mode 2) matvec geometries. row_bytes = cols (int8, 1 byte/elem). Generated by tools/rknpu_int8_gen, baked by build.rs.",
  "geometries": [
    { "model": "tinyllama-1.1b", "rows": 2048,  "cols": 2048, "row_bytes": 2048, "mode": 2 },
    { "model": "tinyllama-1.1b", "rows": 256,   "cols": 2048, "row_bytes": 2048, "mode": 2 },
    { "model": "tinyllama-1.1b", "rows": 5632,  "cols": 2048, "row_bytes": 2048, "mode": 2 },
    { "model": "tinyllama-1.1b", "rows": 2048,  "cols": 5632, "row_bytes": 5632, "mode": 2 },
    { "model": "tinyllama-1.1b", "rows": 32000, "cols": 2048, "row_bytes": 2048, "mode": 2 }
  ]
}
```

(Include the same five-row blocks for qwen2.5-1.5b, phi-3.5-mini, llama-3.2-3b, gemma-2-2b, medgemma-4b using each model's `rows`/`cols` from the existing mode-10 file, with `row_bytes = cols`.)

- [ ] **Step 2: Add the root `Makefile` target** that builds the tool then iterates the JSON, writing each blob to `assets/rknpu_matvec/<rows>x<cols>x<row_bytes>_m2.rknnblob`:

```make
gen-rknpu-int8-blobs: ## Generate open-source INT8 (mode 2) regcmd blobs
	$(MAKE) -C tools/rknpu_int8_gen rknpu_int8_gen
	mkdir -p assets/rknpu_matvec
	python3 tools/gen_int8_blobs.py tools/rknpu_int8_geometries.json \
	  tools/rknpu_int8_gen/rknpu_int8_gen assets/rknpu_matvec
```

- [ ] **Step 3: Write `tools/gen_int8_blobs.py`** — reads the JSON, and for each geometry runs the C tool `<gen> <rows> <cols> <out>/<rows>x<cols>x<row_bytes>_m2.rknnblob`, skipping any that already exist (dedupe on filename). Print a per-model summary.

- [ ] **Step 4: Generate blobs and confirm build.rs bakes them.** Run: `make gen-rknpu-int8-blobs && cargo check 2>&1 | grep -i "rknpu_matvec"`. Expected: the coverage warning now reports mode-2 blobs present (count > 0) rather than "0 of N bundled". Run `ls assets/rknpu_matvec/*_m2.rknnblob | wc -l` and confirm it matches the deduped geometry count.

- [ ] **Step 5: Commit** (tool + driver + geometries; the generated `assets/*.rknnblob` may be gitignored or committed per repo convention — check `.gitignore` for `assets/rknpu_matvec`).

```bash
git add tools/rknpu_int8_geometries.json tools/gen_int8_blobs.py Makefile
git commit -m "feat(rknpu): INT8 geometry set + gen-rknpu-int8-blobs pipeline"
```

---

## Task 6: Kernel INT8 precision caps + mode-2 lookup + fix the mode/precision contradiction

**Files:**
- Modify: `src/drivers/npu.rs` (`lookup_rknpu2_matvec_regcmd` → parametrize mode; RK3588 `precision_caps` include INT8/INT16)
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing lookup test.** In `tests/kernel_unit_tests.rs` (near `rknpu_stub_blob_tests`), add a test that a mode-2 blob is selected for an int8 query and a mode-10 blob is NOT:

```rust
    #[test]
    fn int8_lookup_matches_mode2_only() {
        let blobs = &[
            RknpuRegcmdBlob { rows: 2048, cols: 2048, row_bytes: 2048, mode: 2,  regcmd: &[1,2,3,4,5,6,7,8] },
            RknpuRegcmdBlob { rows: 2048, cols: 2048, row_bytes: 2048, mode: 10, regcmd: &[9,9,9,9,9,9,9,9] },
        ];
        // local copy of the lookup logic, parametrised by mode (mirrors npu.rs)
        let hit = lookup(blobs, 2048, 2048, 2048, 2);
        assert_eq!(hit, Some(&[1u8,2,3,4,5,6,7,8][..]));
        assert_eq!(lookup(blobs, 2048, 2048, 2048, 10), Some(&[9u8;8][..]));
        assert_eq!(lookup(blobs, 2048, 2048, 1280, 2), None); // wrong geometry
    }
```

(Provide the `RknpuRegcmdBlob` mirror struct + `lookup` helper in the test module, matching the existing `rknpu_stub_blob_tests` mirror pattern.)

- [ ] **Step 2: Run it, expect FAIL** (helper not yet defined). Run: `cargo test-host int8_lookup_matches_mode2_only`. Expected: compile error / FAIL.

- [ ] **Step 3: Implement.** In `src/drivers/npu.rs`, generalise `lookup_rknpu2_matvec_regcmd` to take a `mode: u32` parameter (keep the stub-mode rejection), and add a `const INT8_MODE: u32 = 2;`. Update the existing Q4 caller to pass `Q4_MODE` (10) and add the int8 caller path (Task 8) to pass `INT8_MODE`. Ensure the RK3588/RK3588S backend `precision_caps` include `PrecisionCaps::INT8` and `INT16` (it already advertises a hybrid set — confirm at the `MmioRegisterMap` for `RK3588_NPU_MMIO_BASE`). Add the test module's `lookup` helper mirror.

- [ ] **Step 4: Run.** `cargo test-host int8_lookup_matches_mode2_only` → PASS; `cargo test-host rknpu` → all PASS.

- [ ] **Step 5: Commit.**

```bash
git add src/drivers/npu.rs tests/kernel_unit_tests.rs
git commit -m "feat(rknpu): mode-parametrised matvec lookup + INT8 (mode 2) support"
```

---

## Task 7: Kernel w8a8 quant/dequant helpers + host tests

The int8 path quantises fp16 activations to int8 (symmetric per-tensor) and dequantises the int32 NPU result back to fp16 with `act_scale * weight_scale`.

**Files:**
- Modify: `src/drivers/npu.rs` (add `mod int8_quant` with pure functions)
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write failing tests** for the quant math. Per the testing convention, add **local mirrors** of `quantize_symmetric_int8` / `dequant_int32_to_f32` inside the test module (byte-identical to the kernel impl in Step 3) and pin reference values. Use the slice-out signature that matches Step 3:

```rust
    // mirror of npu::int8_quant — keep in sync with src/drivers/npu.rs
    fn quantize_symmetric_int8(xs: &[f32], q_out: &mut [i8]) -> f32 {
        let mut max_abs = 0.0f32;
        for &x in xs { let a = if x < 0.0 { -x } else { x }; if a > max_abs { max_abs = a; } }
        let scale = if max_abs > 0.0 { max_abs / 127.0 } else { 1.0 };
        let inv = 1.0 / scale;
        for (o, &x) in q_out.iter_mut().zip(xs) {
            let v = (x * inv).round();
            *o = if v > 127.0 { 127 } else if v < -127.0 { -127 } else { v as i8 };
        }
        scale
    }
    fn dequant_int32_to_f32(acc: i32, a_scale: f32, w_scale: f32) -> f32 { acc as f32 * a_scale * w_scale }

    #[test]
    fn symmetric_int8_quant_roundtrips_within_scale() {
        let xs = [0.0f32, 1.0, -1.0, 0.5, -0.25];
        let mut q = [0i8; 5];
        let scale = quantize_symmetric_int8(&xs, &mut q);
        assert!((scale - (1.0f32 / 127.0)).abs() < 1e-6);
        assert_eq!(q[1], 127);
        assert_eq!(q[2], -127);
        for (i, &x) in xs.iter().enumerate() {
            let back = q[i] as f32 * scale;
            assert!((back - x).abs() <= scale, "i={i} x={x} back={back}");
        }
    }

    #[test]
    fn dequant_int32_applies_both_scales() {
        let out = dequant_int32_to_f32(1000, 0.01, 0.02);
        assert!((out - (1000.0 * 0.01 * 0.02)).abs() < 1e-6);
    }
```

- [ ] **Step 2: Run, expect FAIL.** `cargo test-host symmetric_int8_quant dequant_int32_applies`. Expected: FAIL until the mirrors + reference values are added (and then they pin the contract the kernel impl must match).

- [ ] **Step 3: Implement the byte-identical kernel copy** as `mod int8_quant` in `src/drivers/npu.rs` (`no_std`-safe — no alloc, operate on caller slices; add `// mirror of test quantize_symmetric_int8 — keep in sync`):

```rust
/// Symmetric per-tensor int8 quantisation. Returns (q[i], scale) where
/// dequant(x) ≈ q[i] * scale. scale = max|x| / 127 (0 → scale 1.0).
pub fn quantize_symmetric_int8(xs: &[f32], q_out: &mut [i8]) -> f32 {
    let mut max_abs = 0.0f32;
    for &x in xs { let a = if x < 0.0 { -x } else { x }; if a > max_abs { max_abs = a; } }
    let scale = if max_abs > 0.0 { max_abs / 127.0 } else { 1.0 };
    let inv = 1.0 / scale;
    for (o, &x) in q_out.iter_mut().zip(xs) {
        let v = (x * inv).round();
        *o = if v > 127.0 { 127 } else if v < -127.0 { -127 } else { v as i8 };
    }
    scale
}

#[inline]
pub fn dequant_int32_to_f32(acc: i32, a_scale: f32, w_scale: f32) -> f32 {
    acc as f32 * a_scale * w_scale
}
```

- [ ] **Step 4: Run.** `cargo test-host symmetric_int8_quant dequant_int32_applies` → PASS.

- [ ] **Step 5: Commit.**

```bash
git add src/drivers/npu.rs tests/kernel_unit_tests.rs
git commit -m "feat(rknpu): w8a8 symmetric int8 quant/dequant helpers + host tests"
```

---

## Task 8: Kernel INT8 matvec dispatcher (wire to `submit_and_wait`)

**Files:**
- Modify: `src/drivers/npu.rs` (add `rknpu_run_llm_int8_matvec` + request type)
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Define the int8 request + dispatcher** mirroring `rknpu_run_llm_q4_matvec` (`npu.rs:2613`) but for mode 2. Add:

```rust
pub struct LlmInt8MatVecRequest<'a> {
    pub weights_int8: &'a [i8],   // native-layout int8 weights for this tile
    pub w_scale: f32,
    pub input_int8: &'a [i8],     // pre-quantised activations
    pub a_scale: f32,
    pub rows: usize,
    pub cols: usize,
    pub row_bytes: usize,
    pub output_f32: &'a mut [f32],
}

fn rknpu_run_llm_int8_matvec(
    base: usize,
    caps: &PrecisionCaps,
    req: &mut LlmInt8MatVecRequest<'_>,
) -> Result<LlmOffloadMode, ()> {
    // Single source of guard truth (host-tested in Task 8 Step 2): rejects
    // before any MMIO when INT8 unsupported or no mode-2 blob matches.
    if !int8_dispatch_precheck(caps.0, req.rows, req.cols, req.row_bytes, RKNPU2_MATVEC_BLOBS) {
        return Err(());
    }
    let regcmd = lookup_rknpu2_matvec_regcmd(req.rows, req.cols, req.row_bytes, INT8_MODE).ok_or(())?;
    let input_pa  = kernel_va_to_pa_u32(req.input_int8.as_ptr() as usize).ok_or(())?;
    let regcmd_pa = kernel_va_to_pa_u32(regcmd.as_ptr() as usize).ok_or(())?;
    // SAFETY: 1:1 EL1 map; caller slices outlive the call.
    unsafe {
        cache_clean_range(req.input_int8.as_ptr() as usize, req.input_int8.len());
        cache_clean_range(req.weights_int8.as_ptr() as usize, req.weights_int8.len());
        cache_clean_range(regcmd.as_ptr() as usize, regcmd.len());
    }
    let raw = crate::drivers::rknpu::job::submit_and_wait(base, regcmd, regcmd_pa, input_pa, 256)?;
    if raw & crate::drivers::rknpu::regs::RAW_STATUS_FAULT_MASK != 0 { return Err(()); }
    if raw & crate::drivers::rknpu::regs::RAW_STATUS_DONE == 0 { return Err(()); }
    // int32 results → dequant handled by caller via dequant_int32_to_f32; the
    // NPU writes its int32 output to the buffer the regcmd's DPU stage targets.
    Ok(LlmOffloadMode::Hardware)
}
```

(Note in a comment: the output buffer wiring + int32→f32 dequant loop are completed in Phase D when the LLM hot path provides the native-layout weight tile and output PA; Phase B verifies the dispatch/lookup/guard logic.)

- [ ] **Step 2: Write a host test** for the *guard* logic (the dispatcher itself touches MMIO via `submit_and_wait`, so it isn't host-runnable; the guard is the host-testable part). Extract the precision-cap + lookup checks into a pure fn `int8_dispatch_precheck(caps_bits: u8, rows, cols, row_bytes, blobs: &[RknpuRegcmdBlob]) -> bool`. Per the testing convention, add a **local mirror** of that fn (and the `RknpuRegcmdBlob` mirror, reused from `rknpu_stub_blob_tests`) in the test module:

```rust
    // mirror of npu::int8_dispatch_precheck — keep in sync with src/drivers/npu.rs
    // INT8 cap bit = 1<<1 = 0x2 (PrecisionCaps::INT8). Returns true only when
    // INT8 is supported AND a mode-2 blob matches the geometry.
    fn int8_dispatch_precheck(caps_bits: u8, rows: u32, cols: u32, row_bytes: u32, blobs: &[RknpuRegcmdBlob]) -> bool {
        if caps_bits & 0x2 == 0 { return false; }
        lookup(blobs, rows, cols, row_bytes, 2).is_some()
    }

    #[test]
    fn int8_dispatch_precheck_rejects_without_caps_or_blob() {
        let blobs = &[RknpuRegcmdBlob { rows: 2048, cols: 2048, row_bytes: 2048, mode: 2, regcmd: &[0u8;8] }];
        // caps without INT8 → false even when a blob matches
        assert!(!int8_dispatch_precheck(0x0, 2048, 2048, 2048, blobs));
        // caps with INT8 but no matching blob (wrong geometry) → false
        assert!(!int8_dispatch_precheck(0x2, 4096, 4096, 4096, blobs));
        // caps with INT8 and a matching blob → true
        assert!(int8_dispatch_precheck(0x2, 2048, 2048, 2048, blobs));
    }
```

- [ ] **Step 3: Run, expect FAIL, implement the byte-identical kernel precheck, run PASS.** `cargo test-host int8_dispatch_precheck`. In `src/drivers/npu.rs` implement `fn int8_dispatch_precheck(caps_bits: u8, rows: usize, cols: usize, row_bytes: usize, blobs: &[RknpuRegcmdBlob]) -> bool` (`// mirror of test`); the dispatcher in Step 1 calls `int8_dispatch_precheck(caps.0, req.rows, req.cols, req.row_bytes, RKNPU2_MATVEC_BLOBS)` before any MMIO (DRY). Expected: PASS.

- [ ] **Step 4: Full suite green.** Run: `cargo test-host 2>&1 | tail -3` and `cargo check 2>&1 | tail -1`. Expected: all tests pass; `cargo check` Finished.

- [ ] **Step 5: Commit.**

```bash
git add src/drivers/npu.rs tests/kernel_unit_tests.rs
git commit -m "feat(rknpu): INT8 (mode 2) matvec dispatcher wired to submit_and_wait"
```

---

## Task 9: Documentation + status surface

**Files:**
- Modify: `docs/architecture/rknpu-llm-offload.md` (note the open INT8 path)
- Modify: `src/kernel/cli.rs` (`llm status` — report mode-2 blob count alongside mode-10)

- [ ] **Step 1: Add a status accessor + test.** Add `pub fn rknpu2_matvec_int8_blob_count() -> usize` (counts `mode == 2` in `RKNPU2_MATVEC_BLOBS`) next to `rknpu2_matvec_blob_count`. Test it returns 0 on an empty set and N on a mixed set (mirror the stub-count test pattern).

- [ ] **Step 2: Surface it in `llm status`.** In `src/kernel/cli.rs` where `rknpu2_blobs=N` is printed, add `int8=<int8_count>` so operators can see the open path is active.

- [ ] **Step 3: Update the architecture doc.** In `docs/architecture/rknpu-llm-offload.md`, add a short section: "Open-source INT8 path (mode 2)" describing `tools/rknpu_int8_gen` (vendored mtx512, GPL-3 host tool), the `gen-rknpu-int8-blobs` target, and that INT4 remains the closed-runtime/capture path pending the precision-constant discovery.

- [ ] **Step 4: Verify + commit.** Run: `cargo test-host rknpu2_matvec_int8_blob_count && cargo check 2>&1 | tail -1`. Expected: PASS + Finished.

```bash
git add src/drivers/npu.rs src/kernel/cli.rs docs/architecture/rknpu-llm-offload.md tests/kernel_unit_tests.rs
git commit -m "docs(rknpu): surface INT8 open-source matvec path + mode-2 blob count in llm status"
```

---

## Out of scope (follow-on plan — needs Orange Pi 5)

- **Phase C:** run a known int8 matmul through `submit_and_wait` on real RK3588; compare to mtx512's CPU golden vector; confirm the Task-1 regcmd convention end-to-end on silicon.
- **Phase D:** stage native int8 weights (or dequant Q4_0→int8 at load), route the LLM matvec hot path through the int8 NPU dispatcher when a mode-2 blob is present, measure tok/s + quality. Complete the int32→f32 dequant output loop at the call site.
- **INT4 (mode 10/8):** reuse this tool + harness; needs the one-time discovery of the unpublished INT4 precision-field value (see `rknpu_opensource_regcmd_landscape_2026_05_31.md`).

---

## AMENDMENT (2026-05-31): runtime address patching

**Why:** Reading mtx512's `npu_matmul.c` + `tests/matmul_int8.c` directly revealed
the regcmd **bakes absolute input/weight/output DMA addresses into the
instruction stream** — `ops[21]=NPUOP(OP_REG_CNA, input_dma, CNA_FEATURE_DATA_ADDR)`,
`ops[30]=NPUOP(OP_REG_CNA, weights_dma, CNA_DCOMP_ADDR0)`,
`ops[57]=NPUOP(OP_REG_DPU, output_dma, DPU_DST_BASE_ADD)` — NOT offsets from
`PC_DMA_BASE_ADDR`. A build-time blob can't know runtime buffer PAs, so a blob is
a **template** whose 3 address fields are patched at runtime before submit. (This
also fixes a latent bug in the existing Q4 path, which never patched.) See memory
`rknpu_regcmd_absolute_addresses_2026_05_31.md`.

**NPUOP byte layout** (for patch offsets): `NPUOP = (op<<48)|(value<<16)|reg`,
stored little-endian as 8 bytes. The 32-bit `value` (the address) occupies bytes
`[op_index*8 + 2 .. op_index*8 + 6)`. So patch sites:
- input activations → byte `21*8+2 = 170`
- weight tile      → byte `30*8+2 = 242`
- output buffer    → byte `57*8+2 = 458`
(These op indices are FIXED across geometries — only the values change. The
implementer MUST confirm them empirically via sentinel addresses, see Task 3.)

### Task 3 — REVISED
- The generator calls `gen_matmul_int8` with **distinct sentinel addresses**
  (e.g. input=`0x11111111`, weights=`0x22222222`, output=`0x33333333`) so the
  patch sites are locatable, and emits the **full ops buffer** mtx512 uses
  (confirm the slot count — mtx512's test uses `npu_regs[112]` = 896 bytes;
  `gen_matmul_int8` writes a fixed op count regardless of M/K/N).
- **Required report additions:** (a) buffer slot count emitted (and bytes);
  (b) op count `gen_matmul_int8` writes; (c) the exact byte offsets where each
  sentinel address lands (verify they equal 170/242/458, i.e. ops 21/30/57);
  (d) confirm `regcfg_amount = slot_count - 8` per `matmul_int8.c:158`
  (`sizeof(npu_regs)/sizeof(uint64_t) - (RKNPU_PC_DATA_EXTRA_AMOUNT+4)` = 112-8 = 104).
- Add a tiny sidecar/printed manifest so Task 4/Task 8 can assert the offsets,
  OR (preferred) hardcode kernel constants `INT8_INPUT_ADDR_BYTE=170`,
  `INT8_WEIGHT_ADDR_BYTE=242`, `INT8_OUTPUT_ADDR_BYTE=458` and let Task 4's
  self-test prove the sentinels live there.

### Task 8 — REVISED
1. **Mutable regcmd copy + patch.** rodata blobs can't be patched in place. In
   `rknpu_run_llm_int8_matvec`, copy the looked-up regcmd into a static mutable
   scratch buffer (`static mut INT8_REGCMD_SCRATCH: [u8; 1024]`, guarded by the
   existing `MAILBOX_BUSY` lock so concurrent dispatch can't race it; assert blob
   ≤ scratch len), then write the 4 little-endian bytes of `input_pa` at offset
   170, `weight_pa` at 242, `output_pa` at 458.
2. **regcfg_amount −8 correction.** Since the blob carries the full 112-slot
   buffer, `submit_and_wait`'s `regcfg_amount` must be `regcmd.len()/8 - 8` (=104)
   to match mtx512. Update `src/drivers/rknpu/job.rs` (currently `len()/8`) and
   pin it with a test: a 896-byte blob → regcfg_amount 104 → `pc_data_amount`
   `(104+4+2-1)/2-1 = 53`. NOTE: this affects the shared submit path used by the
   Q4 path too — confirm the Q4 blobs (when they exist) also carry the full
   buffer, else gate the −8 on a per-call flag.
3. **Request struct.** `LlmInt8MatVecRequest` carries `weights_int8` (native-layout
   int8 weight tile in DMA-able memory), `input_int8` (quantised activations),
   and an `output_int32: &mut [i32]` buffer; the dispatcher resolves each to a PA
   via `kernel_va_to_pa_u32`, patches them in, cache-cleans (scratch + input +
   weights), submits, then cache-invalidates output. Caller dequants int32→f32
   via `dequant_int32_to_f32` (Task 7).
4. **Submit with the scratch PA** (not the rodata PA), since the patched bytes
   live in scratch.
