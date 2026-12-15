# GLES2/EGL over Mali-G610 CSF — Design

**Date:** 2026-07-19
**Status:** Approved (design); implementation staged
**Target hardware:** RK3588 / Orange Pi 5B — ARM Mali-G610 MP4 (Valhall gen4, CSF firmware model)

## Goal

Add a real **GLES2 + EGL** graphics stack, exposed as a **C ABI** (`libGLESv2` /
`libEGL`) consumable from Rust and bridged into MicroPython, driving the
existing Mali-G610 CSF driver for both **2D and 3D**. "2D" is expressed through
GLES2 itself (orthographic projection + textured quads); RGA2/VOP2 remain for
pure copies.

## Locked decisions

- **API surface:** spec-facing GLES2 + EGL entry points, C ABI.
- **Consumers:** Rust in-kernel/app code and MicroPython (via a C-module bridge).
- **Shaders:** *fixed-function* — a library of pre-compiled Valhall shader
  binaries keyed on `(has_texture, vertex_color, lighting, alpha)`. No on-device
  GLSL→ISA compiler. `glShaderSource`/`glCompileShader` accept GLSL but resolve
  to the nearest built-in variant; unsupported constructs fail `glLinkProgram`
  with an info log (never a silent wrong render).
- **Surfaces:** both pbuffer (offscreen → GUI compositor texture) and window
  (dedicated VOP2 overlay plane, double-buffered page-flip).
- **2D path:** unified — GLES2 textured quads under an ortho projection. No
  separate 2D API.

## Reuses existing driver (no rewrite of the low level)

The new stack sits on top of `src/drivers/mali/`:

- `mem.rs` / `mmu.rs` — GPU-VA allocation and page-table wiring.
- `csf.rs` — CSF queue submission and fencing.
- `graphics.rs` — VtCs (vertex+tiler) / FragCs (fragment) command-stream
  builders, framebuffer/render-target packing (`FbDesc`, `RtDesc`,
  `pack_framebuffer`, `pack_render_target`), blit contexts.
- `mod.rs` — init, GPU-VA/compute helpers.

Only small additive `pub` exports on the driver are expected; no behavioral
changes to existing paths.

## Components

New tree `src/gpu/` (GLES2/EGL layer):

| Unit | Responsibility | Depends on |
|------|----------------|-----------|
| `gles2/state.rs` | GL context state machine; object tables (buffers, textures, programs, FBOs); GL error queue | — |
| `gles2/api.rs` | C-ABI `gl*` entry points → mutate state / enqueue draws | state, draw |
| `gles2/draw.rs` | Translate a draw call + current state into Mali command streams; depth-buffer alloc; blend/depth/viewport descriptors; submit + fence | graphics.rs, csf.rs, mem.rs |
| `gles2/shaders.rs` | Fixed-function Valhall binary library; GLSL→variant selection; uniform layout (MVP matrix, color, sampler) | graphics.rs |
| `egl/display.rs` | `eglGetDisplay/Initialize/ChooseConfig/CreateContext/MakeCurrent`; EGL error queue | state |
| `egl/surface.rs` | pbuffer + window surfaces; `eglSwapBuffers` | vop2_rk3588, display_native, mem.rs |
| `mp_gles2` | MicroPython C-module bridging the C ABI into Python | api, egl |

Each unit has one clear purpose and communicates through the C-ABI / driver
interfaces, so it can be understood and host-tested independently.

## Data flow

```
App (Rust or MicroPython)
  eglInitialize → ChooseConfig → CreateContext → CreatePbuffer/WindowSurface
  eglMakeCurrent(ctx, surface)          binds GL state + color/depth RT
  gl* calls:
    glGenBuffers/glBufferData           → upload into GPU-VA (mem.rs)
    glGenTextures/glTexImage2D          → upload texels, build texture descriptor
    glCreateProgram/Shader/glLinkProgram→ select fixed-function Valhall variant
    glUniform*/glVertexAttribPointer    → record in context state
    glViewport/glEnable(DEPTH/BLEND)    → record raster/blend/depth state
    glClear / glDrawArrays|Elements     → draw.rs builds VtCs + FragCs referencing
                                          vbuf/ibuf, variant binary, uniforms,
                                          current surface RT → csf submit → fence
  eglSwapBuffers(surface):
    window  → page-flip VOP2 plane (double-buffered scanout)
    pbuffer → flush + hand buffer handle to GUI compositor as a texture
```

Draws accumulate into the current CSF queue and are fenced at `eglSwapBuffers`
(or explicit `glFinish`). Each surface owns a color buffer (double-buffered for
window) plus a lazily-allocated depth/stencil buffer.

## Error handling & robustness (medical-grade)

- Spec-compliant `glGetError` / `eglGetError` enums.
- Every draw validates bounds before submission: attrib pointers within buffer
  size, texture dimensions, enabled-attribute coverage — rejected with
  `GL_INVALID_*` rather than submitting a GPU-faulting command stream.
- GPU MMU/CSF faults surface as `EGL_CONTEXT_LOST`; the GUI compositor retains
  its last good frame (no visible artifacts).
- Fixed-function variant selection is deterministic; an unsupported shader fails
  link with an info log, never a silent wrong render.

## Staging

Each slice is a separate spec→plan→implementation cycle. Only Slice 1 enters the
first implementation plan.

1. **Slice 1 (MVP):** EGL display/config/context + **pbuffer** surface; GLES2
   subset — buffers, one flat-color + one textured variant, `glClear`,
   `glDrawArrays(GL_TRIANGLES)`, `glReadPixels`. Proves the full path:
   host-testable builders + on-silicon readback.
2. **Slice 2:** Textures, `glDrawElements`, depth test, blend, ortho 2D quads
   (the "2D" story); remaining fixed-function variants.
3. **Slice 3:** **Window** surface → VOP2 plane page-flip present; GUI-compositor
   pbuffer integration.
4. **Slice 4:** MicroPython C-module bridge.

## Testing

- **Host unit tests:** command-stream builders, state machine, variant
  selection, bounds validation (QEMU has no Mali).
- **On-silicon smoke:** render a golden triangle / textured quad to a pbuffer,
  `glReadPixels`, compare to a golden bitmap. Reuse the existing board test
  harness.
- **Known constraint:** per project notes, QEMU GUI tests are blocked by a
  HIPAA seed-gate ordering issue, so on-silicon readback is the real correctness
  gate.

## Out of scope

- On-device GLSL→Valhall compiler (arbitrary shaders).
- GLES3 features, geometry/compute shaders in the GL API surface.
- Full EGL config enumeration beyond what pbuffer/window need.
- Refactoring existing RGA2/VOP2 2D paths (they remain for pure copies).
