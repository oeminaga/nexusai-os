# Mali-G610 GPU Clear → VOP2 Scanout (first graphics milestone) — Design

**Date:** 2026-06-20
**Status:** Approved (design); ready for spec self-review + user review
**Target:** Real RK3588 hardware (Orange Pi 5B) — NOT QEMU/software
**Relates to:** [[mali_gpu_alive_2026_06_20]] (CSF GPU operational), the page-flip
work [[gui_pageflip_scanout_2026_06_20]] (VOP2 `repoint_plane_fb` reused here),
[[gui_accel_strategy_2026_06_20]] (Mali 3D track). Supersedes the compute
self-test as the chosen first milestone (user: graphics, not compute).

## Goal

Make the Mali-G610 GPU **clear a linear framebuffer to a solid color via the CSF
fragment pass**, then scan that surface out on the VOP2 we already drive. Visible
proof the GPU graphics + scanout spine works end-to-end on silicon — **no shaders,
no tiler, no vertex data** — and it exercises the exact CSF submission machinery
the triangle (next milestone) will need.

## Why this milestone

The CSF firmware is operational (`global_init OK`, 0 faults). Clear-only
`RUN_FRAGMENT` is the smallest *graphics* op: it needs only a framebuffer
descriptor (FBD) + a render-target descriptor with a clear color + a 3-instruction
command stream — no compiled shader, no geometry/tiler pass. It validates: CSF CS
submission (ring/doorbell), descriptor assembly, fragment-pass completion, GPU
cache maintenance, and handing a GPU-produced surface to VOP2. Everything the
triangle adds (shaders, tiler heap, two-pass) sits on top of this proven base.

## Grounding (authoritative sources)

Two deep-research passes + two focused source studies (Mesa `src/panfrost`
genxml `v10.xml` + panvk CSF backend, mainline `panthor`, Collabora/icecream95).
Captured facts (cite in plan): [docs/superpowers/research/2026-06-20-mali-m0-compute-grounding.md]
covers the shared CSF submission machinery + the 4 scaffolding bugs; the
clear-path specifics below are from the second deep-research (task `wrhqv8f52`).

**Clear-only `RUN_FRAGMENT` (panvk `issue_fragment_jobs()` in
`src/panfrost/vulkan/csf/panvk_vX_cmd_draw.c`):**
- Sets `needs_tiling = false` (in-code comments "clear job" / "RUN_FRAGMENT used
  for clears") — **the tiler/geometry pass is NOT involved.**
- Loads exactly three staging registers, then runs the fragment job:
  - SR64 **reg40** = FBD GPU VA
  - SR32 **reg42** = `(miny << 16) | minx` (bbox min)
  - SR32 **reg43** = `(maxy << 16) | maxx` (bbox max)
- `cs_req_res(b, CS_FRAG_RES)` … `RUN_FRAGMENT` … `cs_finish_fragment(b, true, …)`
  (emits `FINISH_FRAGMENT` + `SYNC_ADD64` to the FRAGMENT syncobj).
- Clear color is in the **RT descriptor's clear-value field** (not a clear shader).

**Linear render target for VOP2:** VOP2 maps all 32-bpp formats to ARGB8888 and
addresses a **linear** surface by pitch (Esmart plane, `YRGB_VIR = pitch/4`). So a
plain linear XRGB8888 surface the GPU clears can be scanned out directly via the
existing `vop2_rk3588::repoint_plane_fb` (the page-flip primitive). AFBC is opt-in
and must be avoided here.

**Completion:** poll the FRAGMENT subqueue syncobj (incremented by `SYNC_ADD64` /
`FINISH_FRAGMENT`); alternatively the `JOB_INT` block (RAWSTAT 0x1000, per-CSG
bit). **Cache:** `GPU_CMD`@0x30 `GPU_FLUSH_CACHES` (L2+LSC clean+inv;
completion = `CLEAN_CACHES_COMPLETED` BIT(17) in GPU IRQ block 0x20–0x2c) plus CPU
D-cache maintenance for the non-coherent walker. **VAs:** explicit (CS bakes
absolute GPU VAs) — use the existing `GpuVaAllocator`.

## Architecture

New module `src/drivers/mali/graphics.rs` — builds the FBD + RT descriptor +
clear-only `RUN_FRAGMENT` command stream, submits via the existing CSF infra,
polls completion, then points VOP2 at the cleared surface. It REUSES:
- `mali::mem` (`alloc_bo`, `GpuVaAllocator`) + `mali::mmu` (AS0 mapping)
- `mali::csf` + `mali::desc` (CS ring/doorbell/builder) — **with the shared
  CS-infra bug-fixes** the M0 grounding found (output `extract` is a u64 @offset 0;
  CS opcodes per `v10.xml`)
- `mali::regs` (GPU_CMD cache flush)
- `vop2_rk3588::repoint_plane_fb` (page-flip — point VOP2 at the cleared RT)

Pure descriptor/CS *packing* lives in small host-testable functions (mirroring
`mali::mmu`'s pure `page_pte`/`memattr` pattern); the MMIO/submit/cache parts are
`#[cfg(target_os = "none")]` hardware code.

## Components

1. **Task 0 — Mesa-source grounding (host).** Clone the Mesa *source* (no build
   required for this milestone — a clear uses no compiled shader); read
   `genxml/v10.xml` (the FRAMEBUFFER / RENDER_TARGET / RUN_FRAGMENT packs) +
   `issue_fragment_jobs()`. Extract: exact FBD + RT field layout
   (offsets/sizes/alignment), the `RUN_FRAGMENT` opcode + field bits, the RT
   clear-color field + byte order, and **CONFIRM the highest-risk item: that a
   single color RT can be emitted with a LINEAR writeback layout** (not forced
   AFBC/u-interleaved). Output: a grounding doc with the exact constants the
   builders use. (The `bifrost_compiler` *build* is deferred to the triangle
   milestone, which is the first that needs compiled shaders.)
2. **FBD + RT descriptor builders** (pure, host-tested): pack a single linear
   32-bpp color target (VA/w/h/stride, clear color, `sample_count=1`, no
   depth/stencil, tile size per genxml) into the v10 FBD + RT descriptor bytes.
3. **Clear-only `RUN_FRAGMENT` command stream** (in `desc.rs`/`csf.rs` builder):
   `MOVE48 reg40 = FBD_VA`, `MOVE32 reg42 = (miny<<16)|minx`,
   `MOVE32 reg43 = (maxy<<16)|maxx`, `RUN_FRAGMENT`, `FINISH_FRAGMENT`/`SYNC_ADD64`.
   Fix the shared CS-infra bugs (extract offset, opcodes) as part of this.
4. **Submit + completion + cache** (`graphics.rs`, HW): alloc + AS0-map the RT,
   FBD, RT desc, CS ring, syncobj BOs (explicit VAs); CPU-clean the CPU-written
   BOs; issue GPU cache flush; set CS ring `insert`; ring doorbell; poll the
   FRAGMENT syncobj (timeout → fault dump); invalidate the CPU view of the RT.
5. **VOP2 flip:** `repoint_plane_fb(yrgb_off, rt_phys)` so VOP2 scans the cleared
   RT (RT laid out at the live plane's stride, like the page-flip work).
6. **CLI:** `gpu clear <rgb>` verb to trigger the whole path on silicon.

## Data flow

`gpu clear C` → alloc linear RT (AS0-mapped, VOP2-addressable) + FBD/RT-desc + CS
ring + syncobj → pack FBD/RT (clear color = C) + CS (reg40/42/43 + RUN_FRAGMENT +
SYNC_ADD64) → CPU-clean + GPU cache flush → ring doorbell → poll syncobj →
invalidate RT → `repoint_plane_fb` → screen shows color C.

## The key risk + handling

**Linear color writeback (highest risk, from the research's open questions):** it
is *unverified* that v10 accepts a plain linear destination for the color RT
*writeback* (panvk may force AFBC/u-interleaved even for linear images). **Task 0
must resolve this from `genxml v10.xml` before the builders are written.** If
linear writeback is unsupported, the fallback is a CPU (or RGA) detile/copy of the
GPU output into a linear scanout buffer before the VOP2 flip — surfaced
immediately, not discovered on silicon. Other risks: exact genxml field values
(Task 0); the `GPU_CMD`@0x30 vs `AS_COMMAND` cache path for G610 (verify); shared
CSF infra bugs; HW-iteration flash cycles (like the firmware bring-up).

## Error handling

Every step gated. On completion timeout, dump `GPU_FAULT_STATUS` / `AS_FAULTSTATUS`
/ `JOB_INT_RAWSTAT` (the firmware-bring-up diagnostic pattern) and **do NOT** flip
VOP2 (no black screen — the prior scanout content stays). Any builder/precondition
failure aborts before the doorbell.

## Testing

- **Host (`cargo test-host`):** FBD/RT/CS builder field-packing tests (pure logic,
  pinned to the Task-0 genxml constants), mirroring the `mali::mmu` test pattern.
- **On-silicon (Orange Pi 5B):** `gpu clear 0xFF0000` → screen turns solid red;
  `GPU_FAULT_STATUS = 0`, syncobj signaled. Expect HW-iteration flash cycles.

## Out of scope (deferred)

- The full triangle (vertex+fragment shaders, tiler heap, two-pass `RUN_IDVS`),
  GLES subset — the multi-quarter follow-on.
- AFBC render targets / compression.
- The separate code-optimization pass (deferred per user; scope TBD).
- Double-buffered GPU-rendered animation / vsync pacing.

## Open questions (resolve in Task 0, before building)

1. Does v10 color RT **writeback** accept a linear destination with arbitrary CPU
   stride, or is AFBC/u-interleaved forced? (Read `pan_fb_store` + RENDER_TARGET
   store-layout in `genxml v10.xml`.) — **gates the no-detile path.**
2. Exact `RUN_FRAGMENT` opcode + staging-register field bits; the RT clear-color
   field + byte order vs XRGB8888.
3. Precise FBD/RT alignment, tile size for a single 1080p/4K color target, and the
   required `sample_count` / `has_zs` / sample-location zeroing.
4. Is `GPU_CMD`@0x30 `GPU_FLUSH_CACHES` the active cache-maintenance route on the
   G610 CSF firmware revision in use, or must the `AS_COMMAND FLUSH_MEM` path be
   used?
