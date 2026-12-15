# view3d baked texture + Mali compute shading — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The textured `view3d` models (colon, bladder) render a frame in 25 ms or less, first on the CPU (QEMU too), then with per-pixel shading on the Mali compute path of the 5B.

**Architecture:** The renderer is split into visibility (one two-word record per pixel) and shading (a pure function of record + baked texture atlas). The CPU runs both in row bands on the worker pool; on `mali-csf` boards a hand-assembled compute shader runs the shading step into the widget's box, checked bit for bit against the CPU function at first use and latched off on any mismatch.

**Tech stack:** `no_std` Rust kernel, pure leaves host-tested through `tests/nxui_tests.rs`, Valhall assembly (`tools/mali_compile_shader.py`), existing `mali::graphics` compose-present context.

**Spec:** `docs/superpowers/specs/2026-12-13-view3d-gpu-shading-design.md` — read it first; this plan argues from it.

## Global constraints

- Target: colon 1000x396 on the 5B in 25 ms or less; QEMU/HVF colon 480x396 in 25 ms or less (measured and reported, not a merge gate).
- The GPU result is bit-identical to `shade_record`. Any mismatch, timeout or GPU fault latches the GPU path off for the boot.
- Integer only in the pure leaves; no panics on any mesh, view or box; `#![allow(dead_code)]` leaves stay alloc-only.
- Shader instructions: only `LOAD.i32`/`STORE.i32`, `IADD`, `IADD_IMM`, `IMUL`, `LSHIFT_OR`/`RSHIFT_OR`, `CSEL.u32.lt`, `MOV`, `SHADDX`. Row id is `WORKGROUP_ID_1` (r58), never `GLOBAL_ID_1`. All addresses 32-bit.
- GPU buffers are fixed physical ranges below 4 GiB, taken once.
- GPU box cap: 1920x1080; a larger box shades on the CPU.
- Flat models, wireframe and script meshes (`app.mesh`, `obj:`) keep the existing `render` path and pixels.
- No change to NXUI syntax or anything under `.agents/nexusai/` (no KV seed re-bake).
- Comments in the repo's style: dated, say why. Everything not run on the board says "board-untested".
- The checkout is shared with other sessions: work in a worktree (superpowers:using-git-worktrees), commit only this plan's files.
- Host test command: `cargo test --locked --target host-tuple --test nxui_tests <filter>`.

## Review focus

1. A box larger than 1920x1080, or zero/negative size: CPU path, no GPU submit, no write outside the box.
2. A box partly past the mode edge or scrolled off the top/left: rows are clipped like `fill_rect`, never wrapped or written out of bounds.
3. Model changed while the GPU path is active: the GPU never shades new records with the previous model's atlas.
4. Present context rebuilt (mode change, second scanout) between two frames: `shade_view3d` returns false or uses the rebuilt mapping, never a stale address.
5. Worker pool refuses the dispatch (busy with inference): serial rows, same bytes.

Each has a test or check in the task that owns the code (tasks 3, 4, 8, 8, 5).

## File map

| File | Role |
|---|---|
| `src/kernel/view3d_shade.rs` (new, pure) | Record packing, `Atlas` with half-size levels, `shade_record`, the self-check block |
| `src/kernel/ui_view3d.rs` | Atlas coordinates + bake for colon and bladder; `Prepared` + `records_rows`; flat/wire untouched |
| `src/kernel/view3d_draw.rs` (new, glue) | Per-model cache, row bands on the pool, CPU/GPU choice, self-check latch, counters |
| `src/kernel/ui_engine.rs` | `draw_view3d_widget` calls `view3d_draw` for textured surfaces |
| `src/drivers/vga.rs` | `write_rows` (whole rows into the compose buffer, clipped) |
| `assets/mali/shaders/view3d_shade_cs.vasm` + `.valhallblob` (new) | The shade shader |
| `src/drivers/mali/graphics.rs`, `src/kernel/glaccel.rs` | Shade program inside the compose-present context; `glaccel::shade_view3d` |
| `src/kernel/cli.rs` | `gpu view3d on\|off\|status` |
| `tests/nxui_tests.rs` | Host tests (mount `view3d_shade.rs` with `#[path]`) |

---

## Stage A — CPU

### Task 1: Record, atlas and the colour definition

**Files:** Create `src/kernel/view3d_shade.rs`; modify `src/kernel/mod.rs` (`pub mod view3d_shade;`), `tests/nxui_tests.rs` (mount + tests).

**Produces:**

```rust
pub const MAX_LEVELS: usize = 8;
pub struct Atlas { pub w: u32, pub h: u32, pub levels: u32, pub texels: Vec<u32> } // all levels, level 0 first
impl Atlas {
    pub fn from_level0(w: u32, h: u32, texels: Vec<u32>) -> Option<Atlas>; // w, h powers of two; builds box-filtered levels down to 1 px or MAX_LEVELS
    pub fn level_base(&self, level: u32) -> u32;   // index of the level's first texel
    pub fn level_size(&self, level: u32) -> (u32, u32); // (w >> level).max(1), (h >> level).max(1)
}
pub struct Record { pub texel: u32, pub light: u32, pub gloss_add: u32, pub fx: u32, pub fy: u32, pub level: u32, pub drawn: bool }
pub fn pack(r: Record) -> [u32; 2];
pub fn unpack(w: [u32; 2]) -> Record;
pub fn gloss_add(gloss_q10: i64) -> u32;          // gloss^32 * 150 / 1024, the loop of today's tissue_lit
pub fn shade_record(atlas: &[u32], atlas_w: u32, w: [u32; 2]) -> u32; // 0 when not drawn
pub fn selfcheck_block() -> (Vec<u32> /*atlas 16x16 + levels*/, u32 /*atlas_w*/, Vec<[u32; 2]> /*records*/);
pub const SELFCHECK_SHA256: [u8; 32]; // of the shaded block, pinned by the host test
```

Layout of word1 (spec A2), low bit first: `drawn` 1, `level` 3, `fy` 4, `fx` 4, `gloss_add` 8, `light` 11. `texel` is the absolute index of the top-left texel in `Atlas::texels`. `shade_record`: the right and lower neighbours are at `+1` and `+(atlas_w >> level)`; the caller guarantees both exist (task 2 pads). Per channel: bilinear blend with weights `fx`, `fy` in sixteenths (integer, `>> 8` once at the end), then `* light / 1024 + gloss_add`, clamp 0..=255, `& 0xFC`; alpha `0xFF`. `light` is clamped to 0..=1024 by `pack`.

- [ ] **Step 1: failing tests** in `tests/nxui_tests.rs`, module `view3d_shade_tests`:
  - `record_round_trips`: every field at 0 and at its maximum survives `unpack(pack(r))`; `light` 2000 packs as 1024.
  - `not_drawn_is_zero`: `shade_record` of a record with `drawn = false` is 0.
  - `flat_atlas_gives_lit_colour`: atlas of one colour `0x00C08040`, `fx = fy = 0`, `light = 1024`, `gloss_add = 0` gives `0xFFC08040`; `light = 512` gives `0xFF604020`; `gloss_add = 150` with white clamps to `0xFFFCFCFC`.
  - `bilinear_midpoint`: 2x2 texels 0, 255, 0, 255 in red, `fx = 8`, `fy = 0` gives red `0x7C` (127 & 0xFC).
  - `levels_halve_and_average`: a 4x4 checker of 0 and 0xFF gives level 1 all `0x7F` per channel, `levels == 3`, `level_base(1) == 16`.
  - `from_level0_rejects`: non-power-of-two size or wrong texel count is `None`.
  - `selfcheck_block_is_pinned`: sha256 of all `shade_record` results of `selfcheck_block()` equals `SELFCHECK_SHA256`; the block holds at least one record with each of: `drawn = false`, `fx = 15`, `fy = 15`, `light` 0 and 1024, `gloss_add` 150, `level` 0 and the last level.
- [ ] **Step 2:** run, expect compile failure (module missing).
- [ ] **Step 3:** implement the module. The self-check block is generated by a fixed integer sequence (no RNG crate), 64x64 records.
- [ ] **Step 4:** run `view3d_shade_tests`, expect PASS; compute and write `SELFCHECK_SHA256` once.
- [ ] **Step 5:** `cargo check --target aarch64-unknown-none --no-default-features`; commit `feat(view3d): pixel record, atlas levels and the shading definition`.

### Task 2: Atlas coordinates and the baked textures

**Files:** modify `src/kernel/ui_view3d.rs`, `tests/nxui_tests.rs`.

**Consumes:** `view3d_shade::Atlas`.

**Produces:**

```rust
pub struct Textured { pub mesh: Mesh, pub uv: Vec<[i32; 2]>, pub atlas: Atlas } // uv per vertex, Q16 over the atlas (65536 = full width/height)
pub fn textured(name: &str) -> Option<Textured>; // "colon", "bladder"; None for every other name
```

Rules: the mesh of `textured(name)` draws the same geometry as `builtin(name)`, but the seam ring-column is duplicated (one vertex column with `u = 0`, one with `u = 65536`) so no triangle spans the wrap, and the colon's cap centre is one vertex per segment or a fan whose `u` follows the ring with `v` at the last row. Level 0 is filled by evaluating `lining_rgb` / `tissue_rgb` at the model point of each texel centre: the point is found by walking the mesh's own triangles in atlas space (rasterize each triangle into the atlas with interpolated model coordinates), so texture and geometry agree. Each level is stored with one padding column and row repeated (wrap in `u`, clamp in `v`) so `+1` and `+row` fetches are always valid; `Atlas` sizes include the padding, the renderer maps `u, v` onto the unpadded part. Start sizes: colon 1024x1024, bladder 512x512; `MAX_VERTS` stays respected.

- [ ] **Step 1: failing tests** (`view3d_atlas_tests`):
  - `textured_only_for_colon_and_bladder`.
  - `atlas_is_deterministic`: two calls give equal `texels`.
  - `every_texel_is_filled`: no level-0 texel equals the unfilled marker (bake starts from `0`, colours are never 0 after `| 0xFF00_0000`).
  - `seam_and_cap_have_no_wide_triangle`: for every triangle the `u` range is below 65536 / 4.
  - `texel_matches_the_solid_texture`: at 50 fixed texels the level-0 colour equals `lining_rgb` of the interpolated model point (colon) within 0 — it is the same function call.
  - `same_silhouette_as_builtin`: flat `render` of `textured("bladder").mesh` and of `builtin("bladder")` cover the same pixels at `FRONT`, 360x360.
- [ ] **Step 2:** run, expect FAIL.
- [ ] **Step 3:** implement.
- [ ] **Step 4:** run, expect PASS; print bake time with `NXUI_VIEW3D_TIMING=1` (eprintln, not an assertion).
- [ ] **Step 5:** commit `feat(view3d): atlas coordinates and baked lining/tissue textures`.

### Task 3: Renderer split — records, then colours

**Files:** modify `src/kernel/ui_view3d.rs`, `tests/nxui_tests.rs`.

**Consumes:** tasks 1 and 2.

**Produces:**

```rust
pub struct Prepared { /* projected faces with per-corner (u, v, light, gloss) and a level per face; box w, h */ }
pub fn prepare(t: &Textured, view: View, w: i32, h: i32, surface: Surface) -> Option<Prepared>; // None: bad box, Surface::Flat, view.wire
impl Prepared {
    pub fn size(&self) -> (i32, i32);
    /// Records of rows y0..y1 into `out` (len == (y1 - y0) * w), depth-resolved. Pure; any split of rows gives the same records.
    pub fn records_rows(&self, y0: i32, y1: i32, out: &mut [[u32; 2]]);
}
pub fn shade_rows(atlas: &Atlas, records: &[[u32; 2]], out: &mut [u32]); // shade_record per pixel
```

`prepare` holds what `render_surface` / `render_inside` compute before `resolve` today (projection, vertex normals, light and highlight per vertex, `Face`s). `Face::scan` interpolates `(u, v, light, gloss)` perspective-correctly instead of the model point, and writes a record. The level per face: `log2` of texels per pixel along the face's longer screen edge, clamped to the atlas's levels. Remove `tissue_lit` and the `Surface::Tissue` / `Surface::Lining` branches of `render_surface` once the widget (task 4) no longer calls them; `render_surface` keeps `Flat` and wire only, so the span API cannot be asked for a texture any more.

- [ ] **Step 1: failing tests** (`view3d_records_tests`):
  - `colon_fills_the_box`: the existing loop over boxes `(360,360) (640,300) (300,520)`, yaw 0/90/180/270, pitch -90/0/15, zoom 25/100/400 — every record `drawn`.
  - `bladder_covers_the_flat_silhouette`: drawn records == pixels of the flat `render`.
  - `row_split_gives_the_same_records`: `records_rows(0, h)` equals the concatenation of `(0, 7)`, `(7, 200)`, `(200, h)`.
  - `bad_boxes_are_none`: `prepare` with `w` or `h` 0 or negative, with `Surface::Flat`, with `wire: true`.
  - `near_wall_is_lit_far_lumen_dark`: colon 480x360 front view, mean of shaded luminance in the outer ring of the picture above 3x the mean in the central 40x40.
  - `pictures_are_pinned`: sha256 of the shaded colon (480x360, yaw 0 and yaw 37) and bladder (360x360 front) equal constants; `NXUI_DUMP_VIEW3D_DIR=<dir>` writes them as PPM.
  - Move the old textured assertions of `bladder_tissue_surface_covers_the_flat_silhouette` onto the new API; keep its wireframe part.
- [ ] **Step 2:** run, expect FAIL.
- [ ] **Step 3:** implement; delete the per-pixel colour path.
- [ ] **Step 4:** run the whole `nxui_tests` crate, expect PASS except `pictures_are_pinned` (constants not set).
- [ ] **Step 5: OWNER CHECKPOINT.** Dump the new pictures and, from the commit before this task, the old ones (`NXUI_DUMP_COLON_PPM` and the bladder dump) into one folder; convert to PNG; hand both sets to the owner. Only after the owner's yes: set the hash constants, run PASS, commit `feat(view3d): visibility records and atlas shading replace the per-pixel texture`.

### Task 4: Widget glue — cache and whole rows

**Files:** create `src/kernel/view3d_draw.rs`; modify `src/kernel/mod.rs`, `src/kernel/ui_engine.rs` (`draw_view3d_widget`), `src/drivers/vga.rs`.

**Produces:**

```rust
// vga.rs
/// Write `rows` rows of `w` ARGB pixels at (x, y) into the active display's pixel buffer, clipped to the mode; marks the rows dirty like fill_rect. Pixels equal to 0 are skipped (not drawn).
pub fn write_rows(x: usize, y: usize, w: usize, pixels: &[u32]);
// view3d_draw.rs
pub fn draw(name: &str, view: View, surface: Surface, x: i32, y: i32, w: i32, h: i32); // textured models only
pub fn stats() -> Stats; // frames_cpu, frames_gpu, last_cpu_us, last_gpu_us, gpu: Off|Armed|Failed(&'static str)
```

`view3d_draw` keeps one `Textured` per model name in a `try_lock`ed cache (built at first draw; a contended lock draws nothing this frame and leaves the widget dirty), one record buffer and one pixel buffer sized to the largest box seen. `draw_view3d_widget` calls it when `app.view3d_surface(idx) != Flat && !view.wire`, else the existing span path. `ui_runtime` must expose the model NAME for the node (`App::view3d_model_name(idx) -> Option<&'static str>`, `None` for a script mesh) — a script mesh with no name stays flat.

- [ ] **Step 1: failing host tests** for the pure part of `write_rows` clipping (extract `clip_rows(x, y, w, rows, mode_w, mode_h) -> Option<(usize /*src col*/, usize /*cols*/, usize /*rows*/)>` into `vga_scanout.rs` or another host-mounted leaf): box inside, box past the right edge, past the bottom, origin outside the mode (None), `w == 0` (None), `pixels.len()` not a multiple of `w` (rounded down).
- [ ] **Step 2:** run, expect FAIL; implement; PASS.
- [ ] **Step 3:** wire `draw_view3d_widget`; `cargo build --target aarch64-unknown-none`.
- [ ] **Step 4:** `GUI_TEMPLATES_VIEWER3D_MODEL=colon GUI_TEMPLATES_ONLY=viewer3d make test-gui-templates` and the same with `bladder`: PASS; look at one screenshot of each.
- [ ] **Step 5:** commit `feat(view3d): textured models draw whole rows from a per-model cache`.

### Task 5: Row bands on the worker pool

**Files:** modify `src/kernel/view3d_draw.rs`.

**Consumes:** `Prepared::records_rows`, `shade_rows`, `llm_workers::parallel_for_each` as used by `img_ffi.rs` `bands()` (lines 60-90).

- [ ] **Step 1:** dispatch records + shade per band of 16 rows; on `Err` from the pool run the whole box serially (Review focus 5). Bands write disjoint slices of the two buffers.
- [ ] **Step 2:** host test already covers split equality (task 3). Add a QEMU check to the viewer3d scenario: the screenshot hash of the colon with `npu pool off` equals the one with the pool on (TCG `smp=8` harness as in `llm_dense_pool_repro`, or skip with a printed reason on single-core HVF).
- [ ] **Step 3:** commit `perf(view3d): records and shading in row bands on the worker pool`.

### Task 6: Measure stage A; decide A5 and stage B

**Files:** create `docs/evidence/board/2026-12-13-view3d-gpu-g1.md`; modify `src/kernel/view3d_draw.rs` (timers), `src/kernel/cli.rs`.

- [ ] **Step 1:** `view3d_draw` records per frame: prepare, records, shade, write microseconds. Console `gpu view3d status` prints `Stats` and those four numbers (the verb's `on|off` arrive in task 9; `status` works now). Add `view3d` to the `gpu` verb's help.
- [ ] **Step 2:** host: `NXUI_VIEW3D_TIMING=1` prints colon 1000x396 and 480x396 frame times; write them into the evidence file with the 84 ms / 42 ms baseline.
- [ ] **Step 3:** QEMU/HVF: run the colon template, read `gpu view3d status`, record.
- [ ] **Step 4: BOARD + OWNER CHECKPOINT.** Evidence file gets a step list for the owner: flash, open the viewer with the colon, `gpu view3d status` three times while it spins, `shot screen`. From the numbers:
  - records share near or above 25 ms: do A5 (bucket faces by first row: sort `Prepared` faces by `rows.0`, keep an active list per band) as an extra task before stage B.
  - shade share under a quarter of the frame, or the frame already under 25 ms: the OWNER decides whether stage B is built (spec B6).
- [ ] **Step 5:** commit `docs(evidence): view3d stage A frame times`.

---

## Stage B — Mali compute (starts only after the task 6 decision)

### Task 7: The shade shader

**Files:** create `assets/mali/shaders/view3d_shade_cs.vasm`, `.valhallblob`; modify `src/drivers/mali/graphics.rs` (patch helper + host test in the crate that already tests `patch_blit4_params`).

**Produces:**

```rust
pub struct View3dShadeParams { pub rec_base: u32, pub atlas_base: u32, pub atlas_w: u32, pub dst_base: u32, pub dst_row_pixels: u32, pub w: u32, pub h: u32, pub scratch: u32 }
pub fn patch_view3d_shade_params(blob: &mut [u8], p: &View3dShadeParams) -> bool; // via patch_sentinels, sentinels 0xB5B00000..=0xB5B70000 in the field order above
```

Shader, one pixel per thread, dispatch `WG=(8,1,1)`, `JOB=(ceil(w/8), h, 1)`, column = r60, row = r58:
1. bounds: `col < w` and `row < h`, else every address is `scratch` (the blit's CSEL pattern).
2. load `word0`, `word1` from `rec_base + (row*w + col)*8`.
3. `drawn == 0`: redirect the store to `scratch`.
4. `level` from word1; row length `atlas_w >> level`; load texels at `atlas_base + (texel + {0, 1, row, row+1})*4`.
5. per channel: the exact integer steps of `shade_record` (shift pairs for fields, `CSEL.u32.lt` for the clamp).
6. store to `dst_base + (row*dst_row_pixels + col)*4`, last store `.end`.

- [ ] **Step 1:** host test `view3d_shade_patch`: all eight sentinels found exactly once in the committed blob; patched values read back; a blob without them returns false.
- [ ] **Step 2:** write the `.vasm` with a header comment in the style of `fb_blit4_cs.vasm` (dispatch, registers, sentinels, guard strategy); assemble with `python3 tools/mali_compile_shader.py`; first re-assemble `fullscreen_solid.vasm` and `cmp` it to prove the toolchain.
- [ ] **Step 3:** write a line-by-line integer walk of the shader as a comment table next to `shade_record` (step, register, formula) and check each line against the Rust by eye — the board self-check is the proof, this keeps the first boot from being a guess.
- [ ] **Step 4:** tests PASS; commit `feat(mali): view3d shade compute shader`.

### Task 8: Shade program in the present context

**Files:** modify `src/drivers/mali/graphics.rs` (`ComposeBlitContext`, create, new submit), `src/kernel/glaccel.rs`.

**Consumes:** task 7.

**Produces:**

```rust
// glaccel.rs (inert `false` stubs on host and non-mali builds)
pub fn view3d_buffers() -> Option<(*mut [u32; 2], usize /*records*/, *mut u32, usize /*atlas texels*/)>; // fixed physical ranges, allocated once from the low heap: records 1920*1080, atlas 2 MiB texels
pub fn shade_view3d(dst_x: u32, dst_y: u32, w: u32, h: u32, atlas_w: u32) -> bool;
```

The two ranges are wrapped with `mem::fixed_physical_bo` and added to the mapped set every time the compose context is (re)created; the shade program gets its own code BO, SPD, command template and words next to the blit's. `shade_view3d`: false when no context exists, the context is `failed`, the box exceeds 1920x1080 or leaves the surface, or a submit is in flight; else patch, flush code, flush records (and the box rows of the compose buffer), submit, wait for the fence with a bound of 50 ms, invalidate the box. A timeout marks the shade program failed (not the present).

- [ ] **Step 1:** host tests for the pure geometry helper `view3d_dst(surf_w, surf_h, compose_va, x, y, w, h) -> Option<(u32 /*dst_base*/, u32 /*row pixels*/)>`: inside, touching the edges, outside, over the cap, 32-bit overflow (Review focus 1 and 4).
- [ ] **Step 2:** implement; `cargo build --target aarch64-unknown-none --features board-orangepi-5b`.
- [ ] **Step 3:** context rebuild: after `need_create`, the next `shade_view3d` uses the new mapping; add a counter `rebuilds` to `gpu status` output. A model change copies the new atlas into the fixed range and bumps an `atlas_id` that `view3d_draw` checks before each submit (Review focus 3).
- [ ] **Step 4:** commit `feat(mali): view3d shade program in the compose-present context`.

### Task 9: Self-check, latch and the switch

**Files:** modify `src/kernel/view3d_draw.rs`, `src/kernel/cli.rs`.

**Consumes:** `selfcheck_block`, `shade_record`, `glaccel::shade_view3d`, `glaccel::view3d_buffers`.

- [ ] **Step 1:** at the first textured draw per boot with a live context: copy the self-check atlas and records into the fixed ranges, shade a 64x64 box into an off-screen corner of a scratch surface (NOT the visible compose rows — use the record range's tail as destination via a second `view3d_dst`), compare every pixel with `shade_record`. Pass: `Armed`. Fail: `Failed("mismatch" | "timeout" | "no-context")`, one `console_log::status_note`, CPU path for the boot.
- [ ] **Step 2:** per frame when `Armed` and the box fits: records on the pool into the fixed range, `shade_view3d`; on `false` shade this frame on the CPU and count it; three `false` in a row = `Failed("submit")`.
- [ ] **Step 3:** `gpu view3d on|off|status` (RAM-only; `on` re-runs the self-check; not available to agent origin — follow the other `gpu` verbs).
- [ ] **Step 4:** QEMU build: stubs keep everything on the CPU, `gpu view3d status` says `gpu=off (no mali)`; `make test-gui-templates` for viewer3d PASS.
- [ ] **Step 5:** commit `feat(view3d): Mali shading with a bit-exact self-check and CPU fallback`.

### Task 10: Board gate and documentation

**Files:** modify `docs/evidence/board/2026-12-13-view3d-gpu-g1.md`, `AGENTS.md` (view3d paragraph, glaccel line), `docs/gui/nxui.md`, `docs/gui/readiness.md` (Mali table).

- [ ] **Step 1:** evidence steps for the owner: boot line of the self-check; `gpu view3d status` while the colon spins (GPU frames rising, CPU frames flat, times); `gpu view3d off`, `shot screen`, `on`, `shot screen`, both files identical after `rec export`; mode change then spin again; `gpu blit-loop 300 async` then spin again.
- [ ] **Step 2:** docs say what was measured and "board-untested" for everything else; no claim of general 3D acceleration — triangles are still CPU.
- [ ] **Step 3:** full host suite `cargo test --locked --target host-tuple --tests`, `cargo fmt --check`, clippy line from AGENTS.md; commit `docs: view3d baked texture and Mali shading`.

## Self-review notes

- Spec coverage: A1 → tasks 1-2; A2 → 1, 3; A3 → 4; A4 → 5; A5 and B6 → task 6 gate; B1, B3, B4 → 8; B2 → 7; B5 → 9; testing and docs → 3, 4, 9, 10. Seam for project 2 = `prepare` / `records_rows` / `shade_rows`.
- The spec's "frame-time print behind an env switch" is `NXUI_VIEW3D_TIMING`.
- Two owner checkpoints block progress on purpose: the picture look (task 3) and the stage B decision (task 6).
