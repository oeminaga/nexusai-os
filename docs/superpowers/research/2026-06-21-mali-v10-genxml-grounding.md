# Mali-G610 (Valhall v10) genxml field grounding — clear-to-color path (2026-06-21)

Field-level constants for the GPU-clear→VOP2 milestone, extracted by deep-research
(task `wuc1jy72f`, 101 agents) from Mesa `genxml v10.xml` + `pan_fb.c` via mirrors
(android.googlesource upstream-main; G610 forks Saikatsaha1996/mesa-Panfrost-G610,
yanyitech/mesa). gitlab.freedesktop.org is anti-bot-walled. **The builders in the
plan implement these exact values; the on-silicon iteration variables are flagged.**

genxml bit notation: `start = "W:B"` = dword W, bit B (absolute bit = W*32 + B);
`size="8"` on address/data fields = 8 BYTES (64-bit). "word N" = 32-bit dword N.

## ✅ RESOLVED: linear color writeback IS supported

Render Target field **`Writeback Block Format`** (4 bits, `start 1:8`, type
`Block Format`) selects layout. **`Block Format` enum: Tiled U-Interleaved=1,
Linear=2, AFBC=12, AFBC Tiled=13** (0 = hang sentinel). **Set = 2 (Linear)** → a
row-major, arbitrary-stride surface VOP2 reads as raw XRGB8888. (Three competing
claims that pan_fb.c hardcodes Tiled were REFUTED 0-3/1-2/1-2.) ⚠️ On-silicon
honor of Linear=2 by the fragment tile-store is the load-bearing risk (verify on HW).

## CS instructions (opcode value 7 for Fragment is STABLE across schemas)

CS opcode inventory (G610 fork): NOP=0, Wait=3, Compute=4, Tiler=5, IDVS=6,
**Fragment=7**, FlushTiler=9, HEAPCLEAR=11, AddImm=17, LDR=20, STR=21, Slot=23,
Call=32, Tailcall=33, Resources=34, EVADD=37, EVSTR=38, EVWAIT=39, HEAPCTX=48,
HEAPINC=49, **EVADD64=51 (=0x33)**, EVSTR64=52, EVWAIT64=53. (EVADD64=0x33 is the
"SYNC_ADD64" of upstream-main — same opcode, the completion/scoreboard add.)

**⚠️ SCHEMA DIVERGENCE — two encodings of the fragment-launch instruction:**
- **upstream-main** `CS RUN_FRAGMENT` (size 2 = 8 bytes): Enable TEM bit0; Tile
  Order 4 bits @start4 (Z Order=0); Progress Increment 1 bit @start32 (Increment=1);
  Opcode @63:56 = 7. `CS FINISH_FRAGMENT`: Increment Fragment Completed bit0; Signal
  slot 4 bits @start48; Opcode@63:56. `CS SYNC_ADD64`: Data reg @start32, Address
  reg @start40, Signal slot @start48, Opcode@63:56.
- **G610 fork** `Fragment launch` (layout=ins, op=7): Has Tile Enable Map bit0; Tile
  render order 3 bits @start4 (default Z Order); Unk bit32. Plus `Fragment Job
  Payload` (layout=cs) + `Fragment Job` aggregate (align 128).
- **PLAN CHOICE:** implement the **G610-fork** schema (target HW is RK3588 G610),
  i.e. Fragment op=7 (Has Tile Enable Map=0, Tile render order=0/Z-Order). If the
  clear faults, the upstream-main field layout (Progress Increment @32) is the first
  on-silicon variant to try. Both decode opcode 7 — the geometry/tile-order bits are
  the differing surface.

**FBD pointer wiring (panvk `get_fb_descs`):** `cs_move64_to(cs_sr_reg64(FRAGMENT,
FBD_POINTER=reg40), fbd_gpu_va | fbd_flags)` — FBD flag bits OR'd into the LOW bits
of the FBD VA; `fbd_flags` is the return of `pan_emit_fb_desc` (PAN_ARCH<14 returns
`tag.opaque[0]`). The clear-path bbox regs (from prior research): reg42 =
`(miny<<16)|minx`, reg43 = `(maxy<<16)|maxx`.

## FRAMEBUFFER descriptor (`Framebuffer` aggregate, align 64)

`Parameters` section @offset 0 (words 0-15, ~64 B) + `Padding` section @offset 64
(16 B). **Total ≥ 80 B; 64-byte aligned.** Fields (G610-fork offsets):
- Width 16 bits @**8:0**, `minus(1)` (⚠️ upstream-main: @6:0 — on-silicon variant)
- Height 16 bits @**8:16**, `minus(1)` (⚠️ upstream-main: @6:16)
- Sample Count 3 bits @11:0, `log2`, **=0 for 1 sample** (stable)
- Sample Pattern 3 bits @11:3
- Effective Tile Size 4 bits @11:9, `log2` (⚠️ value for a single color target =
  on-silicon variable; start with the common 16×16 → encoding TBD-on-HW)
- Render Target Count 4 bits @11:19, `minus(1)`, **=0 for 1 RT** (stable)
- Z/S Write Enable @12:18 / 12:8; Has ZS CRC Extension @12:21 — **all 0 (no DS)**
- Z Clear 32-bit float @word13 (0.0 for no DS)
- Tiler address 64-bit @word14 — **0 for a clear-only (no-tiler) pass** (⚠️ verify a
  pure clear tolerates a zero tiler; prior research: clear sets `needs_tiling=false`)

## RGB Render Target descriptor (`Render Target`, align 64)

- Internal Format 6 bits @0:26 (`Color Buffer Internal Format`): **R8G8B8A8 = 1**
- Internal Buffer Offset 12 bits @0:4, `shr(4)` (0)
- Write Enable 1 bit @1:0 = **1**
- Writeback Format 5 bits @1:3 (`Color Format`): **R8G8B8A8 = 19**
- **Writeback Block Format 4 bits @1:8 (`Block Format`): = 2 (Linear)**
- Writeback MSAA 2 bits @1:12 (0)
- sRGB 1 bit @1:14 (0); Dithering Enable 1 bit @1:15 (panvk sets 1; 0 fine for clear)
- Swizzle 12 bits @1:16 — **sets channel order (RGBA vs BGRA)**; calibrate to VOP2's
  ARGB8888 read (on-silicon, like the RGA-fill color calibration)
- RGB color surface 128 bits @word8 (`RT Buffer`): Base 64-bit @0:0 (surface GPU VA),
  Row Stride 32-bit uint @word10 (**bytes**), Surface Stride 32-bit uint @word11
- Clear 128 bits @word12 (`RT Clear`): Color 0..3 each 32-bit uint; for 32-bpp the
  packed clear lands in **Color 0 @word12**.

**Clear color packing:** `pan_pack_color(pan_blendable_formats, packed[4], &color,
R8G8B8A8, dithered=false)` → `Color0=packed[0]`. ⚠️ Format-table-driven, NOT a raw
copy — the exact opaque-red word + the Swizzle are an on-silicon calibration
(expect a "wrong color" first boot, like the RGA-fill green). Starting guess for
R8G8B8A8 identity-swizzle opaque red `(1,0,0,1)`: bytes [R=FF,G=00,B=00,A=FF] →
u32-LE `0xFF0000FF`; adjust Swizzle/word until VOP2 shows red.

## Completion + cache (from clear-path research `wrhqv8f52`)

- Completion: `Fragment launch` then `FINISH_FRAGMENT`(increment) + **EVADD64
  (op 51/0x33)** add to a syncobj; CPU polls the syncobj `>= seqno` (DC IVAC before
  read). Alt: JOB_INT block (RAWSTAT 0x1000, per-CSG bit).
- GPU cache: `GPU_CMD`@0x30 `GPU_FLUSH_CACHES` = `GPU_CMD_DEF(4, (l2)|(lsc<<4)|
  (oth<<8))`, CACHE_CLEAN=BIT0/CACHE_INV=BIT1; done = `CLEAN_CACHES_COMPLETED`
  BIT(17) in GPU IRQ block (RAWSTAT 0x20/CLEAR 0x24/MASK 0x28/STAT 0x2c). ⚠️ verify
  GPU_CMD path vs older AS_COMMAND FLUSH_MEM for the G610 firmware revision.
- CPU side (non-coherent walker): clean FBD + RT desc + CS ring before doorbell;
  after completion, invalidate the CPU view of the RT before VOP2 reads it.

## Open on-silicon iteration variables (expect flash cycles, like firmware bring-up)
1. Fragment-launch field layout (fork vs main) — try fork first.
2. FRAMEBUFFER Width/Height word offset (8 vs 6).
3. Effective Tile Size encoding for a single color target.
4. Whether a clear tolerates Tiler address = 0 (no tiler context).
5. Linear=2 honored by the tile-store on real silicon (the #1 risk).
6. Clear-color word + Swizzle calibration to VOP2's ARGB8888.
7. GPU_CMD vs AS_COMMAND cache-flush path.
