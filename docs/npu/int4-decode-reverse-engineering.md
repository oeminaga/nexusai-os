# RKNPU2 INT4 decode — reverse-engineering reference

Status: 2026-07-12. Off-board reference + plan. The blocker is **how librknnrt
programs the CNA so weight bytes are read as two int4 nibbles instead of one
int8**. The register *addresses* are already known (mtx512 RE, mirrored in
`tools/rknpu_int8_gen/vendor/npu_hw.h`); what is unknown is the *programming
semantics* — which fields, which values, in which order — because librknnrt
builds the regcmd as an opaque blob and the kernel just DMAs it.

This document is the Rosetta stone (RKNPU registers ↔ NVDLA, from which the
RKNPU IP is derived) plus the decisive experiment that resolves the open
question. Read it before the next on-board session.

---

## 1. The one thing to internalise: two different subsystems

The RK3588 NPU is a close derivative of NVIDIA's open-source **NVDLA**. NVDLA's
docs and headers are public, and they draw a hard line that the RKNPU register
names blur:

- **Datatype / precision** — selected by NVDLA's `D_MISC_CFG` register
  ("convolution mode, precision, weight reuse, data reuse"). This is what makes
  a MAC lane treat its operand as int8 vs int16 vs fp16. On RKNPU this is the
  **CNA conv/precision field at `0x100C`** (`conv_mode`, `in_precision`,
  `proc_precision`). INT4 is a **datatype**, per NVDLA docs — *not* compression.

- **Weight compression** — a *separate* sparse-weight subsystem: `D_WEIGHT_FORMAT`
  (compressed or not) plus three side structures the hardware fetches —
  **weight data**, **WMB** (Weight Mask Buffer), **WGS** (Weight Group Size) —
  addressed by `D_WEIGHT_ADDR`, `D_WMB_ADDR`, `D_WGS_ADDR`, sized by `D_WMB_BYTES`.
  On RKNPU this is the **DCOMP block at `0x1100`** (`CNA_DCOMP_CTRL`,
  `CNA_DCOMP_REGNUM`, `CNA_DCOMP_ADDR0`, and **16** `CNA_DCOMP_AMOUNT0..15`).

The tell that DCOMP == NVDLA compression, not int4: NVDLA's CBUF has **16 banks**
and compressed weights carry a per-region size table; RKNPU exposes exactly
**16** `DCOMP_AMOUNT` registers. That is the compressed-weight-per-bank byte-count
table, not a nibble-unpacking control.

### Consequence

**Enabling DCOMP to get int4 is very likely the wrong lever.** Turning on the
sparse-compression engine without valid WMB/WGS structures (which a plain int4
weight tensor does not have) is a coherent explanation for why every DCOMP-enable
attempt **faults the CNA**: the engine tries to fetch a mask buffer that isn't
there, or the per-bank AMOUNT table doesn't match the DMA it's told to run.

If that's right, int4 decode should come from the **precision datatype field**
(`0x100C`) plus a **weight byte-count that reflects the packed size**, with DCOMP
left *off* — exactly how the vendor almost certainly does it. Section 5 is the
experiment that confirms or kills this.

---

## 2. Register cross-map (RKNPU ↔ NVDLA)

| RKNPU reg (addr)                         | NVDLA analogue            | Role | Relevant to int4? |
|------------------------------------------|---------------------------|------|-------------------|
| `CNA_..._CON @ 0x100C` (conv_mode, in_precision, proc_precision) | `CDMA/CMAC D_MISC_CFG` | Conv mode + **datatype/precision** | **Yes — primary suspect** |
| `weight_bytes @ 0x1030`, `weight_bytes_per_kernel @ 0x1034` | weight size in `D_WEIGHT` path | Bytes the CNA fetches per weight tile/kernel | **Yes — must halve for packed int4** |
| `weight_width/height/kernels @ 0x1038`   | weight cube dims          | Logical weight geometry | Maybe (layout) |
| `weight_bank/data_bank @ 0x1040`, `data_entries @ 0x1044` | `D_BANK` (data+weight banks in CBUF) | CBUF bank split | Maybe (packed size changes fit) |
| `cvt_type/cvt_bypass @ 0x104C`, `cvt_scale* @ 0x1050..105C` | CSC input converter | Per-operand scale/convert | Maybe (W4A8 dequant) |
| `CNA_DCOMP_CTRL @ 0x1100`                 | `D_WEIGHT_FORMAT`         | **Sparse compression enable** | **Probably NOT — faults** |
| `CNA_DCOMP_REGNUM @ 0x1104`              | compression region count  | # of compressed regions | Compression only |
| `CNA_DCOMP_ADDR0 @ 0x1110`               | `D_WEIGHT_ADDR` (+WMB/WGS) | Compressed weight base | Compression only |
| `CNA_DCOMP_AMOUNT0..15 @ 0x1140..117C`   | per-bank compressed sizes (16 banks) | Bytes per compressed region | Compression only |

Precision enum already known (`npu_hw.h`): `int8=0, fp16=2, int32=4, fp32=5`.
Field is 3 bits (`& 0x7`), so the int4 value is one of **{1, 3, 6, 7}**. This is
the empirical sweep target (`npu int4-sweep`, bit-exact vs CPU reference) —
the same method that cracked the INT8 Q4_0 `/-8` constant. Do not guess-and-ship.

Conv-mode values already in play from git history: mode 8 = `FP16xINT4→FP16`,
plus modes 7, 10, 11, 12, 15 among the int4-weight modes. mode 11 = W4A8. The
observed failure ("mode-11 weights read as int8 under all P4 values") is the
key datapoint Section 5 explains.

---

## 2.5. BOARD RESULT 2026-07-12 — proc_precision is NOT the int4 selector

`npu int4-decode-sweep` (native layout, DCOMP off, generator-halved weights)
failed all 16 configs, but the `first_got` values decoded the precision field
completely:

| p4 (proc_precision) | binary | HW behaviour | evidence |
|---------------------|--------|--------------|----------|
| 1, 3 | 001, 011 | **int8** (bit1 don't-care, 1≡3) | integer results ~hundreds, identical for 1 and 3 |
| 6 | 110 | int32 (≡4), unsupported | DISPATCH-ERR, got=0 |
| 7 | 111 | **fp32** (≡5) | got ≈ −38000 (int bits read as float) |

The 3-bit `proc_precision` field is **fully accounted for as
{int8, fp16, int32, fp32}** — there is no int4 encoding in it. This kills the
"int4 = proc_precision" guess (mtx512's `PRECISION_INT4`, npu_matmul.c:503).

**The field we never swept:** `CNA_CONV_CON1` packs
`proc_precision[9:7] | in_precision[6:4] | conv_mode[3:0]` (npu_matmul.c:41).
`conv_mode` is a **4-bit** field the open generator has always set to 0
(`direct_convolution`). The vendor int4 "modes" (7,8,10,11,12,15) are 4-bit
values — they belong in `conv_mode`, not proc_precision. Next test:
`npu int4-convmode-sweep` sets conv_mode to each vendor mode with
proc_precision pinned to int8, native layout, DCOMP off.

## 2.6. BOARD RESULT 2026-08-20 — p4=6 IS int4; the §2.5 refutation was incomplete

Regenerating the 64×64 mode-11 blob with the full capture-decoded int4
register triple (not just `CNA_CONV_CON1`) flipped the result:

- `CNA_CONV_CON1 = 0x300` (proc_precision=6, in_precision=0/int8 for W4A8,
  conv_mode=0)
- `CORE_MISC_CFG = 0x601` (proc=6, **qd_en=1** — the missing piece in July;
  qd_en appears to gate the int4 weight path in CORE)
- `DPU_DATA_FORMAT = 0x80000006` (out=int32, in=int8, proc=6)

With weights in the native `(N/64,K/32,64,32)` twos-low packing, the
activation-one-hot probe (`npu int4-onehot-trace`) decoded column 0
**bit-exactly** (signed nibbles, correct sign and value, correct row mapping)
— impossible if the MACs ran int8/int32 — and column 32 also passed
(but see the aliasing caveat below). So §2.5's "no int4 encoding in
proc_precision" is superseded: p4=6 IS the int4 datatype selector, but it
only engages when CORE_MISC_CFG.qd_en=1 and DPU proc agree. The July
dispatch-err at p4=6 came from patching CONV_CON1 alone.

**Remaining bug: the K-mapping.** Only some reduction positions read the
expected nibble: k=0 exact; k=1 reads our k=2; k=31/63 read zeros (outside
whatever region the CNA walks). The `selftest_w` pattern is period-11 in c,
so the one-hot columns alias (k=10 ≡ k=32 etc.) and the mapping cannot be
solved from it. Decisive follow-up: `npu int4-wprobe` — weight-one-hot
(single nibble = 1) with all-distinct activations x[c]=c+1, which returns the
exact (row, k) each nibble feeds.

### wprobe readback 2026-08-20 — activations are int4 too

`npu int4-wprobe` (all 64 columns, rows {0,1,32,33}) gave a clean picture:

- **Row mapping exact** (nibble at row r fires output row r only), and
- **every weight nibble of a row IS read**: row 0's sources are exactly the
  64 nibbles in bytes 0-15 (K-block 0) + 1024-1039 (K-block 1) — i.e. the
  native (N/64,K/32,64,32) twos-low weight layout is CORRECT and complete.
- **The activation path is int4, not int8**: weight at low nibble of byte i
  pairs with activation x[i] for i=0..6, but x[7]=8 came back as -8 = s4(8)
  — the input buffer is read as packed nibbles. With proc=6 + qd_en=1 the
  MAC is effectively INT4×INT4 (the mode-10 arithmetic contract), regardless
  of CNA in_precision=0.

Consequence: the mode-11 (W4A8) geometry is really a W4A4 engine. The
selftest must pack activations as int4 too — `npu int4-a4-selftest` sweeps
in_precision {6,0} × activation nibble order against an int4×int4→int32 CPU
reference. If it passes, the production W4A8 route should either pack
activations as int4 or be dropped in favour of the wired-up mode-10 path.

### RESOLVED 2026-08-20 — bit-exact PASS

`npu int4-a4-selftest` on DigiCyst:

```
in_precision=6 act=even-low:  PASS mismatches=0     ← the configuration
in_precision=6 act=even-high: FAIL
in_precision=0 act=even-low:  FAIL
in_precision=0 act=even-high: FAIL
```

The complete, board-proven int4 recipe for the open-source generator blob:

| piece | value |
|---|---|
| CNA_CONV_CON1 | `0x360` (proc=6, in=6, conv=0 — byte-identical to the vendor type-10 capture) |
| CORE_MISC_CFG | `0x601` (proc=6, qd_en=1) |
| DPU_DATA_FORMAT | `0x80000006` (out=int32, proc=6) |
| DCOMP | off (all zero) |
| weight layout | native (N/64,K/32,64,32), twos-low nibbles |
| activation layout | int4-packed linear, even k → low nibble; values must fit ±7 |
| arithmetic | INT4×INT4→INT32 (W4A4), NOT W4A8 |

`npu int4-selftest` now runs exactly this configuration (via
`npu_int4_a4_case(6, true)`); the blob is baked with in_precision=6
(`make gen-rknpu-int4-blob`).  §2.5's "no int4 in proc_precision" and the
W4A8 framing of the mode-11 path are both closed.

Production wiring (same day): `MatvecOffload::run_int4` (llm_engine.rs) now
packs activations with `int4_pack::pack_input_int4_linear` (even k → low
nibble, ±7 symmetric) and stages weights with the N64K32 packer; the refuted
32-row-block packer was deleted.  TinyLlama blobs (`2048x2048`, `5632x2048`,
`6144x2048`, `2048x5632`) are generated with the fixed constants
(`make gen-rknpu-int4-tinyllama-blobs`).  In `matvec_q4` the single-submit
mode-11 blob route is tried before the multi-strobe mode-10 generated path.

Accuracy note (2026-08-20, `tools/w4a4_accuracy_sim.py` on real GGUF
weights): per-tensor int4 activations are the structural error floor
(~0.25 rel L2 even with ideal weights and NO outlier channels; clipping and
SmoothQuant-style per-channel smoothing are within noise).  Full-model W4A4
decode text is therefore unusable by construction — so `npu int4-w4a4 on` is
SELECTIVE (Int4W4A4Mode::FfnOnly): only the FFN matvecs (w1/w2/w3, ~67% of
layer weight bytes) route to int4 while attention (wq/wk/wv/wo) and the
classifier keep int8 activations.  `npu int4-w4a4 full` lifts the role gate
for max-speed experiments.  The quality-and-speed endgame remains a captured
vendor mode-8 (fp16×int4) blob — fp16 activations have ~zero quant error —
via tools/rknpu_compile_matvec.py; the kernel fp16 dispatch path
(`rknpu_run_llm_q4_matvec`) exists but its weight-buffer plumbing was never
finished.

### CAMPAIGN RESULT 2026-08-20 (final) — generated-blob int4 is a dead end for decode perf

All five bundled mode-11 shapes pass bit-exact on board (`npu
int4-a4-selftest-large`: 64×64, 2048×2048, 2048×5632, 5632×2048, 6144×2048
all `mismatches=0`; the large shapes initially DISPATCH-ERR'd only because
their `.offsets` sidecars were missing — `rknpu_int8_gen` now writes them
itself).  The production chain is also verified (`llm selftest int4`: PASS,
max rel err 0.283 = int4 quant noise level).

But decode telemetry (`npu status` shape table, selective W4A4 on) showed
the int4 config streams weights at ~ELEMENT rate, not byte rate:
5632×2048 int4 = 1082 µs for 5.77 MB (~5.3 GB/s) vs int8 6144×2048 =
965 µs for 12.6 MB (~13-14.6 GB/s) — the blob register diff vs int8 is only
the 5 intended precision fields, so the weight-walk rate is a hardware
behaviour of the int4 config, not a fixable field.  Net: no tok/s win at any
W4A4 setting (measured 8.4-10.3 vs int8 9.4-10.3), and W4A4 text is
unusable by construction (see accuracy note above; selective FFN-only
routing included).  The int4 paths remain in-tree as opt-in, validated
infrastructure (`npu int4-w4a4` default OFF), but the speed+quality route is
the vendor-capture campaign (mode-8 fp16×int4), not generated blobs.

**Experiment wired 2026-10-07 — vendor-vs-generated A/B (`npu
bench-capture`).**  The open question left by the 2026-08-20 telemetry: is
the ~5.3 GB/s int4 element-rate walk OUR generator's fault (a
perf-relevant register we don't bake) or the hardware's?  The A/B times,
on the same silicon in the same boot: the VENDOR's captured type-10
program (`assets/rknpu_matvec/1536x8960x5600_m10` — the complete
`librknnrt` multitask capture, already bundled and replay-proven) against
OUR generated blob for the same N×K (`1536x8960x4480_m11`, generated
2026-10-07 with the in-tree `rknpu_int8_gen --int4`).  Vendor-faster ⇒
diff the two blobs' register programming and fix the generator;
vendor-equal ⇒ the element-rate walk is hardware and the int4 perf story
closes for good.  Notes on the assets: the `2048x2048x1280_m10` capture
pair was unusable for this — the 07-14 and 07-15 copies are
byte-identical (differential offset recovery impossible) and both lack
the DPU epilogue task (the 07-15 capture race), so the vendor side runs
the complete 1536x8960 capture instead; the 2048 capture is bundled as
`2048x2048x1280_cap_m10` in the new `RKNPU2_MATVEC_BLOBS_CAPTURED`
registry (in/wt offsets 202/274 recovered by register-slot alignment,
out = `NO_PATCH_OFFSET` ⇒ fail-closed) for the record.

Also fixed 2026-08-20: a timed-out dispatch left the NPU task running with
its DMA aimed at the already-freed scratch buffer (the "console dies after
int4 sweeps" wedge); `rearm_npu_reset()` now pulses the full NPU reset on
every failed dispatch instead of being a no-op.

## 3. Why "mode-11 reads as int8 under all P4 values" is expected, not a dead end

If int4 is a datatype (Section 1), setting `conv_mode=11` alone is not enough:
the CNA still fetches `weight_bytes` bytes and the CSC still steps one operand
per byte unless **all three** of these agree that a byte holds two operands:

1. **precision field** (`0x100C`) = the int4 value (the {1,3,6,7} sweep), and
2. **`weight_bytes` / `weight_bytes_per_kernel`** (`0x1030/0x1034`) = the
   *packed* byte count (half of int8 for the same logical kernel), and
3. **weight memory layout** = the native packed layout the CSC expects
   (per git history: `N/64, K/32, 64, 32` nibble packing), not an int8-style
   byte-per-weight layout.

If any of the three still describes int8, the hardware reads one weight per byte
and you see "int8 under all P4 values" — which is precisely the symptom.
Sweeping P4 (the precision candidate) while leaving `weight_bytes` and the layout
at int8 cannot ever unpack nibbles. **The sweep space is 3-dimensional, not 1.**

This reframes the problem from "find the magic enable bit" to "find the
consistent {precision value, weight_bytes formula, packed layout} triple." The
vendor capture hands you all three at once.

---

## 4. What we already have (don't rebuild)

- `tools/rknpu_int8_gen/vendor/npu_hw.h` — register addresses + precision enum
  (mtx512 RE by Jasbir Matharu). DCOMP block fully named.
- `tools/rknpu_capture_regcmd_mod/` — kprobe module: snapshots the regcmd at
  `rknpu_submit` into debugfs. Ground-truth capture of what reaches the kernel.
- `tools/rknpu_capture_regcmd.sh` — bpftrace + `/dev/mem` capture path.
- `tools/rknpu_ldpreload_capture/` — **new**, this session: userspace
  (no kernel module) capture via `ioctl`/`mmap` interposition. See its README.
  **Caveat (from prior board sessions): userspace capture may be fundamentally
  blocked** — two earlier shims captured nothing because the regcmd lives in a
  separate MEM_CREATE'd BO referenced by handle, not inline in the submit arg,
  and it was not found in a libc-`mmap`'d buffer. This shim is a more targeted
  attempt (it correlates the BO's dma_addr to its userspace VA and hooks both
  `mmap`/`mmap64`), but if librknnrt maps the regcmd via a raw mmap syscall or
  never maps it to userspace, it will still miss it. Treat it as best-effort;
  the kprobe path is the reliable one.
- `tools/rknpu_diff_offsets.py` — differential diff to locate baked DMA addresses.
- `tools/rknpu_int4_native_probe.py`, `rknpu_int4_native_decode.py` — int4 probes
  driving librknnrt's `rknn_B_normal_layout_to_native_layout` to recover the
  packed weight layout in pure userspace (this is how the `N/64,K/32,64,32`
  native layout was confirmed — no regcmd capture needed for *layout*).

The gap is not tooling. It is a **captured vendor int4 regcmd to diff against**,
and the only proven-reliable capture is the in-kernel kprobe on a kernel whose
headers match the running image. A second, independent unknown: librknnrt 2.3.2's
public matmul API rejects the W4A8 create modes (types 11/15, rc=-5) and needs
quant config for type 10, so even a userspace capture of librknnrt would not
emit the engine's actual W4A8 mode — the vendor int4 path that *does* program
DCOMP/precision correctly is reached only through the full RKNN model runtime,
not the matmul API.

---

## 5. The decisive experiment: vendor differential capture

> Turnkey board procedure: [int4-type10-capture-runbook.md](int4-type10-capture-runbook.md)
> (harness patch for type-10 quant + kprobe capture + decode checklist).

Goal: get librknnrt to emit a regcmd for a real int4 (W4A8) model, capture it,
and read off the answer. This resolves the Section 1 fork directly.

### 5a. Produce a vendor int4 regcmd
On an Ubuntu/Debian RK3588 board with the vendor stack (rknn-toolkit2 + the
`librknnrt.so` runtime):
1. Build/obtain a tiny int4 (W4A8) matmul or conv `.rknn` model — the smallest
   that quantises a weight tensor to 4-bit. A single `MatMul`/`Gemm` is ideal.
2. Also build the **same geometry as int8**, for the diff baseline.
3. Run each through the vendor runtime once while capturing (below).

### 5b. Capture — kprobe is the reliable path
- **kprobe path (recommended)** (root, needs `CONFIG_KPROBES` and kernel headers
  matching the *running* image): `tools/rknpu_capture_regcmd.sh` or insmod
  `tools/rknpu_capture_regcmd_mod/`. Only in-kernel code can resolve the regcmd
  BO handle to the actual bytes. The practical cost here is the header/kernel
  match — on the nightly Armbian image the headers were unpublished, so this
  needs a bake-swap to a kernel whose headers ship in apt (e.g. 26.5.1 vendor).
- **userspace path (best-effort, may fail)**: `LD_PRELOAD` the shim in
  `tools/rknpu_ldpreload_capture/`. It correlates the regcmd BO's dma_addr to
  its userspace VA (addressing why the earlier submit-arg-walking shim saw only
  handles) and also dumps the weight buffer. **But prior sessions found userspace
  capture insufficient** — if the regcmd BO isn't libc-`mmap`'d, the shim can't
  reach it. Run it first because it's cheap, but expect to fall back to kprobe.
  Validate one capture against the kprobe path before trusting it.

### 5c. Read the answer — the checklist
Decode both captures (int4 and int8) into `(offset, value)` register writes and
compare. For each item, the int4-vs-int8 delta tells you the semantics:

1. **Is `0x1100` (DCOMP_CTRL) written at all in the int4 capture?**
   - **Not written / written 0** → DCOMP is *not* the int4 mechanism. Stop trying
     to enable it. Confirms Section 1. Proceed to items 2–4.
   - **Written non-zero** → int4 *does* route through the compression engine;
     capture `DCOMP_REGNUM`, `DCOMP_ADDR0`, and the 16 `DCOMP_AMOUNT` values and
     replicate exactly (you will also need the WMB/WGS structures in memory).
2. **`0x100C` (conv_mode / in_precision / proc_precision)** — record the exact
   byte. Decompose into the sub-fields; the precision sub-field value is the
   int4 encoding you've been sweeping for. This alone answers "{1,3,6,7}?".
3. **`0x1030` / `0x1034` (weight_bytes / per_kernel)** — compare to the int8
   capture of the same geometry. Expect ~half. This is the packed byte count
   formula.
4. **The weight buffer contents** (userspace shim dumps this) — inspect the
   packing: nibble order (hi/lo first), the `N/64,K/32,64,32` tiling, and any
   per-group scale/zero-point placement (W4A8 dequant). Cross-check against
   `cvt_scale*` (`0x1050..105C`).

Also diff `data_entries` (`0x1044`), `weight_bank` (`0x1040`), and
`weight_offset` (`0x1074`) — packed weights change CBUF fit and may shift these.

### 5d. Attribute captures to geometry
Both capture paths support the marker-file convention (`RKNPU_CAPTURE_MARKER`)
so `rknpu_compile_matvec.py` can tag each blob with its `RxCxB_m<mode>` name.
Use `_m10`/`_m11` for the int4 modes, `_m2` for the int8 baseline.

---

## 6. Fallback: static RE of librknnrt

If a clean vendor int4 model is hard to produce, extract the semantics from the
binary directly. librknnrt.so is aarch64.

1. Load `librknnrt.so` in Ghidra/IDA (aarch64).
2. Anchor on the known register offsets as immediate constants: search for
   `0x100C`, `0x1030`, `0x1100`, `0x1140`. The function writing these into a
   buffer is the regcmd builder.
3. Trace backward from the precision field write to find where the model's
   weight-dtype flows in — the conditional that selects the int4 precision value
   and the `weight_bytes` formula.
4. Dynamic assist: **Frida** on the running vendor runtime. Hook the builder
   function; on each call dump its args + the buffer it emits, with a backtrace.
   This gives the model-config → register-value mapping without a full decompile.

Static RE is the backstop; the differential capture (Section 5) is faster and
gives ground truth. Do that first.

### 6a. Static RE progress (2026-07-12)

Tooling: radare2 6.1.8 installed (`brew install radare2`); analysed
`.state/librknnrt.so` (2.3.2, aarch64, stripped) with a saved project
`.state/rknn.r2proj` (re-open with `r2 -p rknn.r2proj librknnrt.so` — no
re-analysis). Findings so far:

- **Int4 matmul quant is symmetric, per-layer, zp=0.** Strings in
  `rknn_matmul_set_quant_params`: "only support per layer quant type in
  current, scale_len and zp_len must 1" and "zp: %d is unsupport, only support
  zp set 0 in current". So W4A8 weights are **signed int4** (zp=0 symmetric) —
  the `twos-*` selftest packings are the right family, not `offset-*` (which
  model a nonzero zero-point). Bias the packing search to twos.
- **K-align 32 for 4-bit weights confirmed** in the matmul geometry-limit
  function `fcn.000f4758` (`cmp w19,4` → limit 0x20). Matches the native
  `N/64,K/32` layout.
- **Not yet found:** the CNA decode-register write for int4. It is NOT in the
  matmul type/limit validators (`fcn.000f4680` k-limit, `fcn.000f4758` type
  bits) — those only compute geometry. The decode programming is in the shared
  conv/regcmd builder the matmul path calls into. Next RE targets: (a) the
  function that emits CNA_CONV_CON1 (0x100C) / the weight-format field for a
  conv with 4-bit weights; (b) whether librknnrt programs the DCOMP block
  (0x1100) for int4 — if it does, DCOMP *is* the int4 nibble expander and the
  earlier board faults were misprogramming (wrong REGNUM/AMOUNT), not the wrong
  unit. Board sweeps have ruled out CON1's proc_precision and conv_mode, so the
  selector is either an unmapped CON1 field or the DCOMP path.

### 6b. Static RE is NOT a shortcut — conclusion (2026-07-12)

Reconnaissance verdict after the r2 pass: **do not expect to crack the decode
register by reading librknnrt.** `.text` is **5.5 MB** — librknnrt embeds a full
NN graph compiler (see the giant op-list string in .rodata). Critically, the
register offsets 0x100C (CON1) and 0x1100 (DCOMP) appear **nowhere** in the
image as code immediates OR as 4-byte data values. So the regcmd register
offsets are **computed inside the compiler backend**, not stored in a template
table or loaded as literals. Pinpointing the int4 decode programming means
navigating a large optimising backend — a sustained Ghidra effort, not a
CLI-r2 session. Treat this as a last resort behind the capture path.

**The useful thing static RE *did* give us:** the exact **type-10 matmul quant
recipe** — per-layer, `scale_len==1`, `zp==0`, signed int4. librknnrt's public
matmul API *accepts* type 10 (INT4_MM_INT4_TO_INT16) at create; the only reason
`set_io_mem(B)` failed before ("Unsupport type bits 0") is a missing quant
config. Supply {per-layer scale, zp=0} and a type-10 run should succeed — and
**a successful type-10 run emits a real int4 regcmd we can kprobe-capture**,
with the decode registers already correctly programmed by the vendor. That
sidesteps the compiler entirely: we don't need to read how librknnrt computes
the registers, only to capture the bytes it produces. This makes the capture
path (§5) the clear next move, and removes the "librknnrt can't even make int4"
worry for type 10.

---

## 7. Sources

- NVDLA Hardware Architectural Spec (weight compression: weight data / WMB / WGS;
  `D_WEIGHT_FORMAT`; INT4 as a datatype not compression) —
  <https://nvdla.org/hw/v1/hwarch.html>
- NVDLA Unit Description (CDMA_WT, CBUF 16×32KB banks, compressed-weight bank15) —
  <https://nvdla.org/hw/v1/ias/unit_description.html>
- NVDLA `D_MISC_CFG` (conv mode + precision) / CMAC precision types —
  <https://github.com/nvdla/hw/blob/nvdlav1/cmod/cmac/NV_NVDLA_cmac.h>
- Tomeu Vizoso, Rockchip NPU driver (NVDLA lineage; mesa `rocket` branch) —
  <https://blog.tomeuvizoso.net/2024/03/rockchip-npu-update-1-walk-in-park.html>,
  <https://gitlab.freedesktop.org/tomeu/mesa/-/tree/rocket>
- Jasbir Matharu, rk3588-npu (register map, INT4 out of scope) —
  <https://github.com/mtx512/rk3588-npu/>
- Pierre-Hugues Husson, rknpu-reverse-engineering —
  <https://github.com/phhusson/rknpu-reverse-engineering>
