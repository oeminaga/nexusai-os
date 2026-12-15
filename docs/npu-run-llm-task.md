# Task: Route the on-device LLM's matmuls onto the (now-live) RK3588 NPU

## Mission (one sentence)
Now that the RKNPU2 core is live on the Orange Pi 5B (RK3588S) — `npu int8-selftest`
prints `PASS mismatches=0` — make the on-device LLM actually **offload its per-layer
matmuls to the NPU** (INT8 w8a8) instead of running everything on CPU SDOT, and prove
it on hardware.

## Context you need
- Bare-metal Rust OS, target `aarch64-unknown-none`, boots via `boot/rk3588-skeleton`
  (no ATF/BL31). Build image: `make image-orangepi-5b`. Host tests: `cargo test-host`.
  Bare-metal type-check: `cargo check`.
- The LLM matvec dispatch is `matvec_q4` in `src/kernel/llm_engine.rs` (~line 2097). Order:
  1. if `offload.backend_is_hardware_accelerated()` → `run_int8` (NPU), then `run_q4`;
  2. else parallel CPU SDOT; 3. sequential CPU SDOT; 4. stub emulation; 5. scalar.
  So the NPU path is ALREADY wired — it just needs a hardware backend.
- INT8 matvec → `MatvecOffload::run_int8` (~line 2760) → `npu::rknpu2_run_llm_int8_matvec`
  → `rknpu::job::submit_and_wait`. This path is verified correct (int8-selftest passes).
- Offload counters: `npu_matvec_offloads` / `npu_matvec_cpu_fallbacks` / `npu_mode` on the
  engine state; surfaced by the `npu` CLI verb (search `npu_matvec_stats`, `write_npu_status`).

## The ONE blocker
The LLM engine builds its NPU backend with `npu::NpuBackend::auto_select()`
(`src/kernel/llm_engine.rs` `init()` ~4924, and `get_or_insert_with` ~5492). But
`auto_select` (`src/drivers/npu.rs` ~1557) gates NPU selection behind
`runtime_probe_available` (~1425), which calls `safe_mmio_read` — and that REJECTS any
address ≥ 0x8000_0000, so the NPU base 0xFDAB0000 is rejected and `auto_select` falls
through to `Stub`. With a `Stub` backend, `backend_is_hardware_accelerated()` is false
and `matvec_q4` never tries the NPU. (This guard was added ON PURPOSE earlier because a
DIRECT NPU register read AT BOOT faulted — the NPU bus isn't settled that early. The
`npu int8-selftest` sidesteps it by using a direct `Rk3588sNpu` POST-BOOT.)

## What to implement
### 1. Give the LLM a live NPU backend (post-boot)
Make `auto_select` (or the LLM engine's backend init) select `Rk3588s` on `soc-rk3588`
so the LLM's runtime backend is hardware-accelerated. Two safe options:
- **(preferred)** On `#[cfg(feature = "soc-rk3588")]`, select `NpuBackend::Rk3588s(Rk3588sNpu::new())`
  by the board feature WITHOUT a boot-time MMIO probe (trust the flag; the core is known
  present). The LLM engine's backend init runs POST-BOOT (on first model load/inference),
  where NPU MMIO is safe — so this is fine for the LLM path.
- OR make `runtime_probe_available` do a real (non-`safe_mmio_read`) probe of the NPU base,
  but ONLY guaranteed-post-boot; do NOT let it run during early boot.
CRITICAL: whichever you choose, the **boot NPU smoke** at `src/main.rs` (~line 1780,
`with_global_backend(|npu| npu.submit(...))`) must NOT touch NPU register MMIO at boot —
guard/skip it under `soc-rk3588` (early NPU access faults fatally). NPU use is deferred to
post-boot; the boot smoke is only a diagnostic.

### 2. Confirm INT8 blob geometry coverage for the target model
The NPU only offloads matmuls whose (rows, cols) have a bundled mode-2 regcmd blob.
- Run `make rknpu-coverage` to see per-model coverage against `tools/rknpu_int8_geometries.json`.
- For the model you will test (start with **tinyllama-1.1b** — its 2048-dim layers +
  32000-row lm_head are already listed), confirm all per-layer shapes are covered.
- If any are missing/mis-aligned, add them to `tools/rknpu_int8_geometries.json` (must satisfy
  `cols % 32 == 0`, `rows % 16 == 0`, `rows ≤ 65535`) and run `make gen-rknpu-int8-blobs`.
- Expected on-CPU shapes: the classifier / lm_head with `rows > 65535` (qwen/llama-3.2/gemma/
  medgemma) stays on CPU by design (host generator stores rows as uint16) — that's fine.

### 3. Runtime-quant + gating already handled — verify, don't rebuild
`run_int8` already: quantizes activations to int8 per-call, packs Q4 weights → int8 TILED
(rows/32,cols/32,32,32) with per-row scale, dispatches full-matrix only (row_start==0,
row_count==rows, 32-aligned dims), dequantizes int32→f32. Don't re-implement; just ensure it's
reached (backend is hardware-accelerated) and counts an offload.

## Definition of done (on hardware)
1. Flash `make image-orangepi-5b`, boot Orange Pi 5B, serial console.
2. `npu int8-selftest` → `PASS mismatches=0` (precondition — core live).
3. Load + run: `llm <a short prompt>` with tinyllama-1.1b.
4. `npu` (or the LLM status line) shows **`offloads=` climbing** (≈ 7 matmuls × layers × tokens)
   and `mode` hardware — NOT all `cpu_fallbacks`. Some fallbacks are expected (norms/softmax/
   attention/RoPE never offload; non-aligned shapes fall back).
5. **Correctness:** greedy (temp 0) decode of the same prompt matches the CPU-only build's first
   ~20 tokens (w8a8 introduces tiny rounding; large divergence = a dispatch/quant bug).
6. **Perf:** record tokens/sec NPU vs CPU (compare against a `Stub`/non-soc build). Report the speedup.

## Verify / constraints
- Keep `cargo check` clean and `cargo test-host` green (there are ~38 npu + 23 rknpu host tests).
- Do NOT change the verified submit sequence in `src/drivers/rknpu/job.rs` or the `run_int8`
  packing/quant in `src/drivers/npu.rs` / `src/kernel/llm_engine.rs`.
- NPU register MMIO is only safe POST-BOOT; never add NPU-register access to the early-boot path.
- If offloads stay 0: check (a) the backend is `Rk3588s` not `Stub` (add a one-line log of
  `kind_label()`), (b) the layer shapes match a bundled blob (`npu` shows `int8=N` blobs; run
  `make rknpu-coverage`), (c) `run_int8`'s gates (full-matrix, 32-aligned) aren't rejecting them.

## Primary references
- `src/kernel/llm_engine.rs` (matvec_q4 dispatch, MatvecOffload, run_int8, backend init).
- `src/drivers/npu.rs` (auto_select, runtime_probe_available, is_hardware_accelerated,
  rknpu2_run_llm_int8_matvec, npu_int8_selftest as the working direct-backend reference).
- `tools/rknpu_int8_geometries.json` + `make gen-rknpu-int8-blobs` / `make rknpu-coverage`.
- rockchip-linux/kernel `drivers/rknpu` (submit/completion semantics, already ported).
