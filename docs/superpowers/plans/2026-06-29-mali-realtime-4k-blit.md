# Real-Time 4K GPU Video Blit — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans (or subagent-driven-development) to implement task-by-task. Steps use `- [ ]`.

**Goal:** Display a real-time, AI-annotated video plane at 4K (3840×2160) on the RK3588 Mali-G610 via compute blit, with bounded "no-delay" per-frame latency — CPU free, AI on the NPU, GPU on graphics/video.

**Architecture:** Pipeline = camera/decoder → NPU (AI inference) → annotated frame in DRAM → **GPU compute blit/scale → scanout**, per frame. The GPU blit is already proven (`compute_blit_*`, `gpu blit`/`blit-from`). This plan makes it real-time: silence the hot path, amortize per-frame setup (persistent context), shrink the blit's GPU time toward the memory-bandwidth floor, overlap it with AI (async), and wire the live frame source + loop.

**Tech stack:** Bare-metal AArch64 `#![no_std]`, Mali-G610 Valhall CSF (PAN_ARCH=10), Mesa v10.xml + `asm.py`. Counter: `arch::aarch64::counter_value()`/`counter_frequency_hz()`.

## Grounded findings (HW-measured 2026-06-29)
- Blit submit (quiet) = **0.7 ms** @ 400×300 (120 K px); **26.6 ms** @ 3840×2160 (8.3 M px). Setup (alloc+map+program_as) = **5.5–7.1 ms**.
- The earlier "67 ms" was **all UART logging** — `run_group_clear` emits ~80 diag lines/submit. Fixed with `csf::CSF_QUIET` (commit 0f76f54). **RULE: zero per-frame logging on the hot path.**
- 4K blit's 26.6 ms is **GPU compute, not bandwidth** (8.3 M-px write ≈ 3 ms bandwidth). Dominated by: (a) the **50% half-warp ALU cap** — the G610 8×2 compute warp drops its `y=1` lane's store, forcing `wg=(8,1,1)` = 8 of 16 lanes; (b) per-thread launch + per-pixel `LOAD`/scale math.
- Working dispatch: `wg=(8,1,1)`, `px=GLOBAL_ID_0(r60)`, `py=WORKGROUP_ID_1(r58)`; NEVER `GLOBAL_ID_1(r61)` (broken). `JOB=(ceil(w/8), h)`.
- 4K30 (33 ms) feasible once setup is amortized (26.6 ms = 37 fps); **4K60 (16.6 ms) needs ~2×** → unroll + wide i128 access toward the ~6–7 ms read+write floor.
- Submission path: `csf::run_group_clear` (csf.rs ~876) does CSG bind + CS ring + kick + poll + (terminate) every call — the part to make persistent.

## Global Constraints
- Medical device: **correctness before speed**; strict bounds (rect clamp, VA<4 GiB checks, all-or-nothing sentinel patch); on-device DRAM→DRAM only (HIPAA-safe). No PHI in logs.
- Work on `main`; path-scoped `git add`; do NOT push; commit trailer `Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>`.
- NEVER edit src/main.rs, vop2_rk3588.rs, python.rs, usb_xhci.rs, prepare_board_images.sh.
- Build: `cargo check --features gpu-mali-rk3588,display-native-rk3588s`. Host tests: `cargo test-host --test kernel_unit_tests <filter>`. Study refs (Mesa); assemble+disasm-verify every shader change. Cold-reboot + run the GPU command FIRST after flashing (a hung job wedges the CSG).

---

## Task 0: Verify 4K stride correctness (gate before optimizing)
**Files:** read only — `src/drivers/vop2_rk3588.rs` (probe_uboot_plane), `src/drivers/mali/mod.rs` (gpu_compute_blit*).

A 4K blit used `w=3840` (job_x=480) but earlier the plane probed `w=0x780=1920`. If the scanout row **stride** is 1920 px while width is 3840, the image folds/shears (each logical row spills into two physical rows) — unacceptable for a diagnostic display.

- [ ] **Step 1:** Have the user run `gpu blit 0 0 3840 2160` and report the screen: 4 clean quadrants filling the display = stride OK; doubled/sheared = stride mismatch.
- [ ] **Step 2:** If folded: log `p.width`/`p.stride` in `gpu_compute_blit` and confirm `compute_blit_bo` uses `dst_row_pixels = stride_bytes/4` (the true scanout stride), not width. Fix the wiring so dst stride = the plane's actual VIR stride. Re-verify clean quadrants.
- [ ] **Step 3:** Commit only if a fix was needed.

## Task 1: Fully-silent blit (hot-path logging off)
**Files:** Modify `src/drivers/mali/graphics.rs` (compute_blit_bo), `src/drivers/mali/mod.rs` (gpu_compute_blit_from).

A per-frame loop must emit **zero** UART (each `log_kv` is ~ms). Today the blit prints ~7 lines/call.

- [ ] **Step 1:** Add a `quiet: bool` param to `compute_blit_from_physical`/`compute_blit_bo` (or set `csf::CSF_QUIET` for the whole call). When quiet: skip the `cblit src/dst/job` + `setup_us/submit_us` `log_kv` and the `group AS programmed` line; keep `CSF_QUIET` set across the whole submit.
- [ ] **Step 2:** `gpu_compute_blit_from` gains a `quiet` arg; the single CLI `gpu blit-from` passes `false` (debug), the loop (Task 5) passes `true`.
- [ ] **Step 3:** Build + a host test asserting the quiet flag threads through (or just `cargo check`). Commit.

## Task 2: Persistent blit context (amortize the 5.5–7.1 ms setup)
**Files:** Modify `src/drivers/mali/graphics.rs`; likely refactor `src/drivers/mali/csf.rs` `run_group_clear` into bind-once + submit-many.

This is the core real-time enabler: per-frame setup must vanish. **Highest risk — refactors the proven submission; do it incrementally with re-verify after each split.**

- [ ] **Step 1:** Define `pub struct BlitContext` holding all persistent BOs (shader_code, spd, tsd, driver_set, res_table, scratch, ring, ring_in/out, suspend, protm, sync, syncobjs, subqueue_ctx), the group AS `l0_pa`, the built CS `words`, and the dst geometry. Plus `src_bo` (the frame source — may be fixed or rebindable).
- [ ] **Step 2:** `blit_context_create(base, va, rt_bo, src dims, dst rect, uart) -> BlitContext`: do today's alloc + pack SPD/TSD/SRT + patch shader + map_bos + program_as + build CS **once**.
- [ ] **Step 3:** Split `run_group_clear` → `csg_bind_once(base, as_id, ring/suspend/...) ` (CSG START + ack, once) and `cs_submit_and_wait(base, words, sync_bo, quiet)` (load ring + kick doorbell + poll syncobj). Keep the existing `run_group_clear` as `csg_bind_once` + `cs_submit_and_wait` so the one-shot paths are unchanged (regression guard: `gpu compute-clear`/`fill` still work).
- [ ] **Step 4:** `blit_context_submit(ctx, base, new_src_pa_opt, quiet)`: if the source rotated, patch `src_base` in the shader BO + flush (cheap); then `cs_submit_and_wait` only (no re-bind, no re-map, no re-program_as).
- [ ] **Step 5:** Verify: a CLI `gpu blit-loop <n>` that creates one context and submits N times, printing total + per-frame µs. Expect per-frame ≈ submit_us (0.7 ms @ small, ~26 ms @ 4K) with setup paid once. Cold-reboot, run, confirm per-frame setup is gone.

## Task 3: Faster 4K blit — multi-pixel/thread + wide i128 (toward 4K60)
**Files:** Create `assets/mali/shaders/fb_blit4_cs.vasm` (+ `.valhallblob`); modify graphics.rs (dispatch + patch).

26.6 ms → target <16.6 ms. Each active lane processes a run of 4 pixels; for the **1:1 (no-scale) case** use `LD_BUFFER.i128`/`STORE.i128` (4 px/op, 16-byte aligned) — 4× fewer memory ops + 4× fewer threads, attacking both the per-thread overhead and the half-warp waste.

- [ ] **Step 1:** Author `fb_blit4_cs.vasm` — 1:1 copy, each thread handles dst cols `[dx*4, dx*4+4)` (16-byte aligned): `LOAD.i128 @r4:r5:r6:r7, src_addr` → `STORE.i128 @r4:r5:r6:r7, dst_addr`, bounds `dx*4 < w`. `job_x = ceil(w/(8*4))`. Sentinels: src_base/src_rowpx/dst_base/dst_rowpx/w/h/scratch. Assemble + disasm-verify (`LD_BUFFER.i128` op, `.w0` SHADDX, flow control — `.wait` for the load on a post-LOAD instr, `.end` on the store).
- [ ] **Step 2:** Wire a 1:1 fast path: when `src_w==dst_w && src_h==dst_h`, use `fb_blit4_cs`; else the scaled `fb_blit_cs`. Guard `w % 4`/alignment (handle the tail columns scalar or require 4-aligned width — 3840 is 4-aligned).
- [ ] **Step 3:** Measure `gpu blit 0 0 3840 2160` (1:1 self/synthetic) submit_us; expect a large drop toward ~6–10 ms. If <16.6 ms, 4K60 is in reach. Commit.
- [ ] **Step 4 (optional):** scaled-path unroll (K dst px/thread, K scalar loads + i128 store) for non-1:1 4K.

## Task 4: Async / double-buffered submit (no-delay overlap with AI)
**Files:** Modify graphics.rs/csf.rs (the submit split from Task 2).

"No delay" = the GPU blit of frame N overlaps the NPU's AI of frame N+1. Don't block on the syncobj inside the frame; check completion at the next frame boundary.

- [ ] **Step 1:** `blit_context_submit_async(ctx)`: kick the doorbell, return immediately (no syncobj poll).
- [ ] **Step 2:** `blit_context_wait(ctx)`: poll the syncobj (called at the start of the next frame, or before reusing the dst). Double-buffer the dst if tearing matters (two scanout buffers, flip).
- [ ] **Step 3:** Verify with `gpu blit-loop` timing: wall-clock per frame should approach the GPU time without the CPU stalling between frames.

## Task 5: Wire the live frame source + per-frame loop
**Files:** Modify graphics.rs/mod.rs; integrate with the camera/decoder + NPU output (camstream / camera-rk3588s / the AI annotated-frame buffer).

- [ ] **Step 1:** Identify where the NPU/decoder writes the annotated frame (PA + dims + stride). Confirm it's a stable or rotating set of DRAM buffers.
- [ ] **Step 2:** Per frame: `blit_context_submit_async(ctx, frame_pa)` (quiet) → on next frame `blit_context_wait`. No allocation, no logging, no re-bind.
- [ ] **Step 3:** Drive at the camera frame rate; measure sustained fps + end-to-end latency (frame-ready → on-screen). Target: 4K30 with margin (4K60 if Task 3 lands).

---

## Self-Review
**Coverage:** correctness gate (T0) → silent hot path (T1) → amortized setup (T2) → faster GPU (T3) → overlap (T4) → live loop (T5). Each maps to a measured bottleneck (UART, setup, GPU time, blocking, integration).
**Risk:** T2 (run_group_clear refactor) is highest — mitigated by keeping `run_group_clear = bind_once + submit_and_wait` so one-shot paths are byte-for-byte equivalent and regression-tested via `gpu compute-clear`/`fill`.
**Order:** T0→T1→T2 are prerequisites for ANY real-time; T3 is the 4K60 lever; T4/T5 are the no-delay integration. T2 alone gives 4K30.
