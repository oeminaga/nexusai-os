# Mali Compute Rectangle-Fill Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax.

**Goal:** A GPU compute primitive `gpu compute-fill <x> <y> <w> <h> <color>` that fills an arbitrary axis-aligned rectangle of the live VOP2 framebuffer with a solid color via a 2D `RUN_COMPUTE` dispatch — the efficient building block for GUI fills (only touches the rect's pixels, subsumes full-screen clear when rect = whole screen).

**Architecture:** Reuse the proven compute submission path (`run_group_clear`, commit 3cdd6ad). New 2D-dispatch shader `fb_rect_cs` computes `addr = base' + py*stride + px*4` (base' = base + y0*stride + x0*4 folded on the CPU) with a branchless `px<w` bounds-select (`CSEL`) redirecting overshoot threads to a harmless scratch BO. Runtime parameters (base'/stride/width/color/scratch) are baked into the shader as `IADD_IMM.i32` immediates and patched per-call into a private blob copy — zero uniform-load latency, builds only on the proven immediate mechanism.

**Tech Stack:** Bare-metal AArch64 `#![no_std]`, Mali-G610 Valhall CSF (PAN_ARCH=10), Mesa v10.xml genxml, Mesa `asm.py` Valhall assembler (`.state/mesa`).

## Global Constraints

- Work on `main`; path-scoped `git add`; do NOT push; commit trailer `Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>`.
- NEVER edit `src/main.rs`, `src/drivers/vop2_rk3588.rs`, `src/kernel/python.rs`, `src/drivers/usb_xhci.rs`, `scripts/prepare_board_images.sh`.
- Bare-metal build: `cargo check --features gpu-mali-rk3588,display-native-rk3588s`. Host tests: `cargo test-host --test kernel_unit_tests <filter>`.
- Study refs (Mesa), don't guess driver/shader code. Assemble + disasm-verify every shader change.
- RT maps GPU VA `0x10000000` → PA `0xE0000000`; FB stride = width*4. A hung job WEDGES the CSG → cold-reboot + run the test command FIRST.
- 2D preload (compiler.h `bi_preload_reg`, arch≥9): `GLOBAL_ID_0→r60` (px), `GLOBAL_ID_1→r61` (py).
- COMPUTE SR (v10.xml): SRT_0=0, FAU_0=8, SPD_0=16, TSD_0=24, GLOBAL_ATTR=32, WG_SIZE=33, JOB_OFFSET_X/Y/Z=34/35/36, JOB_SIZE_X/Y/Z=37/38/39. `WG_SIZE = (wg_x-1)|(wg_y-1)<<10|(wg_z-1)<<20`.
- Compute SPD word0 = `0x80000018` (Type=Shader8|Stage=Compute1<<4|RegAlloc=32/thread2<<30); word1 = Preload. Rect shader reads r60+r61 → preload = R60(bit12)|R61(bit13) = `0x3000`.
- `IADD_IMM.i32`'s 32-bit immediate is stored as 4 contiguous little-endian bytes at instruction_offset+1 (verified empirically against fb_fill_cs: 0x10000000 @ blob offset 9, 0x00FF0000 @ 49).

---

## File Structure

- `assets/mali/shaders/fb_rect_cs.vasm` + `.valhallblob` — NEW 2D rect-fill shader (16 instrs) with 5 sentinel immediates.
- `src/drivers/mali/graphics.rs` — NEW: `RECT_PARAM_SENTINELS`, `patch_rect_params()`, `ComputeRectCs` + `build_compute_rect_cs()` (or generalize the CS builder for JOB_SIZE_Y), `compute_rect_fill_physical()` + `compute_rect_bo()`. Reuses `compute_wg_size_packed`, `pack_subqueue_context`, `run_group_clear`.
- `src/drivers/mali/mod.rs` — NEW `gpu_compute_fill(x,y,w,h,color)`.
- `src/kernel/cli.rs` — NEW `gpu compute-fill <x> <y> <w> <h> <color>` verb.
- `tests/kernel_unit_tests.rs` — host tests for `patch_rect_params`, `build_compute_rect_cs`, sentinel uniqueness.

---

## Task 1: Author + assemble the 2D rect-fill shader

**Files:**
- Create: `assets/mali/shaders/fb_rect_cs.vasm`, `assets/mali/shaders/fb_rect_cs.valhallblob`

The shader: r60=px, r61=py. Compute `addr = base' + py*stride + px*4`, store `color` if `px<w` else to scratch. Params are sentinel `IADD_IMM.i32` immediates (distinctive values, patched at runtime). Uses ONLY proven patterns (IADD_IMM, MOV, SHADDX.s64 with zero-extended pairs) plus IMUL.i32 + CSEL.u32.lt (confirmed in ISA.xml + test corpus).

- [ ] **Step 1: Write `fb_rect_cs.vasm`**

```
# Mali-G610 (Valhall, PAN_ARCH=10) 2D compute rectangle-fill kernel.
#
# Dispatched 2D: WG=(64,1,1), JOB_SIZE=(ceil(w/64), h, 1). Preload GLOBAL_ID_0->r60 (px),
# GLOBAL_ID_1->r61 (py). Writes `color` to FB pixel (x0+px, y0+py) when px<w (the X axis may
# overshoot w because JOB_SIZE_X rounds up; overshoot threads write to a harmless scratch BO).
#
# addr = base' + py*stride + px*4, where base' = RT_base + y0*stride + x0*4 (folded on the CPU).
# Five params are sentinel IADD_IMM.i32 immediates, patched per-call (see patch_rect_params):
#   0xBBBB0000 = base' lo    0xCCCC0000 = stride bytes   0xDDDD0000 = width w
#   0xEEEE0000 = scratch lo  0xAAAA0000 = color
MOV.i32 r10, 0x00000000
# r2:r3 = base' (lo patched; hi=0, framebuffer VA < 0x11000000)
IADD_IMM.i32 r2, r10, #0xBBBB0000
MOV.i32 r3, 0x00000000
# r4 = stride bytes (patched); r5 = py*stride; r5:r6 = row offset (64-bit, hi=0)
IADD_IMM.i32 r4, r10, #0xCCCC0000
IMUL.i32 r5, r61, r4
MOV.i32 r6, 0x00000000
# r2:r3 += r5:r6  (base' + row_off)
SHADDX.s64 r2, r2, r5, shift:0
# r8:r9 = px (r60) zero-extended; r2:r3 += (r8:r9 << 2) = + px*4 -> real pixel addr
IADD_IMM.i32 r8, r60, #0x00000000
MOV.i32 r9, 0x00000000
SHADDX.s64 r2, r2, r8, shift:2
# bounds: px(r60) < w(r0) ? real(r2:r3) : scratch(r12:r13). Branchless CSEL on both halves.
IADD_IMM.i32 r0, r10, #0xDDDD0000
IADD_IMM.i32 r12, r10, #0xEEEE0000
MOV.i32 r13, 0x00000000
CSEL.u32.lt r2, r60, r0, r2, r12
CSEL.u32.lt r3, r60, r0, r3, r13
# r1 = color (patched); store 32-bit to [r2:r3]. .end terminates + flushes the warp.
IADD_IMM.i32 r1, r10, #0xAAAA0000
STORE.i32.slot0.end @r1, r2, offset:0
```

- [ ] **Step 2: Assemble**

Run: `python3 tools/mali_compile_shader.py assets/mali/shaders/fb_rect_cs.vasm assets/mali/shaders/fb_rect_cs.valhallblob`
Expected: exit 0, blob written. If the assembler rejects IMUL/CSEL operand syntax, adjust per the test corpus (`.state/mesa/src/panfrost/bifrost/valhall/test`): CSEL form is `CSEL.u32.lt dst, cmpA, cmpB, ifTrue, ifFalse`; IMUL form is `IMUL.i32 dst, a, b`. Re-assemble until exit 0.

- [ ] **Step 3: Disasm-verify the round-trip**

Run: `python3 .state/mesa/src/panfrost/bifrost/valhall/disasm.py assets/mali/shaders/fb_rect_cs.valhallblob`
Expected: 16 instructions matching the source (IMUL.i32, two SHADDX, two CSEL.u32.lt, STORE.i32...end). Confirm the 5 sentinels (`0xBBBB0000`, `0xCCCC0000`, `0xDDDD0000`, `0xEEEE0000`, `0xAAAA0000`) each appear once.

- [ ] **Step 4: Verify each sentinel is a unique, byte-aligned 4-byte LE value in the blob**

Run:
```bash
python3 - <<'PY'
b=open("assets/mali/shaders/fb_rect_cs.valhallblob","rb").read()
for n,v in [("base",0xBBBB0000),("stride",0xCCCC0000),("width",0xDDDD0000),("scratch",0xEEEE0000),("color",0xAAAA0000)]:
    le=v.to_bytes(4,"little"); idx=[i for i in range(len(b)-3) if b[i:i+4]==le]
    print(n, le.hex(), idx, "OK" if len(idx)==1 else "FAIL-NOT-UNIQUE")
PY
```
Expected: every param prints exactly one offset and `OK`. If any is `FAIL-NOT-UNIQUE` or absent, the assembler pooled it into a constant table or split it — change that sentinel to a more distinctive value and re-assemble. (This proves `patch_rect_params`' search-and-replace is unambiguous.)

- [ ] **Step 5: Commit**

```bash
git add assets/mali/shaders/fb_rect_cs.vasm assets/mali/shaders/fb_rect_cs.valhallblob
git commit -F - <<'MSG'
feat(mali): 2D compute rectangle-fill shader fb_rect_cs

Each thread writes `color` to FB pixel (x0+px, y0+py); addr = base' + py*stride
+ px*4 with base' folded on the CPU. Branchless px<w bounds-select (CSEL.u32.lt)
redirects X-overshoot threads to a scratch BO. Five runtime params are sentinel
IADD_IMM.i32 immediates (0xAAAA/BBBB/CCCC/DDDD/EEEE 0000), patched per-call.
Assembled + disasm-verified; each sentinel is a unique byte-aligned 4-byte LE
value in the blob (patch_rect_params target).

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>
MSG
```

---

## Task 2: `patch_rect_params` — bake runtime values into a blob copy

**Files:**
- Modify: `src/drivers/mali/graphics.rs` (add near the compute helpers, after `compute_wg_size_packed`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: `pub const RECT_PARAM_SENTINELS: [u32; 5]` = `[0xBBBB_0000, 0xCCCC_0000, 0xDDDD_0000, 0xEEEE_0000, 0xAAAA_0000]` (base_lo, stride, width, scratch_lo, color).
  `pub fn patch_rect_params(blob: &mut [u8], base_lo: u32, stride: u32, width: u32, scratch_lo: u32, color: u32) -> bool` — replaces each sentinel's first (and only) 4-byte LE occurrence with the real value; returns false if any sentinel is missing or appears more than once.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn mali_patch_rect_params_replaces_each_sentinel_once() {
    // Synthetic blob: the 5 sentinels (LE) embedded among filler bytes, each once.
    let s = mali_graphics::RECT_PARAM_SENTINELS;
    let mut blob = Vec::new();
    blob.extend_from_slice(&[0xAB; 3]); // unaligned filler
    for v in s {
        blob.extend_from_slice(&v.to_le_bytes());
        blob.extend_from_slice(&[0x00, 0x11]); // separators
    }
    let ok = mali_graphics::patch_rect_params(&mut blob, 0x10FD_2000, 7680, 1920, 0x0900_0000, 0x00AB_CDEF);
    assert!(ok, "all sentinels patched");
    // The new values are present, the sentinels are gone.
    for (v, sent) in [(0x10FD_2000u32, s[0]), (7680, s[1]), (1920, s[2]), (0x0900_0000, s[3]), (0x00AB_CDEF, s[4])] {
        assert!(blob.windows(4).any(|w| w == v.to_le_bytes()), "value present");
        assert!(!blob.windows(4).any(|w| w == sent.to_le_bytes()), "sentinel gone");
    }
}

#[test]
fn mali_patch_rect_params_rejects_missing_sentinel() {
    let mut blob = vec![0u8; 64]; // no sentinels
    assert!(!mali_graphics::patch_rect_params(&mut blob, 1, 2, 3, 4, 5));
}

#[test]
fn mali_rect_param_sentinels_are_distinct() {
    let s = mali_graphics::RECT_PARAM_SENTINELS;
    for i in 0..s.len() { for j in (i + 1)..s.len() { assert_ne!(s[i], s[j]); } }
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test-host --test kernel_unit_tests mali_patch_rect_params 2>&1 | tail -5`
Expected: FAIL — `patch_rect_params` / `RECT_PARAM_SENTINELS` not found.

- [ ] **Step 3: Implement**

```rust
/// Sentinel immediates baked into fb_rect_cs.valhallblob, patched per fill call:
/// [base' lo, stride bytes, width, scratch lo, color]. Each is a unique 4-byte LE value.
pub const RECT_PARAM_SENTINELS: [u32; 5] =
    [0xBBBB_0000, 0xCCCC_0000, 0xDDDD_0000, 0xEEEE_0000, 0xAAAA_0000];

/// Replace each sentinel's single 4-byte little-endian occurrence in `blob` with the runtime
/// value. Returns false (patch nothing) if ANY sentinel is missing or appears more than once —
/// the caller must not submit a half-patched shader. Order: base_lo, stride, width, scratch_lo,
/// color (matches RECT_PARAM_SENTINELS).
pub fn patch_rect_params(
    blob: &mut [u8],
    base_lo: u32,
    stride: u32,
    width: u32,
    scratch_lo: u32,
    color: u32,
) -> bool {
    let vals = [base_lo, stride, width, scratch_lo, color];
    // First pass: locate each sentinel's unique offset; bail if any is absent/duplicated.
    let mut offsets = [0usize; 5];
    for (k, &sent) in RECT_PARAM_SENTINELS.iter().enumerate() {
        let le = sent.to_le_bytes();
        let mut found: Option<usize> = None;
        let mut i = 0;
        while i + 4 <= blob.len() {
            if blob[i..i + 4] == le {
                if found.is_some() {
                    return false; // duplicate sentinel — ambiguous
                }
                found = Some(i);
            }
            i += 1;
        }
        match found {
            Some(o) => offsets[k] = o,
            None => return false,
        }
    }
    // Second pass: write the real values.
    for (k, &v) in vals.iter().enumerate() {
        blob[offsets[k]..offsets[k] + 4].copy_from_slice(&v.to_le_bytes());
    }
    true
}
```

- [ ] **Step 4: Run to verify pass**

Run: `cargo test-host --test kernel_unit_tests mali_patch_rect_params mali_rect_param_sentinels 2>&1 | tail -6`
Expected: 3 passed.

- [ ] **Step 5: Commit**

```bash
git add src/drivers/mali/graphics.rs tests/kernel_unit_tests.rs
git commit -F - <<'MSG'
feat(mali): patch_rect_params — bake rect-fill params into a blob copy

RECT_PARAM_SENTINELS + patch_rect_params replace each sentinel's unique 4-byte LE
occurrence with the runtime base'/stride/width/scratch/color. Refuses to patch if
a sentinel is missing or duplicated (no half-patched shader). Host-tested.

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>
MSG
```

---

## Task 3: `build_compute_rect_cs` — generalize the dispatch CS for 2D (JOB_SIZE_Y)

**Files:**
- Modify: `src/drivers/mali/graphics.rs` (add after `build_compute_clear_cs`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: COMPUTE SR reg consts (`COMPUTE_SPD_0_REG`…`COMPUTE_JOB_SIZE_Z_REG`), `csf::CsBuilder`, `csf::SUBQUEUE_CTX_REG`, `csf::ENDPOINT_SB_SLOT`, `csf::LS_SB_SLOT`, scratch regs `SR_FLUSH_ID`/`SR_SYNC_ADDR`/`SR_SYNC_VAL`.
- Produces: `pub struct ComputeRectCs { subqueue_ctx_va, spd_va, tsd_va, srt_va, sync_va: u64, wg_size_packed, job_size_x, job_size_y, task_increment: u32 }` and `pub fn build_compute_rect_cs(p: &ComputeRectCs, words: &mut [u64]) -> usize`. Identical to `build_compute_clear_cs` except it sets `JOB_SIZE_Y = p.job_size_y` (clear hard-codes 1).

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn mali_build_compute_rect_cs_sets_job_size_y() {
    let mut words = [0u64; 32];
    let n = mali_graphics::build_compute_rect_cs(
        &mali_graphics::ComputeRectCs {
            subqueue_ctx_va: 0x2000_0000, spd_va: 0x2100_0000, tsd_va: 0x2200_0000,
            srt_va: 0x2300_0004, sync_va: 0x2400_0000,
            wg_size_packed: 63, job_size_x: 30, job_size_y: 2160, task_increment: 30,
        },
        &mut words,
    );
    // JOB_SIZE_X(r37)=30, JOB_SIZE_Y(r38)=2160, JOB_SIZE_Z(r39)=1.
    let find32 = |reg: u64| words[..n].iter()
        .find(|&&w| w >> 56 == 0x02 && (w >> 48) & 0xFF == reg)
        .map(|&w| w & 0xFFFF_FFFF);
    assert_eq!(find32(37), Some(30), "JOB_SIZE_X");
    assert_eq!(find32(38), Some(2160), "JOB_SIZE_Y");
    assert_eq!(find32(39), Some(1), "JOB_SIZE_Z");
    // ENDPT compute (0x22..01) precedes RUN_COMPUTE (0x04, task_increment=30, axis X).
    let e = words[..n].iter().position(|&w| w >> 56 == 0x22).unwrap();
    let r = words[..n].iter().position(|&w| w >> 56 == 0x04).unwrap();
    assert!(e < r);
    assert_eq!(words[r] & 0x3FFF, 30);
    assert_eq!((words[r] >> 14) & 0x3, 0, "task_axis=X");
    assert_eq!(words[n - 1] >> 56, 0x2F, "ERROR_BARRIER last");
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test-host --test kernel_unit_tests mali_build_compute_rect_cs 2>&1 | tail -5`
Expected: FAIL — `build_compute_rect_cs` / `ComputeRectCs` not found.

- [ ] **Step 3: Implement** (copy `build_compute_clear_cs`, add `job_size_y`)

```rust
/// Parameters for the 2D compute rectangle-fill command stream.
#[derive(Copy, Clone, Debug)]
pub struct ComputeRectCs {
    pub subqueue_ctx_va: u64,
    pub spd_va: u64,
    pub tsd_va: u64,
    pub srt_va: u64,
    pub sync_va: u64,
    pub wg_size_packed: u32,
    pub job_size_x: u32,
    pub job_size_y: u32,
    pub task_increment: u32,
}

/// Assemble the 2D compute rect-fill CS. Identical to `build_compute_clear_cs` but sets
/// JOB_SIZE_Y = p.job_size_y (the rect's row count) instead of hard-coding 1.
pub fn build_compute_rect_cs(p: &ComputeRectCs, words: &mut [u64]) -> usize {
    let mut cb = csf::CsBuilder::new(words);
    cb.mov(csf::SUBQUEUE_CTX_REG, p.subqueue_ctx_va);
    cb.set_sb_entry(csf::ENDPOINT_SB_SLOT, csf::LS_SB_SLOT);
    cb.mov(COMPUTE_SPD_0_REG, p.spd_va);
    cb.mov(COMPUTE_TSD_0_REG, p.tsd_va);
    cb.mov(COMPUTE_SRT_0_REG, p.srt_va);
    cb.mov32(COMPUTE_FAU_0_REG, 0);
    cb.mov32(COMPUTE_FAU_0_REG + 1, 0);
    cb.mov32(COMPUTE_GLOBAL_ATTR_OFFSET_REG, 0);
    cb.mov32(COMPUTE_WG_SIZE_REG, p.wg_size_packed);
    cb.mov32(COMPUTE_JOB_OFFSET_X_REG, 0);
    cb.mov32(COMPUTE_JOB_OFFSET_Y_REG, 0);
    cb.mov32(COMPUTE_JOB_OFFSET_Z_REG, 0);
    cb.mov32(COMPUTE_JOB_SIZE_X_REG, p.job_size_x);
    cb.mov32(COMPUTE_JOB_SIZE_Y_REG, p.job_size_y);
    cb.mov32(COMPUTE_JOB_SIZE_Z_REG, 1);
    cb.endpt_compute();
    cb.run_compute(p.task_increment, 0 /* X */, 0, 0, 0, 0);
    cb.wait(0x00FF);
    cb.mov32(SR_FLUSH_ID, 0);
    cb.flush_cache2(1, 1, SR_FLUSH_ID, 2);
    cb.wait(1u16 << 2);
    cb.mov(SR_SYNC_ADDR, p.sync_va);
    cb.mov(SR_SYNC_VAL, 1);
    cb.sync_add64(SR_SYNC_ADDR, SR_SYNC_VAL);
    cb.error_barrier();
    cb.len()
}
```

- [ ] **Step 4: Run to verify pass** (and the clear test still passes)

Run: `cargo test-host --test kernel_unit_tests mali_build_compute 2>&1 | tail -6`
Expected: `mali_build_compute_rect_cs_sets_job_size_y` PASS + `mali_build_compute_clear_cs_sequence` PASS.

- [ ] **Step 5: Commit**

```bash
git add src/drivers/mali/graphics.rs tests/kernel_unit_tests.rs
git commit -F - <<'MSG'
feat(mali): build_compute_rect_cs — 2D dispatch CS (JOB_SIZE_Y)

ComputeRectCs + build_compute_rect_cs mirror the proven build_compute_clear_cs but
set JOB_SIZE_Y to the rect's row count for a 2D RUN_COMPUTE dispatch. Host-tested;
clear-CS test still green.

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>
MSG
```

---

## Task 4: `compute_rect_fill_physical` / `compute_rect_bo` + `gpu_compute_fill` + CLI verb

**Files:**
- Modify: `src/drivers/mali/graphics.rs` (add after `compute_clear_bo`)
- Modify: `src/drivers/mali/mod.rs` (add after `gpu_compute_clear`)
- Modify: `src/kernel/cli.rs` (add a `gpu compute-fill` arm in `handle_gpu_command`)

**Interfaces:**
- Consumes: `FB_RECT_COMPUTE_SHADER_NAME` (= "fb_rect_cs"), `patch_rect_params`, `compute_wg_size_packed`, `build_compute_rect_cs`/`ComputeRectCs`, `pack_subqueue_context`, `csf::run_group_clear`, `mem::*`, `super::mmu::*`.
- Produces: `pub fn compute_rect_fill_physical(base, va, fb_w, fb_h, stride_bytes, rx, ry, rw, rh, color, rt_cpu_va, rt_pa, uart) -> Result<u64, MaliError>` (returns rt_pa on success); `pub fn gpu_compute_fill(rx,ry,rw,rh,color, uart) -> bool`.

- [ ] **Step 1: Add the shader-name const + `compute_rect_bo` + `compute_rect_fill_physical`** to `graphics.rs`

Mirror `compute_clear_bo` (commit 3cdd6ad) with these differences — clamp the rect to the framebuffer, fold base', allocate a scratch BO, patch the shader, dispatch 2D:

```rust
/// 2D compute rect-fill kernel blob stem.
pub const FB_RECT_COMPUTE_SHADER_NAME: &str = "fb_rect_cs";
/// Per-workgroup thread dims for the rect fill: 64 (X) × 1 × 1. JOB_SIZE_X rounds w up to this.
pub const COMPUTE_RECT_WG_X: u32 = 64;

/// Public entry: GPU compute rectangle-fill at a fixed framebuffer physical address.
/// Fills FB pixels [rx, rx+rw) × [ry, ry+rh) with `color` (clamped to the fb_w×fb_h surface).
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
pub fn compute_rect_fill_physical(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    fb_w: u16,
    fb_h: u16,
    stride_bytes: u32,
    rx: u32,
    ry: u32,
    rw: u32,
    rh: u32,
    color: u32,
    rt_cpu_va: usize,
    rt_pa: u64,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<u64, super::power::MaliError> {
    use super::power::MaliError;
    let surf_bytes = (stride_bytes as usize)
        .checked_mul(fb_h as usize)
        .ok_or(MaliError::FirmwareBad)?;
    let rt_bo =
        mem::fixed_physical_bo(va, rt_cpu_va, rt_pa, surf_bytes).ok_or(MaliError::FirmwareBad)?;
    compute_rect_bo(base, va, rt_bo, fb_w, fb_h, stride_bytes, rx, ry, rw, rh, color, uart)
}

#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
fn compute_rect_bo(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    rt_bo: mem::Bo,
    fb_w: u16,
    fb_h: u16,
    stride_bytes: u32,
    rx: u32,
    ry: u32,
    rw: u32,
    rh: u32,
    color: u32,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<u64, super::power::MaliError> {
    use super::power::MaliError;

    // Clamp the rect to the framebuffer (reject empty / fully-out-of-bounds).
    let fbw = fb_w as u32;
    let fbh = fb_h as u32;
    if rx >= fbw || ry >= fbh {
        uart.write_line("mali: compute-fill SKIP — rect origin outside framebuffer");
        return Err(MaliError::FirmwareBad);
    }
    let w = rw.min(fbw - rx);
    let h = rh.min(fbh - ry);
    if w == 0 || h == 0 {
        uart.write_line("mali: compute-fill SKIP — empty rect");
        return Err(MaliError::FirmwareBad);
    }

    // base' = RT_base(0x10000000) + ry*stride + rx*4 (folded; < 0x11000000 so hi=0).
    let base_off = (ry as u64) * (stride_bytes as u64) + (rx as u64) * 4;
    let base_prime = rt_bo.gpu_va + base_off;
    if base_prime >> 32 != 0 {
        uart.write_line("mali: compute-fill SKIP — base' exceeds 32-bit (unexpected RT VA)");
        return Err(MaliError::FirmwareBad);
    }

    // 2D dispatch: WG=(64,1,1), JOB_SIZE=(ceil(w/64), h, 1). task_increment guarded to 14 bits.
    let wg_x = COMPUTE_RECT_WG_X;
    let job_x = (w + wg_x - 1) / wg_x;
    if job_x > 0x3FFF {
        uart.write_line("mali: compute-fill SKIP — rect width exceeds single-axis limit");
        return Err(MaliError::FirmwareBad);
    }

    // Shader blob (private patched copy).
    let shader = super::blobs::shader(FB_RECT_COMPUTE_SHADER_NAME);
    if !fullscreen_shader_ready(shader) {
        uart.write_line("mali: compute-fill SKIP — fb_rect_cs shader blob not staged");
        return Err(MaliError::FirmwareAbsent);
    }
    let shader = shader.unwrap();

    // BOs.
    let shader_len_alloc = ((shader.len() + 63) & !63).max(64);
    let shader_code_bo = mem::alloc_bo(va, shader_len_alloc).ok_or(MaliError::FirmwareBad)?;
    let spd_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    let local_storage_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    let driver_set_bo = mem::alloc_bo(va, 256).ok_or(MaliError::FirmwareBad)?;
    let res_table_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let scratch_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?; // out-of-bounds sink
    let ring_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_in_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_out_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    const SUSPEND_BUF_SIZE: usize = 0x10_0000;
    let suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let protm_suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let sync_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let syncobjs_bo = mem::alloc_bo(va, 128).ok_or(MaliError::FirmwareBad)?;
    let subqueue_ctx_bo = mem::alloc_bo(va, SUBQUEUE_CTX_SIZE).ok_or(MaliError::FirmwareBad)?;

    // scratch_bo VA must also be < 4 GiB (hi=0) for the shader's 32-bit scratch_lo immediate.
    if scratch_bo.gpu_va >> 32 != 0 {
        uart.write_line("mali: compute-fill SKIP — scratch VA exceeds 32-bit");
        return Err(MaliError::FirmwareBad);
    }

    // Copy + patch the shader blob.
    unsafe {
        core::ptr::write_bytes(shader_code_bo.cpu_va as *mut u8, 0, shader_len_alloc);
        core::ptr::copy_nonoverlapping(shader.as_ptr(), shader_code_bo.cpu_va as *mut u8, shader.len());
        let blob = core::slice::from_raw_parts_mut(shader_code_bo.cpu_va as *mut u8, shader.len());
        if !patch_rect_params(
            blob,
            base_prime as u32,
            stride_bytes,
            w,
            scratch_bo.gpu_va as u32,
            color,
        ) {
            uart.write_line("mali: compute-fill SKIP — shader param patch failed (sentinel)");
            return Err(MaliError::FirmwareBad);
        }
    }
    crate::arch::aarch64::flush_data_cache_range(
        shader_code_bo.cpu_va,
        shader_code_bo.cpu_va + shader_code_bo.len,
    );

    // Compute SPD: word0=0x80000018, word1=Preload R60|R61=0x3000 (2D ids), binary=shader VA.
    unsafe {
        let sp = core::slice::from_raw_parts_mut(spd_bo.cpu_va as *mut u8, 32);
        for b in sp.iter_mut() { *b = 0; }
        let word0: u32 = 8 | (1 << 4) | (2u32 << 30);
        let word1: u32 = 0x0000_3000; // Preload R60 (GLOBAL_ID_0) | R61 (GLOBAL_ID_1)
        let bin = shader_code_bo.gpu_va;
        sp[0..4].copy_from_slice(&word0.to_le_bytes());
        sp[4..8].copy_from_slice(&word1.to_le_bytes());
        sp[8..12].copy_from_slice(&((bin & 0xFFFF_FFFF) as u32).to_le_bytes());
        sp[12..16].copy_from_slice(&((bin >> 32) as u32).to_le_bytes());
    }
    crate::arch::aarch64::flush_data_cache_range(spd_bo.cpu_va, spd_bo.cpu_va + spd_bo.len);

    // TSD (minimal LOCAL_STORAGE word1=0x1F), SRT (zeroed table), subqueue ctx, sync zeroing.
    unsafe {
        let ls = core::slice::from_raw_parts_mut(local_storage_bo.cpu_va as *mut u8, 32);
        for b in ls.iter_mut() { *b = 0; }
        ls[4..8].copy_from_slice(&0x0000_001Fu32.to_le_bytes());
        core::ptr::write_bytes(driver_set_bo.cpu_va as *mut u8, 0, 256);
        core::ptr::write_bytes(res_table_bo.cpu_va as *mut u8, 0, 64);
        core::ptr::write_bytes(scratch_bo.cpu_va as *mut u8, 0, 64);
        let sq = core::slice::from_raw_parts_mut(subqueue_ctx_bo.cpu_va as *mut u8, SUBQUEUE_CTX_SIZE);
        pack_subqueue_context(syncobjs_bo.gpu_va, 0, 0, sq);
        core::ptr::write_bytes(syncobjs_bo.cpu_va as *mut u8, 0, 128);
        (sync_bo.cpu_va as *mut u64).write_volatile(0);
    }
    for bo in [&local_storage_bo, &driver_set_bo, &res_table_bo, &scratch_bo, &subqueue_ctx_bo, &syncobjs_bo, &sync_bo] {
        crate::arch::aarch64::flush_data_cache_range(bo.cpu_va, bo.cpu_va + bo.len);
    }

    // Build the 2D CS.
    let wg_size_packed = compute_wg_size_packed(wg_x, 1, 1);
    let mut words = [0u64; 32];
    let n = build_compute_rect_cs(
        &ComputeRectCs {
            subqueue_ctx_va: subqueue_ctx_bo.gpu_va,
            spd_va: spd_bo.gpu_va,
            tsd_va: local_storage_bo.gpu_va,
            srt_va: res_table_bo.gpu_va | 4,
            sync_va: sync_bo.gpu_va,
            wg_size_packed,
            job_size_x: job_x,
            job_size_y: h,
            task_increment: job_x,
        },
        &mut words,
    );

    // Map BOs into group AS slot 1, submit, poll sync.
    let group_as: u32 = 1;
    let mut tbl_alloc = mem::GpuVaAllocator::new(0x3000_0000, 0x0100_0000);
    let bos = [
        rt_bo, shader_code_bo, spd_bo, local_storage_bo, driver_set_bo, res_table_bo,
        scratch_bo, ring_bo, ring_in_bo, ring_out_bo, suspend_bo, protm_suspend_bo,
        sync_bo, syncobjs_bo, subqueue_ctx_bo,
    ];
    let l0_pa = super::mmu::map_bos(&mut tbl_alloc, &bos, &[shader_code_bo])?;
    csf::log_kv(uart, "mali: crect base_prime  ", base_prime);
    csf::log_kv(uart, "mali: crect job_x       ", job_x as u64);
    csf::log_kv(uart, "mali: crect job_y(h)    ", h as u64);
    csf::log_kv(uart, "mali: crect scratch.va  ", scratch_bo.gpu_va);
    super::mmu::program_as(base, group_as, l0_pa, super::mmu::transcfg(48, true), super::mmu::memattr())?;
    uart.write_line("mali: compute-fill group AS programmed (slot 1)");
    csf::run_group_clear(
        base, group_as, &ring_bo, &ring_in_bo, &ring_out_bo, &suspend_bo,
        &protm_suspend_bo, &sync_bo, &words[..n], 0, uart,
    )?;
    crate::arch::aarch64::invalidate_data_cache_range(rt_bo.cpu_va, rt_bo.cpu_va + rt_bo.len);
    Ok(rt_bo.pa)
}
```

- [ ] **Step 2: Add `gpu_compute_fill` to `mod.rs`** (mirror `gpu_compute_clear`'s VOP2 probe + FB-PA guard)

```rust
/// Compute rectangle-fill of a framebuffer sub-region to `color` via the Mali GPU. Returns
/// true on success. Same VOP2-plane discovery + 0xE0000000 guard as gpu_compute_clear.
#[cfg(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )
))]
pub fn gpu_compute_fill(
    rx: u32, ry: u32, rw: u32, rh: u32, color: u32,
    uart: &mut crate::drivers::uart::Uart,
) -> bool {
    let (w, h, stride_bytes, yrgb_off) = match crate::drivers::vop2_rk3588::probe_uboot_plane() {
        Some(p) => (p.width as u16, p.height as u16, (p.stride as u32) * 4, p.yrgb_off),
        None => { uart.write_line("mali: gpu_compute_fill ERR — no active VOP2 plane"); return false; }
    };
    let fb_pa = unsafe { ((0xFDD9_0000usize + yrgb_off) as *const u32).read_volatile() as usize };
    if fb_pa != 0xE000_0000 {
        uart.write_line("mali: gpu_compute_fill ERR — live VOP2 FB is not expected 0xE0000000");
        return false;
    }
    let base = memory::RK3588_MALI_GPU_BASE;
    let mut va = mem::GpuVaAllocator::new(0x1000_0000, 0x1000_0000);
    match graphics::compute_rect_fill_physical(
        base, &mut va, w, h, stride_bytes, rx, ry, rw, rh, color, fb_pa, fb_pa as u64, uart,
    ) {
        Ok(rt_pa) => {
            csf::log_kv(uart, "mali: compute-fill rt_pa  ", rt_pa);
            uart.write_line("mali: compute-fill OK");
            true
        }
        Err(e) => {
            uart.write(b"mali: compute-fill FAILED: ");
            uart.write_line(match e {
                power::MaliError::FirmwareAbsent => "FirmwareAbsent/fb_rect_cs missing",
                power::MaliError::FirmwareBad => "FirmwareBad",
                power::MaliError::GlbAckTimeout => "GlbAckTimeout",
                power::MaliError::CsTimeout => "CsTimeout",
                _ => "other",
            });
            false
        }
    }
}
```

- [ ] **Step 3: Add the `gpu compute-fill` CLI arm** in `handle_gpu_command` (`src/kernel/cli.rs`, before the `planes` arm)

```rust
    } else if subcmd == b"compute-fill" {
        // gpu compute-fill <x> <y> <w> <h> <color>
        let (a0, r0) = split_once_space(trim_spaces(rest));
        let (a1, r1) = split_once_space(r0);
        let (a2, r2) = split_once_space(r1);
        let (a3, r3) = split_once_space(r2);
        let a4 = trim_spaces(r3);
        let x = parse_u32_ascii_or_hex(a0).unwrap_or(0);
        let y = parse_u32_ascii_or_hex(a1).unwrap_or(0);
        let w = parse_u32_ascii_or_hex(a2).unwrap_or(0);
        let h = parse_u32_ascii_or_hex(a3).unwrap_or(0);
        let color = parse_u32_ascii_or_hex(if a4.is_empty() { b"0xFF0000FF" } else { a4 })
            .unwrap_or(0xFF00_00FF);
        #[cfg(all(
            target_os = "none",
            any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            )
        ))]
        {
            let ok = crate::drivers::mali::gpu_compute_fill(x, y, w, h, color, uart);
            write_bytes(uart, b"gpu compute-fill: ");
            uart.write_line(if ok { "OK" } else { "FAILED" });
        }
        #[cfg(not(all(
            target_os = "none",
            any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            )
        )))]
        {
            let _ = (x, y, w, h, color);
            uart.write_line("gpu compute-fill: display-native-rk3588[s] only");
        }
```
Also append `| gpu compute-fill <x> <y> <w> <h> <color>` to the usage line.

- [ ] **Step 4: Build + check**

Run: `cargo check --features gpu-mali-rk3588,display-native-rk3588s 2>&1 | grep -cE "^error"`
Expected: `0`.

- [ ] **Step 5: cargo fmt + commit**

```bash
cargo fmt
git add src/drivers/mali/graphics.rs src/drivers/mali/mod.rs src/kernel/cli.rs
git commit -F - <<'MSG'
feat(mali): gpu compute-fill — GPU rectangle fill via 2D RUN_COMPUTE

compute_rect_fill_physical/compute_rect_bo clamp the rect to the fb, fold base' =
RT_base + y0*stride + x0*4, patch fb_rect_cs (base'/stride/width/scratch/color),
dispatch 2D (WG 64x1, JOB ceil(w/64) x h) via the proven run_group_clear. CLI
`gpu compute-fill <x> <y> <w> <h> <color>`. Out-of-bounds X threads sink to a
scratch BO (branchless CSEL). Compiles; HARDWARE-UNVERIFIED.

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>
MSG
```

---

## Task 5: Hardware verify

- [ ] **Step 1:** `make image-orangepi-5b` (skeleton recipe ~Makefile:4382; NOT the Armbian U-Boot path). Flash. **Cold reboot.**
- [ ] **Step 2:** Run a compute clear first to confirm a clean CSG: `gpu compute-clear 0x000000` (black).
- [ ] **Step 3:** `gpu compute-fill 100 100 400 300 0x00ff00` — expect a green rectangle at (100,100), 400×300, on screen; UART prints `compute-fill OK` + base'/job_x/job_y. Try a second color/rect to confirm only that region changes (proves bounds-select).
- [ ] **Step 4:** If it faults: check `base'`/`scratch.va` map (AS1 walk in the log), the patched immediates (compare a CPU hexdump of `shader_code_bo` to expectations), and that `px<w` masks the tail (a too-wide green band = CSEL/width wrong).

---

## Self-Review

**Spec coverage:** arbitrary color ✓ (patched immediate), arbitrary rect ✓ (rx/ry/rw/rh, clamped), efficient ✓ (only rect pixels dispatched, 2D ids avoid div/mod, params as immediates = no uniform loads), subsumes full-screen ✓ (rect = whole fb). CLI ✓. Tests ✓ (patch, 2D CS). HW verify ✓.

**Placeholder scan:** none — every step has concrete code/commands.

**Type consistency:** `RECT_PARAM_SENTINELS`/`patch_rect_params` (Task 2) consumed in Task 4; `ComputeRectCs`/`build_compute_rect_cs` (Task 3) consumed in Task 4; `compute_rect_fill_physical` (Task 4) consumed by `gpu_compute_fill`; param order base_lo/stride/width/scratch_lo/color consistent between sentinels, shader comment, and patch call. COMPUTE SR reg consts reused from commit 3cdd6ad.
