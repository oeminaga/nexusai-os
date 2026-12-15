# Mali-G610 bare-metal FW tiler-heap registration — Grounding (CS_CONFIG_FAULT 0x40)

**Date:** 2026-06-27
**Trigger:** On-silicon hardware result #4 — tiler-backed `RUN_FULLSCREEN` faulted
`DIAG_CS_FATAL=0x40 = DRM_PANTHOR_EXCEPTION_CS_CONFIG_FAULT` (panthor_device.h:433),
`CS_OUT_ACK=0x40000011` (bit30=FATAL), no MMU fault, FATAL_INFO=0. Earlier result #3
(HEAP_SET binding a zeroed 32-byte context, no vt bracket) **stalled** the CS at the
HEAP_SET qword.
**Method:** Three independent groundings of CURRENT authoritative source via live APIs —
panthor (Linux master), kbase (Rockchip BSP `develop-6.6`), Mesa panvk (`main`). No guessing.

---

## Executive summary — the prior hypothesis is REFUTED

The commit `62505fa` comment and memory `mali_run_fullscreen_opcode_phantom_2026_06_26`
hypothesised that *"the FW only accepts a heap context REGISTERED via the kernel
TILER_HEAP_CREATE FW command"* and that bare-metal heap registration via the GLB/firmware
interface was the remaining blocker.

**That is wrong. There is NO firmware command to create or register a tiler heap** — not in
panthor, not in kbase, and there is no such bit in the CSF register ABI. The CSF firmware
learns the heap **entirely from the command stream**:

1. The **heap context** is a **zeroed**, GPU-cache-line-aligned **32-byte** GPU buffer. The
   driver never writes any field — the FW self-initialises it on first use.
2. **`HEAP_SET <ctx_va>`** (CS opcode 48 / 0x30) binds that zeroed context to the CS heap
   register. panvk emits it **once at subqueue init**, so our single-shot stream **must emit
   it itself** before any tiler work.
3. The **first chunk** reaches the tiler via the **TILER_HEAP descriptor** (tiler-context
   `Heap@word6` → Base/Bottom/Top), which is a **separate** object from the HEAP_SET context.
4. **Tiler work must be bracketed by `VERTEX_TILER_STARTED` … `VERTEX_TILER_COMPLETED`
   HEAP_OPERATIONs** (`cs_vt_start` / `cs_vt_end`). panvk wraps every tiler pass in these;
   **our `build_fullscreen_cs` has neither.**

The OOM/grow handshake (per-CS `CS_TILER_OOM` event → kernel writes `CS_TILER_HEAP_START/END`
→ doorbell) is a **reactive grow channel only**. For one fullscreen primitive that fits in a
single chunk it is never exercised and can be omitted entirely.

**Root-cause for 0x40 (grounded hypothesis):** the tiler ran without the heap bind
(`HEAP_SET`) and without the `VERTEX_TILER_STARTED/COMPLETED` render-pass bracket → invalid CS
config → `CS_CONFIG_FAULT`. The fix is to add all three (HEAP_SET + vt_start + vt_end), not to
implement any FW registration. This also explains #3's stall: `HEAP_SET` with no following
`vt_start` leaves the FW's per-pass heap state un-opened.

---

## Q1 — Does heap creation issue any FW command? (panthor + kbase)

**Answer: NO.** Both drivers allocate GPU memory and return VAs; neither rings a doorbell,
sets a GLB/CSG request bit, or calls the firmware at create time.

- **panthor** `panthor_heap_create` (`drivers/gpu/drm/panthor/panthor_heap.c:274-358`):
  allocates chunks, `xa_alloc`s a heap id, **`memset(gpu_ctx, 0, stride)`** (`:337`), returns
  `*heap_ctx_gpu_va` (`:338-339`) and `*first_chunk_gpu_va` (`:325`). No FW/GLB/doorbell
  reference anywhere in the file.
  - `#define HEAP_CONTEXT_SIZE 32` (`:22`); per-context stride = `ALIGN(HEAP_CONTEXT_SIZE,
    gpu_cache_line_size)` (`:106-112`). Comment `:18-20`: *"The driver should only touch it
    to initialize it (zero all fields)."*
- **kbase** `kbase_csf_tiler_heap_init` (`drivers/gpu/arm/bifrost/csf/mali_kbase_csf_tiler_heap.c:665`):
  validate → `kzalloc` heap → `kbase_csf_heap_context_allocator_alloc` (sub-allocates +
  `memset(ctx,0,…)`, `HEAP_CTX_SIZE = 32`, `mali_kbase_csf_heap_context_alloc.c:26,64`) →
  `create_initial_chunks` → returns `heap_gpu_va` + `first_chunk_va`. grep of the file for
  `GLB|CSG_REQ|doorbell|kbase_csf_firmware|scheduler_kick` finds only doc-comment mentions —
  **no FW handshake.**
- CSF register ABI (`mali_kbase_csf_registers.h`): the **only** tiler-related GLB bit is
  `GLB_REQ_INACTIVE_TILER` (shift 22) — a tiler-idle bit. **No** `GLB_REQ_*HEAP*`,
  `*TILER_HEAP*`, `*CREATE*`, and **no** CSG_REQ heap bit. No `CS_TILER_HEAP_INIT`.

## Q2 — Chunk header + heap context layout

- **Chunk header = 64 bytes**, only meaningful field `next` (u64) at offset 0:
  `next = (next_gpuva & GENMASK_ULL(63,12)) | (chunk_size >> 12)`; **0 if no next chunk**.
  panthor `panthor_heap.c:27-37,178-179`; kbase `encode_chunk_ptr`
  (`mali_kbase_csf_tiler_heap.c:61`, `CHUNK_HDR_SIZE=64`).
- **Heap context = 32 bytes, all zero.** No struct describes it in either driver — FW-private.

## Q3 — What does HEAP_SET point at, and when? (Mesa panvk)

- `cs_heap_set`'s operand is the **kernel zeroed heap *context* VA** =
  `tiler_heap.context.dev_addr` (from `DRM_IOCTL_PANTHOR_TILER_HEAP_CREATE →
  thc.tiler_heap_ctx_gpu_va`), **NOT** the packed `tiler_heap.desc` descriptor.
  `panvk_vX_gpu_queue.c:507-513` (bind), `:741-750` (source of `context.dev_addr`).
- Emitted **once at subqueue init**, on the VERTEX_TILER and FRAGMENT subqueues, and relied
  upon to persist. A self-contained one-shot stream must emit it itself.
- v10.xml `CS HEAP_SET` (`:815-818`): `Address` 8-bit register index @start=40; `Opcode` @56
  = 48. cs_builder.h `cs_heap_set` `:2371-2376`.

## Q4 — Tiler context Heap vs Scratch fields (v10)

`TILER_CONTEXT` (v10.xml `:2008-2024`, size 32 words / 192 B): `Polygon List@0`,
`Hierarchy Mask@2:0`, `FB Width@3:0`/`FB Height@3:16`, **`Heap`@word6 (64-bit address)**,
**`Geometry buffer`@word8** (address `shr(12)`, size in low 12 bits), `Completed top@10`,
`Completed bottom@12`.

- `Heap@word6` → the **TILER_HEAP buffer descriptor** (`tiler_heap.desc`), `TILER_HEAP`
  (v10.xml `:1977-1984`): `Size@1`, `Base@2`, `Bottom@4`, `Top@6`, with
  `base=first_heap_chunk_gpu_va`, `bottom=base+64`, `top=base+size`
  (`panvk_vX_gpu_queue.c:752-757`). **NOT** the HEAP_SET context.
- `Geometry buffer@word8` → `(desc + 4096) | ((64*1024)>>12)` (`panvk_vX_gpu_queue.c:440-444`).

→ **Our current packing is already correct** here: `tiler::pack_heap_context` packs a
TILER_HEAP descriptor (Base/Bottom/Top) into `tiler_heap_ctx_bo`, and `pack_tiler_context`
sets `Heap@word6 = tiler_heap_ctx_bo VA`, `Scratch@word8 = encode_geom_buf(...)`. The geom_buf
fix already cleared the earlier `0x58 DATA_INVALID`.

## Q5 — The VERTEX_TILER bracket (the missing piece)

- `cs_vt_start` / `cs_vt_end` emit a **HEAP_OPERATION** (CS opcode 49 / 0x31) with
  `Operation = VERTEX_TILER_STARTED(0)` / `VERTEX_TILER_COMPLETED(1)`. cs_builder.h
  `:2379-2398`; v10.xml `CS HEAP_OPERATION` (`:820-825`): `Wait Mask@16(16b)`,
  `Operation@32(3b)`, `Signal slot@48(4b)`, `Opcode@56=49`.
- panvk wraps **all** tiler work: `cs_vt_start(b, cs_now())` at the end of `get_tiler_desc`
  (`panvk_vX_cmd_draw.c:1333`), `cs_vt_end` in `flush_tiling` right before FINISH_TILING
  (`:3649/3666`).
- **PAN_ARCH=10 byte-exact encoding** (`cs_apply_async`, `cs_now()`): HEAP_OPERATION with
  `wait_mask=0` is *synchronous*, so `signal_slot→0`. Therefore:
  - `vt_start` = `(49<<56)` = `0x3100_0000_0000_0000`
  - `vt_end`   = `(49<<56) | (1<<32)` = `0x3100_0001_0000_0000`
- panthor TILER_OOM telemetry confirms the bracket's meaning: the FW reports
  `heap_vt_start`/`heap_vt_end` in the CS output page (`panthor_sched.c:1592-1597`); these
  counters are advanced by the VERTEX_TILER_STARTED/COMPLETED operations.

## Exception code

`DRM_PANTHOR_EXCEPTION_CS_CONFIG_FAULT = 0x40` (panthor_device.h:433). Tiler OOM is **not** a
fault code — it is the per-CS `CS_TILER_OOM` event (bit 26). So 0x40 is a genuine
command-stream configuration fault, consistent with running the tiler without a bound/open
heap render pass.

---

## Decision & next change (one grounded change per boot)

**Approach A confirmed minimal & correct; path B (OOM exception handler) NOT needed.**

Single grounded change for the next boot — add the heap render-pass bracket panvk always
emits, which our stream lacks:

1. Re-add `HEAP_SET <heap_set_ctx_bo>` at the top (binds the zeroed 32-byte context).
2. Emit `vt_start` (HEAP_OPERATION VERTEX_TILER_STARTED) after the tiler SR setup, before
   ENDPT/RUN_FULLSCREEN.
3. Emit `vt_end` (HEAP_OPERATION VERTEX_TILER_COMPLETED) after RUN_FULLSCREEN, before
   FINISH_TILING.

Everything else already grounded-correct: TILER_HEAP descriptor (Heap@word6), geom_buf
(Scratch@word8), zeroed heap context BO, chunk header (next=0), CS sequence, AS1 mapping.

**Expected on-silicon outcome:** either pixels change at `0xE0000000` (done), or a *new* fault
that advances the diagnosis (e.g. a fragment-stage signature → add `cs_frag_end`; or a
chunk/heap-address signature → revisit TILER_HEAP Base/Bottom/Top). If 0x40 persists
unchanged, the next suspect is the HEAP_SET register choice / context address space, not FW
registration.

## Sources

- panthor (Linux master): `drivers/gpu/drm/panthor/{panthor_heap.c, panthor_fw.[ch],
  panthor_sched.c, panthor_device.h}` — via `raw.githubusercontent.com/torvalds/linux/master`.
- kbase (Rockchip `develop-6.6`): `drivers/gpu/arm/bifrost/csf/{mali_kbase_csf_tiler_heap.c,
  mali_kbase_csf_heap_context_alloc.c, mali_kbase_csf.c, mali_kbase_csf_registers.h}`.
- Mesa `main`: `src/panfrost/genxml/{v10.xml, cs_builder.h}`,
  `src/panfrost/vulkan/csf/{panvk_vX_gpu_queue.c, panvk_vX_cmd_draw.c}` — via gitlab API
  (project 176).
