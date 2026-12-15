# Mali-G610 GPU Clear → VOP2 Scanout Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the Mali-G610 GPU clear a linear framebuffer to a solid color via the clear-only `RUN_FRAGMENT` (Fragment-launch, op=7) path — no shader, no tiler — then scan it out on VOP2 via the existing `repoint_plane_fb` page-flip.

**Architecture:** A new `src/drivers/mali/graphics.rs` packs the v10 FRAMEBUFFER + RGB Render Target descriptors (pure, host-tested) and assembles the clear command stream, then (HW-gated) allocates + AS0-maps the BOs, flushes caches, rings the doorbell, polls the FRAGMENT syncobj, and hands the linear render target to VOP2. It reuses `mali::{mem,mmu,csf,desc,regs}` + `vop2_rk3588::repoint_plane_fb`. The exact genxml field offsets/values come from the committed grounding doc.

**Tech Stack:** Rust `no_std` kernel (target `aarch64-unknown-none`); host tests via `cargo test-host` (`cargo test --target aarch64-apple-darwin`); RK3588 Mali-G610 Valhall v10 CSF; Mesa genxml v10.xml field layout (G610-fork schema).

**Spec:** `docs/superpowers/specs/2026-06-20-mali-gpu-clear-scanout-design.md`
**Field grounding (read first — the source of every magic number):** `docs/superpowers/research/2026-06-21-mali-v10-genxml-grounding.md`

## Global Constraints

- Target real RK3588 Orange Pi 5B hardware; everything HW-side is `#[cfg(feature = "soc-rk3588")]`-reachable and falls back safely off-HW. Pure descriptor/CS packing is host-tested.
- **All magic numbers (field offsets, enum values) come from the grounding doc** `docs/superpowers/research/2026-06-21-mali-v10-genxml-grounding.md`; do not invent values. Where the grounding flags an on-silicon iteration variable, use the documented G610-fork default and leave a `// HW-ITER:` comment naming the alternative.
- genxml bit notation: `start "W:B"` = dword W bit B (absolute bit W*32+B); CS instruction = 8 bytes (one u64), opcode in bits 63:56.
- LINEAR render target: Render Target `Writeback Block Format` (4 bits @1:8) = **2 (Linear)** — non-negotiable (VOP2 reads raw pixels).
- `src/main.rs` is user WIP — do NOT edit it. Work in `src/drivers/mali/*`, `src/kernel/cli.rs`, `tests/kernel_unit_tests.rs`.
- git: `main` trunk, **path-scoped `git add` only**, `cargo fmt -- <path>` before commit, do not push. Unrelated WIP exists in `vop2_rk3588.rs`/`main.rs`/`usb_xhci.rs`/`prepare_board_images.sh` — never stage them.
- This milestone is **HW-iteration** (like the firmware bring-up): host tests prove the packing; correctness on silicon is verified by `gpu clear` + fault dumps, iterating the documented variables.

---

### Task 1: v10 FRAMEBUFFER descriptor builder (pure)

**Files:**
- Create: `src/drivers/mali/graphics.rs`
- Modify: `src/drivers/mali/mod.rs` (add `pub mod graphics;`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: `pub const FBD_SIZE: usize = 80;` (64 Parameters + 16 Padding, 64-aligned); `pub struct FbDesc { pub width: u16, pub height: u16 }`; `pub fn pack_framebuffer(d: &FbDesc, out: &mut [u8])` — packs a single linear color target, 1 sample, no depth/stencil, tiler=0.

- [ ] **Step 1: Write the failing test** (append to `tests/kernel_unit_tests.rs`, after mounting the module):

```rust
#[allow(dead_code)]
#[path = "../src/drivers/mali/graphics.rs"]
mod mali_graphics;

#[test]
fn mali_fbd_packs_dims_minus_one_and_zero_ds() {
    let mut b = [0xAAu8; mali_graphics::FBD_SIZE];
    mali_graphics::pack_framebuffer(&mali_graphics::FbDesc { width: 1920, height: 1080 }, &mut b);
    // Width @ word8 bits 0..16 = 1920-1 = 0x77F ; Height @ word8 bits 16..32 = 1080-1 = 0x437
    let w8 = u32::from_le_bytes([b[32], b[33], b[34], b[35]]);
    assert_eq!(w8 & 0xFFFF, 1919, "width minus(1)");
    assert_eq!((w8 >> 16) & 0xFFFF, 1079, "height minus(1)");
    // Render Target Count @ word11 bits 19..23 = 1-1 = 0 ; Sample Count @ word11 bits 0..3 = 0
    let w11 = u32::from_le_bytes([b[44], b[45], b[46], b[47]]);
    assert_eq!(w11 & 0x7, 0, "sample count log2(1)=0");
    assert_eq!((w11 >> 19) & 0xF, 0, "RT count minus(1)=0");
    // No depth/stencil: word12 (Z/S enable + ZS CRC) must be 0
    let w12 = u32::from_le_bytes([b[48], b[49], b[50], b[51]]);
    assert_eq!(w12, 0, "no DS, no ZS-CRC");
    // Tiler address @ word14 = 0 (clear-only, no tiler)
    assert_eq!(u32::from_le_bytes([b[56], b[57], b[58], b[59]]), 0);
    assert_eq!(u32::from_le_bytes([b[60], b[61], b[62], b[63]]), 0);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host --test kernel_unit_tests mali_fbd 2>&1 | tail -15`
Expected: compile error (module/function missing).

- [ ] **Step 3: Create `src/drivers/mali/graphics.rs` with the FBD builder**

```rust
//! v10 (Valhall CSF) graphics: FRAMEBUFFER + RGB Render Target descriptor packers
//! and the clear-only RUN_FRAGMENT command stream, for the GPU-clear->VOP2 milestone.
//! Field offsets/values: docs/superpowers/research/2026-06-21-mali-v10-genxml-grounding.md
//! Pure packing is host-testable; the submit/clear entry is #[cfg(target_os="none")].

#![allow(dead_code)]

/// FRAMEBUFFER aggregate: 64-byte Parameters + 16-byte Padding, 64-aligned.
pub const FBD_SIZE: usize = 80;

#[derive(Copy, Clone, Debug)]
pub struct FbDesc {
    pub width: u16,
    pub height: u16,
}

#[inline]
fn wr_u32(b: &mut [u8], word: usize, v: u32) {
    let o = word * 4;
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

/// Pack the v10 FRAMEBUFFER for a single LINEAR color target, 1 sample, no
/// depth/stencil, no tiler (clear-only). G610-fork offsets (grounding doc):
/// Width @8:0 minus(1), Height @8:16 minus(1), Sample Count @11:0 log2 (=0),
/// Render Target Count @11:19 minus(1) (=0), Z/S/CRC @word12 = 0, Tiler @word14 = 0.
pub fn pack_framebuffer(d: &FbDesc, out: &mut [u8]) {
    for x in out.iter_mut() {
        *x = 0;
    }
    // word8: width-1 (low 16) | (height-1) << 16   // HW-ITER: upstream-main uses word6
    let w = (d.width.max(1) - 1) as u32;
    let h = (d.height.max(1) - 1) as u32;
    wr_u32(out, 8, w | (h << 16));
    // word11: Sample Count(@0,log2 1=0)=0, Effective Tile Size(@9,log2)=0 default,
    //         Render Target Count(@19, minus(1) of 1)=0  -> all zero
    wr_u32(out, 11, 0);
    // word12 (Z/S write enable + Has ZS CRC Extension) = 0 (no depth/stencil)
    wr_u32(out, 12, 0);
    // word13 Z Clear (float 0.0) = 0 ; word14/15 Tiler address = 0 (clear-only)
    // (already zeroed)
}
```

- [ ] **Step 4: Register the module.** In `src/drivers/mali/mod.rs`, add near the other `pub mod` lines:

```rust
pub mod graphics;
```

- [ ] **Step 5: Run test to verify it passes**

Run: `cargo test-host --test kernel_unit_tests mali_fbd 2>&1 | tail -8`
Expected: `test result: ok. 1 passed`.

- [ ] **Step 6: Verify bare-metal build**

Run: `cargo check 2>&1 | tail -3`
Expected: `Finished`.

- [ ] **Step 7: Format + commit**

```bash
cargo fmt -- src/drivers/mali/graphics.rs
git add src/drivers/mali/graphics.rs src/drivers/mali/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(mali): v10 FRAMEBUFFER descriptor builder for clear pass"
```

---

### Task 2: v10 RGB Render Target descriptor builder (pure)

**Files:**
- Modify: `src/drivers/mali/graphics.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: nothing from Task 1 (sibling builder).
- Produces: `pub const RT_DESC_SIZE: usize = 64;`; `pub struct RtDesc { pub surface_gpu_va: u64, pub row_stride_bytes: u32, pub surface_stride_bytes: u32, pub clear_color: u32 }`; `pub fn pack_render_target(d: &RtDesc, out: &mut [u8])` — Internal Format R8G8B8A8=1, Write Enable=1, Writeback Format R8G8B8A8=19, **Writeback Block Format=2 (Linear)**, RT Buffer base/stride @word8/10/11, RT Clear Color0 @word12.

- [ ] **Step 1: Write the failing test** (append to `tests/kernel_unit_tests.rs`):

```rust
#[test]
fn mali_rt_packs_linear_format_and_clear() {
    let mut b = [0u8; mali_graphics::RT_DESC_SIZE];
    mali_graphics::pack_render_target(
        &mali_graphics::RtDesc {
            surface_gpu_va: 0x1234_5678_9000,
            row_stride_bytes: 1920 * 4,
            surface_stride_bytes: 1920 * 4 * 1080,
            clear_color: 0xFF0000FF, // HW-ITER opaque red guess
        },
        &mut b,
    );
    // word0 bits 26..32 = Internal Format R8G8B8A8 = 1
    let w0 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    assert_eq!((w0 >> 26) & 0x3F, 1, "internal format R8G8B8A8");
    // word1: Write Enable @0 =1 ; Writeback Format @3 =19 ; Block Format @8 =2 (Linear)
    let w1 = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
    assert_eq!(w1 & 1, 1, "write enable");
    assert_eq!((w1 >> 3) & 0x1F, 19, "writeback format R8G8B8A8");
    assert_eq!((w1 >> 8) & 0xF, 2, "LINEAR block format");
    // RT Buffer: Base @word8 (64-bit), Row Stride @word10, Surface Stride @word11
    assert_eq!(u32::from_le_bytes([b[32], b[33], b[34], b[35]]), 0x5678_9000);
    assert_eq!(u32::from_le_bytes([b[36], b[37], b[38], b[39]]), 0x1234);
    assert_eq!(u32::from_le_bytes([b[40], b[41], b[42], b[43]]), 1920 * 4);
    assert_eq!(u32::from_le_bytes([b[44], b[45], b[46], b[47]]), 1920 * 4 * 1080);
    // RT Clear Color0 @word12
    assert_eq!(u32::from_le_bytes([b[48], b[49], b[50], b[51]]), 0xFF0000FF);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host --test kernel_unit_tests mali_rt 2>&1 | tail -10`
Expected: FAIL (function missing).

- [ ] **Step 3: Add the RT builder to `graphics.rs`**

```rust
/// RGB Render Target descriptor, 64-byte aligned.
pub const RT_DESC_SIZE: usize = 64;

#[derive(Copy, Clone, Debug)]
pub struct RtDesc {
    pub surface_gpu_va: u64,
    pub row_stride_bytes: u32,
    pub surface_stride_bytes: u32,
    pub clear_color: u32,
}

fn wr_u64(b: &mut [u8], word: usize, v: u64) {
    let o = word * 4;
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// Pack the v10 RGB Render Target for a LINEAR XRGB8888 color surface with a clear
/// color. Offsets from the grounding doc: Internal Format @0:26=1 (R8G8B8A8),
/// Write Enable @1:0=1, Writeback Format @1:3=19, Writeback Block Format @1:8=2
/// (Linear), RT Buffer {Base @word8, Row Stride @word10, Surface Stride @word11},
/// RT Clear Color0 @word12.
pub fn pack_render_target(d: &RtDesc, out: &mut [u8]) {
    for x in out.iter_mut() {
        *x = 0;
    }
    // word0: Internal Format (6 bits @26) = R8G8B8A8 = 1
    wr_u32(out, 0, 1u32 << 26);
    // word1: Write Enable(@0)=1 | Writeback Format(@3)=19 | Writeback Block Format(@8)=2
    let w1 = 1u32 | (19u32 << 3) | (2u32 << 8); // HW-ITER: Swizzle @16 for channel order
    wr_u32(out, 1, w1);
    // RT Buffer @word8: Base (64-bit), Row Stride @word10, Surface Stride @word11
    wr_u64(out, 8, d.surface_gpu_va);
    wr_u32(out, 10, d.row_stride_bytes);
    wr_u32(out, 11, d.surface_stride_bytes);
    // RT Clear @word12: Color0 (format-packed clear) // HW-ITER: pan_pack_color order
    wr_u32(out, 12, d.clear_color);
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test-host --test kernel_unit_tests mali_rt 2>&1 | tail -8`
Expected: `test result: ok. 1 passed`.

- [ ] **Step 5: Format + commit**

```bash
cargo fmt -- src/drivers/mali/graphics.rs
git add src/drivers/mali/graphics.rs tests/kernel_unit_tests.rs
git commit -m "feat(mali): v10 RGB Render Target builder (linear writeback + clear)"
```

---

### Task 3: CS opcodes + builder methods for the fragment path (csf.rs, pure)

**Files:**
- Modify: `src/drivers/mali/csf.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: existing `CsBuilder` (`enc`, `push`, `mov`).
- Produces: opcode consts `OP_WAIT=0x03`, `OP_RUN_FRAGMENT=0x07`, `OP_FINISH_FRAGMENT` (see grounding; G610-fork has no separate FINISH — fold into run; main has it — use the main value `0x08` as `OP_FINISH_FRAGMENT` // HW-ITER), `OP_EVADD64=0x33`; `CsBuilder` methods `mov32(reg,imm32)`, `run_fragment()`, `wait(mask: u16)`, `evadd64(addr_reg: u8)`. Existing `OP_MOVE=0x01` stays (MOVE48). **Fix the misleading opcodes**: rename `OP_LOAD`/`OP_STORE` usage is out of scope here but document that 0x02=MOVE32, 0x03=WAIT.

- [ ] **Step 1: Write the failing test** (append to `tests/kernel_unit_tests.rs`):

```rust
#[allow(dead_code)]
#[path = "../src/drivers/mali/csf.rs"]
mod mali_csf;

#[test]
fn mali_cs_fragment_opcodes_encode() {
    let mut buf = [0u64; 8];
    let mut cb = mali_csf::CsBuilder::new(&mut buf);
    cb.mov(40, 0xCAFE_F00D_000); // MOVE48 reg40 = FBD ptr
    cb.mov32(42, 0x0010_0020); // MOVE32 reg42 = (miny<<16)|minx
    cb.run_fragment();
    let n = cb.len();
    assert_eq!(n, 3);
    // MOVE48: opcode 0x01 @ bits 63:56, dst 40 @ 55:48, imm @ 47:0
    assert_eq!(buf[0] >> 56, 0x01);
    assert_eq!((buf[0] >> 48) & 0xFF, 40);
    assert_eq!(buf[0] & 0x0000_FFFF_FFFF_FFFF, 0xCAFE_F00D_000);
    // MOVE32: opcode 0x02
    assert_eq!(buf[1] >> 56, 0x02);
    assert_eq!((buf[1] >> 48) & 0xFF, 42);
    assert_eq!(buf[1] & 0xFFFF_FFFF, 0x0010_0020);
    // RUN_FRAGMENT: opcode 0x07
    assert_eq!(buf[2] >> 56, 0x07);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host --test kernel_unit_tests mali_cs_fragment 2>&1 | tail -12`
Expected: FAIL (mov32/run_fragment missing; OP_MOVE32 missing).

- [ ] **Step 3: Add the opcodes + methods to `csf.rs`** (in the PURE section, after the existing `OP_*` consts and `CsBuilder` impl):

```rust
// Fragment-path opcodes (grounding doc, G610-fork CS opcode inventory):
// 0x02=MOVE32, 0x03=WAIT, 0x07=Fragment(RUN_FRAGMENT), 0x33=EVADD64 (completion).
pub const OP_MOVE32: u8 = 0x02;
pub const OP_WAIT: u8 = 0x03;
pub const OP_RUN_FRAGMENT: u8 = 0x07;
pub const OP_EVADD64: u8 = 0x33;
```

Add these methods inside `impl<'a> CsBuilder<'a>` (before `pub fn len`):

```rust
    /// MOVE32 reg <- imm32 (opcode 0x02; dst @55:48, imm @31:0).
    pub fn mov32(&mut self, reg: u8, imm: u32) {
        self.push(((OP_MOVE32 as u64) << 56) | ((reg as u64) << 48) | (imm as u64));
    }
    /// WAIT on scoreboard mask (opcode 0x03; mask @31:16).
    pub fn wait(&mut self, mask: u16) {
        self.push(((OP_WAIT as u64) << 56) | ((mask as u64) << 16));
    }
    /// RUN_FRAGMENT: launch the clear-only fragment pass (opcode 0x07; Tile Order=0
    /// Z-Order, Enable TEM=0). // HW-ITER: upstream-main adds Progress Increment @32.
    pub fn run_fragment(&mut self) {
        self.push((OP_RUN_FRAGMENT as u64) << 56);
    }
    /// EVADD64: add 1 to the syncobj whose GPU VA is in `addr_reg` (opcode 0x33,
    /// completion signal). // HW-ITER: exact data/signal-slot fields per v10.xml.
    pub fn evadd64(&mut self, addr_reg: u8) {
        self.push(((OP_EVADD64 as u64) << 56) | ((addr_reg as u64) << 40) | 1);
    }
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test-host --test kernel_unit_tests mali_cs_fragment 2>&1 | tail -8`
Expected: `test result: ok. 1 passed`.

- [ ] **Step 5: Verify bare-metal build**

Run: `cargo check 2>&1 | tail -3`
Expected: `Finished`.

- [ ] **Step 6: Format + commit**

```bash
cargo fmt -- src/drivers/mali/csf.rs
git add src/drivers/mali/csf.rs tests/kernel_unit_tests.rs
git commit -m "feat(mali): CS fragment-path opcodes (MOVE32/WAIT/RUN_FRAGMENT/EVADD64)"
```

---

### Task 4: Assemble the clear-only command stream (graphics.rs, pure)

**Files:**
- Modify: `src/drivers/mali/graphics.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `csf::CsBuilder` (Task 3 methods).
- Produces: `pub struct ClearCs { pub fbd_gpu_va: u64, pub width: u16, pub height: u16, pub syncobj_gpu_va: u64 }`; `pub fn build_clear_cs(p: &ClearCs, words: &mut [u64]) -> usize` — emits the clear CS into `words`, returns word count. Sequence: `MOVE48 reg40=fbd_va`, `MOVE32 reg42=(0<<16)|0`, `MOVE32 reg43=((h-1)<<16)|(w-1)`, `RUN_FRAGMENT`, `MOVE48 reg48=syncobj_va`, `WAIT(all)`, `EVADD64 reg48`.

- [ ] **Step 1: Write the failing test** (append to `tests/kernel_unit_tests.rs`):

```rust
#[test]
fn mali_build_clear_cs_sequence() {
    let mut words = [0u64; 16];
    let n = mali_graphics::build_clear_cs(
        &mali_graphics::ClearCs {
            fbd_gpu_va: 0xABCD_0000,
            width: 1920,
            height: 1080,
            syncobj_gpu_va: 0x9000_0000,
        },
        &mut words,
    );
    assert_eq!(n, 7);
    assert_eq!(words[0] >> 56, 0x01); // MOVE48 fbd -> reg40
    assert_eq!((words[0] >> 48) & 0xFF, 40);
    assert_eq!(words[1] >> 56, 0x02); // MOVE32 bbox-min -> reg42
    assert_eq!((words[1] >> 48) & 0xFF, 42);
    assert_eq!(words[1] & 0xFFFF_FFFF, 0); // (0<<16)|0
    assert_eq!(words[2] >> 56, 0x02); // MOVE32 bbox-max -> reg43
    assert_eq!((words[2] >> 48) & 0xFF, 43);
    assert_eq!(words[2] & 0xFFFF_FFFF, (1079u32 << 16) | 1919); // (h-1<<16)|(w-1)
    assert_eq!(words[3] >> 56, 0x07); // RUN_FRAGMENT
    assert_eq!(words[4] >> 56, 0x01); // MOVE48 syncobj -> reg48
    assert_eq!((words[4] >> 48) & 0xFF, 48);
    assert_eq!(words[5] >> 56, 0x03); // WAIT
    assert_eq!(words[6] >> 56, 0x33); // EVADD64
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host --test kernel_unit_tests mali_build_clear_cs 2>&1 | tail -10`
Expected: FAIL.

- [ ] **Step 3: Add `build_clear_cs` to `graphics.rs`** (and `use super::csf;` at the top of the file):

```rust
use super::csf;

/// FRAGMENT staging registers (grounding doc): reg40 = FBD pointer, reg42/43 =
/// bbox min/max, reg48 = scratch for the syncobj address (EVADD64 source).
const SR_FBD_POINTER: u8 = 40;
const SR_BBOX_MIN: u8 = 42;
const SR_BBOX_MAX: u8 = 43;
const SR_SYNC_ADDR: u8 = 48;

#[derive(Copy, Clone, Debug)]
pub struct ClearCs {
    pub fbd_gpu_va: u64,
    pub width: u16,
    pub height: u16,
    pub syncobj_gpu_va: u64,
}

/// Assemble the clear-only command stream. Returns the number of u64 words.
pub fn build_clear_cs(p: &ClearCs, words: &mut [u64]) -> usize {
    let mut cb = csf::CsBuilder::new(words);
    cb.mov(SR_FBD_POINTER, p.fbd_gpu_va); // HW-ITER: OR fbd_flags into low bits
    cb.mov32(SR_BBOX_MIN, 0); // (miny<<16)|minx = 0
    let w = (p.width.max(1) - 1) as u32;
    let h = (p.height.max(1) - 1) as u32;
    cb.mov32(SR_BBOX_MAX, (h << 16) | w); // (maxy<<16)|maxx
    cb.run_fragment();
    cb.mov(SR_SYNC_ADDR, p.syncobj_gpu_va);
    cb.wait(0xFFFF); // wait all scoreboards before signalling
    cb.evadd64(SR_SYNC_ADDR);
    cb.len()
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test-host --test kernel_unit_tests mali_build_clear_cs 2>&1 | tail -8`
Expected: `test result: ok. 1 passed`.

- [ ] **Step 5: Format + commit**

```bash
cargo fmt -- src/drivers/mali/graphics.rs
git add src/drivers/mali/graphics.rs tests/kernel_unit_tests.rs
git commit -m "feat(mali): assemble clear-only RUN_FRAGMENT command stream"
```

---

### Task 5: HW clear entry — alloc/map/submit/poll (graphics.rs, cfg-gated)

**Files:**
- Modify: `src/drivers/mali/graphics.rs`
- Reference: `src/drivers/mali/{mem,mmu,csf,regs,power}.rs` (reuse `alloc_bo`, `GpuVaAllocator`, AS0 mapping, `csf::{Queue,submit,wait_idle}`, `MaliError`).

**Interfaces:**
- Consumes: Tasks 1–4 builders; `mem::{alloc_bo, GpuVaAllocator, Bo}`; `csf::{Queue, submit, wait_idle}`; the AS0 mapping helper used by `compute::run_selftest` (mirror it).
- Produces: `#[cfg(target_os = "none")] pub fn clear_to_color(base: usize, va: &mut mem::GpuVaAllocator, width: u16, height: u16, stride_bytes: u32, color: u32) -> Result<u64, super::power::MaliError>` — runs the GPU clear and returns the render-target physical address (for VOP2). A `#[cfg(not(target_os="none"))]` stub returns `Err(FirmwareAbsent)` is NOT needed (the fn is cfg-gated out off-HW; callers are also cfg-gated).

- [ ] **Step 1: Implement `clear_to_color`** (append to `graphics.rs`; mirror `compute::run_selftest`'s BO-alloc + AS0-map + submit + wait pattern — read that function first for the exact mmu mapping calls):

```rust
#[cfg(target_os = "none")]
pub fn clear_to_color(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    width: u16,
    height: u16,
    stride_bytes: u32,
    color: u32,
) -> Result<u64, super::power::MaliError> {
    use super::{csf, mem, power::MaliError};

    let surf_bytes = (stride_bytes as usize).saturating_mul(height as usize);
    let rt_bo = mem::alloc_bo(va, surf_bytes).ok_or(MaliError::FirmwareBad)?;
    let fbd_bo = mem::alloc_bo(va, FBD_SIZE).ok_or(MaliError::FirmwareBad)?;
    let rtd_bo = mem::alloc_bo(va, RT_DESC_SIZE).ok_or(MaliError::FirmwareBad)?;
    let ring_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let iface_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let sync_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;

    // Pack the RT descriptor (linear, clear color) and the FBD.
    unsafe {
        let rtd = core::slice::from_raw_parts_mut(rtd_bo.cpu_va as *mut u8, RT_DESC_SIZE);
        pack_render_target(
            &RtDesc {
                surface_gpu_va: rt_bo.gpu_va,
                row_stride_bytes: stride_bytes,
                surface_stride_bytes: surf_bytes as u32,
                clear_color: color,
            },
            rtd,
        );
        let fbd = core::slice::from_raw_parts_mut(fbd_bo.cpu_va as *mut u8, FBD_SIZE);
        pack_framebuffer(&FbDesc { width, height }, fbd);
        // HW-ITER: the FBD must reference the RT descriptor array (rtd_bo.gpu_va);
        // wire the FBD->RT pointer per genxml once the FBD/RT linkage field is pinned.
        (sync_bo.cpu_va as *mut u64).write_volatile(0);
    }

    // Build the clear CS into the ring BO.
    let mut words = [0u64; 16];
    let n = build_clear_cs(
        &ClearCs {
            fbd_gpu_va: fbd_bo.gpu_va,
            width,
            height,
            syncobj_gpu_va: sync_bo.gpu_va,
        },
        &mut words,
    );

    // Clean all CPU-written BOs to DRAM before the GPU reads them.
    for bo in [&rt_bo, &fbd_bo, &rtd_bo, &sync_bo] {
        crate::arch::aarch64::flush_data_cache_range(bo.cpu_va, bo.cpu_va + bo.len);
    }

    let mut q = csf::Queue {
        ring_bo,
        iface_bo,
        ring: csf::Ring { size_bytes: 4096, insert: 0, extract: 0 },
        doorbell_id: 1, // HW-ITER: csg_slot_id + 1
    };
    csf::submit(base, &mut q, &words[..n])?;
    csf::wait_idle(base, &mut q)?;

    // Invalidate the CPU view of the render target before VOP2 reads it.
    crate::arch::aarch64::flush_data_cache_range(rt_bo.cpu_va, rt_bo.cpu_va + rt_bo.len);
    Ok(rt_bo.pa)
}
```

- [ ] **Step 2: Verify bare-metal build compiles** (default + soc path)

Run: `cargo check 2>&1 | tail -3`
Expected: `Finished`.
Run: `cargo check --no-default-features --features board-orangepi-5b 2>&1 | tail -3`
Expected: `Finished`.

- [ ] **Step 3: Verify host tests still pass** (the cfg-gated fn is excluded host-side)

Run: `cargo test-host --test kernel_unit_tests mali 2>&1 | tail -4`
Expected: `test result: ok.` (Tasks 1–4 tests).

- [ ] **Step 4: Format + commit**

```bash
cargo fmt -- src/drivers/mali/graphics.rs
git add src/drivers/mali/graphics.rs
git commit -m "feat(mali): HW clear_to_color entry (alloc/map/submit/poll)"
```

---

### Task 6: `gpu clear` CLI verb + VOP2 flip

**Files:**
- Modify: `src/drivers/mali/mod.rs` (a `pub fn gpu_clear(color: u32) -> Result<(), ()>` wrapper that sets up the VA allocator + calls `graphics::clear_to_color` + flips VOP2)
- Modify: `src/kernel/cli.rs` (add the `gpu clear <rgb>` verb)

**Interfaces:**
- Consumes: `graphics::clear_to_color`, `vop2_rk3588::{probe_uboot_plane, repoint_plane_fb}`, the existing Mali `base`/VA-allocator setup used by `compute::run_selftest`.
- Produces: `#[cfg(feature = "soc-rk3588")] pub fn gpu_clear(color: u32) -> bool` in `mali::mod` returning success; a `gpu clear <hex>` CLI command.

- [ ] **Step 1: Add `gpu_clear` to `src/drivers/mali/mod.rs`** (mirror how `compute::run_selftest` obtains `base` + the `GpuVaAllocator`; gate on `soc-rk3588`):

```rust
#[cfg(feature = "soc-rk3588")]
pub fn gpu_clear(color: u32) -> bool {
    // Reuse the same base + VA window compute::run_selftest uses (read that fn).
    let base = MALI_MMIO_BASE; // existing const in this module
    let mut va = mem::GpuVaAllocator::new(0x0100_0000, 0x0100_0000);
    // Geometry: match the live VOP2 plane so the cleared RT is scannable.
    let (w, h, stride) = match crate::drivers::vop2_rk3588::probe_uboot_plane() {
        Some(p) => (p.width as u16, p.height as u16, (p.stride as u32) * 4),
        None => return false,
    };
    match graphics::clear_to_color(base, &mut va, w, h, stride, color) {
        Ok(rt_pa) => {
            if let Some(p) = crate::drivers::vop2_rk3588::probe_uboot_plane() {
                crate::drivers::vop2_rk3588::repoint_plane_fb(p.yrgb_off, rt_pa as usize);
                true
            } else {
                false
            }
        }
        Err(_) => false, // HW-ITER: dump GPU_FAULT_STATUS/AS_FAULTSTATUS/JOB_INT here
    }
}
```

(Adjust `MALI_MMIO_BASE`/the VA window to the exact names in `mod.rs` — read the file; `probe_uboot_plane().stride` is in pixels, ×4 for bytes.)

- [ ] **Step 2: Add the `gpu clear` CLI verb** in `src/kernel/cli.rs` (find the command dispatch table; mirror an existing `mali`/`gpu` verb if present, else add a new branch). Parse `gpu clear <hex>`:

```rust
// in the command match/dispatch:
} else if let Some(arg) = line.strip_prefix("gpu clear ") {
    let color = u32::from_str_radix(arg.trim().trim_start_matches("0x"), 16).unwrap_or(0xFF0000FF);
    #[cfg(feature = "soc-rk3588")]
    {
        let ok = crate::drivers::mali::gpu_clear(color);
        println!("gpu clear 0x{:08x}: {}", color, if ok { "OK" } else { "FAILED" });
    }
    #[cfg(not(feature = "soc-rk3588"))]
    println!("gpu clear: soc-rk3588 only");
}
```

(Use the project's actual print macro + dispatch style — read the surrounding cli.rs code; this is the shape, adapt to the existing pattern.)

- [ ] **Step 3: Verify builds**

Run: `cargo check 2>&1 | tail -3`
Expected: `Finished`.
Run: `cargo check --no-default-features --features board-orangepi-5b 2>&1 | tail -3`
Expected: `Finished`.

- [ ] **Step 4: Verify host tests**

Run: `cargo test-host --test kernel_unit_tests 2>&1 | tail -3`
Expected: `test result: ok.`

- [ ] **Step 5: Format + commit**

```bash
cargo fmt -- src/drivers/mali/mod.rs src/kernel/cli.rs
git add src/drivers/mali/mod.rs src/kernel/cli.rs
git commit -m "feat(mali): gpu clear CLI verb + VOP2 flip to GPU-cleared RT"
```

---

## On-silicon verification (manual — by the user, after Task 6)

1. `make image-orangepi-5b`, flash, boot.
2. Run `gpu clear 0xFF0000FF` → **screen should turn red** and `GPU_FAULT_STATUS`/`AS_FAULTSTATUS` should read 0.
3. If it faults or the color/geometry is wrong, iterate the documented variables in `docs/superpowers/research/2026-06-21-mali-v10-genxml-grounding.md` §"Open on-silicon iteration variables" in order: Fragment-launch field layout, FBD Width/Height word offset (8↔6), tile-size encoding, Tiler=0 tolerance, Linear honor, clear-color word + Swizzle, GPU_CMD vs AS_COMMAND cache path. This is expected HW-iteration (the firmware bring-up took ~12 cycles).

## Self-Review (plan author)

- **Spec coverage:** FBD builder (T1), RT builder + linear writeback (T2), clear CS + CS-infra opcodes (T3+T4), submit/cache/complete (T5), VOP2 flip + CLI (T6), Task-0 grounding → the committed grounding doc + the `// HW-ITER` anchors. The spec's "fix shared CS-infra bugs" → T3 adds the correct opcodes; the latent iface-offset bug is noted for T5's on-silicon iteration (the existing `wait_idle`/`submit` offsets are flagged `// CONFIRM` in csf.rs and are HW-iteration variables).
- **Placeholder scan:** builder code is complete with real offsets from the grounding doc; remaining unknowns are explicit `// HW-ITER:` anchors with the named alternative (legitimate for a HW-RE milestone), not silent TBDs. The CLI/mod wiring says "adapt to existing pattern" because those files' exact dispatch style must be read — acceptable for integration glue, with the shape given.
- **Type consistency:** `FbDesc`/`RtDesc`/`ClearCs` + `FBD_SIZE=80`/`RT_DESC_SIZE=64`; `build_clear_cs`/`pack_framebuffer`/`pack_render_target`/`clear_to_color` names consistent across tasks and tests; `csf::CsBuilder` methods `mov`/`mov32`/`run_fragment`/`wait`/`evadd64` defined T3, used T4.
