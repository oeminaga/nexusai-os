# Coral NPU M0 — IREE Walking Skeleton

**Date:** 2026-06-02
**Status:** Design — revised 2026-06-02 after toolchain recon (split target leg)
**Owner:** Okyaz Eminaga
**Related memory:** `npu_compiler_strategy_2026_06_02.md`,
`alt_model_arch_audit_2026_05_12.md`, `q4_rmse_optimal_2026_05_12.md`,
`rknpu_opensource_regcmd_landscape_2026_05_31.md`

## 1. Summary & goal

Stand up the **thinnest end-to-end ML-compiler pipeline** for an open RISC-V NPU,
so every layer is proven before any real engineering is invested in the parts
that are actually hard. The pipeline:

```
hand-MLIR ─┐                              ┌─→ host (llvm-cpu, x86)        ─┐
ONNX ──────┼─→ [linalg] ─→ IREE ─→ target ┼─→ qemu rv64gcv (FP32 on RVV)  ─┼─→ output ─→ verify vs NumPy
PyTorch ───┘                              └─→ Coral core_mini_axi sim      ─┘
                                             (rv32imf_zve32x, scalar FP32)
```

**Done = a single small matvec, expressed three ways (hand-written MLIR, ONNX,
PyTorch), each compiled by IREE and run on three execution targets (host CPU,
qemu `rv64gcv` with the Vector extension, and the Coral `core_mini_axi` Verilator
simulator), numerically verified against a NumPy oracle — with all three
frontends producing identical results.**

This is **M0** of a four-milestone R&D arc (see §10). It is deliberately a
*correctness/integration* milestone, not a performance one: IREE's RVV codegen is
documented as "not tuned to optimal," which is fine — M0 measures *whether the
pipeline runs and is numerically correct*, not how fast.

## 2. Background & context

### 2.1 Why this exists (the strategy decision)

A go/no-go on adopting a CUDA-equivalent ML compiler (MLIR/IREE) for NexusAI's
NPU work concluded (see `npu_compiler_strategy_2026_06_02.md`):

- **Wholesale IREE on the current AArch64 + closed-vendor-ASIC fleet = NO-GO.**
  It unifies nothing (each vendor has its own native stack), leaves the INT4/Q4
  hot path blocked on unpublished vendor constants, and adds an FDA
  tool-validation surface.
- **IREE is the right answer in exactly one world: a greenfield *open* RISC-V
  NPU** you own end-to-end. There you unify by narrowing hardware, and you own
  the ISA, so you *write* the INT4 lowering instead of reverse-engineering it.

The chosen reference architecture is **Google Coral NPU**. Distinct from the
**Coral EdgeTPU** ("Coral" already in the NexusAI tree, INT8-only Apex M.2) — the
two must be kept rigorously separate. An exit to silicon without a tapeout exists
(Synaptics SL2610 SoC; VeriSilicon IP). This R&D arc runs **parallel to** the
AArch64 medical product and is never on its critical path.

### 2.2 Verified toolchain reality (2026-06-02 recon)

- **Coral NPU core = `rv32imf_zve32x`** (exact ISA
  `rv32imf_zve32x_zicsr_zifencei_zbb`): a **32-bit** core whose vector unit is
  **`Zve32x` = integer-only** (no float vector ops — that requires `Zve32f`). Its
  in-repo simulator is the **Verilator `core_mini_axi_sim`**, built with **Bazel
  7.4.1** and run on `.elf` binaries:
  `bazel build //tests/verilator_sim:core_mini_axi_sim` →
  `bazel-bin/tests/verilator_sim/core_mini_axi_sim --binary <elf>`. (A separate
  MPACT-based behavioral ISS may also exist; the plan pins whichever installs
  cleanly, defaulting to the documented Verilator sim.)
  (`github.com/google-coral/coralnpu`)
- **IREE's documented RVV path targets `rv64gcv`** (float vectors), via qemu:
  compile with `--iree-llvmcpu-target-triple=riscv64
  --iree-llvmcpu-target-abi=lp64d
  --iree-llvmcpu-target-cpu-features="+m,+a,+f,+d,+zvl512b,+v"
  --riscv-v-fixed-length-vector-lmul-max=8`; run under
  `qemu-riscv64 -cpu rv64,Zve64d=true,vlen=512,elen=64,vext_spec=v1.0`.
  (`iree.dev/building-from-source/riscv`)
- **IREE bare-metal runtime** (`samples/simple_embedding`, generic-platform
  support): build with `IREE_BUILD_COMPILER=OFF`, `CMAKE_SYSTEM_NAME=Generic`,
  `IREE_ENABLE_THREADING=OFF`, `IREE_HAL_DRIVER_DEFAULTS=OFF` +
  `IREE_HAL_DRIVER_LOCAL_SYNC=ON`, `IREE_HAL_EXECUTABLE_LOADER_EMBEDDED_ELF=ON`,
  `IREE_HAL_EXECUTABLE_LOADER_VMVX_MODULE=ON`; provide `IREE_TIME_NOW_FN` /
  `IREE_WAIT_UNTIL_FN`, `IREE_FILE_IO_ENABLE=0`. Static-library module output via
  `--iree-llvmcpu-static-library-output-path=` (emits `.h` + `.o`).
  (`iree.dev/guides/deployment-configurations/bare-metal`)
- **A near-identical skeleton has already been walked publicly:** Antmicro ran the
  IREE runtime bare-metal on RISC-V-with-RVV inside the Renode simulator — the
  fallback for the qemu leg if needed.
  (`antmicro.com/blog/2023/05/kenning-bare-metal-iree-runtime-renode`)

### 2.3 Consequence: the target leg is split

Because Coral's vector unit is **integer-only**, our **FP32** op **will not
vectorize on the Coral core** — there it runs *scalar* (the `F` extension). True
FP32-on-RVV-*vector* only happens on the qemu `rv64gcv` target. So M0's RISC-V leg
is two distinct sub-targets:

- **`qemu rv64gcv`** — proves FP32 genuinely *vectorizes* on RVV.
- **Coral `core_mini_axi` Verilator sim** — proves the *actual Coral toolchain*
  (rv32 cross-compile → ELF → sim → runtime → I/O) runs end-to-end, scalar FP32.

Coral vectorization needs integer ops, which is exactly what **M1 (INT8)**
introduces — the arc stays coherent.

### 2.4 What makes M0 unlike prior NexusAI NPU work

All prior NPU work is **in-kernel Rust** driving discrete vendor blocks. M0 is an
**external host toolchain bring-up** (IREE/LLVM compiler + qemu + the Coral
Bazel/Verilator sim + RISC-V cross-compile) that runs *outside* the kernel. It
lives in a **separate sibling repo** (§5), keeping the heavyweight toolchain
entirely out of the FDA-validated kernel's tool-validation surface.

## 3. Non-goals (explicitly deferred)

- **The Coral matrix-MAC-engine codegen.** Writing the IREE backend/codegen that
  targets Coral's quantized matrix engine is **M2** — the genuinely hard, novel
  "own the backend" work. M0 rides IREE's *existing* CPU/RVV path only.
- **INT8 / INT4 / Q4 quantization** (and therefore actually using Coral's vector
  unit). M0 is FP32. Quant is M1+.
- **Real or large models.** M0 is one small matvec. Full transformer block is M1.
- **Performance.** No tuning, no speed benchmarking. Correctness only.
- **Wiring anything into the NexusAI kernel.** No kernel changes in M0.

## 4. Approach

Three sequencings were considered:

- **A — Backbone-first, then fan in the three frontends (CHOSEN).** Prove
  compile→runtime→verify on host first; retarget the *same* `.mlir` to the two
  RISC-V sub-targets; *then* attach the ONNX and PyTorch importers. Each step
  introduces exactly one new hard thing; the heaviest dependency (torch-mlir)
  lands last, behind a working backbone, so its failures are isolated.
- **B — Sim-first (skip host).** Rejected: a break can't be localized to
  "compiler/runtime logic" vs "RISC-V/sim leg."
- **C — Frontend-first vertical slice (PyTorch straight to sim).** Rejected:
  front-loads the heaviest dependency into the least-proven backbone.

**Rationale for A:** the hard, unproven part is the *backbone*
(linalg→target→runtime→verify), and the Coral sub-target is the highest-value
de-risk (does the *Coral-specific* toolchain run an IREE module at all?). The
three importers all converge to the same linalg, so once the backbone works they
are independent, additive, lower-risk front-ends — yielding a free
**frontend-equivalence** correctness check.

## 5. Architecture & repo layout

New sibling repo `~/OS-coral-npu` (its own git history; not a NexusAI branch or
submodule). The pipeline is linear and converges at linalg (see §1 diagram).

```
OS-coral-npu/
  README.md
  Makefile               # m0-host, m0-qemu, m0-coral, m0-onnx, m0-torch, m0, m0-verify
  ops/
    matvec_256.mlir          # hand-written linalg.matvec (canonical source op)
    gen_onnx.py              # emits matvec_256.onnx (same logical op)
    export_torch.py          # PyTorch nn.Module -> torch-mlir -> matvec_256_torch.mlir
  oracle/
    matvec_256_numpy.py      # seeded weights/input + FP32 ground truth + tolerance check
    weights.npz              # the one canonical seeded W and x, shared by all paths
  runtime/
    simple_embedding/        # IREE bare-metal harness: host + rv64gcv + rv32-coral builds
  third_party/               # IREE, torch-mlir, coralnpu (pinned commits; build trees gitignored)
  build/                     # *.vmfb, *.o/.h, *.elf (gitignored)
  scripts/
    install_iree.sh          # pip iree compiler/runtime + build RISC-V runtimes
    install_coral_sim.sh     # bazel build core_mini_axi_sim
    install_frontends.sh     # onnx + torch-mlir
  docs/
    DEVLOG.md                # dev loop, every failure+fix, runtime binary size per target
  .gitignore
```

Each unit has one job and a clear interface:
- `ops/*` — produce the same logical op in three source formats; all lower to the
  same linalg; all consume the *same* seeded `weights.npz`.
- `oracle/matvec_256_numpy.py` — the single source of numeric truth, consumed by
  every verify step.
- `runtime/simple_embedding` — loads an IREE module and runs it; one harness,
  three build configs (host / rv64gcv / rv32-coral); knows nothing about which
  frontend produced the module.
- `Makefile` — orchestrates; each target independently runnable; skips cleanly
  when a toolchain leg is absent.

## 6. The op, precision, oracle

- **Op:** one `linalg.matvec` — `y[N] = W[N,K] · x[K]` with **N=K=256** (a single
  decode step, i.e. M=1 in GEMM terms; matvec mirrors the LLM decode hot path).
- **Precision:** **FP32.** The skeleton proves the *pipeline*, not the math. On
  host and qemu `rv64gcv` it vectorizes; on the Coral core it runs *scalar*
  (Zve32x is integer-only) — by design.
- **Data:** one canonical seeded `W` (256×256) and `x` (256), saved to
  `weights.npz`, reused by all three frontends and the oracle so every path
  computes the identical function.
- **Oracle:** `oracle/matvec_256_numpy.py` computes the FP32 matvec in NumPy.
  Comparison tolerance `rtol=1e-4, atol=1e-5` (FP32 accumulation over 256 terms
  with target-dependent reassociation; any further loosening is documented in
  DEVLOG). Mirrors the established `tools/*_numpy.py` + `tests/*_smoke.py`
  methodology.

## 7. Phases (as concrete `make` targets)

**Phase 0 — toolchain & repo skeleton.** Create the sibling repo, the oracle +
`weights.npz`, the hand-written `ops/matvec_256.mlir`, and install IREE
(host compiler/runtime via pip). Gate: `iree-compile --version` works and the
oracle self-test passes.

**Phase 1 — `make m0-host`.** `ops/matvec_256.mlir` → `iree-compile`
(`--iree-hal-target-device=local
--iree-hal-local-target-device-backends=llvm-cpu
--iree-llvmcpu-target-triple=x86_64-pc-linux-elf`) → run with
`iree-run-module --device=local-sync --function=matvec --input=@x` → compare to
oracle. *(Proves compile + run + verify with zero RISC-V.)*

**Phase 2a — `make m0-qemu`.** The **same** `.mlir` → `iree-compile` for
`riscv64` + `lp64d` + `"+m,+a,+f,+d,+zvl512b,+v"` +
`--riscv-v-fixed-length-vector-lmul-max=8` → run under
`qemu-riscv64 -cpu rv64,Zve64d=true,vlen=512,elen=64,vext_spec=v1.0` with the
RISC-V `iree-run-module` (built per IREE's `linux_riscv64.cmake`) → verify.
*(Proves FP32 actually vectorizes on RVV.)*

**Phase 2b — `make m0-coral`.** The **same** `.mlir` → `iree-compile` for
`riscv32` + `ilp32f` + `"+m,+f"` with
`--iree-llvmcpu-static-library-output-path=` → link into the `simple_embedding`
bare-metal harness cross-built for `rv32imf_zve32x` (generic-platform CMake from
§2.2) → `matvec_256_coral.elf` → run on
`core_mini_axi_sim --binary build/matvec_256_coral.elf` → verify (output read
from the sim's I/O). *(Proves the real Coral toolchain end-to-end; scalar FP32.)*

**Phase 3 — `make m0-onnx` + `make m0-torch`.** `gen_onnx.py` →
`iree-import-onnx matvec_256.onnx -o matvec_256_from_onnx.mlir`; `export_torch.py`
→ torch-mlir → `matvec_256_torch.mlir`. Each is run through **host + qemu
`rv64gcv`** and verified against the oracle. The Coral leg is target-specific and
frontend-independent, so it is proven once via the hand-MLIR (Phase 2b); the
**frontend-equivalence** cross-check (all three frontends' host outputs
numerically identical) guarantees the importers agree.

`make m0` runs every phase and **skips cleanly when a toolchain leg is missing**
(the `smoke-llm` convention). `make m0-verify` re-runs only the oracle
comparisons against existing `build/` artifacts.

## 8. Definition of done (verifiable acceptance criteria)

1. `m0-host`: hand-MLIR → `llvm-cpu` → output matches the NumPy oracle
   (`rtol=1e-4, atol=1e-5`).
2. `m0-qemu`: the same `.mlir` → `riscv64` + RVV → runs under qemu `rv64gcv` →
   matches the oracle.
3. `m0-coral`: the same `.mlir` → `riscv32` scalar → `simple_embedding` ELF →
   runs on the `core_mini_axi` Verilator sim → matches the oracle.
4. `m0-onnx` and `m0-torch`: each → host + qemu `rv64gcv` → matches the oracle
   (the importer's linalg proven on both host and the RISC-V codegen path; the
   Coral target leg is frontend-independent, proven once in DoD 3).
5. **Frontend-equivalence:** all three frontends produce numerically identical
   output for the same logical op (same `weights.npz`).
6. `docs/DEVLOG.md` records: the end-to-end dev loop, every failure encountered
   and its fix, and the **bare-metal runtime + embedded-module binary size on the
   RISC-V targets** (the runtime-embed footprint the strategy decision left open).

## 9. Risks & mitigations

| Risk | Mitigation |
|---|---|
| IREE RVV codegen "not tuned to optimal" | M0 is correctness-only; perf is a non-goal. |
| Coral sim is heavy (Bazel 7.4.1 + Verilator RTL) | Stand it up in Phase 0/2b as its own gated task; if it fights, the qemu `rv64gcv` leg (2a) still proves the RVV pipeline while 2b is debugged. |
| IREE runtime cross-compile for `rv32imf` bare-metal + Coral ELF/AXI I/O is unproven | Highest-risk task; isolated in Phase 2b behind a working backbone. Start from the stock `simple_embedding` generic build; get a hello/abs ELF running on the sim **before** the matvec. Record reality in DEVLOG. |
| qemu RVV leg friction | Renode + RVV fallback (Antmicro's proven path). |
| torch-mlir build is heavy/brittle | Last phase, gated behind a proven backbone; failures don't block 1–2b. |
| 32-bit address space / memory layout on Coral | Op is tiny (256×256 FP32 ≈ 256 KB weights); revisit at M1. |
| Toolchain version drift | Pin IREE / torch-mlir / coralnpu commits in `third_party`; record versions in DEVLOG. |

## 10. Bridge back to NexusAI & the milestone arc

**Bridge back:** later milestones copy `ops/*.mlir` patterns + the NumPy oracle
into NexusAI and reuse the `make smoke-llm` fidelity-harness shape. No kernel
coupling is introduced in M0.

| Milestone | New hard thing introduced |
|---|---|
| **M0** (this spec) | the whole integration loop, FP32, on host + qemu-RVV + Coral-sim (scalar) |
| **M1** | full transformer block / tiny LLM; **INT8** → first real use of Coral's vector unit; **kills the per-model numerics tax** |
| **M2** | **write IREE codegen for Coral's matrix-MAC engine** — the real "own the backend" work |
| **M3** | Q4/INT4 hot path — now tractable because you own the lowering |
