# Mali Two-Subqueue CS Restructure — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make `gpu fullscreen-clear` complete instead of dead-locking, by submitting the draw as **two concurrent CSF subqueues** (VERTEX_TILER + FRAGMENT) with a cross-queue sync handoff, exactly like panvk — replacing the current single combined CS stream whose `FINISH_TILING`/`vt_end`/`WAIT`/`RUN_FRAGMENT` in one stream never satisfies (syncobj timeout every boot, independent of geometry).

**Architecture:** panvk runs the render pass as two CS streams on one CSG that execute concurrently and hand off on-GPU:
- **VERTEX_TILER (CS stream 0):** preamble → full IDVS SR file → `RUN_IDVS` → `FINISH_TILING` → `HEAP_OPERATION.vt_end` → `SYNC_ADD64 +1` to `syncobjs[VT]`.
- **FRAGMENT (CS stream 1):** preamble → `SYNC_WAIT64gt` on `syncobjs[VT]` → FBD/BBOX → `RUN_FRAGMENT` → `FINISH_FRAGMENT` → `SYNC_ADD64 +1` to `syncobjs[FRAG]`.
Both streams are written to their own ring + queue-interface page, both doorbells are rung, the host services VT `TILER_OOM`, then polls `syncobjs[FRAG]`. Reference: `docs/superpowers/research/mali-panvk-trace/panvk-draw.txt` lines 77–201 (VT) and 204–361 (FRAG).

**Tech Stack:** Rust (`#![no_std]` bare-metal AArch64), `src/drivers/mali/{csf.rs,graphics.rs}`; host tests in `tests/kernel_unit_tests.rs` (run with `cargo test-host`); bare-metal build `cargo check` (target `aarch64-unknown-none`). Hand-written Valhall VS already correct and frozen (`assets/mali/shaders/fullscreen_vs.valhallblob`).

## Global Constraints

- Bare-metal: no `std`, no alloc on the GPU submit path; CS words are built into caller-provided `&mut [u64]` slices.
- The proven-correct IDVS register file + RUN_IDVS encoding lives in `graphics.rs build_fullscreen_cs` (commit history up to `8f04f68`/`e1d9fd9`): `run_idvs(0, /*malloc*/true, /*frag_srt*/true)`, `TILER_FLAGS=0x430008`, the full SR set (SRTs, SPDs, TSD, BLEND, ZSD, DCD0/1/2, depth clamps, offsets, INDEX_COUNT=3, INSTANCE_COUNT=1, SCISSOR). The VT CS MUST use this exact set (NOT RUN_FULLSCREEN).
- Cross-queue sync uses the existing `CsBuilder::sync_add64(addr_reg, val_reg)` (csf.rs:331) and `sync_wait64(addr_reg, ref_reg)` (csf.rs:340).
- Do NOT edit `src/main.rs`, `src/drivers/vop2_rk3588.rs`, `src/kernel/python.rs`, `src/drivers/usb_xhci.rs`, `scripts/prepare_board_images.sh`.
- Work on `main`; path-scoped `git add`; don't push. Commit message trailer: `Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>`.
- One consolidated hardware flash at the end (user foots every flash) — everything must pass `cargo test-host` + `cargo check` before the flash.

---

## File Structure

- `src/drivers/mali/graphics.rs` — `build_vt_cs` (rewrite to RUN_IDVS + full SR file), `build_frag_cs` (complete the fragment pass + FINISH_FRAGMENT), the `VtCs`/`FragCs` param structs (extend with the IDVS SR fields), and `fullscreen_bo_to_color` (allocate the two subqueue contexts + syncobj slots, call both builders, hand both rings to the new submission).
- `src/drivers/mali/csf.rs` — `run_group_render(vt_words, frag_words, …)`: set up CS stream 0 (VT) and stream 1 (FRAG), each with its own ringbuf BO + QIF page; write both; kick both doorbells; service VT `TILER_OOM`; poll `syncobjs[FRAG]`. Factor the existing single-stream stream-setup/kick in `run_group_clear` (csf.rs:846) into a reusable per-stream helper.
- `tests/kernel_unit_tests.rs` — extend `mali_*` tests: VT CS invariants (RUN_IDVS opcode 0x06, TILER_FLAGS 0x430008, trailing SYNC_ADD64), FRAG CS invariants (leading SYNC_WAIT64 0x35, RUN_FRAGMENT, trailing SYNC_ADD64), and that `syncobjs[VT]` ≠ `syncobjs[FRAG]` slot addresses.

---

## Task 1: Rewrite `build_vt_cs` to RUN_IDVS + full IDVS SR file

**Files:**
- Modify: `src/drivers/mali/graphics.rs:412-493` (`VtCs` struct + `build_vt_cs`)
- Test: `tests/kernel_unit_tests.rs` (new `mali_build_vt_cs_run_idvs_sequence`)

**Interfaces:**
- Produces: `pub struct VtCs { vt_ctx_va, heap_set_ctx_va, tiler_ctx_va, syncobjs_vt_va, vs_pos_spd_gpu_va, fs_spd_gpu_va, tsd_gpu_va, blend_gpu_va, zsd_gpu_va, srt_gpu_va, dcd0, dcd1, dcd2, width, height: ... }` and `pub fn build_vt_cs(p: &VtCs, words: &mut [u64]) -> usize`.
- Consumes: the IDVS SR register constants already in graphics.rs (`IDVS_*_REG`), `csf::CsBuilder`, `run_idvs`, `sync_add64`.

- [ ] **Step 1: Write the failing test** in `tests/kernel_unit_tests.rs`:
```rust
#[test]
fn mali_build_vt_cs_run_idvs_sequence() {
    let p = mali::graphics::VtCs {
        vt_ctx_va: 0x11234000, heap_set_ctx_va: 0x11028000, tiler_ctx_va: 0x11027000,
        syncobjs_vt_va: 0x11233000, vs_pos_spd_gpu_va: 0x10FD4000, fs_spd_gpu_va: 0x1102B090,
        tsd_gpu_va: 0x10FD5000, blend_gpu_va: 0x1102B081, zsd_gpu_va: 0x1102C000,
        srt_gpu_va: 0x1102A004, dcd0: 0x81002B, dcd1: 0x1FFFF, dcd2: 0x1000,
        width: 1920, height: 2160,
    };
    let mut w = [0u64; 64];
    let n = mali::graphics::build_vt_cs(&p, &mut w);
    let words = &w[..n];
    // RUN_IDVS opcode 0x06 present; RUN_FULLSCREEN 0x08 absent.
    assert!(words.iter().any(|x| (x >> 56) as u8 == 0x06), "RUN_IDVS missing");
    assert!(!words.iter().any(|x| (x >> 56) as u8 == 0x08), "stale RUN_FULLSCREEN present");
    // malloc bit33 + frag_srt bit38 set on the RUN_IDVS word.
    let idvs = *words.iter().find(|x| (*x >> 56) as u8 == 0x06).unwrap();
    assert!(idvs & (1 << 33) != 0 && idvs & (1 << 38) != 0, "RUN_IDVS flags");
    // TILER_FLAGS = 0x430008 materialised (MOVE32 to reg 56).
    assert!(words.iter().any(|x| *x & 0xFFFF_FFFF == 0x0043_0008), "TILER_FLAGS");
    // Ends with SYNC_ADD64 (opcode 0x37) to hand off to FRAG.
    assert_eq!((words[n - 1] >> 56) as u8, 0x37, "trailing SYNC_ADD64");
}
```

- [ ] **Step 2: Run it, expect FAIL** (current `build_vt_cs` emits RUN_FULLSCREEN 0x08, no RUN_IDVS):
Run: `cargo test-host mali_build_vt_cs_run_idvs_sequence`
Expected: FAIL on "RUN_IDVS missing" / field mismatch (struct fields don't exist yet).

- [ ] **Step 3: Extend `VtCs`** to carry the full IDVS SR set (mirror the relevant fields of `FullscreenCs`): replace `dcd_va` with `vs_pos_spd_gpu_va, fs_spd_gpu_va, tsd_gpu_va, blend_gpu_va, zsd_gpu_va, srt_gpu_va, dcd0, dcd1, dcd2`, rename `syncobjs_va`→`syncobjs_vt_va`. Keep `vt_ctx_va, heap_set_ctx_va, tiler_ctx_va, width, height`.

- [ ] **Step 4: Rewrite `build_vt_cs` body** — preamble (subqueue ctx reg, SET_SB_ENTRY, HEAP_SET) unchanged, then port the **exact** IDVS SR sequence from `build_fullscreen_cs` (graphics.rs:253-323): `TILER_CTX`, `SRT_0`/`FRAGMENT_SRT`, `FAU_0`/`FAU_2`=0, `VERTEX_POS_SPD`/`VERTEX_VARY_SPD`=0/`FRAGMENT_SPD`, `TSD_0`, `BLEND_DESC`, `ZSD`, `TILER_FLAGS=0x430008`, `VARY_SIZE`=0, `DCD0/1/2`, depth clamps, `GLOBAL_ATTR_OFFSET`=0, `INDEX_COUNT`=3, `INSTANCE_COUNT`=1, offsets=0, `SCISSOR_BOX`; then `set_sb_entry`, `vt_start`, `endpt_idvs_tiler_fragment`, `run_idvs(0, true, true)`, `finish_tiling`, `vt_end_deferred(1<<ENDPOINT_SB_SLOT, DEFERRED_SYNC_SB_SLOT)`. **Replace** the old `run_fullscreen`/`SR_DCD_POINTER` lines. Then the handoff: `cb.mov(SR_SYNC_ADDR, p.syncobjs_vt_va); cb.mov(SR_SYNC_VAL, 1); cb.sync_add64(SR_SYNC_ADDR, SR_SYNC_VAL);`. Return `cb.len()`.

- [ ] **Step 5: Run test, expect PASS.** Run: `cargo test-host mali_build_vt_cs_run_idvs_sequence` → PASS. Then `cargo check` (bare-metal) → Finished.

- [ ] **Step 6: Commit** `git add src/drivers/mali/graphics.rs tests/kernel_unit_tests.rs && git commit` (message: "feat(mali): build_vt_cs uses RUN_IDVS + full SR file (two-subqueue prep)").

---

## Task 2: Complete `build_frag_cs` (fragment pass + FINISH_FRAGMENT + completion sync)

**Files:**
- Modify: `src/drivers/mali/graphics.rs:495-` (`FragCs` + `build_frag_cs`)
- Test: `tests/kernel_unit_tests.rs` (new `mali_build_frag_cs_sequence`)

**Interfaces:**
- Produces: `pub fn build_frag_cs(p: &FragCs, words: &mut [u64]) -> usize` emitting: preamble → `sync_wait64(vt_syncobj, ref=0-reg)` → FBD_POINTER(reg40) → BBOX_MIN/MAX(42/43) → `endpt_fragment()` → `run_fragment()` → `finish_fragment(...)` → `flush_cache2()` → `sync_add64(frag_syncobj, +1)`.

- [ ] **Step 1: Write failing test:**
```rust
#[test]
fn mali_build_frag_cs_sequence() {
    let p = mali::graphics::FragCs {
        frag_ctx_va: 0x11234100, heap_set_ctx_va: 0x11028000, fbd_va: 0x1102D000,
        vt_syncobj_va: 0x11233000, frag_syncobj_va: 0x11233040, width: 1920, height: 2160,
    };
    let mut w = [0u64; 64];
    let n = mali::graphics::build_frag_cs(&p, &mut w);
    let words = &w[..n];
    assert_eq!((words.iter().position(|x| (x >> 56) as u8 == 0x35)).is_some(), true, "SYNC_WAIT64 present");
    assert!(words.iter().any(|x| (x >> 56) as u8 == 0x07), "RUN_FRAGMENT (0x07) present");
    assert_eq!((words[n - 1] >> 56) as u8, 0x37, "trailing SYNC_ADD64");
    // SYNC_WAIT64 must come before RUN_FRAGMENT.
    let wpos = words.iter().position(|x| (x >> 56) as u8 == 0x35).unwrap();
    let fpos = words.iter().position(|x| (x >> 56) as u8 == 0x07).unwrap();
    assert!(wpos < fpos, "wait precedes fragment");
}
```

- [ ] **Step 2: Run, expect FAIL** (build_frag_cs incomplete/absent fragment+sync). Run: `cargo test-host mali_build_frag_cs_sequence`.

- [ ] **Step 3: Implement `build_frag_cs`** per the register-usage doc-comment at graphics.rs:516-521 and the FRAG sequence in `build_fullscreen_cs:372-387` (FBD_POINTER | FBD_POINTER_FLAGS_1RT, BBOX_MIN=0, BBOX_MAX=(h<<16)|w, `run_fragment`). Add: a zero reg for the SYNC_WAIT64 ref (`cb.mov(SR_SYNC_VAL, 0)`), `cb.mov(SR_SYNC_ADDR, p.vt_syncobj_va)`, `cb.sync_wait64(SR_SYNC_ADDR, SR_SYNC_VAL)` BEFORE the FBD regs; `finish_fragment`/`flush_cache2` if those helpers exist (add minimal `finish_fragment()` to csf.rs if missing — opcode per v10.xml `CS FINISH_FRAGMENT`); then `cb.mov(SR_SYNC_ADDR, p.frag_syncobj_va); cb.mov(SR_SYNC_VAL, 1); cb.sync_add64(SR_SYNC_ADDR, SR_SYNC_VAL)`.

- [ ] **Step 4: Run test → PASS; `cargo check` → Finished.**

- [ ] **Step 5: Commit** ("feat(mali): build_frag_cs fragment pass + cross-queue sync").

---

## REVISED APPROACH (2026-06-28, post-code-audit): SEQUENTIAL two-call, lower risk

After auditing `run_group_clear` (csf.rs:846, ~800 lines, FATAL-prone, single-stream)
and the call site `fullscreen_bo_to_color` (graphics.rs:1374, builds `FullscreenCs`@1805,
calls `run_group_clear`@2053), the LOWEST-RISK path is NOT a new concurrent `run_group_render`
(would need a 2nd QIF page in mali::init + CSG multi-stream config + threading a 2nd stream
through ~10 sites). Instead: **call the PROVEN `run_group_clear` UNCHANGED, twice, sequentially.**

This also fixes the suspected root cause directly: a single CS holding IDVS|Tiler|Fragment
(endpt 0x0E) appears unable to complete FINISH_TILING. Splitting endpoints per pass:
- **Call 1 (VT):** `build_vt_cs` with endpt **idvs|tiler (0x0C)** — RUN_IDVS, FINISH_TILING,
  vt_end, SYNC_ADD64 → syncobjs[slot0]. `run_group_clear(... vt_words, sync_bo@slot0,
  tiler_heap_chunk ...)` polls slot0.
- **Call 2 (FRAG):** `build_frag_cs` endpt **fragment (0x02)** — SYNC_WAIT64 on slot0
  (already =1 from call 1, persists; do NOT re-zero sync_bo between calls), RUN_FRAGMENT,
  SYNC_ADD64 → slot1. `run_group_clear(... frag_words, sync_bo_slot1_view, chunk=0 ...)`
  polls slot1. Build a slot-1 Bo view: `Bo { gpu_va: sync.gpu_va+64, cpu_va: sync.cpu_va+64,
  pa: sync.pa+64, len: 64 }` (SYNC64_STRIDE=64).

Required edits (concrete):
1. csf.rs: add `pub fn endpt_idvs_tiler(&mut self) { self.push((OP_ENDPT as u64)<<56 | 0x0C); }`.
2. graphics.rs build_vt_cs: replace `endpt_idvs_tiler_fragment()` with `endpt_idvs_tiler()`.
3. graphics.rs fullscreen_bo_to_color: sync_bo 64→128 B (2 slots); build VtCs+FragCs from the
   existing FullscreenCs fields + a 2nd subqueue-ctx (pack_subqueue_context) for FRAG; map the
   shader BOs exec; call run_group_clear twice as above; keep all post-stall dumps after call 2.
OPEN RISK (flash-only): does the tiler/CSG state survive call-1's exit + call-2's fresh CSG
START+TERMINATE so RUN_FRAGMENT can read the polygon list? Heap/TilerContext BOs persist
(caller-allocated); FW tiler-context continuity is the unknown. If call 2 faults TILE_RANGE
or renders nothing, fall back to the concurrent two-stream model (original Task 3 below).

## Task 3 (FALLBACK if sequential fails): Two-stream submission `run_group_render` in csf.rs

**Files:**
- Modify: `src/drivers/mali/csf.rs:846-` (factor stream-setup from `run_group_clear`; add `run_group_render`)

**Interfaces:**
- Consumes: `build_vt_cs`/`build_frag_cs` outputs (two `&[u64]`), the VT+FRAG ring BOs, QIF pages, `syncobjs[FRAG]` VA.
- Produces: `pub fn run_group_render(base, glb_iface, vt: &CsStreamSubmit, frag: &CsStreamSubmit, vt_chunk_va, frag_syncobj_cpu_va, uart) -> Result<(), MaliError>` where `CsStreamSubmit { cs_words, ring_bo, iface_bo, ring, cs_idx }`.

- [ ] **Step 1:** Factor the per-stream setup currently inlined in `run_group_clear` (program `CS_IN_RINGBUF_BASE/SIZE/INPUT/OUTPUT`, `CS_IN_CONFIG`, write CS to ring, publish insert) into `fn configure_and_load_stream(csg_ctrl, cs_idx, stream_stride, submit, uart)`. No behavior change for stream 0 — re-run existing `run_group_clear` tests (none host-side; verify via `cargo check`).

- [ ] **Step 2:** Implement `run_group_render`: call `configure_and_load_stream` for `cs_idx=0` (VT) and `cs_idx=1` (FRAG); set `CSG_IN_DOORBELL_REQ` bits `(1<<0)|(1<<1)`; ring global doorbell once. Then enter a poll loop that (a) services VT `TILER_OOM` on stream 0 (reuse the existing OOM responder, parameterized by `cs_idx`), and (b) breaks when `*(frag_syncobj_cpu_va as *const u64) > 0` (FRAG completion) or on timeout. Keep the existing fault/diag dumps.

- [ ] **Step 3:** `cargo check` (bare-metal) → Finished. Add a host test `mali_csstreamsubmit_two_distinct_idx` asserting VT `cs_idx=0` ≠ FRAG `cs_idx=1` and the doorbell mask is `0b11` (pure helper if the mask calc is factored out).

- [ ] **Step 4: Commit** ("feat(mali): run_group_render submits VT+FRAG subqueues concurrently").

---

## Task 4: Wire `fullscreen_bo_to_color` to the two-subqueue path

**Files:**
- Modify: `src/drivers/mali/graphics.rs` (`fullscreen_bo_to_color` / the render entry that currently builds `FullscreenCs` + calls `run_group_clear`)

**Interfaces:**
- Consumes: `build_vt_cs`, `build_frag_cs`, `run_group_render`.

- [ ] **Step 1:** Allocate a second CS ring BO + QIF page for the FRAG stream (mirror the VT ring allocation). Allocate two subqueue-context BOs (VT, FRAG) via `pack_subqueue_context`. Allocate the syncobj array with two 64-byte slots: `syncobjs[0]`=VT, `syncobjs[1]`=FRAG (`SYNC64_STRIDE=64`).
- [ ] **Step 2:** Build `VtCs` (all SR fields from the existing `FullscreenCs` packing) → `build_vt_cs`; build `FragCs` → `build_frag_cs`.
- [ ] **Step 3:** Map all BOs (existing `map_bos` + exec mapping for the shader BOs). Call `run_group_render` with both streams + `syncobjs[FRAG]` CPU VA. Keep all existing post-stall dumps (TilerContext, chunk, geom_buf).
- [ ] **Step 4:** `cargo test-host` (all mali tests) → PASS; `cargo check` → Finished; `cargo fmt`.
- [ ] **Step 5: Commit** ("feat(mali): fullscreen clear uses two-subqueue submission").

---

## Task 5: Verify + hardware flash (single consolidated boot)

- [ ] `cargo test-host` full suite green; `cargo check` clean; `cargo fmt --check`.
- [ ] Hand the user ONE commit range to flash. Expected on `gpu fullscreen-clear 0xff0000`:
  - VT stream: `RUN_IDVS` → `FINISH_TILING` completes (Completed top != bottom, chunk non-zero past +0x40) → `SYNC_ADD64` raises `syncobjs[VT]`.
  - FRAG stream: `SYNC_WAIT64` unblocks → `RUN_FRAGMENT` → `syncobjs[FRAG]` raised → host poll returns OK → **red pixels at `0xE0000000`.**
- [ ] If it still stalls: capture which syncobj advanced (`syncobjs[VT]` vs `[FRAG]`) — that pinpoints whether the tiler (VT) or the fragment hands off. Secondary fixes staged: `cull_zero_area`, second-OOM servicing for a full-screen polygon list.

## Self-Review notes
- Spec coverage: Tasks 1–4 cover the VT CS (RUN_IDVS), FRAG CS (RUN_FRAGMENT), concurrent submission, and the entry wiring; Task 5 verifies. The cross-queue sync uses existing `sync_add64`/`sync_wait64`.
- Type consistency: `VtCs.syncobjs_vt_va` / `FragCs.{vt_syncobj_va,frag_syncobj_va}` must reference the SAME two syncobj slots allocated in Task 4 (VT=slot0, FRAG=slot1).
- Risk: `finish_fragment` helper may not exist in csf.rs — Task 2 adds it if missing (verify opcode against `src/panfrost/genxml/v10.xml` `CS FINISH_FRAGMENT`).
