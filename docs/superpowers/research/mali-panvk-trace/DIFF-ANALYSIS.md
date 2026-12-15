# panvk reference trace vs ours — the 18-boot bug, found

**Date:** 2026-06-28. **How:** built Mesa (panvk + drm-shim) in Docker, faked a Mali-G610
(`PAN_GPU_ID=a867`), ran a headless clear+fullscreen-triangle (`tri.c`) under the noop
panthor shim with `PANVK_DEBUG=trace`. `pandecode_cs_binary` statically decoded the real CS
+ descriptors — NO board, NO real GPU. Raw dumps: `panvk-draw.txt` (the draw), `panvk-init.txt`
(subqueue init). This is ground truth for how a working driver drives a G610 on this firmware.

## HEADLINE: we used the wrong instruction + zero tiler flags

| | OURS (18 boots) | panvk (works) |
|---|---|---|
| Draw instruction | **`RUN_FULLSCREEN` (0x08)** | **`RUN_IDVS` (0x06)** |
| `TILER_FLAGS` (r56) | **`0x00000000`** (Draw mode = None) | **`0x00430008`** = Draw mode **Triangles(8)** \| Low Depth Cull \| High Depth Cull \| Unk(1) |
| Draw/fragment | single stream | **two subqueues**: VT (RUN_IDVS+FINISH_TILING+SYNC_ADD64) → FRAG (SYNC_WAIT64gt + RUN_FRAGMENT) |

With `RUN_FULLSCREEN` + `TILER_FLAGS=0`, the tiler had **no primitive type to assemble** → it
ran, OOM'd for a chunk, but binned zero primitives (geom_buf empty, Completed top==bottom, no
fault) — exactly our symptom every boot. `RUN_FULLSCREEN` is panvk's vk_meta fast-path that
expects flags=0 and self-supplies geometry in a way that did not work for us; a *real* geometry
draw uses `RUN_IDVS` with `Draw mode=Triangles` in `TILER_FLAGS`.

## The exact IDVS register recipe panvk emits before RUN_IDVS (subqueue 0 / VERTEX_TILER)

Register → IDVS SR name (v10.xml `IDVS SR` enum). `dN` = 64-bit MOVE48, `rN` = 32-bit MOVE32.

```
d24 TSD_0            = <local storage>          (we set ✓)
d40 TILER_CTX        = <tiler ctx>              (we set ✓)
d50 BLEND_DESC       = <blend desc> | count     (we put blend in DCD; panvk sets SR r50)
d0  SRT_0/VERTEX_SRT = <vs resource table>      (WE DON'T SET — was 0)
d16 VERTEX_POS_SPD   = <vs position SPD>        (we set ✓)
d18 VERTEX_VARY_SPD  = 0                         (we set ✓)
d4  SRT_2/FRAGMENT_SRT = <fs resource table>    (WE DON'T SET — was 0)
d20 FRAGMENT_SPD     = <fs SPD>                  (we set ✓)
r56 TILER_FLAGS      = 0x430008  (Triangles!)   (WE SET 0 ❌ — THE BUG)
r48 VARY_SIZE        = 0
r57 DCD0             = 0x81002B                  (ours DCD0=0x800200 — differs; see below)
r58 DCD1             = 0x1FFFF                   (ours 0x1FFFF ✓)
r38 DCD2             = 0x1000                    (ours 0x1000 ✓)
d52 ZSD              = <depth/stencil>          (we put ZSD in DCD; panvk sets SR r52)
r42 SCISSOR_BOX w0   = 0
r43 SCISSOR_BOX w1   = (maxY<<16)|maxX           (we set ✓)
r44 LOW_DEPTH_CLAMP  = 0                          (WE DON'T SET)
r45 HIGH_DEPTH_CLAMP = 0x3F800000 (1.0)          (WE DON'T SET — put min/max_z in DCD instead)
r32 GLOBAL_ATTRIBUTE_OFFSET = 0                  (WE DON'T SET)
r33 INDEX_COUNT      = 3                          (we set ✓)
r34 INSTANCE_COUNT   = 1                          (we set ✓)
r35 INDEX_OFFSET     = 0                          (WE DON'T SET)
r36 VERTEX_OFFSET    = 0                          (WE DON'T SET)
r37 INSTANCE_OFFSET  = 0                          (WE DON'T SET)
RUN_IDVS.varying_srt0.varying_fau0.varying_tsd0.frag_srt1.frag_tsd0  r0, #0
FINISH_TILING
... HEAP_OPERATION.vt_end + SYNC_ADD64 (signal VT syncobj) ...
```
(The `STORE_MULTIPLE [d66 ...] r0..r60` after RUN_IDVS are the trace register-dump tracepoints,
NOT part of the draw — ignore.)

## DCD0 (r57) decode: panvk 0x81002B vs ours 0x800200 (Draw struct word 0x39)
- panvk 0x81002B = Allow-forward-pixel-to-kill(0) | Allow-forward-pixel-killed(1) |
  Pixel-kill-op=2(bit3) | ZS-update-op=2(bit5) | Front-face-CCW(bit16) | Scissor-to-bbox(bit23).
- ours 0x800200 = Clean-Fragment-Write(bit9) | Scissor-to-bbox(bit23). **Missing the
  pixel-kill/forward flags + Front-face-CCW.** (Fragment-stage correctness; secondary to the
  tiler-flags bug but worth matching.)

## Two-subqueue model (confirmed required)
- **Subqueue 0 (VERTEX_TILER):** the IDVS draw above → FINISH_TILING → `HEAP_OPERATION.vt_end`
  → `SYNC_ADD64.csg [syncobjs[VT]]`.
- **Subqueue 1 (FRAGMENT):** `SET_EXCEPTION_HANDLER`, build FBD/bbox, `SYNC_WAIT64gt.inherit`
  on the VT syncobj, then `RUN_FRAGMENT.tile_order=zorder` → `FINISH_FRAGMENT.frag_end`
  → `SYNC_ADD64`. (Separate CS stream, kicked concurrently; handoff is the on-GPU sync.)
- Subqueue init preamble per queue: `MOVE48 d90,<ctx>` ; `SET_SB_ENTRY #3,#0` ; (VT/FRAG)
  `MOVE48 d66,<heap_ctx>` ; `HEAP_SET d66`. (heap_ctx was #0x0 in the shim — the real one is
  from TILER_HEAP_CREATE; our zeroed BO is the right analogue.)

## Fix plan (RUN_IDVS pivot, now fully grounded)
1. Add `OP_RUN_IDVS=0x06` + `run_idvs(flags_override, draw_id_reg, sel modifiers)` to csf.rs.
   Encoding (current Mesa RUN_IDVS): opcode 6; resource selectors as modifiers; flags_override
   in low bits (OR'd with DCD2/r38 at runtime per v10.xml "IDVS launch").
2. In the VT CS: set the full IDVS SR file above — critically `r56 TILER_FLAGS=0x430008`
   (Triangles|cull), `r57/58/38` DCD0/1/2 as SR (not a DCD ptr), `d52 ZSD`, `d50 BLEND`,
   `r44/45` depth clamps, `r32/35/36/37` offsets, `d0/d4` SRTs (0 OK if no resources). Replace
   `RUN_FULLSCREEN` with `RUN_IDVS`.
3. Keep the two-subqueue VT/FRAG split (build_vt_cs + build_frag_cs already scaffolded) with the
   SYNC_ADD64 / SYNC_WAIT64gt handoff.
4. TILER_FLAGS recompute: Draw mode=Triangles(8); depth-cull bits per panvk (0x430008 here);
   keep our scissor/fb dims.

This converts "tiler bins nothing" into a real triangle that bins → fragment → pixels.
The reference trace (`panvk-draw.txt`) is the byte-for-byte oracle for every value.
