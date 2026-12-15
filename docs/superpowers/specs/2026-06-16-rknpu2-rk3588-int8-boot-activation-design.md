# RKNPU2 RK3588 — INT8 Boot Activation & LLM Hot-Path Offload (M1)

**Date:** 2026-06-16
**Status:** Design — pending review
**Owner:** Okyaz Eminaga
**Related memory:** `rknpu_driver_port_2026_05_16.md`,
`rknpu_opensource_regcmd_landscape_2026_05_31.md`,
`rknpu_regcmd_absolute_addresses_2026_05_31.md`,
`feedback_qemu_hvf_pci_ecam.md`, `feedback_work_on_main_no_branches.md`
**Related spec:** `2026-05-31-rknpu2-int8-opensource-matvec-design.md` (the
host INT8 regcmd generator this work consumes)

## 1. Summary & goal

Make the RK3588 NPU **actually execute LLM matvec on real silicon**, activated
**by default during boot**, instead of silently falling back to CPU SDOT.

Today every piece is present but disconnected:

- The RKNPU2 driver (`src/drivers/rknpu/`), `submit_and_wait`, IRQ completion,
  blob lookup, and `build.rs` baking are complete and protocol-correct.
- The host INT8 regcmd generator (`tools/rknpu_int8_gen/`, GPL-3 mtx512) builds
  and runs on this host; `make gen-rknpu-int8-blobs` produces mode-2 blobs.
- The kernel INT8 dispatcher `rknpu_run_llm_int8_matvec` (`src/drivers/npu.rs`)
  is complete **and correctly runtime-patches the absolute DMA addresses**.

But three gaps keep the NPU dormant:

1. **No blobs are bundled** — `assets/rknpu_matvec/` is empty, so every lookup
   returns `None` → `Err` → CPU fallback.
2. **The LLM hot path never calls the INT8 path.** `matvec_q4` → `run_q4` →
   `backend.llm_q4_matvec` only drives the **Q4 (mode 10)** path, which has no
   blobs *and* is not address-patched. `run_llm_int8_matvec` (mode 2, the
   software-unblockable, correctly-patched path) is invoked only from tests.
3. **The boot probe's safety is accidental.** The RK3588 MMIO probe is gated on
   `npu-rk3588`, which is **default-on including QEMU builds**; it survives only
   because QEMU returns all-ones at `0xFDAB0000` rather than aborting (the code's
   own comments say that address *should* abort). "Default-activated at boot"
   must not rely on luck.

This spec (M1) closes all three for **INT8 (w8a8)** and makes activation safe by
design, verified on an Orange Pi 5 / RK3588 board. Performance optimization is
**M2** (§9), spun into its own spec once we have on-silicon numbers.

## 2. Goals / non-goals

**Goals (M1):**

- RK3588 NPU auto-selected at boot **only on real silicon**; provably never
  touches `0xFDAB0000` on QEMU/HVF.
- A single NPU backend instance, initialized at boot, used by the LLM hot path.
- LLM matvec routes to the INT8 (mode 2) NPU path when a matching blob exists and
  the backend is RK3588; CPU SDOT otherwise.
- INT8 mode-2 blobs for the default model generated and committed.
- The Q4 (mode 10) path hardened with the same copy-to-scratch + address-patch as
  INT8 (prevents future stale-DMA corruption; no behavior change today).
- NPU utilization is observable (offloads vs CPU fallbacks).
- Correctness validated on host (fidelity gate) **and** on the board
  (`npu_matvec_offloads > 0`, output matches CPU reference within tolerance).

**Non-goals (M1 — deferred to M2 or later):**

- Net token/s **speedup**. M1 may carry quantization overhead; M2 optimizes.
- Q4/INT4 *execution* on the NPU (needs Orange Pi capture + the unpublished INT4
  precision constant). M1 only *hardens* the Q4 code path. INT4 is **kept in the
  background, not dropped**: the INT8 route is precision-parameterized so an INT4
  route can reuse the same dispatch/quant scaffolding (§4.2), and the mode-10 path
  is hardened rather than removed (§4.4). M2 (§9) revisits INT4 execution once the
  capture + precision constant land.
- Runtime FDT `compatible`-based platform detection (Approach B, §3) — future
  universal-binary hardening.
- IOMMU, multi-core NPU dispatch, DVFS/SRAM tuning.
- Wiring INT8 offload for non-RK3588 backends (Intel/AMD/Coral/VTA).

## 3. Foundational decision: safe boot activation (Approach A)

**Chosen: gate the hardware MMIO probe on `soc-rk3588`, not `npu-rk3588`.**

- `npu-rk3588` / `npu-rk3588s` continue to gate **driver code compilation**.
- `soc-rk3588` (already exists; pulled in by `display-native-rk3588(s)` and thus
  **all four RK3588/RK3588S board profiles**) gates the **runtime MMIO probe**.
- New rule: probe RK3588 only when **both** the driver feature **and**
  `soc-rk3588` are set:
  - `ENABLE_RK3588_NPU_PROBE = cfg!(feature = "npu-rk3588") && cfg!(feature = "soc-rk3588")`
  - `ENABLE_RK3588S_NPU_PROBE = cfg!(feature = "npu-rk3588s") && cfg!(feature = "soc-rk3588")`

Result: any RK3588/RK3588S Orange Pi board build (board profile → `soc-rk3588`)
auto-probes and activates the NPU at boot; QEMU/HVF/`run-llm`/default builds (no
`soc-rk3588`) **never read `0xFDAB0000`**. This converts today's accidental safety
into designed safety with a minimal change, consistent with the existing
compile-time SoC selection pattern (`soc-rk3588` already switches UART/RAM
base/GIC).

**Target boards (all in scope, all already have profiles + `image-*` targets):**

| Board | Profile | Silicon | NPU feature |
|---|---|---|---|
| Orange Pi AI Station | `board-orangepi-ai-station` | RK3588S | `npu-rk3588s` |
| Orange Pi 5B | `board-orangepi-5b` | RK3588S | `npu-rk3588s` |
| Orange Pi 5 Ultra | `board-orangepi-5-ultra` | RK3588 | `npu-rk3588` |
| Orange Pi 5 Plus | `board-orangepi-5-plus` | RK3588 | `npu-rk3588` |

The RK3588 and RK3588S NPUs are the **same silicon at the same MMIO base**
(`0xFDAB0000`, 6 TOPS ×3) — identical regcmd/`precision_caps`. Because the default
feature set enables **both** `npu-rk3588` and `npu-rk3588s`, `auto_select()` tries
the RK3588 (full-die) probe first, so an RK3588S board (5B / AI Station) selects
and logs the `Rk3588` backend variant. This is functionally correct (same NPU); it
is only a **boot-label** nuance. M1 may optionally make the boot log reflect the
board's true variant, but it is not required for correctness.

**Rejected alternatives:** Approach B (runtime FDT `compatible`) — more code, FDT
parsing today only handles RAM/framebuffer; good future enhancement, not needed
now. Approach C (fault-tolerant probe) — HVF cannot recover from the abort
(ISV=0 per `feedback_qemu_hvf_pci_ecam.md`); unreliable.

**Verification obligation:** confirm a current QEMU `run-llm`/`run-hvf` boot logs
"npu not available on this platform" both before (regression baseline) and after
the gate change, and that the board build logs "npu backend rk3588".

## 4. Component design

### 4.1 Activation gate + eager boot init

- **`src/kernel/memory.rs:22-23`** — add the `&& cfg!(feature = "soc-rk3588")`
  conjunction to `ENABLE_RK3588_NPU_PROBE` / `ENABLE_RK3588S_NPU_PROBE`.
- **`src/main.rs:1507`** — today this builds a throwaway local `npu` used only for
  boot logging (`:1654`, `:1696`), while the LLM hot path lazily initializes a
  *separate* global backend (`npu.rs:1834` `ensure_global_backend_initialized`).
  Replace with a single boot-time init of the **global** backend and log from it:
  - Add `pub fn init_global_backend() -> BackendBootInfo` in `npu.rs` that calls
    `ensure_global_backend_initialized()` and returns a small `BackendBootInfo`
    snapshot for logging (selected variant + bundled blob coverage for the active
    model). Boot logging reads the snapshot; the hot path uses the same singleton
    via `with_global_backend`.
  - main.rs calls it at the current `:1507` insertion point (after exception
    vectors `:1334` and MMU `:1374` — already correct ordering), preserving the
    `'A'` HVF debug probe.
  - Remove the duplicate `auto_select()` so there is exactly one backend instance.
- **Interface:** boot owns selection/logging; the hot path consumes the same
  singleton. No probe cost on first token.

### 4.2 INT8 hot-path wiring (the light-up)

Add an INT8 route alongside `MatvecOffload::run_q4` in
`src/kernel/llm_engine.rs` (struct at `:2512`, dispatch in `matvec_q4` `:2079`).

**w8a8 bridge:**

- **Weights (Q4_0 → int8 + per-row scale):** converted into a cached int8 buffer
  keyed by weight tensor. M1 populates this cache **lazily on first use** per
  weight matrix (correct + amortized across all tokens; conversion is O(rows·cols)
  once, the matvec is O(rows·cols) per token). Per-row scale = `max|row|/127` over
  the dequantized Q4_0 row.
- **Activations (fp32 → int8):** quantized per input vector each call,
  `a_scale = max|x|/127`, O(cols) — negligible.
- **Dispatch:** if backend is RK3588(s) **and** a mode-2 blob exists for
  `(rows, cols, row_bytes=cols)`, build `LlmInt8MatVecRequest` (`npu.rs:2702`) and
  call `run_llm_int8_matvec` (`:2878`/`:2965`).
- **Output:** int32 → fp32 via `out[r] = acc[r] * a_scale * w_scale[r]`.
- **Ordering in `matvec_q4`:** INT8 NPU (gated) → existing parallel CPU SDOT →
  sequential SDOT → scalar. Any NPU `Err` falls through silently as today, but
  increments the fallback counter (§4.5).

**Fidelity gate:** the INT8 route is only *enabled* once host validation
(`make smoke-llm` / the existing fidelity harness) shows w8a8 matvec RMSE within
an agreed tolerance vs the Q4 reference for the default model's geometries. If a
geometry fails tolerance, it falls back to CPU for that shape. Tolerance value and
per-geometry results are recorded in the plan's verification step.

### 4.3 INT8 blob generation & bundling

- Run `make gen-rknpu-int8-blobs` (host-only; builds `tools/rknpu_int8_gen/`,
  runs `tools/gen_int8_blobs.py` over `tools/rknpu_int8_geometries.json`).
- Output: mode-2 `.rknnblob` files in `assets/rknpu_matvec/`, picked up by
  `build.rs` (`:294-510`) into `RKNPU2_MATVEC_BLOBS`.
- **Commit the blobs** (small, ~896 B each) so the kernel image self-contains them.
- M1 must cover at least the **default model** geometries end-to-end; the manifest
  already lists 25 geometries across 6 models. Logits rows > 65535 are excluded by
  the INT8 generator constraint and fall back to CPU (acceptable; lm_head stays on
  CPU in M1).

### 4.4 Q4 latent-bug fix (hardening)

- **`src/drivers/npu.rs:2641-2696`** (`rknpu_run_llm_q4_matvec`): mirror the INT8
  path — copy the looked-up regcmd into a stack scratch buffer and runtime-patch
  the input/weight/output absolute addresses before `submit_and_wait`, instead of
  submitting the read-only rodata blob directly.
- Q4 byte offsets must be determined when real Q4 blobs land; until then, define
  them as named constants alongside the INT8 ones (`:2716-2724`) and gate the
  patch so the path still cleanly returns `Err` (no blobs today). No behavior
  change in M1; this removes the documented stale-DMA hazard for the future.

### 4.5 NPU visibility

- Counters already exist (`npu_matvec_offloads`, `npu_matvec_cpu_fallbacks`,
  `llm_engine.rs:5251`). Surface them:
  - **Boot line:** when an HW-accelerated backend is selected but bundled blob
    coverage for the active model is zero/partial, emit a clear boot warning
    (distinct from the existing `rknpu-stub-blobs` banner).
  - **Runtime status:** extend an existing CLI/status verb (e.g. the `npu`/`llm`
    status path; reuse `drivers::npu::telemetry()` already polled in
    `main.rs:236`) to print offloads vs fallbacks and the selected backend.
- Goal: an operator can confirm at a glance whether the NPU is doing work.

## 5. Data flow (per matvec, RK3588 build on silicon)

```
fp32 input ──quantize──▶ int8 input (+a_scale)
Q4_0 weight ─(lazy, cached)─▶ int8 weights (+w_scale[row])
                    │
                    ▼
        run_llm_int8_matvec (mode 2)
          ├ lookup blob (rows,cols,cols,2)
          ├ copy→scratch, patch in/wt/out PAs
          ├ cache-clean, submit_and_wait (IRQ/poll)
          └ cache-invalidate output int32
                    │
                    ▼
   int32 acc ──× a_scale·w_scale[row]──▶ fp32 out
   (Err at any step → CPU SDOT, fallback counter++)
```

## 6. Testing & verification

- **Host unit tests** (`tests/kernel_unit_tests.rs`): w8a8 quant round-trip;
  int32→fp32 dequant; INT8 route selection logic (blob present/absent, backend
  kind, geometry match); Q4 address-patch offset math.
- **Host fidelity** (`make smoke-llm` / existing harness): w8a8 matvec vs Q4
  reference RMSE per default-model geometry → drives the fidelity gate.
- **QEMU boot safety**: `make run-llm` (and `run-hvf`) still boot; log shows
  "npu not available on this platform"; no MMIO abort. Regression baseline +
  post-change.
- **On-silicon (DoD)**: flash an RK3588/RK3588S board image (`image-orangepi-5b`
  and/or `image-orangepi-5-plus`, whichever board is on hand; both pull
  `soc-rk3588`); boot log shows the rk3588 backend + blob coverage; run LLM;
  observe `npu_matvec_offloads > 0` and output correctness within tolerance vs a
  CPU-only run of the same prompt/seed. (5B/AI-Station log the `Rk3588` variant
  per §3 — expected.)
- **Regression**: `cargo test-host` green; `make audit` (default 5-gate) green,
  including the `--no-default-features` bare-metal compile.

## 7. Risks & mitigations

- **w8a8 accuracy too low for a geometry** → per-geometry fidelity gate falls
  back to CPU; M1 still proves the NPU path on geometries that pass.
- **Gate change accidentally disables NPU on the board** → board profile pulls
  `soc-rk3588`; verify the board build logs "npu backend rk3588" (explicit DoD).
- **Gate change regresses QEMU** → QEMU never had real NPU; end state (Stub /
  CPU) is identical, now reached without touching MMIO. Verified by boot test.
- **Single global backend refactor breaks an existing caller** → audit all
  `auto_select()` / `with_global_backend` call sites; the local→global unification
  must preserve current boot log semantics.
- **M1 is slower than CPU** (quant overhead) → explicitly accepted as non-goal;
  M2 addresses via load-time int8 weight pre-conversion.
- **Concurrent HEAD activity on `main`** (`feedback_work_on_main_no_branches.md`)
  → re-check branch state before any git action; if live HEAD-flipping is
  observed, propose an isolated worktree.

## 8. Touch-point summary

| Area | File:line | Change |
|---|---|---|
| Probe gate | `src/kernel/memory.rs:22-23` | `&& cfg!(feature="soc-rk3588")` |
| Boot init | `src/main.rs:1507` | single global backend init + log |
| Global init API | `src/drivers/npu.rs:1834` | `init_global_backend()`/snapshot |
| INT8 route | `src/kernel/llm_engine.rs:2079,2512` | w8a8 bridge + dispatch |
| Q4 hardening | `src/drivers/npu.rs:2641-2696` | copy-to-scratch + patch |
| Visibility | `main.rs:236`, `llm_engine.rs:5251` | boot warn + status |
| Blobs | `assets/rknpu_matvec/` | generate + commit mode-2 blobs |

## 9. M2 (follow-on, separate spec)

- Load-time int8 weight pre-conversion (replace lazy cache) for a real speedup.
- Measure tokens/s on silicon: INT8 NPU vs CPU SDOT; tune tiling/coverage.
- Broaden geometry coverage; consider lm_head on NPU within the 65535 limit.
- Revisit Q4 execution once Orange Pi capture + the INT4 precision constant land.
