# RKNPU2 INT4 (type-10) capture runbook

Board procedure to capture a **working** int4 regcmd from the vendor
`librknnrt.so` and read off the decode-register programming DigiCyst is
missing. This is the concrete next step after on-silicon guessing was
exhausted (see [int4-decode-reverse-engineering.md](int4-decode-reverse-engineering.md)):
both `proc_precision` and `conv_mode` were refuted as the int4 selector, and
static RE showed librknnrt is a 5.5 MB compiler backend whose register offsets
are computed, not greppable — so we capture the bytes the vendor emits rather
than read how it computes them.

## Why type 10 specifically

`RKNN_INT4_MM_INT4_TO_INT16` (matmul type 10) is the int4 mode librknnrt's
**public matmul API accepts at create** (types 11/15 W4A8 are rejected at
create, rc=-5). Prior board work got `rknn_matmul_set_io_mem(B)` failing with
"Unsupport type bits 0" — that is a *missing quant config*, not a hardware
limit. Static RE of `rknn_matmul_set_quant_params` gives the exact recipe:

> "only support per layer quant type in current, scale_len and zp_len must 1"
> "zp: %d is unsupport, only support zp set 0 in current"

So: **per-layer quant, `scale_len==1`, `zp==0` → signed int4.** Supply that and
a type-10 run should succeed, emitting a real int4 regcmd with the decode
registers correctly programmed. The int4-weight native layout (`N/64,K/32`) and
CNA decode are shared across all int4-weight modes, so a type-10 capture is
directly informative for the W4A8 (mode-11) path DigiCyst uses.

**Also capture M>1 (batched prefill GEMM) — added 2026-10-07.**  The
`tools/rknpu_int8_gen` open-source generator's M>1 extension is
board-proven DEAD (docs/npu/BATCHED_PREFILL_GEMM.md "What the board runs
proved"): its baked m>1 DPU strides write 16-B atoms at 64-B pitch
(~1/4 of the output cube, aliased), the vendor formulas were never
exercised at m>1 upstream, and no {input×output×weight} packing family
fits the board dumps offline.  The correct batched regcmd encoding must
come from a vendor capture: while running this runbook's capture session,
ALSO create a **type-2 (`RKNN_INT8_MM_INT8_TO_INT32`) matmul with M=4 or
M=8** (K=N=64 suffices — the `64x64x64_b8` selftest geometry) and capture
its regcmd the same way.  From it we read off the CNA input cube
(`datain_height`, DMA line/surf strides) and DPU output strides
(`DST_SURF_STRIDE`, `SURFACE_ADD`) that REAL vendor programming uses at
M>1 — one capture serves both the mode-8 fp16 question and the prefill
GEMM.  Then encode the packing in `src/drivers/npu.rs`
(`Int8BatchedLayout` + the two index helpers), regenerate the selftest's
expected map, and `npu int8-batched-selftest 8` is the acceptance gate
before `npu prefill-batch` may arm (toggle stays default-OFF meanwhile).

## Prerequisites

- **RK3588/RK3588S board** (Orange Pi 5B) on Ubuntu/Armbian with the vendor
  `librknnrt.so` reachable (rknpu2 runtime or rknn-toolkit2).
- **Kernel headers matching the *running* kernel** — the kprobe module must be
  built against the exact kernel it loads into. This is the real gate: on the
  Armbian nightly (26.8.0-trunk) headers were unpublished; the fix is the
  bake-swap to a kernel whose headers ship in apt (26.5.1 vendor — both debs in
  apt.armbian.com, staged at `.state/headers-vendor-rk35xx-26.5.1.deb`). Do the
  swap first; without a header/kernel match the `.ko` won't load.
- `sudo apt install build-essential linux-headers-$(uname -r) python3`
- `CONFIG_KPROBES=y` (default on Radxa/Armbian images).
- The on-board `rknn_matmul_api.h` (from the rknpu2 runtime include dir) — you
  will **verify the `rknn_quant_params` struct layout against it** before
  trusting the harness patch below.

## Step 1 — verify the harness int4 config

`tools/rknpu_compile_matvec.py` **now implements int4 support** (gated to
`INT4_WEIGHT_MODES = {7,8,10,11,12,15}`, so the working int8 path is untouched):
for int4 modes it sets `B_layout=1` (native) and calls
`rknn_matmul_set_quant_params` with a per-layer scale (`scale_len=1`) and `zp=0`
before `set_io_mem`. The only thing left to confirm on the board is the ctypes
struct layout (§1a) — everything else is done. The reference patch is retained
below for context and in case you need to adapt it.

### 1a. Verify the struct first (required)

Open the on-board `rknn_matmul_api.h` and confirm `rknn_quant_params`. As of
rknn-toolkit2 it is (field order/padding MUST match — a mismatched ctypes struct
silently corrupts the call):

```c
typedef struct rknn_quant_params {
    char     name[RKNN_MAX_NAME_LEN];  // 256
    float   *scale;
    int32_t  scale_len;
    int32_t *zp;
    int32_t  zp_len;
} rknn_quant_params;
```

If your header differs, adjust the ctypes mirror below to match exactly.

### 1b. Harness patch

```python
# --- add near the other ctypes structs ---
class RknnQuantParams(ctypes.Structure):
    # VERIFY against the on-board rknn_matmul_api.h before trusting (§1a).
    _fields_ = [
        ("name", c_char * RKNN_MAX_NAME_LEN),
        ("scale", POINTER(c_float)),
        ("scale_len", c_int32),
        ("zp", POINTER(c_int32)),
        ("zp_len", c_int32),
    ]

# int4-WEIGHT modes: native B layout + a per-layer quant config are required.
INT4_WEIGHT_MODES = frozenset({7, 8, 10, 11, 12, 15})

# --- in make_api(), add to the bound-symbols dict ---
    "set_quant_params": bind(
        "rknn_matmul_set_quant_params",
        c_int32,
        [c_uint64, POINTER(RknnQuantParams)],
    ),

# --- in compile_one(), replace the B_layout/group_size block ---
    if mode in INT4_WEIGHT_MODES:
        info.B_layout = 1        # native (N/64,K/32) — required; B_layout=0
                                 # is the "Unsupport type bits 0" cause
        info.B_quant_type = 0    # per-layer (runtime rejects per-channel/group)
        info.group_size = 0      # per-layer → no grouping
    else:
        info.B_layout = 0
        info.B_quant_type = 0
        info.group_size = 0

# --- in compile_one(), AFTER create succeeds, BEFORE the set_io_mem loop ---
    if mode in INT4_WEIGHT_MODES:
        qp = RknnQuantParams()
        qp.name = b"B"                       # the weight tensor
        one_scale = (c_float * 1)(1.0)        # per-layer scale, len 1
        one_zp = (c_int32 * 1)(0)             # zp MUST be 0 (symmetric int4)
        qp.scale = one_scale
        qp.scale_len = 1
        qp.zp = one_zp
        qp.zp_len = 1
        rc = api["set_quant_params"](ctx.value, ctypes.byref(qp))
        if rc != 0:
            raise RuntimeError(
                f"rknn_matmul_set_quant_params failed: rc={rc} "
                f"(mode={mode_name}) — check struct layout §1a and that the "
                f"runtime supports type-10 quant on this platform"
            )
```

Note: the captured regcmd encodes *addresses/strides*, not weight values, so the
placeholder buffers stay zeroed — the scale/zp only need to satisfy the API gate,
not be numerically meaningful, for the regcmd to be emitted.

## Step 2 — run the capture

Use the existing orchestrator, which builds the kprobe module, runs the harness
twice (different buffer allocations), snapshots each regcmd via debugfs, and
diffs the two passes to locate the baked DMA addresses:

```sh
sudo RKNPU_MODE=10 tools/rknpu_capture_int4.sh
```

Per geometry it writes `assets/rknpu_matvec/<R>x<C>x<B>_m10.rknnblob` (template)
and `<...>_m10.offsets` (`in wt out` patch offsets). Start with the smallest
geometry to fail fast.

If `set_io_mem` still rejects type 10 after the patch, the platform's matmul API
genuinely doesn't expose int4 matmul — fall back to capturing a **conv** int4
op via the full RKNN model runtime (build a 1×1-conv int4 `.rknn`, run it under
the same kprobe), which shares the same CNA decode path.

## Step 3 — read off the decode registers

Decode the captured mode-10 regcmd into `(offset, value)` writes and diff
against an int8 (mode-2) capture of the same geometry. Work the checklist from
[int4-decode-reverse-engineering.md](int4-decode-reverse-engineering.md) §5c:

1. **Is `0x1100` (DCOMP_CTRL) written non-zero?** This is the pivotal question.
   - Yes → DCOMP *is* the int4 nibble expander; capture `DCOMP_REGNUM`,
     `DCOMP_ADDR0`, and the 16 `DCOMP_AMOUNT` values and replicate them (the
     earlier board faults were misprogramming, not the wrong unit).
   - No → the selector is an unmapped field of `CNA_CONV_CON1` (0x100C); diff
     the full 32-bit CON1 value int4-vs-int8 — the differing bits above [9:0]
     are the weight-precision field the open RE never mapped.
2. Record `0x100C` (full word), `0x1030`/`0x1034` (weight_bytes vs the int8
   baseline — expect ~half), and inspect the captured **weight buffer** dump for
   the exact nibble packing (confirm signed int4, `N/64,K/32` tiling).

## Step 4 — bake and dispatch

`scp assets/rknpu_matvec/*_m10.*` back to the dev host; `build.rs` bakes the
blob + `.offsets` sidecar; the engine's fail-closed int4 dispatch activates
(it only dispatches blobs that carry patch offsets). Then, separately, fold the
discovered register value(s) into DigiCyst's own `gen_matmul_int4` generator so
the direct-regcmd W4A8 (mode-11) path decodes correctly without needing a
captured blob per geometry — verify bit-exact via `npu int4-selftest`.

## Troubleshooting

- **`.ko` won't load / symbol mismatch**: kernel/headers don't match. Rebuild on
  the running kernel or complete the 26.5.1 bake-swap. This is the most common
  failure and the reason the kprobe path had been stalled.
- **Capture empty**: confirm `/sys/kernel/debug/rknpu_capture/` exists after
  insmod and that the harness marker file path matches `RKNPU_CAPTURE_MARKER`.
- **Do not use the userspace LD_PRELOAD shim for this** — prior sessions proved
  the regcmd BO isn't reachable from userspace on this stack; the shim is a
  best-effort fallback only. The kprobe is the ground-truth path here.

## Step 5 — W4A16 (RKLLM full-model) capture — added 2026-10-09

The matmul API covers type 10, but the vendor's *production* LLM path is
**W4A16 groupwise** (fp16 activations × int4 weights + per-group scales —
e.g. `DeepSeek-R1-Distill-Qwen-1.5B_W4A16G128.rkllm`, measured ~10.5 tok/s
on RK3588-class silicon in the vendor ecosystem). That is DigiCyst's "mode-8"
endgame target, and it answers three open questions at once: the fp16×int4
precision programming, the multitask weight-stream structure, and the sticky
DPU continuation state our 2-task replication hangs on (2026-10-07 board:
gen-2task fails at the readout task, int_raw=0xc000007e).

1. **Model**: on an x86_64 Linux PC install `rkllm-toolkit` (from
   airockchip/rknn-llm) and convert a small model to W4A16
   (`rkllm.build(..., quantized_dtype='w4a16', quantized_algorithm='grq',
   group_size=128)` — GRQ is their int4 algorithm, per the rknn-llm
   changelog). Qwen2.5-0.5B or the 1.5B both work; smaller converts faster.
   The output is a single `.rkllm` file.
2. **Board run**: copy the `.rkllm` + `librkllmrt.so` + the rkllm demo to
   the capture board (same Armbian/headers setup as above). Start the kprobe
   module FIRST, then run one short inference (a few tokens suffice).
3. **Capture volume warning**: a full model submits *hundreds* of regcmds
   (one per layer per projection). The capture module's buffer is finite —
   snapshot only the first N submits (or one layer's worth), or raise the
   buffer; the per-shape repetition means a handful of tasks covers every
   unique program (wqkv/wo/gate-up/down/classifier × the K-chunk splits).
4. **Read-off**: decode with `tools/rknpu_decode_regcmd.py` (+ `--tasklens`)
   and diff against our generated mode-10/int8 regcmds. Checklist:
   `CNA_CONV_CON1`/`CORE_MISC_CFG`/`DPU_DATA_FORMAT` precision fields
   (fp16-in × int4-weight is the answer we lack), the weight-buffer dump
   layout (groupwise scale trailer placement — our vendor capture shows
   +4 B per 32-group), task structure (CNA-only accumulate chunks + single
   readout), and whatever sticky DPU state precedes the readout task.
5. **Landing path** (all already in-tree since 2026-10-06/07): drop the
   captures into `assets/rknpu_matvec/` with `.tasklens`/`.offsets`
   sidecars → `npu bench-capture` A/Bs them against our generated blobs →
   port the deltas into `src/drivers/rknpu/int4_gen.rs` / the q4 fp16
   dispatch (`rknpu_run_llm_q4_matvec`, weight-PA plumbed 2026-10-06) →
   bit-exact gates: `npu int4-native-bitexact`, then decode A/B on a fixed
   prompt.
