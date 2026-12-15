# Compositor Layer 1 — Multi-Plane Atomic Compositing — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Drive N VOP2 windows (Cluster/Esmart) as hardware-composited layers — program each window (addr/format/rect/scale/alpha) from a `PlaneCfg`, set z-order via the layer mixer, commit atomically via `cfg_done` — so a `gpu planes` CLI test shows 2–3 colored layers HW-composited on screen.

**Architecture:** Port the mainline `rockchip_drm_vop2.c` standard. Pure register-packing (`PlaneCfg` → field values) lives in a new host-testable leaf `vop2_planes.rs`; the MMIO programming (per-window + layer mixer + alpha + cfg_done) extends `vop2_rk3588.rs`; a `compositor`-thin entry `vop2_commit_planes(&[PlaneCfg])` orchestrates. Software fallback (the current `vga.rs` path) is untouched and remains the default.

**Tech Stack:** Rust `no_std` (`aarch64-unknown-none`); host tests via `cargo test-host`; RK3588 VOP2 MMIO @ `0xFDD9_0000`.

**Spec:** `docs/superpowers/specs/2026-06-21-vop2-standard-compositor-design.md`
**Reference (port from this, do not reinvent):** `.state/hdmi-ref/linux/rockchip_drm_vop2.c` — `vop2_plane_atomic_update` (L1194), `vop2_setup_layer_mixer` (L2305), `vop2_setup_alpha` (L2198), `vop2_cfg_done` (L300); register offsets in `.state/hdmi-ref/linux/rockchip_vop2_reg.c` + the existing consts in `src/drivers/vop2_rk3588.rs`.

## Global Constraints

- **`src/drivers/vop2_rk3588.rs` has UNCOMMITTED user WIP (≈21 lines).** Layer 1 edits this file, and a path-scoped `git add src/drivers/vop2_rk3588.rs` would fold that WIP into our commits. **BLOCKING PRE-REQ:** the user must commit or stash their vop2 WIP (or explicitly OK including it) before Tasks 2–4. Task 1 (new file `vop2_planes.rs`) does not touch vop2_rk3588.rs and can proceed regardless.
- Port the register field encodings VERBATIM from the named reference functions + `rockchip_vop2_reg.c` (format enum, scale-factor formula, `layer_sel`/`port_sel` bit layout, alpha). Do not invent values.
- **Software fallback always:** do not modify the existing `vga.rs` software render or the inherited-plane boot path; `vop2_commit_planes` is additive. On any invalid PlaneCfg / unsupported format / probe failure, return an error and leave the prior scanout intact (never black).
- HW code gated `#[cfg(any(feature = "display-native-rk3588", feature = "display-native-rk3588s", feature = "board-orangepi-ai-station"))]` (matches `vop2_rk3588` availability).
- git: `main` trunk, **path-scoped `git add` only**, `cargo fmt -- <path>` before commit, do not push. Builds: `cargo check` + `cargo check --no-default-features --features board-orangepi-5b` both `Finished`; host tests stay green.

---

### Task 1: Pure `PlaneCfg` + register-packing (`vop2_planes.rs`, host-tested)

**Files:**
- Create: `src/drivers/vop2_planes.rs`
- Modify: `src/drivers/mod.rs` (add `pub mod vop2_planes;`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces:
  - `pub struct PlaneCfg { pub win: WinId, pub fb_phys: u64, pub fmt: PixFmt, pub x: u16, pub y: u16, pub w: u16, pub h: u16, pub stride_px: u32, pub zpos: u8, pub alpha: u8 }`
  - `pub enum WinId { Cluster0, Cluster1, Esmart0, Esmart1, Esmart2, Esmart3 }` (the windows we manage)
  - `pub enum PixFmt { Xrgb8888, Argb8888 }`
  - `pub fn act_info(w: u16, h: u16) -> u32` = `(((h-1) as u32) << 16) | ((w-1) as u32 & 0x1FFF)` (per `CLUSTER_WIN0_ACT_INFO` "[28:16]=h-1, [12:0]=w-1")
  - `pub fn dsp_st(x: u16, y: u16, vact_st: u16, hact_st: u16) -> u32` = `((((y as u32)+(vact_st as u32)) << 16) | (((x as u32)+(hact_st as u32)) & 0x1FFF))` (display start = active-start + surface offset; vact_st/hact_st are the VP's active start, from the mode)
  - `pub fn vir_words(stride_px: u32) -> u32` = `stride_px` (VIR is stride in 4-byte words == pixels for 32bpp)
  - `pub fn win_format_bits(fmt: PixFmt) -> u32` — the CTRL `[5:1]` format field value for XRGB8888/ARGB8888 (read the value from `rockchip_vop2_reg.c` VOP2_FMT_ARGB8888 mapping; document the source line)
  - `pub fn layer_sel(order: &[WinId]) -> u32` — pack `OVL_LAYER_SEL`: each 4-bit nibble = the `layer_sel_win_id` of the window at that z-position (port the per-window `layer_sel_win_id` table + the packing from `vop2_setup_layer_mixer`). Empty/unused positions keep their reset id.

- [ ] **Step 1: Write the failing tests** (append to `tests/kernel_unit_tests.rs`):

```rust
#[allow(dead_code)]
#[path = "../src/drivers/vop2_planes.rs"]
mod vop2_planes;

#[test]
fn vop2_planes_act_info_packs_minus_one() {
    // 1920x1080 -> ((1080-1)<<16)|(1920-1) = 0x0437_077F
    assert_eq!(vop2_planes::act_info(1920, 1080), (1079u32 << 16) | 1919);
}

#[test]
fn vop2_planes_dsp_st_offsets_by_active_start() {
    // surface at (10,20), VP active start (hact_st=112, vact_st=59):
    // ((20+59)<<16) | (10+112) = (79<<16)|122
    assert_eq!(vop2_planes::dsp_st(10, 20, 59, 112), (79u32 << 16) | 122);
}

#[test]
fn vop2_planes_vir_is_pixels() {
    assert_eq!(vop2_planes::vir_words(1920), 1920);
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test-host --test kernel_unit_tests vop2_planes 2>&1 | tail -12`
Expected: compile error (module/functions missing).

- [ ] **Step 3: Create `src/drivers/vop2_planes.rs`** with the structs/enums + the pure packing fns above. For `win_format_bits` and `layer_sel`, read the exact values from `.state/hdmi-ref/linux/rockchip_vop2_reg.c` + the `layer_sel_win_id` comments already in `vop2_rk3588.rs` (the boot log showed a healthy `layer_sel=0x76543210`) and encode them; cite the source line in a comment. `#![allow(dead_code)]`, no MMIO/`crate::` deps (host-mountable).

- [ ] **Step 4: Run to verify pass**

Run: `cargo test-host --test kernel_unit_tests vop2_planes 2>&1 | tail -8`
Expected: `test result: ok.`

- [ ] **Step 5: Register + build + commit**

Add `pub mod vop2_planes;` to `src/drivers/mod.rs`. Then:
Run: `cargo check 2>&1 | tail -3` → `Finished`.
```bash
cargo fmt -- src/drivers/vop2_planes.rs
git add src/drivers/vop2_planes.rs src/drivers/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(vop2): pure PlaneCfg + register packing for multi-plane compositing"
```

---

### Task 2: Per-window plane programming (`vop2_rk3588.rs`)

**Files:** Modify `src/drivers/vop2_rk3588.rs` (after the vop2 WIP pre-req is resolved).

**Interfaces:**
- Consumes: `vop2_planes::{PlaneCfg, WinId, PixFmt, act_info, dsp_st, vir_words, win_format_bits}`.
- Produces: `#[cfg(...)] fn program_window(p: &vop2_planes::PlaneCfg, vact_st: u16, hact_st: u16)` — writes one window's registers from the PlaneCfg: enable+format (CTRL), `YRGB_MST=fb_phys`, `VIR=vir_words`, `ACT_INFO=act_info`, `DSP_INFO`, `DSP_ST=dsp_st`, AXI ids, no-scale (1:1). Maps `WinId` → the base offset (Cluster0=`CLUSTER0_BASE`, Esmart0=`ESMART0_*`, etc., extending the existing consts).

- [ ] **Step 1: Implement `program_window`** — mirror the existing single-window programming in `vop2_rk3588.rs` (the inherited-plane path already writes `ESMART0_REGION0_*`/`CLUSTER_WIN0_*`), parameterized by `WinId`. Port the field semantics from `vop2_plane_atomic_update` (L1194) — for Layer 1 use 1:1 (no scaling), format from `win_format_bits`, enable bit, AXI ids per the existing `ESMART0_CTRL1_AXI_IDS`/`CLUSTER0_AXI_*` consts. Add the Esmart1/2/3 + Cluster1 base offsets (each +0x200 from the prior, per the existing `0x1800 + n*0x200` comment) if not present.

- [ ] **Step 2: Verify builds** (no behavior change yet — `program_window` unused until Task 4)

Run: `cargo check --no-default-features --features board-orangepi-5b 2>&1 | tail -3` → `Finished`.
Run: `cargo test-host --test kernel_unit_tests 2>&1 | tail -3` → `ok.`

- [ ] **Step 3: Format + commit**

```bash
cargo fmt -- src/drivers/vop2_rk3588.rs
git add src/drivers/vop2_rk3588.rs
git commit -m "feat(vop2): program_window — per-window plane programming from PlaneCfg"
```

---

### Task 3: Layer-mixer z-order + alpha (`vop2_rk3588.rs`)

**Files:** Modify `src/drivers/vop2_rk3588.rs`.

**Interfaces:**
- Consumes: `vop2_planes::layer_sel`, `WinId`.
- Produces: `#[cfg(...)] fn setup_layer_mixer(order: &[vop2_planes::WinId])` — port `vop2_setup_layer_mixer` (L2305): write `OVL_LAYER_SEL` (= `vop2_planes::layer_sel(order)`), set `OVL_CTRL` `LAYERSEL_REGDONE_IMD`, set `OVL_PORT_SEL` PORT0_MUX = `nlayers-1` for VP0; and `#[cfg(...)] fn setup_alpha(order: &[(vop2_planes::WinId, u8)])` — port `vop2_setup_alpha` (L2198) per-window alpha/blend. Use the existing `OVL`/`VP0_BG_*`/`layer_sel`/`port_sel` register knowledge in the file (the boot log already prints `layer_sel`/`port_sel`).

- [ ] **Step 1: Implement** `setup_layer_mixer` + `setup_alpha` porting the two reference functions, using the OVL register offsets (read them from `rockchip_vop2_reg.c` / the existing file; the boot showed `Overlay layer_sel`/`port_sel` are read already, so the offsets exist).

- [ ] **Step 2: Verify builds**

Run: `cargo check --no-default-features --features board-orangepi-5b 2>&1 | tail -3` → `Finished`.

- [ ] **Step 3: Commit**

```bash
cargo fmt -- src/drivers/vop2_rk3588.rs
git add src/drivers/vop2_rk3588.rs
git commit -m "feat(vop2): layer-mixer z-order + per-plane alpha (HW compositing)"
```

---

### Task 4: `vop2_commit_planes` + `gpu planes` CLI test

**Files:** Modify `src/drivers/vop2_rk3588.rs` (commit entry) + `src/kernel/cli.rs` (CLI verb).

**Interfaces:**
- Consumes: `program_window`, `setup_layer_mixer`, `setup_alpha`, `cfg_done`, `probe_uboot_plane` (for `vact_st`/`hact_st`).
- Produces: `#[cfg(...)] pub fn vop2_commit_planes(planes: &[vop2_planes::PlaneCfg]) -> bool` — for each plane: `program_window`; then `setup_layer_mixer(order by zpos)` + `setup_alpha`; then `cfg_done()` (atomic latch). Returns false (no commit) if no live plane / empty input.

- [ ] **Step 1: Implement `vop2_commit_planes`** — get the VP active start (`hact_st`/`vact_st`) from `probe_uboot_plane`/the VP timing, program each plane, set the mixer + alpha by ascending `zpos`, `cfg_done`.

- [ ] **Step 2: Add `gpu planes` CLI** in `src/kernel/cli.rs` (extend the `gpu` verb from the Mali work): allocate 2–3 small linear XRGB8888 buffers, fill each a solid color (red/green/blue) via the existing `vga`/RGA fill into kernel buffers, build `PlaneCfg`s at overlapping positions + ascending zpos, call `vop2_commit_planes`, print OK/FAILED. Gate identically to `gpu_clear`.

- [ ] **Step 3: Verify builds + host tests**

Run: `cargo check 2>&1 | tail -3` → `Finished`.
Run: `cargo check --no-default-features --features board-orangepi-5b 2>&1 | tail -3` → `Finished`.
Run: `cargo test-host --test kernel_unit_tests 2>&1 | tail -3` → `ok.`

- [ ] **Step 4: Commit**

```bash
cargo fmt -- src/drivers/vop2_rk3588.rs src/kernel/cli.rs
git add src/drivers/vop2_rk3588.rs src/kernel/cli.rs
git commit -m "feat(vop2): vop2_commit_planes + gpu planes CLI (HW multi-layer composite)"
```

## On-silicon verification (manual — user)

`make image-orangepi-5b`, flash, boot. `gpu planes` → **2–3 overlapping colored rectangles, HW-composited by VOP2 at scanout** (z-order correct, edges where planes overlap). No fault, no black screen. This is the first proof the standard multi-plane compositing works on silicon; Layer 2 (vblank flip) builds on it.

## Self-Review (plan author)

- **Spec coverage (Layer 1):** plane programming → Task 2 (`program_window`); HW layer compositing → Task 3 (`setup_layer_mixer`+`setup_alpha`); atomic commit → Task 4 (`vop2_commit_planes`+`cfg_done`); pure packing host-tested → Task 1. (vblank flip, damage, surface model, GUI migration = Layers 2–5, out of this plan.)
- **Placeholder scan:** Task 1 is fully concrete code+tests. Tasks 2–4 specify the port as "mirror the existing single-window code + port the named reference function," with exact register consts (they exist in `vop2_rk3588.rs`) and exact reference line numbers — appropriate for a verbatim HW port from the local reference; the field-encoding values are read from `rockchip_vop2_reg.c` (cited) rather than guessed.
- **Type consistency:** `PlaneCfg`/`WinId`/`PixFmt` + `act_info`/`dsp_st`/`vir_words`/`win_format_bits`/`layer_sel` defined in Task 1, consumed in Tasks 2–4; `program_window`/`setup_layer_mixer`/`setup_alpha`/`vop2_commit_planes` signatures consistent.
- **Blocking pre-req flagged:** the vop2_rk3588.rs WIP must be reconciled before Tasks 2–4.
