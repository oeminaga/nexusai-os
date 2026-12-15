# RGA2 Blit → Display (P1 first slice) — Design Spec

**Date:** 2026-06-15
**Status:** Approved design (brainstorming complete) — ready for implementation plan
**Target:** RK3588 / Orange Pi 5B, bare-metal NexusAI kernel (`aarch64-unknown-none`, `single_core`), feature `rga-2d`
**Parent:** P1 of `docs/superpowers/specs/2026-06-15-video-pipeline-roadmap.md`. Builds on the HW-proven RGA2 bring-up from `2026-06-15-rga2-fill-accelerator-design.md`.

## Goal

Prove the RGA2 **BITBLT (memory-to-memory copy)** path on hardware: CPU-author an RGB color-bar test image in a buffer, RGA-copy it 1:1 into a window of the framebuffer, and verify the bars render with correct colors. This establishes the zero-copy spine's core operation (the video workhorse — scale and CSC build directly on it) and confirms RGA color handling on the real path.

**This slice = plain 1:1 blit + display sink only.** Scale, CSC (NV12→RGB), a real buffer pool/ring, and the NPU-vision sink are explicitly later increments (layer up).

## Key property: matching-format blit copies pixels verbatim

When the RGA source and destination descriptors are **identical** (`SRC_INFO == DST_INFO`, `csc=BYPASS`, no scale, alpha disabled), the engine's read-decode and write-encode are exact inverses → **output bytes == input bytes, bit-for-bit** (mainline `rga-hw.c` same-format copy path). Therefore, if the source buffer is CPU-authored with the *same* pixel convention the kernel already uses (which the VOP displays correctly), a same-format blit lands those exact bytes in the FB → **correct colors by construction**. This sidesteps the color-fill channel ambiguity (R3) entirely — fill used the `SRC_FG_COLOR` register interpreted against `DST_INFO` alone; a blit reads real pixels through `SRC_INFO`.

We therefore pick `SRC_INFO = DST_INFO = 0x1` (XBGR8888, 32-bit, no swap, no scale, csc bypass). The exact format *code* is irrelevant to a verbatim copy as long as src and dst match and it's the 32-bit width.

## Architecture / data flow

```
static BLIT_TEST_SRC: [u32; 256*128]  (CPU-filled R/G/B/White/Black bars, [B,G,R,X])
        │  flush_data_cache_range(src)            <- NEW vs fill: clean SOURCE
        ▼
RGA2 BITBLT  (SRC_INFO == DST_INFO, 1:1, opaque)  <- verbatim copy
        │  flush_data_cache_range(dst window) before + after
        ▼
window of the inherited VOP framebuffer  ──▶ VOP scanout ──▶ HDMI
```
The kernel is identity-mapped (flat DRAM), so a `static`'s virtual address == its physical address, and it lives in the kernel image region (≈0x480000, well under 4 GiB) — satisfying RGA2's 32-bit (`<4 GiB`) physical-address requirement with no allocator dependency.

## Components

| File | Change | Responsibility |
|------|--------|----------------|
| `src/drivers/rga_rk3588.rs` | add | `RgaBlitRegs` + `build_blit_regs(...)` (pure, **host-tested**); `blit(...)` (gated MMIO, reuses `probe`, bounded poll + soft-reset, src+dst coherency) |
| `src/drivers/vga.rs` | add | `rga_blit_selftest()` — fill the static color-bar buffer (CPU `write_pixel`), clean its cache, call `rga::blit` into a window, return bool |
| `src/main.rs` | modify | call `rga_blit_selftest()` **late** (after the boot splash is drawn) so the bars overlay the splash and persist on the panel; log result over UART |
| `tests/kernel_unit_tests.rs` | add | host test for `build_blit_regs` register math |

### Pure register math (host-testable)

```rust
pub struct RgaBlitRegs {
    pub mode_ctrl: u32,
    pub src_info: u32, pub src_base: u32, pub src_vir: u32, pub src_act: u32,
    pub dst_info: u32, pub dst_base: u32, pub dst_vir: u32, pub dst_act: u32,
}
/// Plain 1:1 opaque BITBLT: src (origin 0,0, size w×h, stride src_stride bytes)
/// -> dst at (dst_x,dst_y), same size, stride dst_stride bytes. Matching format
/// => verbatim color copy. Callers guarantee w,h >= 2 and w,h <= 4096.
pub fn build_blit_regs(
    src_phys: usize, src_stride: usize,
    dst_phys: usize, dst_stride: usize, dst_x: u32, dst_y: u32,
    w: u32, h: u32,
) -> RgaBlitRegs;
```
Computed values (from BITBLT research, offsets verified vs RK3288 TRM ch28 + mainline `rga-hw.h/.c`):
- `mode_ctrl = 0x40` (render=BITBLT(0), bitblt=SRC_TO_DST(0), gradient_sat) — matches mainline.
- `src_info = dst_info = 0x1` (XBGR8888, swap 0, hscl/vscl=NO, csc=BYPASS).
- `src_base = src_phys` (origin 0,0).
- `src_vir = (src_stride/4) | (min(src_stride/4, 0x3FF) << 16)` — pitch in **`vir_width[0:14]`** (15-bit, holds 4K), low-10 mirrored into `vir_stride[16:25]` per mainline.
- `src_act = ((h-1) << 16) | (w-1)`.
- `dst_base = dst_phys + dst_y*dst_stride + dst_x*4`.
- `dst_vir = dst_stride/4` (words; `DST_VIR_INFO` pitch is 15-bit, holds 4K).
- `dst_act = ((h-1) << 16) | (w-1)` (DST act fields are 12-bit → w,h ≤ 4096).

### MMIO blit (gated `target_os="none"`)

Register offsets (add to the existing `hw` module): `SRC_INFO 0x104`, `SRC_Y_RGB_BASE 0x108`, `SRC_VIR_INFO 0x118`, `SRC_ACT_INFO 0x11c`, `SRC_X_FACTOR 0x120`, `SRC_Y_FACTOR 0x124` (the last two = 0 for no-scale). Reuses existing `SYS_CTRL/STATUS/INT/MMU_CTRL0/MMU_CTRL1/DST_*/ALPHA_CTRL*`.

```
blit(src_phys, src_stride, dst_phys, dst_stride, dst_x, dst_y, w, h):
  if !RGA_BLIT_ENABLED || !available(): return Err           # gate, like fills
  regs = build_blit_regs(...)
  flush_data_cache_range(src_phys .. src_phys + h*src_stride)         # clean SOURCE (CPU wrote it)
  let drow0 = dst_phys + dst_y*dst_stride; let dspan = h*dst_stride
  flush_data_cache_range(drow0 .. drow0 + dspan)                      # dst before
  W(MMU_CTRL0,0); W(MMU_CTRL1,0)
  W(MODE_CTRL, regs.mode_ctrl)
  W(SRC_INFO, regs.src_info); W(SRC_Y_RGB_BASE, regs.src_base)
  W(SRC_VIR_INFO, regs.src_vir); W(SRC_ACT_INFO, regs.src_act)
  W(SRC_X_FACTOR,0); W(SRC_Y_FACTOR,0)
  W(DST_INFO, regs.dst_info); W(DST_BASE0, regs.dst_base)
  W(DST_VIR_INFO, regs.dst_vir); W(DST_ACT_INFO, regs.dst_act)
  W(ALPHA_CTRL0,0); W(ALPHA_CTRL1,0); W(INT,0)
  W(SYS_CTRL,0x00); W(SYS_CTRL,0x01)                                  # slave-mode start
  poll STATUS bit0==0 (POLL_CAP); on timeout W(SYS_CTRL,0x18) + Err
  flush_data_cache_range(drow0 .. drow0 + dspan)                      # dst after -> VOP sees it
  Ok
```
A separate gate `RGA_BLIT_ENABLED: bool = true` (blit is the proven-color path, so on by default; mirrors the `RGA_FILL_ENABLED` pattern so it can be flipped if a HW issue appears).

### Color-bar selftest (`vga.rs`)

```rust
#[cfg(feature = "rga-2d")]
pub fn rga_blit_selftest() -> bool {
    // static source buffer (identity-mapped => phys == &)
    // CPU-fill 5 vertical bars: Red FF0000, Green 00FF00, Blue 0000FF, White FFFFFF, Black 000000
    //   using the same 0xAARRGGBB convention as write_pixel (correct for the VOP)
    // flush_data_cache_range over the buffer
    // grab active handoff fb (base, stride); blit into a window e.g. (64,64) size 256x128
    // return rga_rk3588::blit(...)
}
```

### Boot wiring (`main.rs`)

Call `rga_blit_selftest()` **after** the boot splash is fully drawn (after the final `boot_module_step`/logo), so the bars overlay the splash and persist on the panel (the display is not redrawn once the CLI is on UART). Log `rga2: blit selftest -> bars at (64,64)` / fallback.

## Coherency (one change vs fill)

RGA bypasses the CPU cache. New requirement vs the fill path: **clean the SOURCE range** before submit (the CPU wrote the bars; they must be in DRAM for RGA to read). Plus the existing dst clean-before / invalidate-after. All via the existing `flush_data_cache_range` (clean+invalidate).

## Error handling

Feature-gated (`rga-2d`, default off). `RGA_BLIT_ENABLED` runtime gate. Bounded `STATUS` poll → soft-reset (`SYS_CTRL=0x18`) → `Err`. Selftest logs success/failure; no fallback needed (it's a diagnostic). Probe failure (no RGA) → selftest returns false → logged.

## Validation & testing

- **Host** (`cargo test-host`): `build_blit_regs` — assert `mode_ctrl=0x40`, `src_info=dst_info=0x1`, `src_base`, `src_vir` packing, `src_act`/`dst_act = ((h-1)<<16)|(w-1)`, `dst_base = dst_phys + y*stride + x*4`, `dst_vir = stride/4`.
- **HW** (5B, `rga-2d`): the five color bars appear in the window with **correct colors** → blit path + verbatim color + buffer + coherency all proven. Diagnostic reads:
  - correct bars → ✅ (and confirms RGA color is fine on the real path).
  - **sheared** bars → `SRC_VIR_INFO` pitch in the wrong sub-field (use `vir_width[0:14]`).
  - **wrong colors** → a src/dst descriptor mismatch (shouldn't happen with matching `0x1`).
  - **nothing** → base/stride/coherency or probe.
- Boot still reaches `root@DigiCyst`.

## Risks

- **B1 — source `<4 GiB`:** the static buffer is in the kernel image (≈0x480000), satisfied; documented so future dynamic buffers honor it.
- **B2 — `SRC_VIR_INFO` wide stride:** pitch must live in the 15-bit `vir_width[0:14]` (the 10-bit `vir_stride` can't hold a 4K pitch); the test image is small so either works, but `build_blit_regs` puts the pitch in `vir_width` for 4K-readiness.
- **B3 — selftest visibility:** must run *after* the boot splash or the bg fill overdraws it (the fill selftest box was overdrawn — same trap).

## Out of scope (later P1 increments)

Downscale/upscale (`hscl/vscl_mode` + `SRC_X/Y_FACTOR`), CSC NV12→RGB (`SRC_INFO.format=10`, `csc_mode=BT601/709`, chroma plane base), a real frame-buffer **pool/ring**, the **NPU-vision sink** (needs an image/conv inference path that doesn't exist yet — only LLM matvec does), and the parked RGA color-**fill** calibration. RGA3 dual-core blits remain a separate future phase.
