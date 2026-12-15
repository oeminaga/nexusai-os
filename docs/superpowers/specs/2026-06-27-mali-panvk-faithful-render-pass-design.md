# Mali-G610 — Faithful panvk render-pass port (subqueue context + 2 subqueues) — Design

**Date:** 2026-06-27
**Status:** Draft for approval
**Target:** RK3588 Mali-G610 CSF, Orange Pi 5B, `gpu fullscreen-clear` → first GPU-rendered pixel at VOP2 PA `0xE0000000`

## Why (the wall we hit)

13 on-silicon boots adapting individual descriptors/config to panvk all failed the same way:
the tiler endpoint runs (raises TILER_OOM, we service it) but `RUN_FULLSCREEN` generates **zero
geometry** (`geom_buf` empty), writes **zero polygon list** (chunk empty), and never completes
(CS parks at the tiler→fragment handoff). No fault. Every documented descriptor/config now
matches panvk.

**Root-cause hypothesis (from the full panvk architecture map, research note
`2026-06-27-mali-panvk-render-pass-grounding.md`):** our driver never sets up the thing panvk's
entire tiler/fragment path is built around — a **persistent per-subqueue context BO** held in CS
register pair **r90:r91**, plus a **root-CS preamble** and **two concurrent CS streams**
(VERTEX_TILER + FRAGMENT) that hand off via an on-GPU **sync-object array**. Without the
subqueue context, the tiler's internal bookkeeping (iter_sb, syncobjs, OOM ctx) reads
uninitialized memory — consistent with "runs but emits nothing, no fault."

## What panvk actually does (grounded; PAN_ARCH=10)

- **One CSG with multiple CS streams.** Subqueue id = CS-stream index: `VERTEX_TILER=0`,
  `FRAGMENT=1` (`COMPUTE=2`, unused here). Both kicked in one submit; they run concurrently and
  synchronize on-GPU.
- **Per-subqueue context BO** (`panvk_cs_subqueue_context`, `aligned(64)`), v10 byte layout:
  `syncobjs`@0 (u64, VA of the sync array), `iter_sb`@8 (u32), `last_error`@12,
  `reg_dump_addr`@16, `render.desc_ringbuf`@24 (24 B), `render.tiler_heap`@48 (u64, = TILER_HEAP
  **descriptor** VA), `render.geom_buf`@56 (u64, = `(tiler_heap+4096)|(65536>>12)`), … The
  context VA lives in CS reg pair **r90:r91** (`PANVK_CS_REG_SUBQUEUE_CTX_START=90`), loaded once
  via `MOVE64 r90, ctx_va`.
- **sync-object array:** one `panvk_cs_sync64 {u64 seqno; u32 error; u32 pad}` (16 B, slot-stride
  64) per subqueue; **every seqno pre-initialized to 1**. VT's slot = index 0.
- **Per-subqueue ROOT CS preamble** (persists across submits): `MOVE64 r90 ← ctx_va`;
  `SET_SB_ENTRY{ep=SB_ITER(0)=3, other=SB_LS=0}`; (VT+FRAG only) `MOVE64 r66 ← heap_ctx_va` +
  `HEAP_SET r66`.
- **VT per-pass:** build TILER_CONTEXT (panvk does it GPU-side via `LOAD_MULTIPLE` from the
  subqueue ctx + `STORE_MULTIPLE`; a CPU-packed equivalent with identical field values is
  acceptable), `cs_vt_start`, the draw, `FINISH_TILING`, `cs_vt_end` (deferred), `SYNC_ADD64`
  → `syncobjs[VT]`.
- **FRAGMENT per-pass:** `SYNC_WAIT64(GREATER)` on `syncobjs[VT]`, set FBD/BBOX, `RUN_FRAGMENT`,
  `FINISH_FRAGMENT`, `SYNC_ADD64` → `syncobjs[FRAG]`, `FLUSH_CACHE2`.
- **Sync seqno:** absolute = `progress_seqno_reg(VT)` (persistent base) + `relative_sync_point`
  (per-cmdbuf counter). For our one-shot, the reference is 0 and `syncobjs[VT].seqno` starts at 1,
  so the first `GREATER(1>0)` passes after the VT `SYNC_ADD64` bumps it.

## Scope

In scope (MVP — faithful tiler→fragment skeleton for a single fullscreen draw):
- Per-subqueue context BOs (VT + FRAG) + the r90:r91 register + root preamble.
- sync-object array (seqnos=1) + VT `SYNC_ADD64` / FRAG `SYNC_WAIT64` handoff.
- Two CS streams bound to CSG slots 0 (VT) and 1 (FRAG), both kicked.
- VT stream = tiler pass (keep our RUN_FULLSCREEN + heap/OOM machinery); FRAG stream = fragment
  pass (RUN_FRAGMENT + FLUSH_CACHE2).
- New CsBuilder ops: `sync_wait64`, `load_multiple`, `store_multiple`, `add_imm64`,
  `move_reg32` (ADD_IMMEDIATE32 #0), `set_subqueue_ctx_reg`.

Out of scope (not needed without incremental rendering / simultaneous-use):
- `desc_ringbuf` (only for SIMULTANEOUS_USE), `oom_fbd` + TILER_OOM exception handler +
  `ir_descs` (we keep the host-polled OOM responder), the kernel `TILER_HEAP_CREATE` ioctl (we
  keep our zeroed heap-context BO + host OOM responder + single chunk).

## Approach: keep CPU-packed descriptors, add the subqueue/2-stream machinery

We keep what's proven (CPU-packed tiler ctx/FBD/DCD with verified field values; the heap
desc + zeroed heap-set context + host OOM responder; FLUSH_CACHE2). We ADD the missing
architecture: the subqueue context (r90:r91), the root preamble, two CS streams, and the
sync-object handoff. The tiler context's `render.tiler_heap`/`geom_buf` are also placed in the
subqueue context so the GPU can LOAD them (matching panvk), even though our CPU-packed tiler ctx
already carries them — because the tiler's OOM/iter bookkeeping reads the subqueue context.

## Components

- `src/drivers/mali/csf.rs`: new CsBuilder ops (`sync_wait64`, `load_multiple`, `store_multiple`,
  `add_imm64`, `move_reg32`); the subqueue-ctx register constant (90); a two-stream
  `run_group_render` (or extend `run_group_clear`) that binds CS slots 0+1, kicks both, services
  TILER_OOM on the VT stream, and waits the FRAG syncobj.
- `src/drivers/mali/graphics.rs`: build the subqueue context BOs (VT + FRAG) + sync array; build
  the VT CS (root preamble + tiler pass) and the FRAG CS (root preamble + SYNC_WAIT + fragment +
  FLUSH_CACHE2); allocate/map the new BOs into AS1.
- `src/drivers/mali/genxml_v10.rs`: (only if we choose GPU-side tiler-ctx build) — not required
  for MVP.

## Error handling / diagnostics

Keep the existing PTW walks + post-stall TilerContext/chunk/geom_buf dumps. Add: dump the
syncobj array (VT + FRAG seqno) post-stall; log which CS stream parked (VT vs FRAG extract); dump
r90:r91 from both streams' status. Diagnostic-driven: one boot decides whether the subqueue
context unblocks geometry generation.

## Testing

Host: byte-exact encoders for `sync_wait64` / `load_multiple` / `store_multiple` / `add_imm64` /
`move_reg32`; the subqueue-context BO layout (offsets syncobjs@0, iter_sb@8, tiler_heap@48,
geom_buf@56); the VT and FRAG CS instruction sequences. Hardware: flash, `gpu fullscreen-clear
0xff0000`; expect geom_buf non-zero (tiler finally generates geometry) → chunk binned → FRAG runs
→ pixels change; or a new fault/stall that advances the diagnosis (now per-stream).

## References

- Architecture map: `docs/superpowers/research/2026-06-27-mali-panvk-render-pass-grounding.md`
- panvk: `src/panfrost/vulkan/csf/{panvk_vX_gpu_queue.c, panvk_cmd_buffer.h, panvk_vX_cmd_draw.c}`
- genxml/cs_builder: `src/panfrost/genxml/{v10.xml, cs_builder.h}` (LOAD/STORE_MULTIPLE 20/21,
  SYNC_ADD64 51, SYNC_WAIT64 53, ADD_IMMEDIATE32 16)
- Prior saga + the wall: memory `mali_run_fullscreen_opcode_phantom_2026_06_26.md`
