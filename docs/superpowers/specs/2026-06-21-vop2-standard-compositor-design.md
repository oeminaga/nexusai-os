# Standard VOP2 Atomic Compositor (Track A) — Design

**Date:** 2026-06-21
**Status:** Approved (architecture); building in the architecture's natural layers
**Target:** Real RK3588 Orange Pi 5B hardware
**Reference (canonical, local):** `.state/hdmi-ref/linux/rockchip_drm_vop2.c` (+ `.h`, `rockchip_vop2_reg.c`) — the mainline rockchip VOP2 atomic-KMS driver. We PORT this standard, not reinvent it ([[feedback_use_existing_resources]]).
**Relates to:** [[gui_pageflip_scanout_2026_06_20]] (the page-flip becomes the standard vblank flip), [[gui_render_optimization_2026_06_21]], [[gui_accel_strategy_2026_06_20]] (RGA2 slots into the pixel-work split). Supersedes the ad-hoc increments — this is the one coherent standard architecture.

## Goal

Replace the GUI's software render model ("full-frame redraw → copy the whole framebuffer every frame", in `vga.rs`) with the **standard VOP2 atomic compositor**: each surface is a hardware plane, the **layer mixer composites planes at scanout** (no CPU blending), presentation is a **vblank page-flip** (no copy), and only **damaged** surfaces re-render. This is the industry-standard architecture the reference implements, mapped to bare metal.

## The standard model (each piece ← a named reference function)

| Concept | Reference (`rockchip_drm_vop2.c`) | What it does |
|---|---|---|
| Program one plane/window | `vop2_plane_atomic_update` (L1194) | base addr, format, src/dst rect, scale, CSC, per-window alpha |
| HW layer compositing | `vop2_setup_layer_mixer` (L2305) + `vop2_setup_alpha` (L2198), via `vop2_crtc_atomic_begin` (L2459) | z-order (`layer_sel`) + per-plane alpha; HW composites at scanout |
| Atomic commit / latch | `vop2_crtc_atomic_flush` (L2487) → `vop2_cfg_done` (L300) | all shadow regs latch together on vblank |
| vblank / frame complete | `vop2_isr` (L2567) → `drm_crtc_handle_vblank` (L2596) | vblank IRQ drives flip completion + pacing |

## Architecture (bare-metal port — no DRM/KMS/Wayland)

A new compositor core owns a **scene**: a z-ordered set of **surfaces** (desktop, each window, cursor, later video), each bound to one **VOP2 window** (Cluster0–3 / Esmart0–3 — ~8 hardware planes). Per frame:

1. **Surface→plane binding + atomic plane program** — port the `vop2_plane_atomic_update` register sequence into `vop2_rk3588.rs` (extend the existing plane code): set each bound window's base addr, format, src/dst rect, scale, CSC, alpha. Surfaces beyond the plane count fall back to software composition into one plane (graceful degrade).
2. **HW layer compositing** — port `vop2_setup_layer_mixer` (`layer_sel` = z-order) + `vop2_setup_alpha` (per-plane blend). The VOP2 mixer composites the bound planes at scanout — no CPU blending.
3. **Double-buffer + vblank page-flip** — each surface double-buffers; commit swaps base addrs + `vop2_cfg_done`; the **VOP2 vblank IRQ** (port the `vop2_isr` vblank path) signals frame-complete and paces the next commit. Replaces the per-frame full-FB copy.
4. **Damage tracking** — per-surface dirty rects; re-render only changed surfaces (offscreen), and if only position/z/alpha changed (no content), **re-commit planes without re-rendering**. Reuses + revives the dormant `wm.rs` damage infra.
5. **Pixel-work split** — VOP2 planes (final composite/scale/alpha) · RGA2 (offscreen surface fills/blits/scale/CSC — the verified blitter) · Mali/GLES (Track B) · CPU (glyphs + tiny ops only).
6. **vblank-paced loop + wall-clock timing** — the event/animation loop runs off the vblank IRQ + the real `cntvct` clock (`dt` from `arch::aarch64::counter_value`/`counter_frequency_hz`); replaces the fake `+16`/call `ticks_ms`. The correct version of the pacing fix.

**CPU/software fallback is always retained** — the current `vga.rs` software path stays as the degrade path (no planes available, unsupported format, off-RK3588). Never a black screen / never worse than today.

## Build order — the architecture's natural layers (one coherent system, not ad-hoc increments)

Each layer is its own spec→plan→SDD cycle; they compose into the one compositor.

- **Layer 1 — Multi-plane atomic compositing (FIRST).** Port `vop2_plane_atomic_update` + `vop2_setup_layer_mixer` + `vop2_setup_alpha` + `vop2_cfg_done` into `vop2_rk3588.rs` so the kernel can drive **N VOP2 windows as composited HW layers** (program K planes with addr/format/rect/scale/alpha/z, commit atomically). Deliverable: a kernel API `vop2_commit_planes(&[PlaneCfg])` + a `gpu planes` CLI test that puts e.g. 2–3 colored layers on screen, HW-composited. Pure plane-config packing is host-tested; the commit is on-silicon.
- **Layer 2 — vblank IRQ + double-buffer flip.** Wire the VOP2 vblank IRQ (frame-complete); double-buffer; flip on vblank. Tear-free, paced.
- **Layer 3 — Damage tracking + surface model.** Per-surface buffers + dirty rects; re-commit-only when content unchanged.
- **Layer 4 — RGA2 offscreen render** into surface buffers (fills/blits/scale/CSC via the verified RGA2), feeding the planes.
- **Layer 5 — GUI per-surface model + vblank loop.** `gui.py` renders windows into per-surface buffers; the compositor composites; the loop is vblank+wall-clock paced. (Largest layer — the GUI render-model migration.)

## Components / files

- `src/drivers/vop2_rk3588.rs` — port the atomic plane-program + layer-mixer + alpha + cfg_done (Layer 1); vblank IRQ (Layer 2). (user WIP — edit-authorized; this is the work.)
- NEW `src/kernel/compositor.rs` — the scene/surface model, damage, plane-binding, commit orchestration (Layers 1–3).
- NEW `src/drivers/vop2_planes.rs` (pure) — `PlaneCfg` + the plane-config packing logic, host-testable.
- `src/drivers/rga_rk3588.rs` — offscreen surface render (Layer 4).
- `src/kernel/wm.rs` — damage infra revival (Layer 3).
- `src/kernel/python.rs` + `micropython_port/*` + `gui.py` — per-surface GUI model (Layer 5).
- `tests/kernel_unit_tests.rs` — host tests for `PlaneCfg` packing, layer_sel/z-order, alpha, damage math.

## Data flow

Scene (surfaces + z + damage) → for each dirty surface: RGA2/CPU renders into its offscreen buffer → `compositor` binds surfaces to VOP2 planes → `vop2_commit_planes` (atomic plane program + layer_sel + alpha + cfg_done) → vblank latches → VOP2 mixer composites planes to HDMI. No full-frame copy; no CPU blend.

## Error handling

Every layer degrades to the current software path on any failure (insufficient planes, unsupported format/scale, off-RK3588, probe failure) — the software full-frame render in `vga.rs` remains the fallback. Plane/format/scale validity is checked before commit (port `vop2_plane_atomic_check` L1054). vblank-wait has a timeout → fall back to immediate commit.

## Testing

- **Host (`cargo test-host`):** `PlaneCfg` register packing vs the reference field layout; `layer_sel`/z-order computation; per-plane alpha; damage-rect union/intersection math; plane-binding (surface→window assignment + overflow→software).
- **On-silicon (Orange Pi 5B):** Layer 1 → `gpu planes` shows 2–3 HW-composited colored layers; later layers → `gui widgets` renders via the compositor, tear-free, smooth, only-damage-redrawn. HW-iteration per layer.

## Out of scope (this Track / deferred)

- **Mali-G610 3D/OpenGL** — Track B (removes "SW Fallback"); the compositor's pixel-split has a Mali slot but Track B fills it.
- AFBC compressed planes (the VOP2 supports it; start linear, add AFBC later).
- The Mali `gpu clear` scaffolding (separate; Track B).
- Multi-display compositing (single HDMI0 first).

## Open questions (resolve while porting Layer 1 from the reference)

1. Exact VOP2 window count/capabilities on RK3588 (which planes scale/AFBC/alpha) — read `rockchip_vop2_reg.c` + the `.h`.
2. The `layer_sel`/`port_sel` encoding for arbitrary z-order (the boot log showed `layer_sel=0x76543210`, `port_sel` values — confirm against `vop2_setup_layer_mixer`).
3. The vblank IRQ number + status/clear registers on VOP2 (for Layer 2).
4. Whether the inherited-plane boot path (main.rs, user WIP) coexists with multi-plane commit, or the compositor takes over plane setup.
