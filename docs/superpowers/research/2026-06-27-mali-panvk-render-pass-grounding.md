# panvk CSF render-pass architecture map (PAN_ARCH=10) — grounding for the faithful port

**Date:** 2026-06-27. **Source:** Mesa `main` (gitlab project 176) via API, read in full.
**Why:** 13 boots of per-descriptor fixes failed identically (tiler runs but `RUN_FULLSCREEN`
emits no geometry). This maps panvk's *whole* render-pass machinery to find what we never built.

## The thing we never built: the per-subqueue context (r90:r91)

panvk's entire tiler/fragment path is driven by a persistent **`panvk_cs_subqueue_context`** BO,
held in CS register pair **r90:r91** (`PANVK_CS_REG_SUBQUEUE_CTX_START = 90`,
`panvk_cmd_buffer.h:292`). Loaded once per subqueue in the root CS via `cs_move64_to(r90, ctx_va)`
(`panvk_vX_gpu_queue.c:482`). Every per-draw `cs_load_to(dst, cs_subqueue_ctx_reg(b), offset)` is
a LOAD_MULTIPLE based at r90:r91. **Our driver never sets r90:r91** → the tiler's bookkeeping
(iter_sb, syncobjs, tiler_oom_ctx) reads uninitialized memory → "runs but emits nothing."

### v10 byte layout (`panvk_cmd_buffer.h:142-184`, aligned 64)
`syncobjs`@0 (u64), `iter_sb`@8 (u32; v10 only — on ≥11 it's pad, so offsets are arch-specific),
`last_error`@12, `reg_dump_addr`@16 (u64), `render.desc_ringbuf`@24 (24B:
`{syncobj@0,ptr@8,pos@16,pad@20}`), `render.tiler_heap`@48 (u64 = TILER_HEAP **descriptor** VA),
`render.geom_buf`@56 (u64 = `(tiler_heap+4096)|(65536>>12)`), `render.oq_chain`@64,
`tiler_oom_ctx.*`@112+. Crucial loaded-by-offsetof fields: syncobjs@0, tiler_heap@48, geom_buf@56.

## Sync-object array + handoff
`panvk_cs_sync64 {u64 seqno; u32 error; u32 pad}` (16B, slot-stride `ALIGN_POT(16,64)=64`), one
per subqueue; **every seqno pre-init to 1** (`gpu_queue.c:501-505`); base VA → ctx.syncobjs@0.
VT=slot0, FRAG=slot1. VT `flush_tiling`: FINISH_TILING, vt_end(deferred), `SYNC_ADD64(+1 →
syncobjs[VT], scope=CSG)`. FRAG `wait_finish_tiling`: `SYNC_WAIT64(GREATER, ref=progress_seqno+rel,
syncobjs[VT])` before RUN_FRAGMENT. Ref starts 0, seqno starts 1 → first GREATER passes.

## Per-subqueue ROOT CS preamble (persists across submits, `gpu_queue.c:480-514`)
1. `MOVE64 r90 ← ctx_va`. 2. v10: `SET_SB_ENTRY{ep=SB_ITER(0)=3, other=SB_LS=0}`. 3. (VT+FRAG only)
`MOVE64 r66 ← tiler_heap.context.dev_addr` + `HEAP_SET r66`. 4. `cs_end`.

## Two-subqueue model
**One CSG, multiple CS streams**; subqueue id = stream index (VERTEX_TILER=0, FRAGMENT=1,
COMPUTE=2). `GROUP_CREATE` with N `queue_create{priority, ringbuf_size=64KB}`. Both kicked in one
`GROUP_SUBMIT` (one `queue_submit{queue_index,stream_addr,stream_size}` per non-empty subqueue);
kernel rings each per-queue doorbell; they run concurrently; inter-subqueue sync is purely the
on-GPU SYNC_ADD64/SYNC_WAIT64 (no kernel round-trip).

## v10 instruction encodings (for the port)
- SYNC_WAIT64 op=53/0x35: ErrorReject@0, Condition@28 (Lequal=0,Greater=1), Data(ref reg)@32:8,
  Address(base reg)@40:8, Opcode@56. (No async/scoreboard fields.)
- SYNC_ADD64 op=51/0x33 (in tree): ErrorProp@0, Scope@1:2 (System=0,CSG=2), WaitMask@16:16,
  Data@32:8, Address@40:8, SignalSlot@48:4, Opcode@56.
- LOAD_MULTIPLE op=20/0x14: Offset@0:16(int), Mask@16:16, Address@40:8, BaseReg(first dst)@48:8,
  Opcode@56. STORE_MULTIPLE op=21/0x15: same, BaseReg=first src.
- `cs_move_reg32` lowers to ADD_IMMEDIATE32 (op 16) #0 on v10 (no MOVE_REG32).

## Tiler heap (two objects — do not conflate)
- `render.tiler_heap`/tiler-ctx Heap@word6 = **TILER_HEAP descriptor** VA (size/base/bottom/top;
  base=first_chunk, bottom=base+64, top=base+size).
- HEAP_SET operand = **kernel heap context** VA (zeroed; FW-managed; OOM growth). The tiler writes
  the polygon list into chunks starting at base+64; OOM only when binning overflows the initial
  (kernel-pre-linked) chunk set. We approximate the kernel context with a zeroed BO + host-polled
  OOM responder + single chunk.

## MVP for the bare-metal port (faithful tiler→fragment skeleton)
BOs: syncobjs(1, seqno 0/0 scheme), VT+FRAG subqueue ctx(2), tiler heap desc + zeroed heap-set
ctx(have), TILER_CONTEXT(have, CPU-packed), FBD+RT(have), DCD(have). NOT needed: desc_ringbuf
(SIMULTANEOUS_USE only), oom_fbd + TILER_OOM exception handler + ir_descs (we host-poll OOM),
TILER_HEAP_CREATE ioctl (bare-metal). NEW: subqueue ctx + r90:r91 + root preamble; two CS streams
(slots 0/1); SYNC_ADD64/SYNC_WAIT64 handoff. Must-keep invariants: ctx VA in r90:r91; VT signals
syncobjs[0], FRAG SYNC_WAIT64 GREATER on it before RUN_FRAGMENT; HEAP_SET(context) in each VT/FRAG
root; tiler-ctx Heap@word6 = TILER_HEAP descriptor VA; iter_sb at offset 8.

Implementation plan: `docs/superpowers/plans/2026-06-27-mali-panvk-faithful-render-pass.md`.
Design: `docs/superpowers/specs/2026-06-27-mali-panvk-faithful-render-pass-design.md`.
