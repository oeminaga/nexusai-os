# Mali-G610 RUN_FULLSCREEN tiler-backed GPU clear — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make `gpu fullscreen-clear 0xRRGGBB` paint the live VOP2 framebuffer at PA `0xE0000000` a solid GPU-rendered color on Orange Pi 5B (RK3588 Mali-G610, Valhall CSF), via a `RUN_FULLSCREEN` fullscreen draw through a real tiler context.

**Architecture:** A GPU clear is a fullscreen draw: the vertex/tiler phase (`RUN_FULLSCREEN`, opcode 0x08) generates an implicit fullscreen primitive and bins it through the tiler into a tiler heap; the fragment phase (`RUN_FRAGMENT`, opcode 0x07) shades each tile with a trivial solid-color fragment shader and writes the result back to the linear render target. This mirrors panvk's standalone-clear path (`cmd_run_fullscreen` in `src/panfrost/vulkan/csf/panvk_vX_cmd_draw.c`). We run both phases on our single CS ring.

**Tech Stack:** Rust `no_std` AArch64 kernel; Mali CSF (panthor/panvk model); descriptor packers generated from Mesa `v10.xml` via `tools/mali_genxml_to_rust.py`; staged Valhall fragment shader blob.

## Why this plan (hardware-grounded)

On-silicon 2026-06-27: a no-geometry `RUN_FRAGMENT` clear with **`tiler=0`** and byte-perfect FBD/RT descriptors drained (`QIF_OUT_EXTRACT=0x80`), signalled its syncobj, took zero faults, and **wrote no pixels**. Conclusion (also matches current mesa `cmd_run_fullscreen`, which uses `IDVS.TILER_CTX`): a standalone fullscreen clear **requires a tiler context + heap** and goes through `RUN_FULLSCREEN`. See memory `mali_run_fullscreen_opcode_phantom_2026_06_26.md`.

## Global Constraints

- Work directly on `main`. NO feature branches, NO worktrees.
- PATH-SCOPED `git add` ONLY. NEVER `git add -A` / `git add .`.
- NEVER edit: `src/main.rs`, `src/drivers/vop2_rk3588.rs`, `src/kernel/python.rs`, `src/drivers/usb_xhci.rs`, `scripts/prepare_board_images.sh`.
- Format with explicit paths only, e.g. `cargo fmt -- src/drivers/mali/graphics.rs` (never bare `cargo fmt`).
- Descriptor layouts come from `v10.xml` via the generator — DO NOT hand-transcribe offsets. Regenerate with `make mali-genxml`; the generated `cargo fmt -- src/drivers/mali/genxml_v10.rs` runs inside that target.
- Ground every CSF value against CURRENT mesa, not the stale local `.state/mesa` (23.0). Fetch via gitlab API (Anubis walls HTML, not the API):
  `API=https://gitlab.freedesktop.org/api/v4/projects/176/repository`;
  list `curl "$API/tree?path=<dir>&ref=main&per_page=100"`;
  fetch `curl "$API/files/<url-encoded-path>/raw?ref=main"`.
  Key files: `src/panfrost/genxml/{v10.xml,cs_builder.h,decode_csf.c}`, `src/panfrost/vulkan/csf/panvk_vX_cmd_draw.c`, `src/panfrost/lib/pan_fb.c`, kernel `drivers/gpu/drm/panthor/panthor_heap.c`.
- Host tests: `cargo test-host`. Bare-metal check: `cargo check --target aarch64-unknown-none --no-default-features`.
- Build image:
  `NEXUSAI_FS_KEY_SEED_PATH=.state/fs_key_seed.bin NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac make kernel-bin BOARD_FEATURE=board-orangepi-5b,single_core,mali-csf`
  then `python3 tools/rk3588_make_sdimage.py .state/rk3588-boot/nexusai-5b-skel.img .state/kernel.bin .state/rk3588-boot/nexusai-5b.img`.
- Flash: `sudo dd if=.state/rk3588-boot/nexusai-5b.img of=/dev/rdiskN bs=1m`.
- Commit messages end with: `Co-Authored-By: Claude Sonnet 4.6 <noreply@anthropic.com>`.

## Established facts (do not re-derive)

- **CS encodings** (current `v10.xml` `CS *` structs + `cs_builder.h`):
  - `RUN_FRAGMENT` (op 7): Enable TEM@0, Tile Order@4 (Z Order=0), Progress Increment@32, Opcode@56. `cs_run_fragment` sets `req_resource_mask |= CS_FRAG_RES`.
  - `RUN_FULLSCREEN` (op 8): Flags Override@0 (32b), Progress Increment@32, DCD@40 (8b = the staging register holding the DCD pointer), Opcode@56. `cs_run_fullscreen(b, flags_override, dcd)` sets `req_resource_mask |= CS_TILER_RES` and `I.dcd = cs_src64(b, dcd)`. For PAN_ARCH<11, RUN_FULLSCREEN staging-reg set = regs 40-43 + reg 56 (`CS_RUN_FULLSCREEN_SR_MASK`).
  - `FINISH_TILING` (op 9): Progress Increment@32, Opcode@56. `cs_finish_tiling` sets `req_resource_mask |= CS_TILER_RES`.
  - `REQ_RESOURCE` (op 0x22): compute=bit0, fragment=bit1, tiler=bit2, idvs=bit3. For this path enable fragment+tiler = `0x06`.
- **Tiler Context** (v10, 192B, generated `TilerContext`): Polygon List@word0 = 0, Hierarchy Mask@word2 (13b), FB Width/Height@word3 (minus(1)), Heap@word6 = heap-context VA, Scratch@word8, Heap Start@word10 = 0, Heap End@word12 = 0 (HW fills). Per `get_tiler_desc`.
- **Tiler Heap context** (v10, 32B, generated `TilerHeap`): Type=Buffer, Buffer type=Tiler heap, Chunk size enum, Size (align 4096), Base/Bottom/Top. panthor `HEAP_CONTEXT_SIZE=32`. Chunk = 64B header (`u64 next` = `(next_gpuva & GENMASK(63,12)) | (chunk_size>>12)`, then 14×u32 MBZ) + body. Single chunk for a no-grow clear → `next=0`.
- **Sample positions** (256B BO): single-sampled `positions[0]` (offset 0) and `origin` (offset 128) = `0x0080_0080` (x=128,y=128); rest 0. (Already implemented in `clear_bo_to_color`.)
- **FBD/RT** packing is correct and HW-verified except the missing tiler pointer; reuse the generated `FramebufferParameters`/`RenderTarget` from the current `clear_bo_to_color`, adding the tiler context VA to FBD word14 (`tiler`).
- The existing `gpu clear` (RUN_FRAGMENT, tiler=0) stays as a transport diagnostic; this plan adds the tiler-backed `gpu fullscreen-clear`.

---

### Task 1: Ground + port the tiler hierarchy-mask selector

**Files:**
- Create: `src/drivers/mali/tiler.rs`
- Modify: `src/drivers/mali/mod.rs` (add `pub mod tiler;`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: `pub fn select_hierarchy_mask(fb_width: u32, fb_height: u32, chunk_size_minus_64: u32) -> u32` (pure, 13-bit result).

- [ ] **Step 1: Ground the formula.** Fetch the definition of `panvk_select_tiler_hierarchy_mask` from current mesa (called at `src/panfrost/vulkan/csf/panvk_vX_cmd_draw.c:1164` as `panvk_select_tiler_hierarchy_mask(phys_dev, &cmdbuf->state.gfx, phys_dev->csf.tiler.chunk_size - 64)`). Locate its definition via the gitlab API: `curl "$API/tree?path=src/panfrost/vulkan&ref=main&recursive=true&per_page=100"` then grep the fetched files for `panvk_select_tiler_hierarchy_mask`; also check `src/panfrost/lib/` (it may delegate to a `pan_*` helper) and the Midgard reference `pan_tiler.c` (`panfrost_choose_hierarchy_mask`, formula `(log2(h/16)<<6)|log2(w/16)` clamped to `align_pot(fb/(64-1))`). Record the exact formula in a comment in `tiler.rs`.

- [ ] **Step 2: Write the failing test** in `tests/kernel_unit_tests.rs` using known-answer pairs derived from the grounded formula (compute the expected mask by hand for 1920×2160 and one small case, e.g. 64×64).

```rust
#[test]
fn mali_tiler_hierarchy_mask_known_values() {
    use mali::tiler;
    // Expected values: fill in from the grounded formula in Step 1.
    assert_eq!(tiler::select_hierarchy_mask(1920, 2160, /*chunk-64*/ 0x3_FFC0), /* EXPECTED */);
    assert_eq!(tiler::select_hierarchy_mask(64, 64, 0x3_FFC0), /* EXPECTED */);
}
```

- [ ] **Step 3: Run it, verify it fails** (`cargo test --target aarch64-apple-darwin mali_tiler_hierarchy_mask_known_values -v` → fails: function not defined / value mismatch).
- [ ] **Step 4: Implement `select_hierarchy_mask`** in `tiler.rs` as a direct port of the grounded formula. Add `pub mod tiler;` to `mod.rs`, and the `#[path]` entry to the test harness `mod mali` block.
- [ ] **Step 5: Run the test, verify it passes.**
- [ ] **Step 6: Commit** (`git add src/drivers/mali/tiler.rs src/drivers/mali/mod.rs tests/kernel_unit_tests.rs`).

### Task 2: Generate Draw / Shader Environment / Blend / Primitive-flags / Scissor packers

**Files:**
- Modify: `tools/mali_genxml_to_rust.py` (extend `TARGET_STRUCTS`)
- Regenerate: `src/drivers/mali/genxml_v10.rs` (via `make mali-genxml`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces generated structs for the descriptors RUN_FULLSCREEN's DCD needs. Confirm exact genxml struct names first (Step 1).

- [ ] **Step 1: Identify the exact v10 struct names.** From the current `v10.xml` (already cached at `/tmp/cur_v10.xml`, or refetch), list the structs the DCD path needs: the Draw Call Descriptor (likely `Draw No CS` / `DCD`), `Shader Environment`, `Blend`, `Primitive Flags` (`PRIMITIVE_FLAGS`), `Scissor`, and `Shader Program`. Note any that contain union/overlay sub-structs (the generator skips non-target sub-struct overlays — confirm the scalar interpretation is what's needed).
- [ ] **Step 2: Add those exact names to `TARGET_STRUCTS`** in `tools/mali_genxml_to_rust.py` (in dependency order — nested sub-structs first).
- [ ] **Step 3: Regenerate** with `make mali-genxml`; inspect the new structs in `src/drivers/mali/genxml_v10.rs` for correct field names/types (watch for `shr` fields now sized by input width per `a0e5f93`; watch for Rust-keyword field names → raw idents).
- [ ] **Step 4: Write validation tests** asserting key field offsets of the new structs against the v10.xml definitions (e.g. Shader Environment resources@0, shader_program@8, thread_storage@16, fau@24; Draw/DCD shader-env offset; Blend mode/equation bytes), in the style of the existing `genxml_render_target_matches_hw_verified_clear_bytes` test.
- [ ] **Step 5: Run `cargo test-host`** — all pass.
- [ ] **Step 6: Commit** (`git add tools/mali_genxml_to_rust.py src/drivers/mali/genxml_v10.rs tests/kernel_unit_tests.rs`).

### Task 3: Tiler heap allocator (single-chunk, panthor model)

**Files:**
- Modify: `src/drivers/mali/tiler.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: generated `TilerHeap` packer (`genxml_v10::TilerHeap`).
- Produces:
  - `pub fn pack_chunk_header(next_gpu_va: u64, chunk_size: u32, out: &mut [u8])` — writes the 64-byte chunk header (`next` encoded `(next_gpu_va & !0xFFF) | (chunk_size>>12)`, or 0 if `next_gpu_va==0`; remaining 56 bytes zero).
  - `pub fn pack_heap_context(chunk_base_gpu_va: u64, chunk_size_bytes: u32, out: &mut [u8])` — fills a `TilerHeap` (Type=Buffer, Buffer type=Tiler heap, Chunk size enum from `chunk_size_bytes`, Size, Base=Bottom=Top mapping per Step 1) into the 32-byte heap context.
- Note `CHUNK_SIZE_BYTES` constant (default 256 KiB unless Step 1 grounding says otherwise).

- [ ] **Step 1: Ground heap Base/Bottom/Top + chunk-size enum.** Confirm from panthor (`drivers/gpu/drm/panthor/panthor_heap.c`) and `cmd_run_fullscreen`/`get_tiler_desc` how the 32-byte heap context's Base/Bottom/Top map to the first chunk (Base=first chunk gpu_va; Bottom/Top = free-range bounds), and the default chunk size panvk uses (`phys_dev->csf.tiler.chunk_size`). Record exact values in comments.
- [ ] **Step 2: Write failing tests** for `pack_chunk_header` (next-encoding: `pack_chunk_header(0x4012_3000, 0x40000, ...)` → first 8 bytes = `(0x4012_3000 & !0xFFF) | (0x40000>>12=0x40)` = `0x4012_3040`; `pack_chunk_header(0, …)` → first 8 bytes = 0) and `pack_heap_context` (Type/Buffer-type/Chunk-size byte0, Base@word2, Size@word1).
- [ ] **Step 3: Run, verify fail.**
- [ ] **Step 4: Implement both packers** using the generated `TilerHeap` packer for the context and direct byte writes for the chunk header (`u64 next` + 14×u32 MBZ).
- [ ] **Step 5: Run, verify pass.**
- [ ] **Step 6: Commit** (`git add src/drivers/mali/tiler.rs tests/kernel_unit_tests.rs`).

### Task 4: CS builder — RUN_FULLSCREEN, FINISH_TILING, fragment+tiler ENDPT

**Files:**
- Modify: `src/drivers/mali/csf.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces on `CsBuilder`:
  - `pub fn run_fullscreen(&mut self, flags_override: u32, dcd_reg: u8)` → `((OP_RUN_FULLSCREEN as u64)<<56) | ((dcd_reg as u64)<<40) | (flags_override as u64)`. (No progress bit; matches `CS RUN_FULLSCREEN`: Flags Override@0, DCD@40, Opcode@56.)
  - `pub fn finish_tiling(&mut self)` → `((OP_FINISH_TILING as u64)<<56)` (OP_FINISH_TILING=0x09).
  - `pub fn endpt_fragment_tiler(&mut self)` → `((OP_ENDPT as u64)<<56) | 0x06` (fragment bit1 | tiler bit2).
- Add `pub const OP_FINISH_TILING: u8 = 0x09;`.

- [ ] **Step 1: Write failing tests** asserting each encoding: `run_fullscreen(0, 44)` → `0x08002C0000000000`; `finish_tiling()` → `0x0900000000000000`; `endpt_fragment_tiler()` → `0x2200000000000006`.
- [ ] **Step 2: Run, verify fail.**
- [ ] **Step 3: Implement** the three methods + the constant in `csf.rs`. (The existing `run_fullscreen` from the reverted work may need its signature/encoding updated to match the `CS RUN_FULLSCREEN` field layout — DCD@40, Flags Override@0, no progress bit.)
- [ ] **Step 4: Run, verify pass.** `cargo fmt -- src/drivers/mali/csf.rs`.
- [ ] **Step 5: Commit** (`git add src/drivers/mali/csf.rs tests/kernel_unit_tests.rs`).

### Task 5: Build the tiler context

**Files:**
- Modify: `src/drivers/mali/tiler.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `genxml_v10::TilerContext`, `select_hierarchy_mask` (Task 1).
- Produces: `pub fn pack_tiler_context(fb_width: u16, fb_height: u16, hierarchy_mask: u32, heap_ctx_gpu_va: u64, out: &mut [u8])` — fills a `TilerContext` with polygon_list=0, hierarchy_mask, fb_width/height, heap=heap_ctx_gpu_va, heap_start/end=0. `pub const SIZE = genxml_v10::TilerContext::SIZE` (192).

- [ ] **Step 1: Write failing test** asserting: `polygon_list`@word0 = 0, `hierarchy_mask`@word2[12:0] = the mask, `fb_width`@word3[15:0] = width-1, `fb_height`@word3[31:16] = height-1, `heap`@word6 = heap_ctx_gpu_va, `heap_start`@word10/`heap_end`@word12 = 0, total bytes = 192.
- [ ] **Step 2: Run, verify fail.**
- [ ] **Step 3: Implement** using the generated `TilerContext` packer.
- [ ] **Step 4: Run, verify pass.**
- [ ] **Step 5: Commit** (`git add src/drivers/mali/tiler.rs tests/kernel_unit_tests.rs`).

### Task 6: Build the Draw Call Descriptor for the solid-color fullscreen shader

**Files:**
- Modify: `src/drivers/mali/graphics.rs` (or `desc.rs`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: generated Draw/ShaderEnv/Blend/ShaderProgram packers (Task 2); the staged `fullscreen_solid` Valhall fragment shader blob (`graphics::FULLSCREEN_FRAGMENT_SHADER_NAME`, embedded via `mali::blobs`).
- Produces: `pub fn pack_fullscreen_dcd(p: &FullscreenDcd, out: &mut [u8]) -> usize` building the DCD → Shader Environment → Shader Program chain + Blend descriptor, where `FullscreenDcd { shader_program_gpu_va, resources_gpu_va, thread_storage_gpu_va, fau_gpu_va, blend_gpu_va, ... }`.

- [ ] **Step 1: Ground the DCD layout RUN_FULLSCREEN consumes.** From `cmd_run_fullscreen` (`csf_cmd_draw.c`): it loads `DCD0`/`DCD1`/`DCD2` from the draw_ptr (v13+) and passes `draw_ptr` as the dcd. For v10, confirm which descriptor struct the DCD pointer references (the `Draw`/`Draw No CS` genxml struct) and its Shader Environment + Blend pointer fields. Cross-check against the staged shader's requirements (the existing `pack_shader_env`/`pack_blend` from `2aac870` + the `fullscreen_solid.vasm` BLEND.slot0 usage).
- [ ] **Step 2: Write failing tests** for the packed DCD: shader-env pointer at its offset, blend pointer/count, shader program descriptor (type=8 shader, stage=2 fragment, binary ptr), and clean-fragment-write/RT-mask bits, using the generated struct offsets.
- [ ] **Step 3: Run, verify fail.**
- [ ] **Step 4: Implement** `pack_fullscreen_dcd` from the generated packers (no hand-transcription).
- [ ] **Step 5: Run, verify pass.**
- [ ] **Step 6: Commit** (`git add src/drivers/mali/graphics.rs tests/kernel_unit_tests.rs`).

### Task 7: Assemble the RUN_FULLSCREEN command stream

**Files:**
- Modify: `src/drivers/mali/graphics.rs` (`build_fullscreen_cs`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: the CS builder methods (Task 4), the staging-register conventions.
- Produces: `pub fn build_fullscreen_cs(p: &FullscreenCs, words: &mut [u64]) -> usize` emitting the single-ring sequence below. `FullscreenCs { fbd_gpu_va, dcd_gpu_va, tiler_ctx_gpu_va, syncobj_gpu_va, scissor: (w,h) }`.

- [ ] **Step 1: Ground the register/sequence requirements.** From `cmd_run_fullscreen` + `set_run_fullscreen_tiler_flags` (`csf_cmd_draw.c:3386-3535`) and the `CS_RUN_FULLSCREEN_SR_MASK` (regs 40-43 + 56 for v10): determine the exact staging registers to populate before RUN_FULLSCREEN — the DCD pointer register, the FBD pointer register (`FRAGMENT, FBD_POINTER`), `IDVS, TILER_CTX`, `IDVS, TILER_FLAGS` (PRIMITIVE_FLAGS = 0 for fullscreen with low/high_depth_cull=false), `IDVS, SCISSOR_BOX` (min 0,0 / max w-1,h-1 or UINT16_MAX), and the BBOX_MIN/MAX for the fragment phase. Record exact register numbers.
- [ ] **Step 2: Write the failing test** `mali_build_fullscreen_cs_tiler_sequence` asserting the ordered opcodes: MOVs for FBD/DCD/TILER_CTX/TILER_FLAGS/SCISSOR, `ENDPT fragment|tiler (0x...06)`, `RUN_FULLSCREEN`, `FINISH_TILING`, `RUN_FRAGMENT`, sync tail (MOV sync addr/val, WAIT, SYNC_ADD64), ERROR_BARRIER.
- [ ] **Step 3: Run, verify fail.**
- [ ] **Step 4: Implement `build_fullscreen_cs`** emitting:
  1. `mov` FBD pointer reg ← `fbd_gpu_va | FBD_POINTER_FLAGS_1RT`
  2. `mov` TILER_CTX reg ← `tiler_ctx_gpu_va`
  3. `mov32` TILER_FLAGS reg ← 0 (PRIMITIVE_FLAGS, depth-cull off)
  4. `mov` SCISSOR_BOX reg ← packed scissor (0,0)-(w-1,h-1)
  5. `mov` DCD pointer reg ← `dcd_gpu_va`
  6. `endpt_fragment_tiler()` (0x06)
  7. `run_fullscreen(0, dcd_reg)`
  8. `finish_tiling()`
  9. `mov` FRAGMENT BBOX_MIN/MAX
  10. `run_fragment()`
  11. sync tail (`mov` sync addr, `mov` sync val=1, `wait(0x00FF)`, `sync_add64`) + `error_barrier()`
  Use the exact register numbers grounded in Step 1; document each.
- [ ] **Step 5: Run, verify pass.** `cargo fmt -- src/drivers/mali/graphics.rs`.
- [ ] **Step 6: Commit** (`git add src/drivers/mali/graphics.rs tests/kernel_unit_tests.rs`).

### Task 8: Wire the hardware path + map BOs + verify

**Files:**
- Modify: `src/drivers/mali/graphics.rs` (`fullscreen_bo_to_color` / `gpu_fullscreen_clear`), `src/drivers/mali/mod.rs` if needed.
- (CLI `gpu fullscreen-clear` already exists in `src/kernel/cli.rs` — do NOT edit `python.rs`; verify the CLI calls the updated path.)

**Interfaces:**
- Consumes everything from Tasks 1-7.

- [ ] **Step 1: Allocate BOs** in the `#[cfg(target_os="none")]` fullscreen path: rt_bo (or fixed scanout PA), fbd_rt_bo, tiler_heap_chunk_bo (CHUNK_SIZE_BYTES), tiler_heap_ctx_bo (32B), tiler_ctx_bo (192B), dcd_bo + shader_env_bo + blend_bo (or one combined), shader_code_bo (copy the staged `fullscreen_solid` blob), sample_pos_bo (256B, reuse existing fill), ring + ring_in/out + suspend/protm + sync BOs.
- [ ] **Step 2: Pack** the chunk header (`next=0`), heap context, tiler context (hierarchy mask from `select_hierarchy_mask(w,h,chunk_size-64)`), DCD chain, FBD (generated `FramebufferParameters` with `tiler = tiler_ctx_bo.gpu_va` at word14) + RT, and the CS via `build_fullscreen_cs`. Flush all CPU-written BOs.
- [ ] **Step 3: Map every BO into the group AS** (`mmu::map_bos` + `program_as` slot 1) — include tiler_heap_chunk, tiler_heap_ctx, tiler_ctx, dcd/shader/blend, shader_code, sample_pos. Keep the FBD hexdump + page-table-walk diagnostics; add walks for tiler_ctx_bo and tiler_heap_chunk_bo.
- [ ] **Step 4: Submit + poll** via `run_group_clear` (or the fullscreen analogue), then verify sampled pixels via `clear_samples_match` against the requested color (sentinels pre-written so a pass proves GPU writeback; note Transaction Elimination — TEM is off in RUN_FRAGMENT, so a real write is required).
- [ ] **Step 5: `cargo test-host` + `cargo check --target aarch64-unknown-none --no-default-features`** both green.
- [ ] **Step 6: Commit** (`git add src/drivers/mali/graphics.rs src/drivers/mali/mod.rs`).

### Task 9: Build, flash, hardware-verify

- [ ] **Step 1: Build + pack** the image (commands in Global Constraints).
- [ ] **Step 2: Hand off to the user to flash + run `gpu fullscreen-clear 0xff0000`.** Capture the boot log.
- [ ] **Step 3: Triage from the log.** Expected good outcome: pixels == requested color. Diagnose the three failure shapes:
  - **AS/MMU fault** (`ASx_FAULTSTATUS != 0`) → a mapped BO's gpu_va wrong / missing mapping; check the new tiler/heap/dcd/shader BOs.
  - **CS fault/fatal** (`DIAG_CS_FAULT`/`CS_FATAL != 0`) → bad CS encoding or descriptor; decode the faulting `ring_qword`.
  - **Clean drain + sync signalled + sentinel pixels** → the tiler still produced no covered fragments; re-ground the tiler context / RUN_FULLSCREEN flags / DCD against `cmd_run_fullscreen` and capture a pandecode if available.
- [ ] **Step 4: Iterate** one grounded change per boot; update memory `mali_run_fullscreen_opcode_phantom_2026_06_26.md` with each on-silicon result.

---

## Self-review notes

- **Spec coverage:** Tiler context + heap (Tasks 1,3,5), DCD+shader chain (Tasks 2,6), CS opcodes (Task 4), CS sequence (Task 7), HW wiring (Task 8), validation (Task 9) — covers the `RUN_FULLSCREEN + tiler` architecture end to end.
- **Grounding tasks are concrete, not placeholders:** each "ground X" step names the current-mesa file (and often line) + the gitlab-API fetch method. The exact numeric values (hierarchy-mask formula, heap Base/Bottom/Top mapping, RUN_FULLSCREEN register numbers, DCD struct name) are pulled during implementation because they live in HTML-walled current mesa — fetch via the API, do not guess.
- **Type consistency:** generated struct/field names are confirmed in Task 2 Step 1/Step 3 before use in Tasks 5-8.
- **Risk:** RUN_FULLSCREEN on a single ring (vs panvk's two subqueues) is the least-certain part (Task 7); if FINISH_TILING/RUN_FRAGMENT ordering on one ring stalls, the fallback is to model the cross-phase scoreboard wait explicitly (WAIT on the tiler scoreboard before RUN_FRAGMENT) — ground from `cmd_run_fullscreen` + `issue_fragment_jobs` scoreboard usage.
