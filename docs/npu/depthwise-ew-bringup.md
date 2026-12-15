# NPU depthwise Conv + elementwise (Add/Sub/Mul) — bring-up plan

**Status (2026-10-16): research only, no register code written.** NXGraph ops
15–22 (`docs/npu/nxgraph.md`) run on CPU. This note records what offloading
depthwise Conv2D and elementwise ops to the RK3588 NPU would take, so the work
can start on a board without redoing the survey.

## Why nothing was implemented blind

- The only board-proven NPU primitives are the INT8 mode-2 matmul and (WIP)
  INT4 mode-10/11. NXGraph Conv2D reaches the NPU through *im2col → mode-2
  matvec*, not a hardware conv mode.
- The repo's direct-conv generator (`gen_conv2d_int8`, `npu_matmul.c` ~l.652;
  layouts in `src/drivers/npu.rs` ~l.12362) is labelled **FIRST-GUESS** and
  must pass `npu conv2d-selftest` bit-exact on silicon before use. Depthwise
  would sit on top of that unvalidated base.
- Wrong inner-register programming on this NPU can stall the AXI bus
  (see the "NPU warmup freeze = unpowered core" incident). Unverified
  programming must not be reachable by default.

## Dense direct-conv bring-up — board-proven 2026-10-16 (step 1)

`npu conv2d-selftest` FAILed on the Orange Pi 5B (32692/32768 mismatches,
`first_bad=(0,0,0) expected=18 got=-38`, 55 µs). `npu conv2d-probe` (delta
input / isolated taps / all-ones + centre tap, with runtime regcmd
overrides `r=<reg>:<val>` so no reflash per hypothesis) established:

| Fact | Evidence |
| --- | --- |
| Output: int32 in 16 B atoms, 4 channels/pixel, pixel pitch 16 B, surface (4 ch) = `H·W·16` B | `co` 0→1 shifts one word; `dst_surf_stride=H·W` makes the footprint exactly 8 surfaces |
| Old `dst_surf_stride=(H·W·128)/16` wrote up to 400 KiB into a 128 KiB buffer | 4× poisoned output buffer: `last_written_word=102399` before, 32767 after |
| `CNA_CBUF_CON1` = entries per **row** (`W·Cin/64`=16), not per cube (512) | with 512 only row 0 was right; with 16, rows 0–7 |
| Feature atoms are 16 channels; line stride register unit is 4 B, value `W·4` | with `W·32` only 8 rows read from inside the 32 KiB input buffer (8× pitch); halving it doubled the valid rows |
| Zero input ⇒ zero output in every mode | no stale-memory reads; garbage was out-of-buffer feature reads |

Fixes landed (generator `gen_conv2d_int8`, kernel `conv_*_offset`, blob
regenerated, host test `bundled_conv_blob_registers_match_resolved_layout`
pins the registers): 16-channel feature packing, `line_stride=W·4`,
`surf_stride=W·4·(H/4−1)` (Rocket law), `data_entries=W·Cin/64`,
`dst_surf_stride=H·W`, `feature_grains=52` (Rocket), Rocket weight tile
order (identical for Cin ≤ 32). The selftest now also reports
`overrun_words` and fails on any write past the logical cube.

**Board verdict (`npu conv2d-sweep`, Orange Pi 5B, 2026-10-16):** baseline
**PASS bit-exact, 0 overrun**. `feature_grains` 33 and 52 both PASS (any
value ≥ H; 2 FAILs), the Rocket surface-stride law `W·4·(H/4−1)` is the
only passing value (1024 / 4096 / 0 all FAIL at (0,0,0)), data banks 1 or 2
both PASS, `PAD_CON1=0xffff8080` FAILs (pad value 0 is right for signed
int8). Dense direct conv is therefore **board-proven**; the sweep keeps the
passing alternates as regression witnesses.

## Depthwise — board-proven 2026-10-18 (step 2)

`tools/rknpu_int8_gen --dwconv W H C [K]` emits `dwconv<W>x<H>xc<C>k<K>_m2`
blobs: the proven dense programming for Cin = Cout = C plus exactly the
Rocket depthwise deltas (`rkt_regcmd.c` / `rkt_task.c` / `rkt_coefs.c`),
pinned by the host test `bundled_dwconv_blob_registers_match_rocket_deltas`:

| Register | Delta |
| --- | --- |
| `CNA_CONV_CON1` 0x100C | conv_mode[3:0] = 3 |
| `CNA_WEIGHT_SIZE0/1/2` | one kernel of `K·K·C` bytes, `weight_kernels = 1` |
| `CORE_MISC_CFG` 0x3010 | `DW_EN` (bit 1) |
| `CORE_DATAOUT_SIZE_1`, `DPU_DATA_CUBE_CHANNEL`, `DPU_WDMA_SIZE_0` | channel count doubled to 64 for C ≤ 32 (`ORIG_CHANNEL` = C−1) |
| `DPU_FEATURE_MODE_CFG` 0x400C | conv_mode[4:3] = 3 |
| `DPU_SURFACE_ADD` 0x40C0 | `H·W·16` (dense int32 law ×2) |

Weight layout `dst(c,ky,kx) = (c/64)·K·K·64 + (ky·K+kx)·min(C,64) + c%64`
(`conv_dw_weight_offset`); feature/output layouts unchanged. Kernel:
`npu_dwconv2d_selftest_with` (bit-exact vs `dwconv2d_int8_cpu_ref`,
poisoned 4× output buffer; writes into channels C..2C are reported as
`extra=`, not failures). **Board round 1 (`npu dwconv2d-sweep`, 2026-10-16):** every row FAILs with
the same 28960/32768 mismatches — `(0,0,0)` correct, `(0,0,1)` reads 0 — so
the compute runs but the depthwise weight order and/or output placement
differs from Rocket's int8-output model. Learned: `DW_EN=0` fails
differently (bit is live); Rocket's `size_e=3` **hangs the NPU** (never
re-add); the doubled DPU channel count only wrote 128 KiB of garbage past
the cube (identical mismatches with/without), so the default is now the
un-doubled count + dense `SURFACE_ADD` (clean footprint).

**Probe decode (`npu conv2d-probe … dw`, 2026-10-16):** identity mode gave
`1 2 3 4 0 0 0 0 1 2 3 4 …` (dense: `1 2 3 4 1 2 3 4 …`) and the delta
taps landed at exactly **2× the dense word index** with correct values and
channel order. So in depthwise mode the DPU writes a **32 B pixel atom (8
slots, upper 4 zero)**, surfaces still hold 4 consecutive channels, and
weights/taps/arithmetic were right all along — only the output pitch
differed, which is what Rocket's "doubled channel count / `surfaces_per_row
× 2`" encodes. Fix: `dst_surf_stride = 2·H·W`, `SURFACE_ADD = 2·H·W·8`,
`conv_dw_out_offset = (c/4)·H·W·32 + (h·W+w)·32 + (c%4)·4` (pinned by
`dw_out_offset_is_twice_dense_and_injective` and the dw blob register
test).

**Board round 2 (2026-10-16):** rows 0–15 bit-exact on all channels,
rows 16–31 never written (`first_bad=(0,16,0)` = poison, mismatches =
exactly half): the DPU emits `H·W × 16 B` per surface regardless of the
32 B pitch. The `ch=64` row wrote exactly the missing 128 KiB as `extra`.
Resolution = Rocket literally: **double the DPU channel count** (16
surfaces) and keep the surface stride at `H·W` — surfaces 2k / 2k+1 tile
channel group k's two row halves 16 KiB apart, which is the contiguous
32 B-pitch cube `conv_dw_out_offset` already assumes. Blob now bakes
`CORE/DPU channels = 63`, `dst_surf_stride = H·W`, `SURFACE_ADD = 2·H·W·8`.

**Board round 3 (2026-10-17, DigiCyst):** the surface-pairing model was
wrong. Baseline FAILed worse (30376/32768; `first_bad=(0,16,0)` but
`got=-28` ≠ poison — the upper rows were now written with *somebody
else's* data), both cube-doubling alternates **hung the DPU** (3 s
DISPATCH-ERR; same class as `size_e=3`, never re-add). The delta probe
(`npu conv2d-probe 0 20 0 0 dw`) decoded the real law: the tap response
for channel 0 landed at byte 262144 + 3072 with the exact rows-16..31
32 B-atom layout (values 8,7 / 5,4 / 2,1 = h=19,20,21), and
`got=-28` at `(0,16,0)` is numerically exactly channel 4's `out(0,0)`.
So the doubled-channel engine runs **two sweeps of C/4 surfaces**: sweep 1
= rows 0..15 of groups 0..7 packed contiguously at `dst_surf_stride`
(16 KiB), sweep 2 = rows 16..31 of groups 0..7 starting at
`base + SURFACE_ADD` (256 KiB in that blob — hence the 128 KiB hole).
`SURFACE_ADD` is the sweep-2 **base offset**, and the contiguous-cube
value is the sweep-1 span `(C/4)·(H/2)·W·32` = 128 KiB — the dense blob's
own 0x40C0. Fix landed 2026-10-18: blob regenerated with the halved
SURFACE_ADD (register pin updated), `conv_dw_out_offset` reads the
two-sweep layout, sweep table reduced to the baseline witness.

**Board round 4 (2026-10-18, DigiCyst):** `npu dwconv2d-sweep` →
`baseline PASS mismatches=0 overrun=0 extra=0, 227 µs`. Depthwise direct
conv is **board-proven bit-exact** at the bundled 32×32×C32 k3 geometry
(weight order `conv_dw_weight_offset`, feature packing, and the two-sweep
output layout all validated at once by the full-vector compare). Per the
order below, the next step is gating an actual NXGraph depthwise dispatch
behind an opt-in feature + this selftest, with CPU fallback on any
mismatch/timeout — then fused elementwise add, then a MobileNet-class
measurement to decide if any of it is worth the NPU round-trip.

## Open reference: Mesa "Rocket" (MIT)

`src/gallium/drivers/rocket/` in Mesa (gitlab.freedesktop.org/mesa/mesa) has
a complete regcmd generator for conv, depthwise and fused elementwise add on
this NPU family. Files: `rkt_regcmd.c` (register stream), `rkt_task.c`
(CBUF bank budgeting and task splitting), `rkt_coefs.c` (weight and bias
layout). It is MIT-licensed, unlike the vendored GPL-3 mtx512 generator.

What depthwise changes in `rkt_regcmd.c`:

| Register / field | Depthwise value |
| --- | --- |
| `CNA_CONV_CON1.CONV_MODE` | 3 |
| `CORE_MISC_CFG.DW_EN` | 1 (with `QD_EN`) |
| `DPU_FEATURE_MODE_CFG.CONV_MODE` | 3 |
| `DPU_RDMA_FEATURE_MODE_CFG.CONV_MODE` | 3 |
| `DPU_BS_OW_CFG.SIZE_E_{0,1,2}` | 3 (dense: 1) |
| `weights_kernels` | 1 |
| output channels | aligned to 64 (doubled first when ≤ 32) |
| weight repack | `input_channel_groups = 2 × WEIGHT_ATOMIC_SIZE` |
| `surfaces_per_row` | ×2 |

Elementwise add is fused into the DPU: `DPU_EW_CFG` (ALU algo 2, op source 1),
`EW_CVT_{OFFSET,SCALE}`, and the RDMA `EW_BASE_ADDR` / `EW_SURF_STRIDE` /
`ERDMA_CFG` registers.

## Gaps versus our flow (must be designed, not copied)

1. **Quantization.** Rocket is asymmetric uint8 (zero points, int32 biases with
   zero-point correction, `OUT_CVT_{OFFSET,SCALE,SHIFT}` requant to int8, and a
   hard-coded list of weight scales that need `truncate_bits=1`). NXGraph is
   symmetric W8A8 with f32 activations, per-row weight scales, and int32
   accumulators dequantized on CPU. A depthwise path needs its own choice:
   int32 output (like mode 2) vs requantized int8.
2. **Layout.** Feature maps are NHWC-in-atomics (C2 = 16 channel groups), with
   `input_line_stride` / `surface_stride` rules and special cases keyed on
   specific widths (8, 40, 80). Needs a layout converter with a CPU oracle.
3. **Task splitting.** CBUF has 12 banks; `rkt_split_tasks` slices rows when a
   layer does not fit. A first version should refuse (CPU fallback) anything
   that needs more than one task.
4. **Build model.** Our regcmds are host-generated template blobs with
   sentinel addresses patched at runtime and baked via `build.rs`. A depthwise
   generator would be a new function next to `gen_conv2d_int8_regcmd` in
   `tools/rknpu_int8_gen`.

## Suggested order (needs the Orange Pi 5B)

1. Run `npu conv2d-selftest` and fix/validate dense direct conv first.
2. Add `gen_dwconv_int8_regcmd` (single task only; refuse otherwise) plus a
   board selftest using the constant-activation trick from the INT4 work, and
   compare against `OP_DWCONV2D`'s CPU result bit-for-bit.
3. Gate dispatch behind an opt-in Cargo feature and the boot selftest; any
   mismatch or timeout falls back to the CPU executor.
4. Only then consider fused elementwise add (needs the RDMA EW path).
5. Measure a MobileNet-class model first: if CPU depthwise is not the
   bottleneck, skip 2–4.

Sigmoid/Tanh/Clip/Pad/Slice have no sensible NPU mapping worth the risk (LUT
programming for activations; Pad/Slice are memory moves).
