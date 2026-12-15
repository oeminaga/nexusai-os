# 3D Overlay Renderer — Phase 1 Design

**Date:** 2026-06-29
**Status:** Approved (brainstorming) — pending spec review → implementation plan
**Scope:** Phase 1 of a multi-phase medical-AR 3D visualization engine.

## Goal

Add 3D graphics support to NexusAI OS for **medical visualization with 3D
structure composited over a live endoscopic video stream** (surgical AR).
"OpenGL" here means an OpenGL-ES-*like* conceptual model (right-handed coords,
clip space, matrix transforms, depth + alpha), **not** a conformant GL/Mesa
port. No GLSL→Valhall shader compiler is built or ported.

Phase 1 delivers the shared foundation plus the cheapest clinically-useful
content: **points, landmarks, lines, calipers, axes, and wireframe meshes**
rendered over the video plane. It is fully host-testable in QEMU and on the
`aarch64-apple-darwin` host target.

## Locked design decisions (from brainstorming)

1. **Pose-driven renderer.** The renderer consumes an externally-supplied
   per-frame `Camera` (view matrix + projection). HUD/manual mode supplies the
   pose locally; registered-AR supplies it from a future tracking subsystem.
   The tracking/SLAM producer is **out of scope**.
2. **Camera buildable from fov *or* real intrinsics** `(fx, fy, cx, cy, w, h)`.
   This single switch is what makes "both, switchable" work and is the seam
   that lets future overlays register to anatomy.
3. **Software CPU rasterizer first**, behind a `Renderer3D` trait, so a
   Mali-GPU backend can slot in later without changing callers.
4. **Hardware compositing via VOP2.** The overlay is rendered to a dedicated
   ARGB8888 buffer bound to a free VOP2 window (e.g. Esmart0), z-ordered above
   the video window, alpha-composited by VOP2. **The renderer never touches the
   live video buffer.**

## Architecture

```
App / Python (_gfx3d)  +  CLI verb `gfx3d ...`   (demos/benchmarks)
        │
   Scene: PointSet · LineSet · WireMesh · Camera/Pose
        │
   Renderer3D (trait)  ──  SoftwareRaster  [Phase 1]   ┊  MaliRaster [later]
        │   clear · draw_points · draw_lines · draw_wire · render · present
   Raster core: model→world→view→clip→near-clip→NDC→viewport→raster
        │        targets: ARGB8888 color buffer (double-buffered) + depth buffer
   Composite: bind back-buffer to free VOP2 window, page-flip, swap
        │      VOP2 hardware mixes overlay (alpha) OVER video window
   Scanout → HDMI0 1080p60
```

### Module layout (new code under `src/kernel/gfx3d/`)

| File | Responsibility | Host-testable |
|------|----------------|---------------|
| `gfx3d/math.rs` | `Vec3`, `Vec4`, `Mat4`, `Quat`; perspective/ortho projection, look-at, transform composition. `f32`, `no_std`, no external crates. | ✅ pure |
| `gfx3d/camera.rs` | `Camera` (view + projection). Constructors: `from_fov(...)` (HUD) and `from_intrinsics(fx,fy,cx,cy,w,h,near,far)` (registered). `set_view(Mat4)` for external pose. | ✅ pure |
| `gfx3d/raster.rs` | `SoftwareRaster`: color (`ARGB8888`) + depth (`f32`) targets; rasterize points (square sprites), lines (DDA w/ depth), wireframe triangles; depth-test; straight-alpha `over` blend; near-plane clip; viewport transform. | ✅ pure (renders into in-memory buffers) |
| `gfx3d/scene.rs` | `PointSet`, `LineSet`, `WireMesh` (indexed), per-vertex color; `Renderer3D` trait. | ✅ pure |
| `gfx3d/composite.rs` | Overlay surface mgmt: allocate two ARGB buffers (double-buffer), cache-flush, bind to a free VOP2 window via `vop2_planes`/`vop2_rk3588`, page-flip, swap. | partial (buffer logic host-testable; MMIO HW-gated) |
| `gfx3d/mod.rs` | Public API surface + re-exports; `Gfx3dContext` owning targets + composite state. | — |

### Glue (existing patterns)

- **FFI:** `#[no_mangle] pub unsafe extern "C" fn` entry points in
  [src/kernel/python.rs](src/kernel/python.rs).
- **MicroPython module `_gfx3d`:** wrappers + table + `MP_REGISTER_MODULE` in
  the C bridge (`micropython_port/edgeos_mp.c` / `nexusai_mp.c`), then
  regenerate headers via `cd micropython_port && python3 gen_headers.py ...`
  (per the documented module-registration pattern in project memory).
- **CLI verb `gfx3d`** in [src/kernel/cli.rs](src/kernel/cli.rs), registered as a
  known command (so the typo-corrector leaves it alone), with subcommands:
  - `gfx3d cube [n]` — spinning wireframe cube over the video plane (n frames; µs-instrumented like `gpu flip`).
  - `gfx3d axes` — world-origin XYZ axes + a few landmark points.
  - `gfx3d bench` — render-only timing decomposition (transform vs raster vs composite µs).
  - `gfx3d clear` — clear/hide the overlay plane.

## Coordinate & rendering conventions (OpenGL-like)

- Right-handed world space, **+Y up**, camera looks down **−Z**.
- Clip space `[-1,1]³`; perspective divide → NDC; viewport transform flips Y to
  framebuffer row order.
- Depth: store `z_ndc` (or `1/w`) in an `f32` depth buffer; **less = nearer**;
  `depth_test` default `LessEqual`. Clear depth = far.
- Color: `ARGB8888`, **straight (non-premultiplied) alpha**; blend = source
  `over` destination. (Premultiplication done internally in the blend step.)
- Near-plane clip on lines/triangles to guard `w ≤ 0` (degenerate projection).

## Data flow (per frame)

1. App updates `Camera` (HUD controls or external pose) and scene lists.
2. `render()`:
   - `clear(color, depth)` on the **back** ARGB buffer + depth buffer.
   - For each primitive: `model → world → view → clip`; near-clip; perspective
     divide → NDC; viewport → pixel coords; rasterize with depth-test +
     alpha-blend into the back buffer.
3. `present()`:
   - Cache-flush the back ARGB buffer (`flush_data_cache_range`).
   - Bind it to the overlay VOP2 window (`repoint`/`PlaneCfg` + `CFG_DONE`).
   - Swap front/back buffers.
4. VOP2 hardware composites the overlay window (per-pixel alpha) over the video
   window per the `layer_sel` z-order → scanout.

## Compositing details (VOP2)

- Reuse [src/drivers/vop2_planes.rs](src/drivers/vop2_planes.rs)
  (`WinId`, `PlaneCfg`, `layer_sel`) and the MMIO path in
  [src/drivers/vop2_rk3588.rs](src/drivers/vop2_rk3588.rs).
- Overlay binds to a **free window** (default `Esmart0`), placed **above** the
  video window in `layer_sel` order.
- **Per-pixel alpha:** `PlaneCfg` currently exposes per-*plane* global `alpha`.
  Phase 1 must enable the window's **pixel-alpha-blend** path (the alpha-enable
  field noted as separate from the format code in `vop2_planes.rs`). This is a
  **verification item**: confirm the pixel-alpha enable bit against the
  rockchip reference before relying on per-pixel translucency; fall back to
  per-plane global alpha if pixel alpha is not wired in Phase 1.
- Overlay buffer sized to the video window's displayed rect (default 1080p) so
  overlay pixels align 1:1 with video pixels (prerequisite for future
  registration). Resolution is configurable.

## Error handling

- Buffer/depth allocation returns `Result`; failure reports cleanly, no panic.
- Degenerate geometry (zero-area triangles, `w ≤ 0`, out-of-frustum) is clipped
  or skipped, never UB.
- VOP2 window-config failure reports and leaves the video plane untouched.
- No camera set → identity view + default projection (renders, doesn't crash).
- PHI: overlay buffers may hold DICOM/endoscopy-derived imagery. No pixel data
  in logs; zeroize overlay buffers on context teardown. Rendering is fully
  on-device, so **no `validate_hipaa()` gate** (per the local-inference rule).

## Testing (host target — `cargo test-host`)

- **math.rs:** identity/inverse, `mat·mat` associativity vs known results,
  `look_at` orthonormality, perspective projects a known point to expected NDC,
  round-trip transform of axis vectors.
- **camera.rs:** `from_fov` vs `from_intrinsics` produce equivalent projections
  for matched parameters; external `set_view` pose composes correctly.
- **raster.rs (renders into in-memory buffers, asserts pixels):**
  - a projected point lands in the expected pixel;
  - a line's two endpoints are set and depth interpolates monotonically;
  - depth-test: a far primitive does not overwrite a near one;
  - alpha blend: 50%-alpha source over known dest yields expected ARGB;
  - near-clip: a segment crossing the near plane is clipped, no NaN/overflow.
- **composite.rs:** double-buffer swap logic; `PlaneCfg`/`layer_sel` values for
  overlay-above-video match expected register field values (pure packing).
- Targets the existing `tests/kernel_unit_tests.rs` convention (algorithms
  reimplemented locally where needed). Goal: keep the suite green and add
  coverage for every new pure function.

## Out of scope (Phase 1)

- Filled/shaded triangles, lighting, varyings beyond per-vertex color (Phase 2).
- Volume rendering / DICOM raymarch (Phase 3).
- Camera pose tracking / SLAM / registered-AR producer (Phase 4 + separate
  subsystem).
- Mali-GPU `Renderer3D` backend (later).
- Texture sampling, anti-aliasing beyond what per-pixel alpha gives.
- Transparency ordering across many translucent triangles (Phase 2 concern).

## Roadmap (context — each phase is its own spec → plan → impl)

- **Phase 1 (this spec):** foundation + points/lines/wireframe over video.
- **Phase 2:** filled & shaded meshes, attribute interpolation, translucency
  sorting, mesh asset format/loader.
- **Phase 3:** DICOM/CT/MRI volume raymarch + transfer function (ties into
  [src/kernel/medimg.rs](src/kernel/medimg.rs)); optional NPU/compute offload.
- **Phase 4:** registered-AR external pose input + live-reconstructed per-frame
  geometry from the NPU/AI pipeline.
- **Later:** Mali-GPU backend behind the same `Renderer3D` trait.

## Real-time strategy (applies across phases)

- Sparse/translucent overlay; tile the rasterizer across cores 4..7 (the same
  cores the parallel matvec path uses) when scenes grow.
- Instrument µs cost (transform / raster / composite) in the spirit of
  `gpu flip` and `rga blit`, to keep a real-time budget alongside the video
  blit.
