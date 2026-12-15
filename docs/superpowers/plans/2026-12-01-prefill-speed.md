# Prefill speed on the Orange Pi 5B (2026-12-01)

## Measured starting point (board, Qwen2.5-1.5B, int8-twin CPU prefill)

| Prompt | `prefill-cpu` | Prefill |
|---|---|---|
| 104 tokens | on (int8-twin, whole-layer tiles) | 31.9 tok/s |
| 93 tokens | on | 32.9 tok/s |
| 100 tokens | off (NPU M=1) | 22.6 tok/s |

Published references on RK3588: RKLLM ~200-290 tok/s (NPU, W8A8);
llama.cpp ~55 tok/s (CPU, Q4_K_M, 1,024-token prompt).

## Why it is slow

Weights are already read once per layer for the whole prompt
(`int8_gemm.rs` whole-layer tiles), and the DSU bus clock is already raised
at boot (`cpu_boost.rs`).  The cost is compute efficiency: 104 tokens x
~1.5 G MAC in 3.26 s = ~47 GMAC/s across the pool, about a fifth of the
A76 SDOT peak.  The inner loop of `gemm_native_sdot` did 2 activation
loads + a `vaddvq` reduction + a stack accumulator update for every 2
SDOTs.

## Steps

1. **Register-blocked 4x4 SDOT microkernel** (this branch): 4 rows of one
   native row group x 4 tokens, 16 int32x4 accumulators kept across all
   K-tiles, one reduction per output.  Exact i32 sums, so bit-identical to
   the old kernel and the NPU M=1 family.  Host (Apple M-series, one core,
   8960x1536, m=104): 77.9 -> 190.3 GMAC/s (2.4x).
   Gate: `int8_gemm_tests` incl. `sdot_microkernel_windows_match_scalar`.
2. **Board measurement**: flash, then `llm infer` with a ~100-token prompt,
   `llm prefill-cpu on`; expect a large gain only if the GEMM dominated.
   Record the stage split if it does not.
3. **Next suspects if (2) is short of ~2x**: serial per-token steps in the
   tile (norms, RoPE, KV write), attention, pool fan-out granularity on 8
   heterogeneous cores (A55 rows lag A76 rows).
4. **NPU batched prefill (RKLLM class)**: needs a vendor regcmd capture
   (`docs/npu/BATCHED_PREFILL_GEMM.md`); separate project.
