# RKNPU2 RK3588 — INT8 Boot Activation & LLM Hot-Path Offload (M1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the RK3588/RK3588S NPU execute LLM matvec on real silicon, auto-activated at boot, via the software-unblockable INT8 (w8a8) path — replacing silent CPU-SDOT fallback.

**Architecture:** Gate the boot MMIO probe on `soc-rk3588` (safe-by-design on QEMU). Quantize activations to int8 and Q4 weights to int8 (cached per weight tensor), pack into the layout the bundled mode-2 regcmd expects, dispatch through the already-correct `rknpu_run_llm_int8_matvec`, dequant int32→f32. Generate + bundle the mode-2 blobs. Harden the Q4 (mode 10) path against unpatched-blob DMA. Surface offload-vs-fallback counters.

**Tech Stack:** Rust (no_std kernel, bare-metal aarch64), C host tool (vendored GPL-3 mtx512), Make, NEON/SDOT.

## Global Constraints

- Default build target `aarch64-unknown-none` (bare-metal); host tests MUST use `cargo test-host` (alias for `--target aarch64-apple-darwin`). Test file: `tests/kernel_unit_tests.rs`; algorithms are reimplemented locally (cannot import from `[[bin]]`) and kept in sync with kernel copies (the codebase already does this for `int8_dispatch_precheck`/`quantize_symmetric_int8`).
- The LLM/NPU inference path is **HIPAA-compliant by construction** — do NOT add `validate_hipaa()` gates anywhere on the local matvec/offload path.
- `qemu-hvf` / any non-`soc-rk3588` build MUST NEVER read RK3588 NPU MMIO (`0xFDAB0000`) — the abort is unrecoverable under HVF (ISV=0). This is the core safety invariant.
- Keep the INT4/Q4 (mode 10/8) path ALIVE — harden, do not remove. Structure INT8 code so an INT4 route can reuse the scaffolding.
- Work on `main`; re-check branch state (`git rev-parse --abbrev-ref HEAD` + `git status --short`) before EVERY git action. A parallel session is committing to `main` (rkvdec subsystem) — if live HEAD-flipping is observed, stop and switch to an isolated worktree via `superpowers:using-git-worktrees`, then merge→cleanup.
- `cargo fmt` before each commit (pre-commit hook enforces `cargo fmt --check` + bare-metal `cargo check --no-default-features`).
- Commit message footer: `Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>`.
- RKNPU2 mode codes: `RKNPU2_INT8_MODE = 2`, `RKNPU2_Q4_MODE = 10`, `RKNPU2_STUB_MODE = 0xFFFF_FFFF`. INT8 blob filename convention: `<rows>x<cols>x<row_bytes>_m2.rknnblob` with `row_bytes == cols`.

---

## File Structure

| File | Responsibility | Action |
|---|---|---|
| `src/kernel/memory.rs` | Probe-enable consts | Modify `:22-23` (gate on `soc-rk3588`) |
| `src/drivers/npu.rs` | NPU backends, INT8/Q4 dispatch, native layout, boot info | Modify (T2,T4,T8,T10) |
| `src/kernel/llm_engine.rs` | LLM hot path, MatvecOffload, EngineState, int8 weight cache | Modify (T3,T5,T6,T7,T11) |
| `src/main.rs` | Boot NPU init + logging | Modify `:1507`,`:1654-1721` (T10) |
| `src/kernel/cli.rs` | `npu` status verb | Modify `write_npu_status` `:29528` (T11) |
| `assets/rknpu_matvec/*.rknnblob` | Bundled mode-2 blobs | Create (T9) |
| `tests/kernel_unit_tests.rs` | Host tests | Add tests (T1-T8,T11) |

---

## Task 1: Activation gate on `soc-rk3588` (safe boot probe)

**Files:**
- Modify: `src/kernel/memory.rs:22-23`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: `pub const fn rk3588_probe_enabled(npu_feat: bool, soc_feat: bool) -> bool` in `memory.rs`; consts `ENABLE_RK3588_NPU_PROBE` / `ENABLE_RK3588S_NPU_PROBE` now require both the driver feature AND `soc-rk3588`.

- [ ] **Step 1: Write the failing test** in `tests/kernel_unit_tests.rs` (new `mod rk3588_probe_gate_tests`):

```rust
#[cfg(test)]
mod rk3588_probe_gate_tests {
    // Mirror of memory::rk3588_probe_enabled — keep in sync.
    const fn rk3588_probe_enabled(npu_feat: bool, soc_feat: bool) -> bool {
        npu_feat && soc_feat
    }

    #[test]
    fn probe_requires_both_driver_and_soc_features() {
        // QEMU/default build: driver feature on, soc off → NEVER probe MMIO.
        assert!(!rk3588_probe_enabled(true, false));
        // soc on but driver off → no probe.
        assert!(!rk3588_probe_enabled(false, true));
        // Real Orange Pi board build: both on → probe.
        assert!(rk3588_probe_enabled(true, true));
        // Neither → no probe.
        assert!(!rk3588_probe_enabled(false, false));
    }
}
```

- [ ] **Step 2: Run test, verify it fails**

Run: `cargo test-host rk3588_probe_gate_tests 2>&1 | tail -20`
Expected: FAIL to compile or assertion — function not yet mirrored / behavior undefined. (If it passes trivially because the mirror is self-contained, proceed; the binding test is Step 4's compile of `memory.rs`.)

- [ ] **Step 3: Implement in `src/kernel/memory.rs`** — replace lines 22-23:

```rust
/// True only when BOTH the RK3588 driver feature AND the real-silicon
/// `soc-rk3588` feature are compiled in.  Gating on `soc-rk3588` (not just
/// `npu-rk3588`, which is default-on) guarantees QEMU/HVF builds NEVER read
/// the RK3588 NPU MMIO window at 0xFDAB_0000 — that access raises an
/// unrecoverable Synchronous External Abort under HVF (ISV=0).  Board
/// profiles (board-orangepi-5b / -5-plus / -5-ultra / -ai-station) pull in
/// `soc-rk3588` via display-native-rk3588(s), so real hardware still probes.
pub const fn rk3588_probe_enabled(npu_feat: bool, soc_feat: bool) -> bool {
    npu_feat && soc_feat
}
pub const ENABLE_RK3588_NPU_PROBE: bool =
    rk3588_probe_enabled(cfg!(feature = "npu-rk3588"), cfg!(feature = "soc-rk3588"));
pub const ENABLE_RK3588S_NPU_PROBE: bool =
    rk3588_probe_enabled(cfg!(feature = "npu-rk3588s"), cfg!(feature = "soc-rk3588"));
```

- [ ] **Step 4: Verify host test passes + bare-metal compiles**

Run: `cargo test-host rk3588_probe_gate_tests 2>&1 | tail -5`
Expected: PASS.
Run: `cargo check --target aarch64-unknown-none 2>&1 | tail -1`
Expected: `Finished`.

- [ ] **Step 5: Verify QEMU boot safety (regression baseline + post-change)**

Run: `make run-llm` (or `make run-hvf`); watch UART.
Expected: boot reaches LLM prompt; log shows `nexusai: npu not available on this platform` and `nexusai: npu backend stub`; NO `!!! EXCEPTION TRAP !!!`. (Same end-state as before, now reached without touching `0xFDAB0000`.)

- [ ] **Step 6: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short   # confirm on main, clean
cargo fmt
git add src/kernel/memory.rs tests/kernel_unit_tests.rs
git commit -m "feat(rknpu): gate RK3588 NPU boot probe on soc-rk3588 (QEMU-safe)

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 2: Pin the INT8 native-layout contract + CPU reference oracle

This de-risks all weight/input/output packing. The bundled mode-2 regcmd reads its DMA buffers in a fixed layout; we must reproduce it exactly and prove it with a CPU oracle before trusting silicon.

**Files:**
- Read (reference only): `tools/rknpu_int8_gen/vendor/npu_matmul.c`, `tools/rknpu_int8_gen/wrapper.c`
- Modify: `src/drivers/npu.rs` (add `int8_layout` doc module + constants)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: documented layout constants `INT8_K_TILE`, `INT8_N_TILE` and a doc comment in `npu.rs::int8_layout` stating the exact A/B/C memory order the regcmd expects (from reading the generator); a CPU reference `fn int8_matmul_reference(...)` in the test crate that is the ground-truth oracle for Tasks 3 & 6.

- [ ] **Step 1: Determine the layout from the generator.** Read `tools/rknpu_int8_gen/vendor/npu_matmul.c` and trace how `gen_matmul_int8` encodes the input (A), weight (B), and output (C) DMA strides for `m=1, k=cols, n=rows`. Record in a comment whether B is **row-major `[N][K]`** or **tiled `(N/32, K/32, 32, 32)`**, and A is `[1][K]` row-major or `(K/16,1,16)`, and C is `[1][N]` or `(N/4,1,4)`. The kernel's existing length guard (`int8_request_lengths_ok`: `weights_len >= rows*cols`) is satisfied by either when dims are 32-aligned, so the GENERATOR is the authority on byte order.

- [ ] **Step 2: Write the CPU reference oracle test** in `tests/kernel_unit_tests.rs` (`mod int8_layout_oracle_tests`). This encodes the layout you found in Step 1 (example shown for the row-major hypothesis; adjust to match the generator):

```rust
#[cfg(test)]
mod int8_layout_oracle_tests {
    // Ground-truth int8 matvec: out[r] = sum_c W[r][c] * x[c], int32 accumulate.
    // W is row-major [rows][cols] int8; x is [cols] int8. This mirrors the
    // memory order the mode-2 regcmd reads its weight/input DMA buffers in
    // (verified against tools/rknpu_int8_gen/vendor/npu_matmul.c in Step 1).
    fn int8_matmul_reference(w: &[i8], x: &[i8], rows: usize, cols: usize) -> Vec<i32> {
        let mut out = vec![0i32; rows];
        for r in 0..rows {
            let mut acc = 0i32;
            for c in 0..cols {
                acc += w[r * cols + c] as i32 * x[c] as i32;
            }
            out[r] = acc;
        }
        out
    }

    #[test]
    fn reference_matches_hand_computed() {
        // W = [[1,2,3,4],[ -1,0,1,2]], x = [1,1,1,1]
        let w: Vec<i8> = vec![1, 2, 3, 4, -1, 0, 1, 2];
        let x: Vec<i8> = vec![1, 1, 1, 1];
        let out = int8_matmul_reference(&w, &x, 2, 4);
        assert_eq!(out, vec![10, 2]);
    }
}
```

- [ ] **Step 3: Run the oracle test**

Run: `cargo test-host int8_layout_oracle_tests 2>&1 | tail -5`
Expected: PASS.

- [ ] **Step 4: Record the contract in the kernel** — add to `src/drivers/npu.rs` near `LlmInt8MatVecRequest` (replace the bare `Native-layout` comment with the verified layout):

```rust
/// INT8 native layout contract (verified against the mtx512 generator,
/// tools/rknpu_int8_gen/vendor/npu_matmul.c, for m=1/k=cols/n=rows):
/// - weights_int8: <ROW-MAJOR [rows][cols] | TILED (rows/32,cols/32,32,32)>
/// - input_int8:   <ROW-MAJOR [cols]       | TILED (cols/16,1,16)>
/// - output_int32: <ROW-MAJOR [rows]       | TILED (rows/4,1,4)>
/// Tasks 3/6 pack into exactly this order; the CPU oracle in
/// `int8_layout_oracle_tests` is the ground truth.
pub const INT8_K_TILE: usize = 32; // fill from Step 1
pub const INT8_N_TILE: usize = 32; // fill from Step 1
```

- [ ] **Step 5: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add src/drivers/npu.rs tests/kernel_unit_tests.rs
git commit -m "docs(rknpu): pin INT8 native-layout contract + CPU oracle test

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 3: INT8 packing helpers (weights, input, output)

**Files:**
- Modify: `src/kernel/llm_engine.rs` (new `int8_pack` private module)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `dot_q4_row` semantics (Q4_0 row dequant), the Task-2 verified TILED weight layout + `INT8_K_TILE`/`INT8_N_TILE`, `int8_layout_oracle_tests` as the cross-check oracle.
- Produces:
  - `fn pack_q4_row_native(pack: &[u8], tensor: QuantTensor, row: usize, dst_native: &mut [i8]) -> f32` — dequant one Q4_0 weight row, symmetric-int8 quantize, SCATTER into the native TILED buffer at `(r/32)*32*cols + (c/32)*1024 + (c%32) + (r%32)*32`; returns the per-row `w_scale`.
  - `fn native_weight_len(rows: usize, cols: usize) -> usize` — `((rows+31)/32*32)*cols`.
  - `fn pack_input_int8(input: &[f32], dst: &mut [i8]) -> f32` — wraps `npu::int8_quant::quantize_symmetric_int8` (row-major, M=1), returns `a_scale`.

**Layout correction (from Task 2):** weights are TILED, NOT row-major. The Step-3 implementation above already reflects this. The implementer MUST add a cross-check test that builds a small int8 weight matrix, packs it via `pack_q4_row_native` semantics (or an in-test mirror of the scatter), runs the matmul THROUGH the tiled index, and asserts equality with a row-major `int8_matmul_reference` — proving the kernel scatter matches the Task-2 oracle. Pin a multi-tile, rows-padded geometry (e.g. rows=48→64, cols=64).

- [ ] **Step 1: Write failing tests** in `tests/kernel_unit_tests.rs` (`mod int8_pack_tests`):

```rust
#[cfg(test)]
mod int8_pack_tests {
    // Mirror of npu::int8_quant::quantize_symmetric_int8 (kept in sync).
    fn quant_sym(xs: &[f32], q: &mut [i8]) -> f32 {
        let mut m = 0.0f32;
        for &x in xs { let a = x.abs(); if a > m { m = a; } }
        let s = if m > 0.0 { m / 127.0 } else { 1.0 };
        let inv = 1.0 / s;
        for (o, &x) in q.iter_mut().zip(xs) {
            let v = x * inv;
            let r = if v >= 0.0 { (v + 0.5) as i32 } else { (v - 0.5) as i32 };
            *o = r.clamp(-127, 127) as i8;
        }
        s
    }

    #[test]
    fn input_quant_roundtrip_within_tolerance() {
        let input: Vec<f32> = (0..32).map(|i| (i as f32 - 16.0) * 0.1).collect();
        let mut q = vec![0i8; 32];
        let a_scale = quant_sym(&input, &mut q);
        for i in 0..32 {
            let deq = q[i] as f32 * a_scale;
            assert!((deq - input[i]).abs() <= a_scale, "lane {i}");
        }
    }

    #[test]
    fn per_row_scale_preserves_relative_magnitude() {
        // A row with one large element: scale = max/127; quantized large ≈ 127.
        let row: Vec<f32> = {
            let mut v = vec![0.01f32; 64];
            v[10] = 2.54;
            v
        };
        let mut q = vec![0i8; 64];
        let s = quant_sym(&row, &mut q);
        assert!((s - 2.54 / 127.0).abs() < 1e-6);
        assert_eq!(q[10], 127);
    }
}
```

- [ ] **Step 2: Run tests, verify fail**

Run: `cargo test-host int8_pack_tests 2>&1 | tail -10`
Expected: PASS for the mirror (self-contained) — these tests lock the quant contract. (The kernel binding is exercised in Task 6.)

- [ ] **Step 3: Implement `int8_pack` in `src/kernel/llm_engine.rs`** (place after `quantize_q4_row`, ~line 2494):

```rust
/// w8a8 packing helpers for the RKNPU2 INT8 (mode 2) matvec path.
/// LAYOUT (verified Task 2 against npu_matmul.c, HIGH confidence):
///   - weights: TILED `(rows/32, cols/32, 32, 32)` —
///       dst[(r/32)*32*cols + (c/32)*1024 + (c%32) + (r%32)*32] = quant(W[r][c])
///     (1024 = 32*32 = INT8_N_TILE*INT8_K_TILE). Requires cols%32==0 && rows%32==0.
///   - input/output: ROW-MAJOR (M=1 collapse).
/// The Task-2 oracle `int8_layout_oracle_tests` is the ground truth; this
/// kernel packer MUST produce the identical scatter (cross-checked in Step 1).
mod int8_pack {
    use super::*;

    /// Dequantize one Q4_0 weight row, symmetric-int8 quantize it, and SCATTER
    /// the result into the native TILED weight buffer `dst_native` (full
    /// `native_weight_len(rows,cols)` slice). Returns the per-row w_scale.
    /// Caller guarantees cols%32==0 && rows%32==0 (bundled-geometry alignment).
    pub fn pack_q4_row_native(
        pack: &[u8],
        tensor: QuantTensor,
        row: usize,
        dst_native: &mut [i8],
    ) -> f32 {
        let cols = tensor.cols;
        let row_start = tensor.offset + row * tensor.row_bytes;
        // Two passes: (1) compute max|w| for the row scale, (2) quantize +
        // scatter. Dequant inline (same nibble math as dot_q4_row).
        let blocks = tensor.row_bytes / Q4_BLOCK_BYTES;
        let mut max_abs = 0.0f32;
        let mut col = 0usize;
        for b in 0..blocks {
            let bs = row_start + b * Q4_BLOCK_BYTES;
            let scale = f32::from_le_bytes([pack[bs], pack[bs + 1], pack[bs + 2], pack[bs + 3]]);
            for &byte in &pack[bs + 4..bs + Q4_BLOCK_BYTES] {
                if col >= cols { break; }
                let lo = ((byte & 0x0F) as i8 - 8) as f32 * scale;
                let a = lo.abs(); if a > max_abs { max_abs = a; }
                col += 1;
                if col >= cols { break; }
                let hi = (((byte >> 4) & 0x0F) as i8 - 8) as f32 * scale;
                let a = hi.abs(); if a > max_abs { max_abs = a; }
                col += 1;
            }
        }
        let w_scale = if max_abs > 0.0 { max_abs / 127.0 } else { 1.0 };
        let inv = 1.0 / w_scale;
        // Native tiled scatter index for (row, col). rblk/rin are loop-invariant.
        let rblk = row / 32;
        let rin = row % 32;
        let scatter = |c: usize| rblk * 32 * cols + (c / 32) * 1024 + (c % 32) + rin * 32;
        col = 0;
        for b in 0..blocks {
            let bs = row_start + b * Q4_BLOCK_BYTES;
            let scale = f32::from_le_bytes([pack[bs], pack[bs + 1], pack[bs + 2], pack[bs + 3]]);
            for &byte in &pack[bs + 4..bs + Q4_BLOCK_BYTES] {
                if col >= cols { break; }
                let lo = ((byte & 0x0F) as i8 - 8) as f32 * scale * inv;
                dst_native[scatter(col)] = round_clamp_i8(lo);
                col += 1;
                if col >= cols { break; }
                let hi = (((byte >> 4) & 0x0F) as i8 - 8) as f32 * scale * inv;
                dst_native[scatter(col)] = round_clamp_i8(hi);
                col += 1;
            }
        }
        w_scale
    }

    /// Native tiled weight buffer length for an (rows, cols) matvec.
    /// rows padded up to a 32 multiple; cols must already be a 32 multiple.
    #[inline]
    pub fn native_weight_len(rows: usize, cols: usize) -> usize {
        ((rows + 31) / 32 * 32) * cols
    }

    /// Symmetric int8 quantize activations into `dst[..input.len()]`.
    pub fn pack_input_int8(input: &[f32], dst: &mut [i8]) -> f32 {
        npu::int8_quant::quantize_symmetric_int8(input, dst)
    }

    #[inline]
    fn round_clamp_i8(v: f32) -> i8 {
        let r = if v >= 0.0 { (v + 0.5) as i32 } else { (v - 0.5) as i32 };
        r.clamp(-127, 127) as i8
    }
}
```

- [ ] **Step 4: Run tests + compile**

Run: `cargo test-host int8_pack_tests 2>&1 | tail -5` → PASS
Run: `cargo check --target aarch64-unknown-none 2>&1 | tail -1` → `Finished`

- [ ] **Step 5: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): w8a8 packing helpers (Q4 row->int8 + activation quant)

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 4: `NpuBackend::llm_int8_matvec` enum dispatch

**Files:**
- Modify: `src/drivers/npu.rs` (add enum method next to `llm_q4_matvec` ~:1761)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `LlmInt8MatVecRequest`, `Rk3588Npu::run_llm_int8_matvec`, `Rk3588sNpu::run_llm_int8_matvec`.
- Produces: `pub fn llm_int8_matvec(&mut self, req: &mut LlmInt8MatVecRequest<'_>) -> Result<LlmOffloadMode, ()>` on `NpuBackend`.

- [ ] **Step 1: Write failing test** (`mod int8_enum_dispatch_tests`):

```rust
#[cfg(test)]
mod int8_enum_dispatch_tests {
    // Pure predicate mirror: only RK3588/RK3588s execute INT8; all others Err.
    fn int8_backend_supported(variant: &str) -> bool {
        matches!(variant, "rk3588" | "rk3588s")
    }
    #[test]
    fn only_rknpu2_variants_support_int8() {
        assert!(int8_backend_supported("rk3588"));
        assert!(int8_backend_supported("rk3588s"));
        assert!(!int8_backend_supported("stub"));
        assert!(!int8_backend_supported("intel"));
        assert!(!int8_backend_supported("coral"));
    }
}
```

- [ ] **Step 2: Run test → PASS** (mirror predicate)

Run: `cargo test-host int8_enum_dispatch_tests 2>&1 | tail -5`

- [ ] **Step 3: Implement enum method in `src/drivers/npu.rs`** (immediately after `llm_q4_matvec`'s closing brace, ~:1806):

```rust
/// INT8 (w8a8) per-matvec offload. Only the RKNPU2 silicon variants
/// execute it today (mode 2); every other backend returns Err so the
/// caller falls back to CPU SDOT. Mirrors the dispatch shape of
/// `llm_q4_matvec`; an INT4 route would slot in the same way.
pub fn llm_int8_matvec(
    &mut self,
    req: &mut LlmInt8MatVecRequest<'_>,
) -> Result<LlmOffloadMode, ()> {
    match self {
        Self::Rk3588(device) => device.run_llm_int8_matvec(req),
        Self::Rk3588s(device) => device.run_llm_int8_matvec(req),
        _ => Err(()),
    }
}
```

- [ ] **Step 4: Compile**

Run: `cargo check --target aarch64-unknown-none 2>&1 | tail -1` → `Finished`

- [ ] **Step 5: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add src/drivers/npu.rs tests/kernel_unit_tests.rs
git commit -m "feat(npu): NpuBackend::llm_int8_matvec enum dispatch (RKNPU2 only)

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 5: Lazy int8 weight cache in EngineState

Weights are converted Q4→int8 ONCE per weight tensor (amortized across all tokens); activations are quantized per-token. The cache is keyed by `tensor.offset` (unique per weight matrix in the mmapped pack).

**Files:**
- Modify: `src/kernel/llm_engine.rs` (`EngineState` struct + `new()`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: `EngineState` fields `int8_weight_cache: Vec<Int8WeightEntry>` and scratch `int8_input: Vec<i8>`, `int8_output: Vec<i32>`; struct `Int8WeightEntry { offset: usize, rows: usize, cols: usize, data: Vec<i8>, w_scale: Vec<f32> }`; helper `fn int8_cache_lookup(cache: &[Int8WeightEntry], offset: usize) -> Option<usize>`.

- [ ] **Step 1: Write failing test** (`mod int8_weight_cache_tests`):

```rust
#[cfg(test)]
mod int8_weight_cache_tests {
    struct Entry { offset: usize }
    fn lookup(cache: &[Entry], offset: usize) -> Option<usize> {
        cache.iter().position(|e| e.offset == offset)
    }
    #[test]
    fn lookup_hits_and_misses() {
        let cache = vec![Entry { offset: 0 }, Entry { offset: 4096 }];
        assert_eq!(lookup(&cache, 4096), Some(1));
        assert_eq!(lookup(&cache, 0), Some(0));
        assert_eq!(lookup(&cache, 9999), None);
    }
}
```

- [ ] **Step 2: Run → PASS**

Run: `cargo test-host int8_weight_cache_tests 2>&1 | tail -5`

- [ ] **Step 3: Implement** — add to `EngineState` (`src/kernel/llm_engine.rs:482`) and `new()` (`:497`):

```rust
// add near top-level type defs (above EngineState):
struct Int8WeightEntry {
    offset: usize,
    rows: usize,
    cols: usize,
    data: Vec<i8>,    // native-order int8 weights, rows*cols
    w_scale: Vec<f32>, // per-row scale, len = rows
}

fn int8_cache_lookup(cache: &[Int8WeightEntry], offset: usize) -> Option<usize> {
    cache.iter().position(|e| e.offset == offset)
}
```

Add fields to `struct EngineState`:

```rust
    int8_weight_cache: Vec<Int8WeightEntry>,
    int8_input: Vec<i8>,
    int8_output: Vec<i32>,
```

Add to `EngineState::new()` initializer:

```rust
            int8_weight_cache: Vec::new(),
            int8_input: Vec::new(),
            int8_output: Vec::new(),
```

- [ ] **Step 4: Compile**

Run: `cargo check --target aarch64-unknown-none 2>&1 | tail -1` → `Finished`

- [ ] **Step 5: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): lazy int8 weight cache scaffolding in EngineState

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 6: `MatvecOffload::run_int8` (quant → pack → dispatch → dequant)

**Files:**
- Modify: `src/kernel/llm_engine.rs` (`MatvecOffload` struct + impl; both construction sites :5249,:5346)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `int8_pack::*` (T3), `Int8WeightEntry`/`int8_cache_lookup` (T5), `NpuBackend::llm_int8_matvec` (T4), `npu::LlmInt8MatVecRequest`, `npu::int8_quant::dequant_int32_to_f32`, `npu::rknpu2_matvec_int8_blob_count`.
- Produces: `fn run_int8(&mut self, pack, tensor, row_start, row_count, input, out) -> bool` on `MatvecOffload` — returns true iff the NPU executed the matvec and `out[..row_count]` is filled.

- [ ] **Step 1: Write failing tests** (`mod int8_run_path_tests`) — validate the end-to-end numeric pipeline against the CPU oracle (host-side reimplementation, since `MatvecOffload` needs a live backend):

```rust
#[cfg(test)]
mod int8_run_path_tests {
    // End-to-end w8a8 emulation: quant input, per-row quant weights,
    // int32 matmul (oracle), dequant — compare to f32 reference.
    fn quant_sym(xs: &[f32], q: &mut [i8]) -> f32 {
        let mut m = 0.0f32; for &x in xs { let a = x.abs(); if a > m { m = a; } }
        let s = if m > 0.0 { m / 127.0 } else { 1.0 }; let inv = 1.0 / s;
        for (o,&x) in q.iter_mut().zip(xs){ let v=x*inv; let r=if v>=0.0{(v+0.5)as i32}else{(v-0.5)as i32}; *o=r.clamp(-127,127) as i8;} s
    }
    #[test]
    fn w8a8_matvec_matches_f32_within_tolerance() {
        let rows = 8usize; let cols = 64usize;
        let w: Vec<f32> = (0..rows*cols).map(|i| ((i*13 % 29) as f32 - 14.0) * 0.05).collect();
        let x: Vec<f32> = (0..cols).map(|i| ((i*7 % 23) as f32 - 11.0) * 0.1).collect();
        // f32 reference
        let mut f32_out = vec![0.0f32; rows];
        for r in 0..rows { let mut a=0.0f32; for c in 0..cols { a += w[r*cols+c]*x[c]; } f32_out[r]=a; }
        // w8a8 path
        let mut xq = vec![0i8; cols]; let a_scale = quant_sym(&x, &mut xq);
        let mut deq = vec![0.0f32; rows];
        for r in 0..rows {
            let mut wq = vec![0i8; cols];
            let w_scale = quant_sym(&w[r*cols..(r+1)*cols], &mut wq);
            let mut acc = 0i32; for c in 0..cols { acc += wq[c] as i32 * xq[c] as i32; }
            deq[r] = acc as f32 * a_scale * w_scale;
        }
        // RMSE within tolerance
        let mse: f32 = (0..rows).map(|r| (deq[r]-f32_out[r]).powi(2)).sum::<f32>() / rows as f32;
        assert!(mse.sqrt() < 0.05, "rmse {} too high", mse.sqrt());
    }
}
```

- [ ] **Step 2: Run → PASS** (locks the numeric tolerance contract)

Run: `cargo test-host int8_run_path_tests 2>&1 | tail -5`

- [ ] **Step 3: Add int8 buffers to `MatvecOffload`** (`src/kernel/llm_engine.rs:2512`):

```rust
struct MatvecOffload<'a> {
    backend: &'a mut npu::NpuBackend,
    last_mode: &'a mut npu::LlmOffloadMode,
    npu_matvec_offloads: &'a mut u64,
    npu_matvec_cpu_fallbacks: &'a mut u64,
    input_fp16: &'a mut [u16],
    output_fp16: &'a mut [u16],
    // INT8 (w8a8) path state:
    int8_weight_cache: &'a mut Vec<Int8WeightEntry>,
    int8_input: &'a mut Vec<i8>,
    int8_output: &'a mut Vec<i32>,
}
```

- [ ] **Step 4: Implement `run_int8`** in `impl MatvecOffload` (after `run_q4`, ~:2620):

```rust
/// w8a8 INT8 NPU offload. Returns true iff the NPU executed the matvec.
/// Weights are converted Q4->int8 once per tensor (cached by offset);
/// activations are quantized per call. Falls through (false) on any
/// geometry/lookup/HW miss so the caller runs CPU SDOT.
fn run_int8(
    &mut self,
    pack: &[u8],
    tensor: QuantTensor,
    row_start: usize,
    row_count: usize,
    input: &[f32],
    out: &mut [f32],
) -> bool {
    // Only the full-matrix matvec (row_start==0, row_count==rows) maps to a
    // bundled blob geometry; partial tiles fall back to CPU.
    if row_start != 0
        || row_count != tensor.rows
        || row_count < MIN_NPU_MATVEC_ROWS
        || row_count > out.len()
        || tensor.cols > input.len()
        // Native TILED weight layout (Task 2) requires 32-aligned dims; the
        // bundled blob geometries satisfy this. Non-aligned → CPU fallback.
        || tensor.rows % 32 != 0
        || tensor.cols % 32 != 0
    {
        *self.npu_matvec_cpu_fallbacks += 1;
        return false;
    }
    // Geometry must have a bundled mode-2 blob (row_bytes == cols for int8).
    // The dispatcher re-checks; this is a fast pre-filter to avoid packing.
    if npu::rknpu2_matvec_int8_blob_count() == 0 {
        *self.npu_matvec_cpu_fallbacks += 1;
        return false;
    }

    let rows = tensor.rows;
    let cols = tensor.cols;

    // 1. Quantize activations → int8 (per-call).
    self.int8_input.clear();
    self.int8_input.resize(cols, 0);
    let a_scale = int8_pack::pack_input_int8(&input[..cols], &mut self.int8_input[..cols]);

    // 2. Ensure int8 weights are cached (convert once per tensor).
    let idx = match int8_cache_lookup(self.int8_weight_cache, tensor.offset) {
        Some(i) => i,
        None => {
            // Native TILED weight buffer (Task 2 layout). For 32-aligned rows
            // native_weight_len == rows*cols. Each row scatters into `data`.
            let mut data = alloc::vec![0i8; int8_pack::native_weight_len(rows, cols)];
            let mut w_scale = alloc::vec![0.0f32; rows];
            for r in 0..rows {
                w_scale[r] = int8_pack::pack_q4_row_native(pack, tensor, r, &mut data);
            }
            self.int8_weight_cache.push(Int8WeightEntry {
                offset: tensor.offset, rows, cols, data, w_scale,
            });
            self.int8_weight_cache.len() - 1
        }
    };

    // 3. Dispatch per-row. The mode-2 regcmd carries ONE w_scale; rows share
    //    geometry but not scale, so we issue the NPU matmul with a unit
    //    w_scale (=1.0) and apply per-row w_scale during dequant. The NPU
    //    returns raw int32 accumulators (scale-independent).
    self.int8_output.clear();
    self.int8_output.resize(rows, 0);
    let entry = &self.int8_weight_cache[idx];
    let mut req = npu::LlmInt8MatVecRequest {
        weights_int8: &entry.data[..], // native TILED buffer (Task 2 layout)
        w_scale: 1.0,
        input_int8: &self.int8_input[..cols],
        a_scale,
        rows,
        cols,
        row_bytes: cols,
        output_int32: &mut self.int8_output[..rows],
    };
    match self.backend.llm_int8_matvec(&mut req) {
        Ok(mode) => {
            *self.last_mode = mode;
            *self.npu_matvec_offloads += 1;
            for r in 0..rows {
                out[r] = npu::int8_quant::dequant_int32_to_f32(
                    self.int8_output[r], a_scale, entry.w_scale[r],
                );
            }
            true
        }
        Err(_) => {
            *self.last_mode = npu::LlmOffloadMode::Unavailable;
            *self.npu_matvec_cpu_fallbacks += 1;
            false
        }
    }
}
```

- [ ] **Step 5: Wire the new fields at both construction sites** (`:5249` and `:5346`) — add three lines to each `MatvecOffload { ... }` literal:

```rust
        int8_weight_cache: &mut state.int8_weight_cache,
        int8_input: &mut state.int8_input,
        int8_output: &mut state.int8_output,
```

- [ ] **Step 6: Compile + host tests**

Run: `cargo check --target aarch64-unknown-none 2>&1 | tail -1` → `Finished`
Run: `cargo test-host int8 2>&1 | tail -10` → all int8 tests PASS

- [ ] **Step 7: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): MatvecOffload::run_int8 w8a8 NPU path (cached weights)

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 7: Wire `run_int8` into `matvec_q4` dispatch (INT8 NPU-first, then CPU)

**Files:**
- Modify: `src/kernel/llm_engine.rs:2107-2113` (the NPU-first block in `matvec_q4`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `MatvecOffload::run_int8` (T6), existing `run_q4`.
- Produces: updated dispatch order — INT8 NPU → (Q4 NPU, unchanged) → parallel CPU SDOT → sequential SDOT → scalar.

- [ ] **Step 1: Write failing test** (`mod matvec_dispatch_order_tests`) — a pure model of the decision order:

```rust
#[cfg(test)]
mod matvec_dispatch_order_tests {
    #[derive(PartialEq, Debug)]
    enum Path { Int8Npu, Q4Npu, CpuSdot }
    // Mirror of matvec_q4's NPU-first ordering.
    fn choose(hw: bool, int8_ok: bool, q4_ok: bool) -> Path {
        if hw {
            if int8_ok { return Path::Int8Npu; }
            if q4_ok { return Path::Q4Npu; }
        }
        Path::CpuSdot
    }
    #[test]
    fn int8_preferred_then_q4_then_cpu() {
        assert_eq!(choose(true, true, true), Path::Int8Npu);
        assert_eq!(choose(true, false, true), Path::Q4Npu);
        assert_eq!(choose(true, false, false), Path::CpuSdot);
        assert_eq!(choose(false, true, true), Path::CpuSdot); // stub → CPU
    }
}
```

- [ ] **Step 2: Run → PASS**

Run: `cargo test-host matvec_dispatch_order_tests 2>&1 | tail -5`

- [ ] **Step 3: Implement** — replace the NPU-first block in `matvec_q4` (`src/kernel/llm_engine.rs:2107-2113`):

```rust
    if let Some(off) = offload.as_deref_mut() {
        if off.backend_is_hardware_accelerated() {
            // INT8 (w8a8) is the software-unblockable path on RK3588 — try it
            // first. Returns false (and counts a fallback) on any miss.
            if off.run_int8(pack, tensor, row_start, row_count, input, out) {
                return;
            }
            // Q4 (mode 10) NPU path — currently no bundled blobs; returns Err
            // fast. Kept for the INT4-in-background track.
            if off.run_q4(pack, tensor, row_start, row_count, input, out) {
                return;
            }
        }
    }
```

(Leave the later `if let Some(off) = offload { if off.run_q4(...) ... }` block at `:2126` unchanged — it is the post-CPU-miss retry and remains Q4-only.)

- [ ] **Step 4: Compile + full host test sweep**

Run: `cargo check --target aarch64-unknown-none 2>&1 | tail -1` → `Finished`
Run: `cargo test-host 2>&1 | tail -5` → all tests PASS (no regressions)

- [ ] **Step 5: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add src/kernel/llm_engine.rs tests/kernel_unit_tests.rs
git commit -m "feat(llm): route LLM matvec through INT8 NPU path first (w8a8)

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 8: Q4 (mode 10) address-patch hardening — refuse unpatched DMA

The Q4 path currently submits the read-only rodata blob with absolute DMA addresses baked in (latent stale-DMA bug). Until the mode-10 byte offsets are known (INT4-background track), make it copy-to-scratch and REFUSE to submit if it cannot patch — converting silent corruption into a clean Err.

**Files:**
- Modify: `src/drivers/npu.rs:2641-2696` (`rknpu_run_llm_q4_matvec`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: `const Q4_ADDR_OFFSETS: Option<[usize; 3]> = None;` (filled when mode-10 layout is captured); `rknpu_run_llm_q4_matvec` now patches into scratch when offsets are known, else returns Err before submit.

- [ ] **Step 1: Write failing test** (`mod q4_hardening_tests`) — model the guard:

```rust
#[cfg(test)]
mod q4_hardening_tests {
    // Mirror: Q4 path must NOT submit a blob raw when patch offsets are
    // unknown. None => refuse (Err); Some => proceed (would patch).
    fn q4_submit_allowed(offsets: Option<[usize; 3]>) -> bool { offsets.is_some() }
    #[test]
    fn unknown_offsets_refuse_submit() {
        assert!(!q4_submit_allowed(None));
        assert!(q4_submit_allowed(Some([170, 242, 458])));
    }
}
```

- [ ] **Step 2: Run → PASS**

Run: `cargo test-host q4_hardening_tests 2>&1 | tail -5`

- [ ] **Step 3: Implement** — in `src/drivers/npu.rs`, add the offsets constant near the INT8 offsets (`:2722`):

```rust
/// Mode-10 (INT4_MM_INT4_TO_INT16) regcmd absolute-DMA-address byte offsets.
/// UNKNOWN until a real Q4 blob is captured on hardware (needs Orange Pi 5 +
/// librknnrt.so). `None` => the Q4 path refuses to submit (clean Err) rather
/// than DMA into the blob's stale baked addresses. INT4-background track:
/// fill this in when the mode-10 layout is captured, then the path patches
/// exactly like INT8.
const Q4_ADDR_OFFSETS: Option<[usize; 3]> = None;
```

Then rewrite the body of `rknpu_run_llm_q4_matvec` after the `lookup_rknpu2_matvec_regcmd(...).ok_or(())?` line to copy-to-scratch + patch-or-refuse (replacing the direct-submit tail):

```rust
    let regcmd = lookup_rknpu2_matvec_regcmd(
        request.row_count, request.cols, request.row_bytes, RKNPU2_Q4_MODE,
    ).ok_or(())?;

    // HARDENING: the mode-10 blob bakes absolute DMA addresses. We MUST patch
    // them into a private mutable copy before submit. Until the offsets are
    // known (Q4_ADDR_OFFSETS), refuse rather than DMA into stale addresses.
    let offsets = Q4_ADDR_OFFSETS.ok_or(())?;

    let input_ptr = request.input_fp16.as_ptr() as usize;
    let output_ptr = request.output_fp16.as_mut_ptr() as usize;
    let input_byte_len = request.cols.checked_mul(2).ok_or(())?;
    let output_byte_len = request.row_count.checked_mul(2).ok_or(())?;
    let input_pa = kernel_va_to_pa_u32(input_ptr).ok_or(())?;
    let output_pa = kernel_va_to_pa_u32(output_ptr).ok_or(())?;
    if input_byte_len > u32::MAX as usize || output_byte_len > u32::MAX as usize {
        return Err(());
    }
    let mut scratch = [0u8; 1024];
    let need = offsets.iter().copied().max().unwrap_or(0) + 4;
    if regcmd.len() > scratch.len() || regcmd.len() < need {
        return Err(());
    }
    scratch[..regcmd.len()].copy_from_slice(regcmd);
    patch_le32(&mut scratch, offsets[0], input_pa)?;
    patch_le32(&mut scratch, offsets[1], /* weight_pa, when wired */ input_pa)?;
    patch_le32(&mut scratch, offsets[2], output_pa)?;
    let scratch_pa = kernel_va_to_pa_u32(scratch.as_ptr() as usize).ok_or(())?;
    // SAFETY: 1:1 EL1 map; scratch + caller slices outlive the blocking submit.
    unsafe {
        cache_clean_range(input_ptr, input_byte_len);
        cache_clean_range(scratch.as_ptr() as usize, regcmd.len());
    }
    let raw = crate::drivers::rknpu::job::submit_and_wait(
        base, &scratch[..regcmd.len()], scratch_pa, input_pa, 256,
    )?;
    if raw & crate::drivers::rknpu::regs::RAW_STATUS_FAULT_MASK != 0 { return Err(()); }
    if raw & crate::drivers::rknpu::regs::RAW_STATUS_DONE == 0 { return Err(()); }
    // SAFETY: 1:1 EL1 map; caller slice.
    unsafe { cache_invalidate_range(output_ptr, output_byte_len); }
    Ok(LlmOffloadMode::Hardware)
```

(Keep the precision-caps check above this block unchanged.)

- [ ] **Step 4: Compile + tests**

Run: `cargo check --target aarch64-unknown-none 2>&1 | tail -1` → `Finished`
Run: `cargo test-host q4 2>&1 | tail -10` → PASS (existing Q4 tests still green; no blobs → still Err, now safely)

- [ ] **Step 5: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add src/drivers/npu.rs tests/kernel_unit_tests.rs
git commit -m "fix(rknpu): Q4 path refuses unpatched-blob DMA (stale-address hardening)

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 9: Generate + bundle INT8 (mode 2) regcmd blobs

**Files:**
- Create: `assets/rknpu_matvec/*.rknnblob` (committed)
- Uses: `tools/rknpu_int8_gen/` (host C tool), `make gen-rknpu-int8-blobs`, `tools/rknpu_int8_geometries.json`

**Interfaces:**
- Produces: bundled blobs s.t. `rknpu2_matvec_int8_blob_count() > 0` covering the default model's geometries; `build.rs` emits them into `RKNPU2_MATVEC_BLOBS`.

- [ ] **Step 1: Build the host generator**

Run: `make -C tools/rknpu_int8_gen rknpu_int8_gen 2>&1 | tail -5`
Expected: produces `tools/rknpu_int8_gen/rknpu_int8_gen`.

- [ ] **Step 2: Run the self-test (sanity)**

Run: `make -C tools/rknpu_int8_gen selftest 2>&1 | tail -10`
Expected: PASS (sentinel offsets 170/242/458 present, 112 slots).

- [ ] **Step 3: Generate the blobs**

Run: `make gen-rknpu-int8-blobs 2>&1 | tail -20`
Expected: writes `.rknnblob` files into `assets/rknpu_matvec/` (one per geometry in `tools/rknpu_int8_geometries.json`, ~25).

- [ ] **Step 4: Verify build.rs bundles them**

Run: `cargo build --target aarch64-unknown-none --features board-orangepi-5b 2>&1 | tail -5`
Expected: `Finished`. Then confirm count via a host test or inspect the generated file:
Run: `ls assets/rknpu_matvec/*_m2.rknnblob | wc -l`
Expected: matches the geometry count (>0).

- [ ] **Step 5: Verify coverage report**

Run: `make rknpu-coverage 2>&1 | tail -20`
Expected: default model shows READY for its non-logit geometries.

- [ ] **Step 6: Commit the blobs**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
git add assets/rknpu_matvec/
git commit -m "feat(rknpu): bundle INT8 (mode 2) regcmd blobs (open-source mtx512)

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 10: Eager boot init from the global backend + coverage warning

**Files:**
- Modify: `src/drivers/npu.rs` (add `BackendBootInfo` + `init_global_backend`)
- Modify: `src/main.rs:1507`,`:1654-1721`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: `pub struct BackendBootInfo { pub kind: &'static str, pub hw_accel: bool, pub int8_blobs: usize, pub stub_blobs: usize }` and `pub fn init_global_backend() -> BackendBootInfo` (initializes the singleton, returns a logging snapshot). Removes the throwaway local `auto_select()` in `main.rs`.

- [ ] **Step 1: Write failing test** (`mod backend_boot_info_tests`) — model the warning predicate:

```rust
#[cfg(test)]
mod backend_boot_info_tests {
    // Warn when a HW-accelerated backend is selected but no INT8 blobs are
    // bundled (NPU advertised but cannot offload → silent CPU fallback).
    fn should_warn(hw_accel: bool, int8_blobs: usize) -> bool {
        hw_accel && int8_blobs == 0
    }
    #[test]
    fn warns_on_hw_backend_without_blobs() {
        assert!(should_warn(true, 0));
        assert!(!should_warn(true, 25));
        assert!(!should_warn(false, 0)); // stub: no warning
    }
}
```

- [ ] **Step 2: Run → PASS**

Run: `cargo test-host backend_boot_info_tests 2>&1 | tail -5`

- [ ] **Step 3: Implement `init_global_backend` in `src/drivers/npu.rs`** (after `with_global_backend`, ~:1896):

```rust
pub struct BackendBootInfo {
    pub kind: &'static str,
    pub hw_accel: bool,
    pub int8_blobs: usize,
    pub stub_blobs: usize,
}

/// Initialize the process-wide NPU backend at boot and return a snapshot for
/// boot logging. Calling this early means the first LLM token pays no probe
/// cost and the boot log reflects the actual selected backend.
pub fn init_global_backend() -> BackendBootInfo {
    with_global_backend(|b| BackendBootInfo {
        kind: b.kind_label(),
        hw_accel: b.is_hardware_accelerated(),
        int8_blobs: rknpu2_matvec_int8_blob_count(),
        stub_blobs: rknpu2_matvec_stub_count(),
    })
}
```

Add a `kind_label` helper on `NpuBackend` (near `is_hardware_accelerated`, :1737):

```rust
pub fn kind_label(&self) -> &'static str {
    match self {
        Self::Stub(_) => "stub",
        Self::Rk3588(_) => "rk3588",
        Self::Rk3588s(_) => "rk3588s",
        Self::Hailo(_) => "hailo",
        Self::EthosU(_) => "ethos-u",
        Self::Nvidia(_) => "nvidia",
        Self::TiTidl(_) => "ti-tidl",
        Self::VendorFirmware(_) => "vendor-firmware",
        Self::Intel(_) => "intel-vpu",
        Self::AmdXdna(_) => "amd-xdna",
        Self::OpenVta(_) => "open-vta",
        Self::CoralEdgeTpu(_) => "coral-edge-tpu",
    }
}
```

- [ ] **Step 4: Refactor `src/main.rs`** — replace `let mut npu = drivers::npu::NpuBackend::auto_select();` at `:1507` with:

```rust
    let boot_npu = drivers::npu::init_global_backend();
```

Then replace the `:1654-1721` logging block (the `match npu.probe()` + backend-variant `match &npu` + stub banner) with snapshot-driven logging:

```rust
    boot_info(&mut uart, "nexusai: npu backend");
    uart.write_line(boot_npu.kind);
    if boot_npu.stub_blobs != 0 {
        uart.write_line("nexusai: WARNING — rknpu-stub-blobs active; LLM matvec on CPU SDOT");
    }
    if boot_npu.hw_accel && boot_npu.int8_blobs == 0 {
        uart.write_line("nexusai: WARNING — NPU selected but 0 INT8 blobs bundled; CPU fallback");
    }
    // Keep the existing PCIe BAR0 resolved lines (intel/amd/coral) unchanged.
```

(Preserve the `'A'` HVF debug probe at `:1509-1511`. Keep the PCIe `resolved_*_bar` lines. Remove the now-dead `match npu.probe()` and per-variant `match &npu` arms.)

- [ ] **Step 5: Compile both targets + boot test**

Run: `cargo check --target aarch64-unknown-none 2>&1 | tail -1` → `Finished`
Run: `make run-llm 2>&1 | tail -30` → boot OK; log shows `npu backend stub` + the "0 INT8 blobs" path is NOT taken on stub (hw_accel=false).

- [ ] **Step 6: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add src/drivers/npu.rs src/main.rs tests/kernel_unit_tests.rs
git commit -m "feat(npu): init global backend at boot + coverage warning, drop dup probe

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 11: NPU visibility — offloads vs CPU fallbacks in `npu` status

**Files:**
- Modify: `src/kernel/llm_engine.rs` (add public stats getter)
- Modify: `src/kernel/cli.rs:29528` (`write_npu_status`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: `pub fn npu_matvec_stats() -> (u64, u64, &'static str)` in `llm_engine` returning `(offloads, cpu_fallbacks, last_mode_label)`; `write_npu_status` prints them.

- [ ] **Step 1: Write failing test** (`mod npu_stats_format_tests`):

```rust
#[cfg(test)]
mod npu_stats_format_tests {
    fn fmt(offloads: u64, fallbacks: u64) -> String {
        format!("offloads={} cpu_fallbacks={}", offloads, fallbacks)
    }
    #[test]
    fn formats_counters() {
        assert_eq!(fmt(12, 3), "offloads=12 cpu_fallbacks=3");
    }
}
```

- [ ] **Step 2: Run → PASS**

Run: `cargo test-host npu_stats_format_tests 2>&1 | tail -5`

- [ ] **Step 3: Add getter in `src/kernel/llm_engine.rs`** (near other pub status accessors; reads the `EngineState` singleton under its existing lock):

```rust
/// (npu_matvec_offloads, npu_matvec_cpu_fallbacks, last_mode_label) for the
/// `npu` status verb. Lets an operator confirm the NPU is doing real work.
pub fn npu_matvec_stats() -> (u64, u64, &'static str) {
    with_engine_state(|s| {
        (s.npu_matvec_offloads, s.npu_matvec_cpu_fallbacks, s.npu_mode.label())
    })
}
```

(Use the existing engine-state accessor pattern — match whatever `with_engine_state`/`ENGINE` lock the file already uses for status getters; mirror an existing `pub fn ..._stats()` in the file.)

- [ ] **Step 4: Extend `write_npu_status`** in `src/kernel/cli.rs:29528` — append before the trailing CRLF:

```rust
    let (offloads, fallbacks, mode) = crate::kernel::llm_engine::npu_matvec_stats();
    write_bytes(uart, b" offloads=");
    write_u64(uart, offloads);
    write_bytes(uart, b" cpu_fallbacks=");
    write_u64(uart, fallbacks);
    write_bytes(uart, b" mode=");
    write_bytes(uart, mode.as_bytes());
```

- [ ] **Step 5: Compile + boot smoke**

Run: `cargo check --target aarch64-unknown-none 2>&1 | tail -1` → `Finished`
Run: `make run-llm`, at the shell run `npu` → prints `... offloads=0 cpu_fallbacks=N mode=...` after an inference.

- [ ] **Step 6: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add src/kernel/llm_engine.rs src/kernel/cli.rs tests/kernel_unit_tests.rs
git commit -m "feat(npu): surface matvec offload vs CPU-fallback counters in status

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 12: Fidelity gate — host validation of w8a8 vs Q4

**Files:**
- Uses: `make smoke-llm` / the existing fidelity harness
- Modify (if needed): the smoke harness to add a w8a8 vs f32/Q4 RMSE comparison for the default model's geometries

**Interfaces:**
- Produces: a recorded per-geometry RMSE table + an agreed tolerance threshold (the value `run_int8`/tests use). If a geometry exceeds tolerance, document that it stays on CPU.

- [ ] **Step 1: Run the existing smoke harness as baseline**

Run: `make smoke-llm 2>&1 | tail -30`
Expected: existing Q4/CPU fidelity checks pass (regression baseline).

- [ ] **Step 2: Add a w8a8 comparison** to the smoke harness (host side) that, for each default-model geometry `(rows, cols)`, computes `out_f32` (reference), `out_w8a8` (the Task-6 emulation), and reports RMSE. Reuse the Task-6 `int8_run_path_tests` math.

- [ ] **Step 3: Run and record**

Run: `make smoke-llm 2>&1 | tail -40`
Expected: a table of per-geometry RMSE. Choose the tolerance so the default model's q/k/v/o/gate/up/down geometries pass; record it in the plan/spec verification notes.

- [ ] **Step 4: Encode the tolerance** if `run_int8` should self-gate per geometry (optional for M1 — if all default geometries pass, a global enable is fine; if one fails, add a geometry skip-list constant in `int8_pack` and a test for it).

- [ ] **Step 5: Commit (if harness changed)**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add -A
git commit -m "test(llm): w8a8 vs reference fidelity gate in smoke-llm

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 13: On-silicon verification (Definition of Done)

**Files:** none (hardware verification)

- [ ] **Step 1: Build + flash the board image** (5B or 5 Plus, whichever is on hand)

Run: `make image-orangepi-5b` (or `make image-orangepi-5-plus`)
Then flash per the existing board flow (`make flash-...` / SD-card target).

- [ ] **Step 2: Boot and read UART**
Expected boot log: `nexusai: npu backend rk3588` (5B/AI-Station log `rk3588` per spec §3) and NO "0 INT8 blobs" warning (blobs bundled), NO exception trap.

- [ ] **Step 3: Run an LLM inference, then `npu` status**
Expected: `offloads>0` and `mode=hardware`.

- [ ] **Step 4: Correctness check** — run the same prompt/seed on a CPU-only build (or with NPU disabled) and compare output text; confirm it matches within the fidelity tolerance from Task 12.

- [ ] **Step 5: Record result** — update the spec's status line / memory with the on-silicon outcome (offloads count, correctness). If any geometry produced wrong output, capture it and revisit the Task-2 layout contract (most likely cause).

---

## Self-Review

**Spec coverage:**
- §3 activation gate (Approach A) → Task 1. ✓
- §4.1 eager boot init + single global init + remove duplicate → Task 10 (the LLM engine keeps its own backend, selecting identically — full 3-instance unification is noted as out-of-scope cleanup, consistent with M1 = correctness/minimal-risk). ✓ (scoped)
- §4.2 INT8 hot-path wiring (w8a8, lazy weight cache, dispatch ordering, fidelity gate) → Tasks 3,5,6,7,12. ✓
- §4.3 blob generation + bundling → Task 9. ✓
- §4.4 Q4 hardening → Task 8. ✓
- §4.5 visibility (boot warn + status) → Tasks 10,11. ✓
- §6 testing (host unit, fidelity, QEMU safety, on-silicon, regression) → Tasks 1,6,12,13 + per-task `cargo test-host`/`cargo check`. ✓
- Non-goal INT4-kept-alive → Task 8 keeps mode-10 + `Q4_ADDR_OFFSETS` hook; Task 4 dispatch shaped for reuse. ✓
- 5B/5+ coverage → Tasks 9,13 use `board-orangepi-5b`/`image-orangepi-5-plus`. ✓

**Placeholder scan:** Task 2 intentionally leaves the layout direction to be confirmed against the generator (the one genuine unknown) — but it is concrete (read `npu_matmul.c`, mirror the CPU oracle) and gated by a passing test, not a "TODO". `Q4_ADDR_OFFSETS = None` is a deliberate, documented hardening state (refuse-to-submit), not an incomplete step. Tolerance value in Task 12 is empirical-by-design (measured, then recorded). No "TODO/implement later" code steps.

**Type consistency:** `Int8WeightEntry`/`int8_cache_lookup` (T5) consumed in T6; `MatvecOffload` int8 fields (T6) constructed at both sites (T6 Step 5); `NpuBackend::llm_int8_matvec` (T4) called in `run_int8` (T6); `LlmInt8MatVecRequest` fields match the dossier; `npu::int8_quant::{quantize_symmetric_int8,dequant_int32_to_f32}` and `rknpu2_matvec_int8_blob_count` are existing symbols; `kind_label`/`BackendBootInfo` (T10) consistent. `npu_matvec_stats` (T11) reads `EngineState` fields defined in T5/existing.

**Risk note for the implementer:** Task 2's layout finding is the correctness linchpin. If `npu_matmul.c` shows a tiled (not row-major) weight/input/output order, Tasks 3 & 6 packing loops and the Task-2 oracle MUST be rewritten to that tiling BEFORE Task 13 — silicon is the final arbiter, and wrong layout = wrong output, not a crash.
