# Mali Compute-Shader FB-Fill — Implementation Plan (route to first GPU pixel)

> REQUIRED SUB-SKILL: superpowers:executing-plans. Steps use `- [ ]`.

**Goal:** Light up `0xE0000000` (the VOP2 framebuffer) with a solid color via a **RUN_COMPUTE** dispatch — a compute shader writes the color to every RT pixel — sidestepping the broken tiler entirely. The CSG/CS/sync pipeline is already proven to complete (the `gpu clear` RUN_FRAGMENT boot signalled its syncobj cleanly).

**Why compute:** `RUN_FRAGMENT` only writes tiles the *tiler* marked; our tiler never retires (exhaustively diagnosed, see [[mali_vs_position_table_0xd_2026_06_28]]). Compute has no tiler/polygon-list dependency — `RUN_COMPUTE` dispatches workgroups that write memory directly.

## Grounded facts (from /tmp/mesa-trace/mesa, panvk_vX_cmd_dispatch.c + v10.xml)
- **Compute SR registers** (cs_sr_reg(COMPUTE, …)): `SRT_0`, `FAU_0`, `SPD_0`, `TSD_0` (64-bit; same base layout as IDVS: 0/8/16/24 — VERIFY against `Compute SR` enum), `GLOBAL_ATTRIBUTE_OFFSET=32`, `WG_SIZE=33`, `JOB_OFFSET_X/Y/Z=34/35/36`, `JOB_SIZE_X/Y/Z=37/38/39`.
- **WG_SIZE** = `mali_compute_size_workgroup`: `(wg_x-1) | (wg_y-1)<<10 | (wg_z-1)<<20 | allow_merge<<31`.
- **JOB_SIZE_{X,Y,Z}** = workgroup COUNT per axis (NOT thread count). **JOB_OFFSET_*=0**, **GLOBAL_ATTRIBUTE_OFFSET=0**.
- **RUN_COMPUTE** (CS struct, opcode 0x04): `Task Increment`@0(14b) | `Task Axis`@14(2b, X=0) | `SRT Select`@40(2b) | `SPD Select`@42 | `TSD Select`@44 | `FAU Select`@46. panvk uses `cs_shader_res_sel(0,0,0,0)` → all selects 0.
- **global_invocation_id.x → r60** (compiler.h BI_PRELOAD_GLOBAL_ID_0, arch≥9). So the shader reads r60 = global thread index.
- Resource selectors: SRT/FAU/SPD/TSD all index 0 (selects=0); the shader needs a valid SPD (stage=Compute), a TSD (LOCAL_STORAGE), and either FAU (RT base+color) or hardcoded values.

## Global Constraints
- Bare-metal `#![no_std]`; reuse the PROVEN submission path (`run_group_clear` CSG/CS/global-doorbell), NOT the skeleton `csf::submit`/`wait_idle` in compute.rs:96-107.
- A hung job WEDGES the CSG (soft TERMINATE times out) → cold-reboot + run the compute command FIRST for a clean CSG (`CSG_PREV_STATE=0`).
- RT BO maps GPU VA `0x10000000` → PA `0xE0000000`; FB stride = width*4 (tightly packed, 1920×2160).
- Don't edit src/main.rs, vop2_rk3588.rs, python.rs, usb_xhci.rs, prepare_board_images.sh. Work on main; path-scoped add; commit trailer `Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>`.

---

## Task 1: Fix `CsBuilder::run_compute` encoding (csf.rs)
Current `run_compute(srt_reg)` = `enc(OP_RUN_COMPUTE, srt_reg, 0)` is WRONG (RUN_COMPUTE has no register operand — it has task_increment/axis + selects).
- [ ] Rewrite: `run_compute(task_increment: u32, task_axis: u8, srt_sel,spd_sel,tsd_sel,fau_sel: u8)` →
  `push((OP_RUN_COMPUTE<<56) | (task_increment & 0x3FFF) | ((task_axis&3)<<14) | ((srt_sel&3)<<40) | ((spd_sel&3)<<42) | ((tsd_sel&3)<<44) | ((fau_sel&3)<<46))`.
- [ ] Host test: assert opcode 0x04, task_increment/axis/select bit positions. `cargo test-host`.

## Task 2: Author the compute FB-fill shader (assets/mali/shaders/fb_fill_cs.vasm)
Each thread writes the color to RT[global_id]. Hardcode RT base (0x10000000) + color (or read FAU).
- [ ] `.vasm`: `MOV r10,0`; `IADD_IMM r6,r10,#0x10000000` (RT base lo); `MOV r7,0` (hi);
  `IADD_IMM r8,r60,#0` (copy global_id); `MOV r9,0`; `SHADDX.s64 @r6:r7, r8:r9, r6:r7, shift:2` (addr = base + id*4);
  `IADD_IMM r0,r10,#0x00FF0000` (red); `STORE.i32.istream?? NO — normal` `STORE.i32 @r0, r6, offset:0`; terminate (.end on store).
  NOTE: use a NORMAL global store (byte[3]=0x58), NOT istream — compute writes linear memory.
- [ ] Assemble via tools/mali_compile_shader.py; disasm-verify via the docker harness (`/tmp/mesa-trace/disasm_vs.c`).
- [ ] Bound check: only write if global_id < width*height (guard the tail workgroup) — add a CSEL/branch or rely on exact dispatch.

## Task 3: Compute descriptors (graphics.rs or a new compute_clear fn)
- [ ] SPD (SHADER_PROGRAM, 16B): Type=Shader(8), **Stage=Compute(1)**, RegAlloc per work_reg_count, preload r60 (GLOBAL_ID_0 = bit12 → 0x1000), binary=shader VA.
- [ ] TSD = LOCAL_STORAGE descriptor (zero TLS ok), like the graphics path's local_storage_bo.
- [ ] FAU optional (hardcoded shader → FAU=0). SRT = res_table|count (or 0 if shader is resource-less — but RUN_IDVS needed non-zero SRT; verify compute tolerates SRT=0, else point at a zeroed res_table).

## Task 4: Build the compute CS (new build_compute_clear_cs in graphics.rs)
- [ ] Preamble: MOV subqueue_ctx (r90), HEAP_SET (zeroed ctx — or skip; compute has no tiler heap — VERIFY whether HEAP_SET is needed for compute).
- [ ] SR file: SPD_0=spd, TSD_0=tsd, SRT_0=srt, FAU_0=0; GLOBAL_ATTRIBUTE_OFFSET=0; WG_SIZE=packed(wg=256,1,1 → (255)|0<<10|0<<20); JOB_OFFSET_X/Y/Z=0; JOB_SIZE_X = ceil(width*height/256), Y=1, Z=1.
- [ ] SET_SB_ENTRY(endpoint, ls); ENDPT compute (REQ_RESOURCE compute=bit0=0x01); `run_compute(task_increment, X, 0,0,0,0)`; then sync tail (MOV sync addr/val, WAIT, SYNC_ADD64) like build_clear_cs.
- [ ] task_increment/axis: study panvk calculate_task_axis_and_increment; for ≤16383 workgroups on X, task_axis=X, task_increment=JOB_SIZE_X (or wg_per_task). 1920*2160/256 = 16200 workgroups (fits 14-bit 16383).

## Task 5: Submission + entry (gpu_compute_clear)
- [ ] Allocate BOs: shader, SPD, TSD, res_table, RT (0x10000000), ring, ring_in/out, suspend, protm, sync. Map all (shader BO exec).
- [ ] Submit via `run_group_clear` (reuse — it requests endpt; ensure CSG_IN_ALLOW_COMPUTE is set, which it already is = shader_present). Pass compute CS words, sync_bo, chunk=0 (no tiler).
- [ ] Poll sync; then read RT[0]/[mid]/[last] — expect the color (0x00FF0000), NOT the sentinel.
- [ ] New CLI verb `gpu compute-clear [<color>]` → gpu_compute_clear.

## Task 6: Verify + flash
- [ ] cargo test-host + cargo check + fmt. Cold-reboot, run `gpu compute-clear 0xff0000` FIRST.
- [ ] EXPECT: syncobj signals + RT pixels = 0x00FF0000 (red) → **first GPU pixel.** If AS fault → check the RT store address (0x10000000+id*4) maps; if no writeback → check global_id (r60) preload + WG_SIZE/JOB_SIZE dispatch covers all pixels.

## Open questions to resolve during build (study, don't guess)
- Compute SR SRT_0/FAU_0/SPD_0/TSD_0 exact reg numbers (verify the `Compute SR` enum, not assume 0/8/16/24).
- Does compute need HEAP_SET / a tiler context? (likely not — no tiler.) Check panvk compute CS preamble.
- ENDPT/REQ_RESOURCE bit for compute (compute=bit0=0x01).
- Whether a panvk COMPUTE drm-shim trace is worth capturing (reuse the harness) to byte-verify the compute CS — RECOMMENDED if the first flashes fault, to avoid guess-iterate.
