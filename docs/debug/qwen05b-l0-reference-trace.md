# Qwen2.5-0.5B: NPU blob correctness + layer-0 reference trace

## RUN THIS FIRST — `npu int8-sweep` (no rebuild needed)

Board 2026-08-25 `llm status` with the 0.5B loaded:

    LLM matvec npu=97 par_sdot=0 sdot=0 scalar=0
    LLM qkv_fused attempts=24 hits=24 no_blob=0 dispatch_fail=0
    LLM ffn_fused attempts=24 hits=24 no_blob=0 dispatch_fail=0

97 = 24 fused-QKV + 24 fused-gate/up + 24 o_proj + 24 down_proj + 1
classifier: EVERY matvec runs on the 896-column blobs generated
2026-08-23, with zero CPU fallback.  The arithmetic those blobs are
supposed to implement is verified coherent in the host reference, so a
bit-exact NPU-vs-CPU check on each geometry is the direct test:

    npu int8-sweep

It runs the bit-exact selftest over every bundled mode-2 geometry.  The
896-column entries are the new ones and the prime suspects:

    1152x896   fused QKV (896 + 128 + 128)
    4864x896   gate/up (fused dispatches this twice: 9728 = 2 x 4864)
    896x4864   down-proj
    896x896    q_proj / o_proj
    128x896    k/v single
    8192x896 + 4480x896   classifier chunks (151936 = 18x8192 + 4480)

Any 896-column geometry reporting FAIL or DISPATCH-ERR names the broken
blob and ends the hunt.  If ALL of them PASS, the blobs compute correctly
in isolation and the fault is in how the engine COMBINES them (fused
split offsets, chunk stride, accumulation) — capture the layer-0 trace
below to localize that.

---

# Layer-0 reference trace (host, from the pack's own bytes)

Generated from `.state/qwen25_05b.nxllm` by a numpy reference forward pass
(not from the GGUF — these are the exact bytes the kernel loads).  Use to
localize the 0.5B degeneracy: the FIRST trace line that disagrees with the
board names the broken operation.

## How to capture the board side

    make flash LLM_BOARD_FEATURE=board-orangepi-5b,single_core,mali-csf,board-local-llm,llm-runtime,agent-control,npu-high-dram-model-heap,llm-trace

(The Makefile now `export`s LLM_BOARD_FEATURE.  Without that export the
override never reached the sub-make that scripts/flash.sh runs, so the
image built WITHOUT llm-trace and produced no trace lines at all — verify
the build printed the feature list before flashing.)

**`llm infer` runs the PRIMARY slot.**  Since the primary is the 1.5B
again, the 0.5B must be made primary first or the trace captures the WRONG
MODEL:

    llm model select 1     # slot 1 = 0.5B, auto-registered at boot
    llm open selected      # expect: family=qwen2.5-0.5b-instruct-q4
    llm status             # confirm the 0.5B is loaded before tracing

then:

    npu offload on         # THE TARGET PATH — the planner slot exists for
                           # NPU-speed planning; a CPU-only fix is useless
    llm infer raw 1 hello

`raw` skips chat templating so position 0 is a plain token.  Traces fire
only at `pos == 0 && layer == 0`, so ONE token is enough.

Then, if time allows, capture the same trace with `npu offload off`.  That
second run is diagnostic leverage, not the goal: the degeneracy reproduces
on BOTH paths, so
  - if NPU and CPU diverge from the reference at the SAME line, the bug is
    in shared code (int8 staging, RoPE table, GQA mapping) and fixing it
    fixes the NPU too;
  - if they diverge at DIFFERENT lines, there are two bugs, and the NPU one
    is the one that matters for shipping.
Either way the fix lands on the NPU path.

## Which token fired

Match the kernel's `embed[0..8]` line against this table (the tokenizer may
prepend BOS, in which case pos 0 is <|endoftext|>, not 'hello'):

    id  14990 'hello'          : -0.006165 +0.006165 -0.009247 +0.003082 -0.006165 +0.003082 -0.006165 +0.003082
    id 151643 <|endoftext|> BOS: -0.000000 +0.007202 +0.007202 +0.028809 -0.000000 -0.036011 -0.007202 -0.028809
    id 151644 <|im_start|>     : -0.000000 -0.007935 +0.007935 -0.000000 -0.007935 +0.003967 -0.007935 +0.011902
    id   9707 'Hello'          : -0.023178 +0.006622 -0.009933 +0.013245 -0.003311 -0.003311 -0.013245 +0.003311

The values below are for **token 14990 ('hello') at pos 0**.  If the board
shows a different `embed` line, say so and a matching reference will be
regenerated for that token.

## Reference values (token 14990, pos 0, layer 0)

    [trace] embed[0..8]: -0.006165 +0.006165 -0.009247 +0.003082 -0.006165 +0.003082 -0.006165 +0.003082
    [trace] L0 pre-att_rms x[0..8]: -0.006165 +0.006165 -0.009247 +0.003082 -0.006165 +0.003082 -0.006165 +0.003082
    [trace] L0 att_rms_weight[0..8]: -0.082947 +0.079468 -0.064209 +0.120056 -0.075317 +0.079407 -0.074219 -0.056793
    [trace] L0 post-att_rms xb[0..8]: +0.035607 +0.034114 +0.041345 +0.025769 +0.032332 +0.017044 +0.031861 -0.012190
    [trace] L0 wq*xb q[0..8]: -0.014660 +0.004376 -0.028571 +0.004632 -0.041588 -0.038780 +0.151666 -0.126194
    [trace] L0 post-rope q[0..8]: -0.029613 +0.060773 -0.003058 +0.126214 -0.145103 +0.142861 +0.015924 -0.434788
    [trace] L0 post-rope k[0..8]: -8.278967 +6.843276 -3.085847 +9.034719 -6.267541 +3.998374 +0.803607 -6.544278
    [trace] L0 attention-output xb[0..8]: +0.007890 -0.021927 -0.041560 -0.010584 -0.000655 -0.014451 +0.012469 -0.005592
    [trace] L0 wo*attout xb2[0..8]: -0.010834 +0.011404 -0.003465 +0.004324 +0.005661 -0.004144 -0.005690 -0.003140
    [trace] L0 post-attn-residual x[0..8]: -0.016998 +0.017568 -0.012712 +0.007407 -0.000503 -0.001062 -0.011855 -0.000058
    [trace] L0 post-ffn_rms xb[0..8]: -1.053588 +1.172127 -0.799489 +0.518261 -0.032696 -0.069403 -0.810564 -0.003654
    [trace] L0 post-activation hb[0..8]: -0.006307 +0.019843 -0.117044 +0.105162 +0.043794 +0.019160 +0.339901 +0.139486
    [trace] L0 w2*hb xb2[0..8]: +0.153904 +0.011045 +0.457697 -0.083066 -0.105795 +0.058971 -0.189099 +0.258184
    [trace] L0 end-of-layer x[0..8]: +0.136906 +0.028613 +0.444985 -0.075659 -0.106298 +0.057909 -0.200954 +0.258126

## Reading the diff

Conventions that matter when comparing:
- `L0 wq*xb q` is traced BEFORE the Qwen q/k/v bias add (kernel order), so
  the reference above is also pre-bias.
- At pos 0 the softmax is over a single key, so `attention-output` is just
  V — any disagreement there is the V projection or the head/GQA mapping,
  NOT the softmax.
- `post-rope k` is large (|k| ~ 8) because Qwen's K bias is large; that is
  expected, not an overflow.
- Tolerance: int8 weight/activation quantization makes the kernel differ by
  a few percent legitimately. Look for a line that changes CHARACTER —
  sign flips, zeros, wildly different magnitude — not small deltas.

## What is already ruled out (do not re-litigate)

The pack is byte-verified correct and the kernel's own W8A8 scheme
reproduces coherent text in the reference — see
memory `classifier-q4-degrades-small-models.md`. The remaining suspects are
kernel-only: int8 staging TILED layout, fused QKV / gate-up splits, KV
cache precision, and the cos/sin RoPE table approximations, at the geometry
dim=896 / kv_dim=128 / heads=14.
