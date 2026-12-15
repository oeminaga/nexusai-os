# What OUR driver emits — decoded reference for the panvk/panfrost trace byte-diff

**Date:** 2026-06-28. **Purpose:** when the `PAN_MESA_DEBUG=trace` pandecode dump from a
real draw on this firmware arrives, diff it field-by-field against the values below (decoded
from on-silicon boot #17, commit 56e3b86, `gpu fullscreen-clear 0xff0000`). Whatever a
known-good draw does differently is the bug.

## CS instruction stream (33 words, decoded from the boot #17 ring dump)

```
[0]  015A000011232000  MOV48  r90 = subqueue_ctx_va            (PANVK_CS_REG_SUBQUEUE_CTX_START)
[1]  012E000011028000  MOV48  r46 = heap_set_ctx_va            (zeroed 32B kernel heap ctx)
[2]  30002E0000000000  HEAP_SET r46
[3]  0128000011027000  MOV48  r40 = tiler_ctx_va               (IDVS.TILER_CTX)
[4]  0238000000000000  MOV32  r56 = 0                          (IDVS.TILER_FLAGS = PRIMITIVE_FLAGS)
[5]  022A000000000000  MOV32  r42 = 0                          (IDVS.SCISSOR_BOX w0: MinX|MinY)
[6]  022B0000086F077F  MOV32  r43 = 0x086F077F                 (SCISSOR w1: MaxX=1919 | MaxY=2159<<16)
[7]  012C000011029000  MOV48  r44 = dcd_va                     (DCD pointer, RUN_FULLSCREEN operand)
[8]  0110000010FD4000  MOV48  r16 = vs_spd_va                  (IDVS.VERTEX_POS_SPD)
[9]  0112000000000000  MOV48  r18 = 0                          (IDVS.VERTEX_VARY_SPD)
[10] 0114000011029090  MOV48  r20 = dcd_va+0x90                (IDVS.FRAGMENT_SPD = embedded FS SPD)
[11] 0221000000000003  MOV32  r33 = 3                          (IDVS.INDEX_COUNT = vertex count)
[12] 0222000000000001  MOV32  r34 = 1                          (IDVS.INSTANCE_COUNT)
[13] 0118000010FD5000  MOV48  r24 = local_storage_va           (IDVS.TSD_0 = LOCAL_STORAGE)
[14] 1700000000000003  SET_SB_ENTRY ep=3(SB_ITER0) other=0(SB_LS)
[15] 3100000000000000  HEAP_OPERATION vt_start (VERTEX_TILER_STARTED)
[16] 220000000000000E  REQ_RESOURCE/ENDPT 0x0E (IDVS|tiler|fragment)
[17] 0800002C00000000  RUN_FULLSCREEN  DCD=r44, flags=0        (opcode 0x08)   <-- the draw
[18] 0900000000000000  FINISH_TILING                          (opcode 0x09)
[19] 3101000100080000  HEAP_OPERATION vt_end DEFERRED (wait 1<<3, signal slot1)
[20] 03000000000?0002  WAIT slot1 (mask 0x02)  <-- CS PARKS HERE (extract=0xA0), no fault
[21] 0128000...(fbd)   MOV48  r40 = fbd_va|flags              (FRAGMENT.FBD_POINTER)
[22] 022A.. r42 bbox_min ; [23] 022B.. r43 bbox_max
[24] 0700..             RUN_FRAGMENT
[25] MOV r48=sync ; [26] MOV r50=1 ; [27] WAIT slot3 ;
[28] MOV r52=0 flush_id ; [29] FLUSH_CACHE2 ; [30] WAIT slot2 ;
[31] SYNC_ADD64 ; [32] ERROR_BARRIER
```
**Observed:** CS executes [0]..[19], parks at [20] WAIT slot1 forever. TILER_OOM raised +
serviced (chunk 0x..6040 handed over). RUN_FULLSCREEN [17] + FINISH_TILING [18] ran but the
tiler endpoint never drained slot 3 ⇒ vt_end [19] (deferred on tiler slot) never signals
slot1 ⇒ WAIT [20] hangs. No CS_FAULT/CS_FATAL/MMU fault.

## Descriptors (decoded from boot #17 dumps)

### TilerContext (192B; HW fills heap_start/end/completed) — tctx dump
```
Polygon List @0      = 0x0                       (panvk also 0 — HW/FW fills)
Hierarchy Mask @2:0  = 0xFF
flags @2:16          = 0x04  (bit18 First provoking vertex = 1; sample_pattern 0; layer 1)
FB Width  @3:0       = 1919(+1=1920)             (minus(1))
FB Height @3:16      = 2159(+1=2160)
Layer count @4       = 0(+1=1) / Layer offset 0
Heap    @6           = 0x11016000  (TilerHeap descriptor: Base/Bottom/Top of 1 chunk)
Scratch @8           = 0x11017010  (geom_buf = (heap_desc+4096)|0x10)
Heap Start @10 (HW)  = 0x10FD6040  <-- chunk_base+0x40
Heap End   @12 (HW)  = 0x10FD6040  <-- EQUAL to start ⇒ ZERO primitives binned
```

### DCD / DRAW (176B buffer: DrawNoCs 128 + Blend 16 + ShaderProgram 32) — dcd dump
```
word0 @0x00 = 0x00800200   (DCD0 / flags_0)
word1 @0x04 = 0x0001FFFF   (DCD1 / flags_1)
word4 @0x10 = 0x00000000
word5 @0x14 = 0x00001000   (DCD2 / flags_2)  <-- RUN_IDVS would OR this into r38
word7 @0x1C = 0x3F800000   (maximum_z = 1.0f)  ; minimum_z = 0
embedded FS ShaderProgram @0x90 (dcd+144): word0=0x80000128 (Type Shader|Stage Fragment|
   coverage GL|regalloc 32/thread), word1=Preload 0x3000 (R60|R61), word2/3=FS binary VA
```

### VS ShaderProgram (vs_spd_bo, 32B) — what we pack
```
word0 = 0x80000138  (Type Shader(8)|Stage Vertex(3)<<4|warp_limit Half(1)<<8|regalloc 32/thread(2)<<30)
word1 = 0x00001800  (Preload: R59 pos-buf LinearID bit11 | R60 gl_VertexID bit12)
word2/3 = vs_code_bo VA
```

### LOCAL_STORAGE (local_storage_bo, 32B) — what we pack
```
word0 = 0  (TLS Size 0)
word1 = 0x0000001F  (WLS Instances = 31 = "No Workgroup Mem")
rest  = 0
```

### FBD (FRAMEBUFFER, from boot FBD dump) — fbd_rt_bo first 0x90 bytes
```
fbd+0x10 word = 0x1102b000 (?), fbd+0x20/0x28 = 0x086F077F (tiling area), fbd+0x2c=0x01008880,
fbd+0x38 = 0x11026000 (tiler ptr region), fbd+0x50: 04 00 00 00 / 80 00 82 99 (RT0),
fbd+0x70: 10 00 00 00 / 1e 00 ... / 00 fd 20 00 (RT base / stride / pa), fbd+0x82 = ff (clear color hi?)
```

## Diff checklist (when the trace arrives)
1. **Instruction encoding**: does the trace use RUN_IDVS(0x06) or RUN_FULLSCREEN(0x08) for the
   draw? Exact opcode-word bits. (Resolves the 23.0-vs-current genxml encoding mismatch.)
2. **Which IDVS SR regs** does it MOV before the draw, and to what — esp. VERTEX_POS_SPD,
   VERTEX_VARY_SPD, FRAGMENT_SPD, DCD0/1/2 (r57/58/38), ZSD (r52), BLEND_DESC (r50),
   INDEX_COUNT (r33), INSTANCE_COUNT (r34), TSD_0 (r24). Anything it sets that we don't.
3. **TILER_CONTEXT** field values vs ours (esp. anything non-zero we leave 0).
4. **DRAW/DCD** flag words (0,1,5) vs our 0x00800200 / 0x0001FFFF / 0x00001000.
5. **VS ShaderProgram** word0/Preload vs our 0x80000138 / 0x1800 — and crucially whether a
   real VS Preload differs (does the HW deliver gl_VertexID in r60? pos-buf id in r59?).
6. **The endpoint/scoreboard + sync handoff** sequence vs ours (SET_SB_ENTRY, vt_start/end,
   the tiler→fragment WAIT).
7. **CSG/global setup** if the trace exposes it (allow masks, endpoint_req, core mask).
