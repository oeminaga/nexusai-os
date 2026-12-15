# 3D hardware acceleration for NXUI `view3d` — design

**Date:** 2026-12-13
**Status:** Approved by the owner 2026-12-13 (design); implementation plan next
**Target hardware:** Orange Pi 5B (RK3588, Mali-G610, `mali-csf` builds); QEMU for the CPU part

## Why

The colon model in the `viewer3d` template is jerky on the board and in QEMU.
Measured on the Mac host (renderer only, 1000x396 box, 2026-12-13):

| Model | Time per frame | Pixels drawn | Spans |
|---|---|---|---|
| torus (flat) | 0.5 ms | 31,198 | 1,342 |
| bladder (textured) | 14 ms | 51,481 | 27,444 |
| colon (inside view) | 84 ms | 396,000 | 167,344 |

The spin asks for a frame every 25 ms. The colon fills every pixel of its
box, each pixel runs about 16 value-noise lookups (`mucosa_rgb`), on one
core, and nearly every pixel is its own `fill_rect` call. A rough split
(texture replaced by a constant) puts well over half of the frame in the
texture function; geometry and the depth test are the small part.

The owner wants the board's 3D hardware used. Decision of 2026-12-13: both
routes, in this order.

1. **Project 1 (this document):** smooth `view3d` now. CPU fixes that also
   help QEMU, then per-pixel shading on the Mali compute path, which is
   board-verified.
2. **Project 2 (own design later):** unblock the Mali triangle pipeline
   (vertex + tiler + fragment), blocked on silicon since 2026-06. Only the
   seam is fixed here (see "Seam for project 2").

## Goals

- Colon at 1000x396 on the 5B: a frame in 25 ms or less (the spin's own
  step), bladder no slower than today.
- QEMU (HVF, one core): colon at 480x396 in 25 ms or less from the CPU part
  alone.
- One picture: the GPU result is bit-identical to the CPU result for the
  same view, so host tests keep pinning the picture.
- The widget still draws inside its own box between `begin_frame` and
  `end_frame`, next to labels and buttons.

## Non-goals

- No GLES, no general shader support, no change to `gles2.rs` / `glsw.rs`.
- No triangle rasterization on the GPU (project 2).
- No change to flat models or wireframe: they stay on `render`.
- No change to the NXUI language or the synthesis prompts (no KV seed
  re-bake).

## Anti-goals

- A GPU fault, timeout or wrong pixel must never show a wrong or torn
  picture: the widget falls back to the CPU path for the rest of the boot.
- A medical window must not change its pixels because of this work. `view3d`
  is not a medical widget; nothing else may be routed through the new path.
- No new raw writer outside the widget's box.

## Constraints found in the code

- Mali compute shaders are hand-assembled Valhall (`assets/mali/shaders/*.vasm`,
  `tools/mali_compile_shader.py`); no compiler on the device. Proven
  instructions: scalar 32-bit `LOAD`/`STORE`, integer add/multiply/shift,
  `CSEL`. `LOAD.i128` hangs; `GLOBAL_ID_1` is broken (use `WORKGROUP_ID_1`
  for the row); addresses are 32-bit, so every buffer the shader touches
  lies below 4 GiB.
- There is ONE application address space (AS1). A one-shot compute call
  reprograms it; the compose present context notices the generation change
  (`mmu::AS1_PROGRAM_GENERATION`) and reprograms its own table again
  (`graphics.rs` `compose_blit_submit`). New GPU work must live in the same
  persistent mapping as the compose present, not next to it.
- The compose present context is created lazily at the first full-frame
  present and rebuilt on a mode change or when a second scanout registers
  (`glaccel.rs` `present_compose`). It holds ONE shader: one code buffer and
  one command template (`graphics.rs` `ComposeBlitContext`).
- The GPU may write the compose buffer: the present context maps it
  read+write.
- Parameters reach a shader as patched immediates (`patch_sentinels`), and
  anomalous thread ids are redirected to a scratch buffer.
- The low heap (below 4 GiB) is a bump allocator: buffers are taken once and
  kept.
- The renderer is a pure, integer-only leaf (`ui_view3d.rs`); the same mesh,
  view and box give the same spans on host and device.

## Approaches considered

1. **Compute shading (chosen for project 1).** The CPU resolves visibility
   and writes a small record per pixel; a compute shader turns records into
   colours inside the widget's box. Builds only on verified ground. Limit:
   speeds up shading only, one hand-written shader.
2. **Triangle pipeline (project 2).** Real 3D for everything. Stalled after
   about 18 board boots; unknown time to the first triangle.
3. **CPU only** (bake the texture, whole rows, worker pool). Needed in any
   case because QEMU has no Mali, and it is the fallback. Not hardware
   acceleration, so not sufficient for what the owner asked.

Chosen: 3's fixes as stage A, then 1 as stage B.

## Design

### Stage A — CPU: baked texture, row output, row bands

**A1. Texture atlas.** The lining and tissue colours stay generated (no
image asset), but once per model instead of once per pixel per frame.

- Each textured builtin mesh gets per-vertex atlas coordinates `(u, v)` in
  Q16. Colon: `u` = angle round the tube, `v` = position along it. Bladder:
  `u` = angle of the body of revolution, `v` = position on the profile.
- `Atlas { w, h, texels: Vec<u32> }` is filled at model build by evaluating
  the existing `lining_rgb` / `tissue_rgb` at the model point of each texel
  centre (interpolated on the mesh surface). Size is the builder's call from
  a measurement; start at 1024x1024 for the colon and 512x512 for the
  bladder, generation under 1 s on the board.
- The seam (`u` wraps) and the far-end cap of the colon need care: the cap
  fan takes the ring's coordinates with a collapsed `v`; the wrap column is
  duplicated so interpolation never crosses the whole atlas.
- Per pixel the renderer interpolates `(u, v, light, gloss)`
  perspective-correctly as today, fetches 4 texels and blends them with
  4-bit weights (bilinear, integer), then applies light and highlight with
  the exact integer formula of `tissue_lit`.
- A script-supplied mesh (`app.mesh`, `obj:`) has no atlas and stays flat.
- `Mesh` stays `{verts, tris}`; coordinates and the atlas live in a per-model
  cache next to it, built at first use and kept, so reopening a window does
  not allocate again.

The picture changes (resampled texture). The golden hashes in
`tests/nxui_tests.rs` are updated on purpose, once, after a look at the
dumped pictures.

**A2. Pixel record and shading as separate steps.** `resolve` no longer
calls the colour function inside the depth loop. It produces, per row, a
record per pixel:

```
word0 = index of the top-left texel in the atlas buffer (all levels in one buffer)
word1 = light (11 bits) | highlight add (8 bits) | fx (4 bits) | fy (4 bits)
        | level (3 bits) | drawn (1 bit)
```

The atlas carries a chain of half-size levels (box-filtered, about a third
more memory) in one buffer. The CPU picks the level per face from how many
texels one pixel covers, so the far wall of the colon does not crawl while
the view rolls; within a level the blend is bilinear. The row length of a
level is `atlas_w >> level`, which is all the shader needs to find the lower
two texels. (My call: "smooth" is the point of this work, and the cost in
the shader is one shift.)

`highlight add` is the finished highlight term (`gloss^32 * 150 / 1024`),
computed on the CPU so the shader needs no power loop. A pure function
`shade_record(atlas, word0, word1) -> u32` is THE definition of the colour;
the CPU path and the shader must both equal it.

**A3. Whole rows.** The widget glue hands the renderer a row sink instead of
a per-run `fill_rect`: one call per row with a slice of finished pixels,
written with one display-state borrow per frame (new `vga` entry, clipped to
the mode like `fill_rect`). Flat and wireframe keep the span path.

**A5. Visibility, only if measured.** `resolve` tests every face on every
row. If the board measurement at the end of stage A shows visibility alone
near or over the target, faces are bucketed by first row (a sorted list and
an active set) inside stage A. Not before the measurement.

**A4. Row bands on the worker pool.** Projection, normals and face setup
run once; rows are split into bands on `llm_workers` exactly as `img_ops`
does (any split gives the serial bytes; serial fallback when the pool
refuses). QEMU is single-core and gains nothing here.

### Stage B — GPU: shading on the Mali compute path

**B1. Buffers (taken once, below 4 GiB).**

- Record buffer: 2 words per pixel for a box of up to 1920x1080 (16.6 MiB
  of the low heap, never freed); a larger box uses the CPU path.
- Both new buffers are fixed physical ranges, wrapped again with
  `mem::fixed_physical_bo` every time the present context is rebuilt.
- Atlas buffer: the current model's atlas, copied on model change.
- Destination: the widget's box inside the vga compose buffer, which the
  present context already maps.

**B2. Shader `view3d_shade_cs.vasm`.** One thread per pixel (or 4 per
thread like `fb_blit4_cs`, the builder's call from a measurement): load the
two record words, skip when `drawn` is 0, load 4 texels, blend with
`fx`/`fy`, multiply by light, add the highlight, clamp, clear the two low
bits per channel as `tissue_lit` does, store to
`dst_base + (row * dst_row_pixels + col) * 4`. Bounds guards redirect
anomalous threads to scratch, as in the blit shaders. Only instructions the
four existing compute shaders already use are allowed (`LOAD`/`STORE.i32`,
`IADD`, `IADD_IMM`, `IMUL`, `LSHIFT_OR`/`RSHIFT_OR`, `CSEL.u32.lt`, `MOV`,
`SHADDX`): bit fields are shift pairs and clamps are `CSEL`. The shader has
6 loads per pixel where the blit has 4; that is the one new thing the first
board run tests, through the self-check. Parameters are
patched immediates: record base, atlas base, atlas width, destination base,
destination row length, box width, box height, scratch.

**B3. Context.** The two new buffers join the mapped set of the persistent
compose-present context in `mali::graphics` / `glaccel.rs` (one AS1
program, one generation); the shade shader gets its own code buffer,
descriptors and command template next to the blit's. `shade_view3d` returns
`false` until a context exists (before the first full-frame present). New entry
`glaccel::shade_view3d(box, records, atlas_id) -> bool`: patch, submit,
wait for the fence with a bound (the builder picks it from the measured
time, a few frames at most). `false` = the caller shades on the CPU.

**B4. Cache discipline.** Same pattern as `present_compose`: flush what the
GPU reads (records, atlas on change, and the box rows of the compose buffer
the CPU drew before) before the submit, invalidate what it wrote (the box)
after, and flush the shader code after patching.

**B5. Self-check and fallback** (the project's self-arm pattern). At first
use per boot the path shades a fixed synthetic record block (every weight,
light and highlight edge, drawn and not drawn, first and last pixel of a
row) and compares all pixels with `shade_record`. Any mismatch, timeout or
GPU fault latches the GPU path off for the boot and prints one status
note. RAM-only A/B switch `gpu view3d on|off|status` (default on when the
self-check passed), with counters: frames on GPU, frames on CPU, last GPU
time in microseconds.

*As built, 2026-12-13 (whole-branch review):* every boot starts with the
path OFF and the check runs at the first textured frame after the operator
types `gpu view3d on`; the default changes only after the board gate
passes. The check shades a 61x64 box (threads past the right edge run) and
also requires the pixels after the box to be untouched. New on silicon
beyond "6 loads per pixel": the 64-register file (the blit declares 32 per
thread and the shader uses r16-r47), up to four loads outstanding on one
slot before a wait, and address high halves held at 0 instead of selected.
The self-check judges colours only after the job ran: a shader that is
wrong on silicon can fault or write outside its box before that, which is
why the path is opt-in.

**B6. Where the gain is, said plainly.** After stage A the CPU still does
visibility and the interpolation of four values per pixel; stage B removes
only the texel fetches and the blend. Stage A may already reach 25 ms on the
board. Stage A therefore ends with a measurement on the board (CPU frame
time, split into resolve and shade), and stage B's expected gain is written
into the evidence file before stage B is built. If the shade share is under
a quarter of the frame, the owner decides whether stage B is still worth a
hand-written shader or whether project 2 starts instead.

### Seam for project 2

Stage A2 leaves the renderer in three steps: geometry setup, visibility
(records), shading. A later GPU rasterizer replaces the first two for a
whole box and keeps the atlas and the colour definition. Nothing else of
project 2 is decided here.

## Testing

- The golden pictures change once. The builder dumps the new colon and
  bladder pictures next to the old ones and the OWNER looks at them before
  the new hashes are committed.
- The QEMU 25 ms goal is measured and reported, not a gate that blocks the
  merge.
- Host (`tests/nxui_tests.rs`): atlas determinism; no gap at the `u` seam or
  the cap; colon still fills the box at every allowed view; `shade_record`
  against hand-computed records; banded rows equal serial rows; updated
  golden hashes; a frame-time print behind an env switch (not an assertion).
- Host: the shader's arithmetic is mirrored by `shade_record`; a host test
  feeds the same synthetic block the board self-check uses and pins its
  hash, so board and host compare against one constant.
- QEMU: `GUI_TEMPLATES_VIEWER3D_MODEL=colon GUI_TEMPLATES_ONLY=viewer3d make
  test-gui-templates` still passes; screenshot looked at once.
- Board gate (new evidence file `docs/evidence/board/2026-12-13-view3d-gpu-g1.md`):
  stage A frame times; self-check result; `gpu view3d status` counters while
  the colon spins; A/B on and off give the same screenshot
  (`shot screen`); present still works after a mode change and after
  `gpu blit-loop`. Until run, everything is board-untested and says so.

## Documentation to update

`AGENTS.md` (view3d paragraph, glaccel line), `docs/gui/nxui.md` (view3d),
`docs/gui/readiness.md` (the Mali table), `HANDBOOK.md` only if the index
budget allows.

## Left to the builder

Atlas sizes, 1 or 4 pixels per shader thread, the fence bound, the exact place the new buffers join the present context, and
the order of the stage A steps (A1 alone already removes most of the cost).

## Owner decisions still open

- Whether stage B is built when stage A alone reaches the target (see B6).
- When project 2 starts.
