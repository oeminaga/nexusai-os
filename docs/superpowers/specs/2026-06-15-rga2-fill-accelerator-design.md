# RGA2 Hardware 2D Fill Accelerator — Design Spec

**Date:** 2026-06-15
**Status:** Approved design (brainstorming complete) — ready for implementation plan
**Target:** RK3588 / Orange Pi 5B, bare-metal NexusAI kernel (`aarch64-unknown-none`, `single_core`)

---

## Goal

Offload solid-color rectangle fills from the CPU to the RK3588 **RGA2** hardware 2D
engine, so the boot background, progress bar, screen clears, and `fill_rect`
(GUI/compositor) draw without the per-pixel CPU loop. Hardware fills also sidestep
the D-cache-flush coherency dance that produced the earlier "scattered" progress
bar, because RGA writes DRAM directly and the VOP scans DRAM directly.

**Non-goal (this spec):** blit/copy, scale, rotate, color-space convert. Those are
where RGA3 belongs and are a separate future phase (see Appendix B).

## Why RGA2 and not RGA3 (decision record)

RGA3 **has no color-fill capability in hardware** — confirmed in the vendor kernel
(`rga_hw_config.c`: `RGA_COLOR_FILL` is listed only for `rga2e_data`; `rga3_data`
is bitblt-only with no fill-color register), and the vendor scheduler
(`rga_policy.c`) routes every `RGA_COLOR_FILL` job to RGA2 by feature gate. RGA3
also mandates RK_IOMMU page tables (no physical-address/bypass mode) and has a
68×2 minimum rect. Making RGA3 "fill" would require standing up the entire IOMMU
subsystem *and* faking each fill as a constant-color BITBLT — strictly worse than
RGA2 for fills. Therefore: **fills run on RGA2**; RGA3 is reserved for a future
blit/scale phase (Appendix B preserves the RGA3/IOMMU research for that work).

## Architecture

A single new driver module `src/drivers/rga_rk3588.rs`, gated behind a Cargo
feature **`rga-2d` (default OFF)**. With the feature off, the kernel is byte-for-byte
the current behavior (zero risk). With it on, a thin dispatcher tries RGA2 and
falls back to the existing CPU fill on any failure.

The module exposes an **engine abstraction** now (so RGA3 slots in later as a second
backend) but ships only the RGA2 backend:

```rust
/// One hardware 2D fill engine. RGA3 (blits) will implement this later.
trait Rga2dEngine {
    fn name(&self) -> &'static str;
    /// Power domain on + clocks ungated + reset + sanity read. Sets internal `ok`.
    /// MUST be safe to call when the domain may be off (it powers it first).
    unsafe fn probe(&mut self) -> bool;
    fn available(&self) -> bool;
    /// Opaque solid fill of an already-clipped rect into a phys-addressed FB.
    unsafe fn fill(&self, fb_phys: usize, stride_bytes: usize,
                   x: u32, y: u32, w: u32, h: u32, xrgb: u32) -> Result<(), &'static str>;
    fn max_dim(&self) -> u32; // 4096 for RGA2
}
```

Module-level dispatcher (the public API the kernel calls):

```rust
pub fn init();                       // probe engines once (no-op unless feature on)
/// Returns true iff a HW engine handled the fill (caller then skips the CPU loop).
pub fn fill_rect(fb_phys: usize, stride_bytes: usize,
                 x: u32, y: u32, w: u32, h: u32, xrgb: u32) -> bool;
```

### Files

| File | Responsibility |
|------|----------------|
| `src/drivers/rga_rk3588.rs` (new) | `Rga2dEngine` trait, `Rga2` backend, `build_fill_regs` (pure, host-testable), dispatcher `init()`/`fill_rect()`, global state. |
| `src/drivers/cru_rk3588.rs` (modify) | Add `power_on_pd_vdpu()` and `ungate_reset_rga2()` mirroring the existing `power_on_pd_vop()` PMU/CRU helpers (reuse `pmu_w`/`cru_w`). |
| `src/drivers/vga.rs` (modify) | Call `rga::fill_rect(...)` first in the handoff `fill_rect` fast-path and in `draw_boot_background_handoff`'s solid-fill path; CPU loop on `false`. |
| `src/drivers/mod.rs` (modify) | `pub mod rga_rk3588;` (feature-gated). |
| `src/main.rs` (modify) | Call `drivers::rga_rk3588::init()` from / right after `vga::init()` (main.rs:1803), before the first `draw_boot_screen`. |
| `Cargo.toml` (modify) | Add `rga-2d = []` feature (NOT in `board-orangepi-5b` until HW-verified). |
| `tests/kernel_unit_tests.rs` (modify) | Host tests for the `build_fill_regs` register math. |

## RGA2 hardware reference (verified, with sources)

RGA2 MMIO base **`0xFDB8_0000`**, window `0x180`. Register/slave mode, internal
per-channel MMU left **off** ⇒ raw 32-bit physical addressing. Source: RK3288 TRM
ch.28 (RGA2 is register-identical on RK3588, compatible
`"rockchip,rk3588-rga","rockchip,rk3288-rga"`), mainline
`drivers/media/platform/rockchip/rga/`, vendor dtsi, `clk-rk3588.c`/`rst-rk3588.c`.

### Bring-up (probe) — order matters; each step UART-logged

1. **Power on `PD_VDPU`** via PMU (`0xFD8D_8000`). RGA2 is in the VDPU island, not
   always-on — touching `0xFDB80000` with the domain off **hangs the AXI bus**.
   Implement `cru_rk3588::power_on_pd_vdpu()` as a clone of `power_on_pd_vop()`
   (disable HW+SW power-down via `pwr_gate_con`/`pwr_gate_sftcon`, then poll
   `pwr_gate_sts` until up; include the memory-repair/BISR step if the petabyt
   reference does for VDPU). **Plan must pin the exact VDPU bit index** from
   `include/dt-bindings/power/rk3588-power.h` (`RK3588_PD_VDPU`) + the PMU register
   map / petabyt `rk3588_init_power_domains`. *(Risk item R1.)*
2. **Ungate clocks**: CRU `CLKGATE_CON45` (`0xFD7C_0000 + 0x800 + 45*4 = 0xFD7C_08B4`),
   bits **7 (HCLK_RGA2), 8 (ACLK_RGA2), 9 (CLK_RGA2_CORE)**. HIWORD-masked write:
   `cru_w(0x08B4, (0b111<<(7+16)) /* mask */ | 0 /* enable=0 */)`. *(Verify CON
   table offset vs TRM — risk item R2.)*
3. **Pulse reset**: CRU `SOFTRST_CON45` (offset ≈ `0x0A00 + 45*4`), bits 7/8/9 —
   assert then deassert (HIWORD-masked). *(Verify softrst table offset — R2.)*
4. **Sanity read**: read `RGA_STATUS` (0x00c); confirm a sane (non-0xFFFFFFFF,
   non-hang) value, then set `ok = true`.

### Solid-fill register sequence (register/slave mode, MMU off)

All offsets from base `0xFDB8_0000`. The fill of an already-clipped rect:

```
W(0x0014, 0)                       # MMU_CTRL0 = 0
W(0x016c, 0)                       # MMU_CTRL1 = 0  -> all channels physical
W(0x0100, 0x2)                     # MODE_CTRL: render_mode=2 (rectangle/color fill), solid
W(0x012c, xrgb)                    # SRC_FG_COLOR: fill color (0x00RRGGBB, match fb packing)
W(0x0138, 0x1)                     # DST_INFO: XRGB8888 (sw_dst_fmt=1 XBGR888, no swap) *verify R3*
W(0x013c, fb_phys + y*stride + x*4)# DST_BASE0 (phys, <4 GiB; no dst x/y reg -> offset the base)
W(0x0148, stride_bytes/4)          # DST_VIR_INFO: dst stride in WORDS
W(0x014c, ((h-1)<<16) | (w-1))     # DST_ACT_INFO: height-1, width-1
W(0x0150, 0); W(0x0154, 0)         # ALPHA_CTRL0/1 = 0 (opaque, no blend)
W(0x0010, 0)                       # INT: polling mode (no IRQ)
W(0x0000, 0x00); W(0x0000, 0x01)   # SYS_CTRL: clear, then slave-mode start (bit0)
# poll STATUS(0x000c) bit0 == 0 (idle) with a bounded iteration cap
```

Constraints (from research): dst base must be **< 4 GiB** physical (FB is at
`0x2000_0000` ✓); stride 4-byte aligned (32bpp ✓); rect ≥ 2×2; max 4096×4096
(tile larger — see dispatcher). No source surface needed for a solid fill.

### Pure, host-testable register math

```rust
struct RgaFillRegs {
    mode_ctrl: u32, fg_color: u32, dst_info: u32,
    dst_base0: u32, dst_vir_info: u32, dst_act_info: u32,
}
fn build_fill_regs(fb_phys: usize, stride_bytes: usize,
                   x: u32, y: u32, w: u32, h: u32, xrgb: u32) -> RgaFillRegs;
```

This is the unit-tested core (matches the project's "reimplement the algorithm in
the test" pattern). The MMIO writes/trigger/poll are the thin bare-metal wrapper
around it.

## Dispatcher policy

1. If `!feature("rga-2d")` → `fill_rect` returns `false` (always CPU).
2. If no engine `available()` → `false`.
3. **Tiny-fill cutoff**: if `w*h < RGA_MIN_AREA` (e.g. 4096 px ≈ 64×64), return
   `false` — the per-op register setup costs more than the CPU loop for small rects.
4. **Tiling**: if `w > 4096` or `h > 4096`, split into ≤4096 tiles and fill each
   (4K width 3840 ✓; full-screen height 2160 ✓ — tiling is for safety/future).
5. Coherency + submit (below). On `Err` (timeout/error) → soft-reset the engine,
   mark it not-`ok`, return `false` (CPU fallback). A bad engine never bricks boot.

## Coherency model

RGA reads/writes DRAM **bypassing the CPU cache**; the VOP also scans DRAM directly.
Around each HW fill the dispatcher:

- **before submit**: `flush_data_cache_range(dst, dst+span)` (clean+invalidate) so
  any dirty/stale CPU lines for the rect can't later evict over RGA's output.
- **after completion**: `flush_data_cache_range(dst, dst+span)` again (invalidate)
  so any later CPU read (e.g. `read_row_rgb888`/screenshots) sees RGA's data.

`flush_data_cache_range` (clean+invalidate, `dc civac`) already exists
(`src/arch/aarch64.rs:268`) and covers both needs; no new helper required. The
flushed span is the rect's rows only (`y..y+h` × stride), not the whole FB.

Note: because RGA→DRAM→VOP is coherent without CPU involvement, the HW path needs
**no** separate scanout flush — unlike the CPU path, which keeps its existing flush.

## Integration (`vga.rs`)

Both edits are "try HW first, else existing CPU code":

- **`fill_rect` handoff fast-path** (around `src/drivers/vga.rs:1232`): before the
  `for y { for x { write_volatile } }` loop, compute the clipped `(x_start, y_start,
  draw_w, draw_h)` (already computed), then
  `if rga_rk3588::fill_rect(fb.base, stride_bytes, x_start, y_start, draw_w, draw_h, argb) { /* done, update frame counters, return */ }`
  else fall through to the CPU loop. **Confirm `stride_bytes`**: the byte-oriented
  paths use `fb.stride` as bytes; the fast path uses a pixel stride — the plan must
  pass RGA the byte stride consistently (`HandoffFb.stride` unit verified in plan).
- **`draw_boot_background_handoff` solid fallback**: when there's no BMP background
  (the solid/gradient-less path), use `rga_rk3588::fill_rect(...)` for the full-screen
  clear; CPU fallback otherwise. (The per-pixel BMP copy path is unchanged — RGA
  fill does not apply to image sampling.)

The progress bar benefits automatically: `draw_boot_progress_handoff` redraws via
`write_pixel`; the plan may optionally route its three solid spans (border/fill/bg)
through `rga::fill_rect`, but the bar is small and already correct after the flush
fix — treat as optional polish, not required.

## Error handling

- **Probe**: any step failing (or a sanity read of `0xFFFFFFFF`) → engine stays
  unavailable → CPU everywhere. All probe steps log to UART so a hang's location is
  visible on the next bring-up iteration.
- **Per-fill timeout**: bounded poll cap on `STATUS` (like DWMMC's `SPIN_*`). On
  timeout → soft-reset `SYS_CTRL` bits 3/4 (`0x18`), clear `INT`, mark not-`ok`,
  return `false`.
- **Feature off** is the ultimate safety: default builds are unaffected.

## Validation & testing

- **Host unit tests** (`cargo test-host`): `build_fill_regs` — dst_base offset math
  (`fb+y*stride+x*4`), `dst_vir_info == stride/4`, `dst_act_info == ((h-1)<<16)|(w-1)`,
  `mode_ctrl == 2`, format/color packing. No MMIO.
- **HW walking skeleton** (feature on, on the 5B): `init()` logs probe result;
  then fill ONE known rect (e.g. a 200×100 magenta box at a fixed spot) at boot;
  UART prints engine name + fill status; **visually confirm** on the panel and
  **read back** a few pixels (after invalidate) to empirically resolve the one
  MEDIUM-confidence item — the exact channel order of `SRC_FG_COLOR`/`DST_INFO` vs
  our VOP2 fb (R3). Adjust the constant if R/B are swapped.
- **Wire-in**: then enable the `vga.rs` fill paths; confirm boot bg + clears render
  identically (or better). Optional perf: time a full-screen RGA fill vs the CPU
  fill via the `cntvct` pattern already added to the skeleton.
- **Flip default**: only after the above passes on hardware, optionally add `rga-2d`
  to `board-orangepi-5b`.

## Risks (carried into the plan)

- **R1 — PD_VDPU power-up (highest):** wrong PMU bit/sequence can hang the bus.
  Mitigated by cloning the proven `power_on_pd_vop()` and pinning the VDPU bit from
  `rk3588-power.h` + petabyt reference; feature-gated; UART-bracketed.
- **R2 — CRU CON45 table offsets:** verify `CLKGATE_CON45`/`SOFTRST_CON45` byte
  offsets against the RK3588 TRM CRU map before first write.
- **R3 — fill color channel order:** `SRC_FG_COLOR`/`DST_INFO` exact pairing for our
  XRGB8888 fb is verified empirically in the walking skeleton.

## Out of scope (future)

Blit/copy, scale, rotate, CSC, IRQ-driven async, command-list mode, and **all of
RGA3** (Appendix B) — explicitly later phases, each its own spec.

### Graphics-acceleration roadmap (context, not this spec)

This driver is the first step of a broader on-device graphics roadmap:

1. **RGA2 solid fills** — this spec.
2. **RGA3 blits / scale / format-convert** — the 2D blitter doing its real job
   (copy, scroll, window move, scaling), dual-core; needs RK_IOMMU (Appendix B).
3. **OpenGL / OpenGL ES on the Mali G610 GPU** — programmable 3D acceleration.
   This is a *separate axis* from RGA: the Mali is a shader GPU, not a 2D blitter,
   so it does NOT sit behind the `Rga2dEngine` trait. A dormant Mali driver exists
   (`src/drivers/gpu_mali_g610.rs` — job manager only, no shader/GL pipeline); a
   real GLES stack (command-stream encoder + shader handling, or a Panfrost-style
   driver) is a large independent sub-project with its own spec when prioritized.

The RGA abstraction here is scoped to 2D fill/blit engines and deliberately does
not try to anticipate the 3D/GL API.

---

## Appendix A — RGA2 register cheat-sheet

| Name | Off | Fill value / meaning |
|------|-----|----------------------|
| SYS_CTRL | 0x000 | `0x00` then `0x01` = slave-mode start; `0x18` = soft-reset |
| STATUS | 0x00c | bit0: 1=busy, 0=idle (poll) |
| INT | 0x010 | 0 = polling; W1C bit6 clears DONE if using IRQ |
| MMU_CTRL0 | 0x014 | 0 |
| MODE_CTRL | 0x100 | 0x2 = rectangle/color fill, solid |
| SRC_FG_COLOR | 0x12c | fill color (0x00RRGGBB) |
| DST_INFO | 0x138 | 0x1 = XRGB8888 (verify R3) |
| DST_BASE0 | 0x13c | `fb_phys + y*stride + x*4` (phys, <4 GiB) |
| DST_VIR_INFO | 0x148 | stride_bytes/4 (words) |
| DST_ACT_INFO | 0x14c | `((h-1)<<16) | (w-1)` |
| ALPHA_CTRL0/1 | 0x150/0x154 | 0 |
| MMU_CTRL1 | 0x16c | 0 (dst MMU enable = bit8, keep 0) |

Clocks: `CLKGATE_CON45` (`0xFD7C08B4`) bits 7/8/9. Resets: `SOFTRST_CON45` bits
7/8/9. Power: `PD_VDPU` via PMU `0xFD8D8000`.

## Appendix B — RGA3 research (for the future blit phase, do NOT build now)

- Cores: `rga3_core0 @ 0xFDB6_0000` (PD_RGA30), `rga3_core1 @ 0xFDB7_0000` (PD_RGA31).
- **No color-fill** — bitblt only; a "fill" must be a constant-color BITBLT.
- **RK_IOMMU mandatory** (`rockchip,iommu-v2`): IOMMUs at `0xFDB60F00` / `0xFDB70F00`,
  regs DTE_ADDR(0x00)/STATUS(0x04)/COMMAND(0x08)…; 2-level table (1024×1024, 4 KiB
  pages); **v2 permission bits swapped vs v1: READABLE=BIT(2), WRITABLE=BIT(1)**;
  enable seq = ENABLE_STALL→FORCE_RESET→write DTE_ADDR→ENABLE_PAGING→ZAP_CACHE→
  DISABLE_STALL. An identity (VA==PA) map of the FB region is enough.
- RGA3 regs: SYS_CTRL(0x000)/CMD_CTRL(0x004)/INT_EN(0x020)/INT_RAW(0x024)/INT_CLR(0x02c);
  cmd block at `0x100+m*4` (48 regs); WR_CTRL(+0x0a0) format field `(x&0xf)<<4`,
  XRGB8888 = 0x6; WR_Y_BASE(+0x0b0) dst; WR_VIR_STRIDE(+0x0a8).
- Stride 16-byte aligned (vs RGA2's 4); min rect **68×2**; max ~8128×8128; 40-bit
  addressing (no <4 GiB limit). No intra-job core split — split a fill into two
  horizontal bands, one blit per core, for ~2×.
- Clocks `*_RGA3_0/1` and resets `SRST_*_RGA3_0/1`: pull exact `CLKGATE_CON#`/bit
  and `SOFTRST` lines from `clk-rk3588.c`/`rst-rk3588.c` locally (web fetch did not
  surface the numerics).
