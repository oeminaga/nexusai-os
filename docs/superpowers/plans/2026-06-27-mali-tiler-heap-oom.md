# Mali-G610 FW-managed tiler heap + TILER_OOM — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Make `gpu fullscreen-clear 0xRRGGBB` write color to VOP2 (`0xE0000000`) by giving the tiler a heap it accepts — clearing the on-silicon `DATA_INVALID_FAULT (0x58)` on the tiler context.

**Architecture:** The CSF tiler heap is FW-managed: a **zeroed** 32-byte heap context + chunks the FW pulls on demand via a **TILER_OOM** CS exception handler. We replace the hand-packed v10 "Tiler Heap" descriptor (which the HW rejected) with the correct zeroed-context + chunk-provision mechanism, and wire `geom_buf` into the tiler context.

**Tech Stack:** Rust `no_std` AArch64 kernel; Mali CSF; descriptor packers generated from `v10.xml`; grounding from panthor + panvk via the gitlab API.

## Why (hardware-grounded)

On-silicon 2026-06-27 the tiler-backed RUN_FULLSCREEN faulted `DIAG_CS_FAULT=0x58 = DATA_INVALID_FAULT`, `FAULT_INFO=tiler_ctx`, no MMU fault. Root cause: we packed the 32-byte heap context as a v10 "Tiler Heap" descriptor (`Type=Buffer`…) but panthor `panthor_heap_create` **`memset`s it to 0**; the heap is FW-managed (zeroed context + separate first chunk + TILER_OOM growth). Full diagnosis: spec `docs/superpowers/specs/2026-06-27-mali-tiler-heap-oom-design.md` + memory `mali_run_fullscreen_opcode_phantom_2026_06_26.md`.

## Global Constraints

- Work on `main`. PATH-SCOPED `git add` only. NEVER edit `src/main.rs`, `src/drivers/vop2_rk3588.rs`, `src/kernel/python.rs`, `src/drivers/usb_xhci.rs`, `scripts/prepare_board_images.sh`.
- Descriptor layouts from the generator (`make mali-genxml`); never hand-transcribe offsets. Don't hand-edit `src/drivers/mali/genxml_v10.rs`.
- Ground every CSF value against CURRENT mesa/panthor via the gitlab API (HTML is Anubis-walled, the API is not): `API=https://gitlab.freedesktop.org/api/v4/projects/176/repository`; list `curl "$API/tree?path=<dir>&ref=main&per_page=100"`; fetch `curl "$API/files/<url-encoded-path>/raw?ref=main"`. panthor (Linux): `curl https://raw.githubusercontent.com/torvalds/linux/master/drivers/gpu/drm/panthor/<f>`.
- `cargo fmt -- <explicit paths>`. Host tests `cargo test-host`; bare-metal `cargo check --target aarch64-unknown-none --no-default-features`.
- Build: `NEXUSAI_FS_KEY_SEED_PATH=.state/fs_key_seed.bin NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac make kernel-bin BOARD_FEATURE=board-orangepi-5b,single_core,mali-csf` then `python3 tools/rk3588_make_sdimage.py .state/rk3588-boot/nexusai-5b-skel.img .state/kernel.bin .state/rk3588-boot/nexusai-5b.img`. Flash: `sudo dd if=.state/rk3588-boot/nexusai-5b.img of=/dev/rdiskN bs=1m`.
- Commit messages end with: `Co-Authored-By: Claude Sonnet 4.6 <noreply@anthropic.com>`.

## Established facts (do not re-derive)

- panthor `panthor_heap_create` (panthor_heap.c): allocs chunks (64-byte header `u64 next=(next_gpuva&~0xFFF)|(chunk_size>>12)`, last `next=0`), **zeroes** the 32-byte heap context, returns `heap_ctx_gpu_va` + `first_chunk_gpu_va`; no FW command at create.
- panvk `panvk_tiler_heap` (panvk_queue.h): `{uint32_t chunk_size; panvk_priv_mem desc; panvk_priv_mem oom_fbd; struct{uint32_t handle; uint64_t dev_addr;} context;}`.
- subqueue ctx (panvk_cmd_buffer.h:154-155): `render.tiler_heap`→tiler-ctx **Heap@word6**; `render.geom_buf`→tiler-ctx **Scratch@word8**.
- `issue_fragment_jobs` registers `MALI_CS_EXCEPTION_TYPE_TILER_OOM` via `cs_set_exception_handler` before fragment work, disables after; `setup_tiler_oom_ctx` builds the OOM context.
- Exception codes (panthor_device.h): `0x58 DATA_INVALID, 0x59 TILE_RANGE, 0x5a ADDR_RANGE`.
- Already in tree: `tiler::{select_hierarchy_mask, pack_chunk_header, pack_heap_context, pack_tiler_context, CHUNK_SIZE_BYTES, TILER_CONTEXT_SIZE}`; `pack_fullscreen_dcd`; `build_fullscreen_cs`; the wired `fullscreen_bo_to_color`; generated genxml packers; `gpu fullscreen-clear` CLI verb.

---

### Task 1: Grounding spike — resolve the heap/OOM mechanism (decides A vs B)

**Files:** Create: `docs/superpowers/research/2026-06-27-mali-tiler-oom-grounding.md` (notes only; no code).

**Deliverable:** a committed grounding note answering each question with file:line citations, and a GO decision: **A (minimal one-chunk, no OOM handler)** or **B (full TILER_OOM handler)**.

- [ ] **Step 1:** Resolve **Heap@word6 source** — find where `render.tiler_heap` (subqueue ctx) is assigned and from what (`device->tiler_heap.context.dev_addr` zeroed-context, vs `.desc`). Search current mesa csf: `panvk_vX_cmd_buffer.c`, `panvk_vX_queue.c`/`panvk_queue.c`, and the per-queue/subqueue-context init. Record the answer.
- [ ] **Step 2:** Read how `device->tiler_heap` (`.desc`, `.oom_fbd`, `.context`) is built — the `TILER_HEAP_CREATE` kmod call + any `desc`/`oom_fbd` packing (search `panvk_vX_device.c` / a `panvk_*tiler*` init fn, and `panvk_kmod`/`pan_kmod` heap create). Record what `desc` and `oom_fbd` contain and their sizes.
- [ ] **Step 3:** Resolve **geom_buf** — its size/content and where it's allocated (Scratch@word8 target).
- [ ] **Step 4:** Extract the **TILER_OOM handler ABI**: `MALI_CS_EXCEPTION_TYPE_TILER_OOM` value; the `CS SET_EXCEPTION_HANDLER` encoding (`cs_set_exception_handler` in cs_builder.h + the genxml `CS SET_EXCEPTION_HANDLER` struct); what `setup_tiler_oom_ctx` writes; the handler CS program's input regs (requested chunk / current state) and output (new chunk VA) and how it resumes. Read `issue_fragment_jobs`, `setup_tiler_oom_ctx`, `calc_tiler_oom_handler_idx`, and the handler-emit function in `panvk_vX_cmd_draw.c` (+ any `panvk_vX_tiler_oom`/`precomp`).
- [ ] **Step 5:** DECISION: if the FW can bin one fullscreen primitive from a pre-provided single chunk WITHOUT raising OOM (e.g. the zeroed context + a chunk reachable some documented way), choose **A**. Otherwise choose **B**. Commit the note (`git add docs/superpowers/research/2026-06-27-mali-tiler-oom-grounding.md`).

> Tasks 2-3 are common to A and B. Tasks 4-6 are the **B** path; if Step 5 chose **A**, replace Tasks 4-6 with the single "provide one chunk, no handler" task the grounding note specifies (the controller updates the plan from the note before continuing).

### Task 2: Zero/correct the heap context + wire geom_buf

**Files:** Modify `src/drivers/mali/tiler.rs`, `src/drivers/mali/graphics.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1:** Per Task 1 finding: change `tiler::pack_heap_context` so the 32-byte heap context matches the reference — if Heap@word6 is the kernel's zeroed context, make it **zero** the BO (drop the v10 Tiler-Heap `Type=Buffer`/Base/Bottom/Top packing); if it is `desc`, fix to the grounded field values. Write the failing test first (assert the 32 bytes are all-zero for the zeroed-context case), run it red, implement, run green.
- [ ] **Step 2:** Allocate a `geom_buf` BO (size from Task 1 Step 3) in `fullscreen_bo_to_color`, map it into AS1, and set tiler-ctx **Scratch@word8 = geom_buf.gpu_va** (extend `tiler::pack_tiler_context` to take `geom_buf_gpu_va`, or set the field). Update the `pack_tiler_context` test to assert Scratch@word8 == geom_buf VA.
- [ ] **Step 3:** `cargo fmt -- <paths>`, `cargo test-host`, `cargo check --target aarch64-unknown-none --no-default-features`. Commit.

### Task 3: Chunk pool + first-chunk wiring

**Files:** Modify `src/drivers/mali/tiler.rs`, `src/drivers/mali/graphics.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1:** Allocate a small pool of `CHUNK_SIZE_BYTES` chunks (start with 1-2; one fullscreen primitive needs little) in `fullscreen_bo_to_color`, each with its 64-byte header packed (`pack_chunk_header`; single chunk `next=0`), mapped into AS1. Per Task 1: convey `first_chunk_gpu_va` to wherever the reference puts it (the OOM handler state for B, or the documented field for A).
- [ ] **Step 2:** Host-test the chunk-pool header packing (already have `pack_chunk_header` tests; add a 2-chunk linked-list test if the pool links them). `cargo test-host` + bare-metal check. Commit.

### Task 4 (path B): SET_EXCEPTION_HANDLER CS opcode + TILER_OOM constant

**Files:** Modify `src/drivers/mali/csf.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1:** Add `cs.set_exception_handler(exc_type: u8, addr_reg: u8, len_reg: u8)` emitting the grounded `CS SET_EXCEPTION_HANDLER` encoding (opcode `SET_EXCEPTION_HANDLER`=25/0x19 per current v10.xml — confirm), and the `MALI_CS_EXCEPTION_TYPE_TILER_OOM` constant (from Task 1 Step 4). Failing test asserting the exact encoding, then implement, then green. `cargo fmt`, commit.

### Task 5 (path B): TILER_OOM handler CS program

**Files:** Modify `src/drivers/mali/graphics.rs` (or new `src/drivers/mali/tiler_oom.rs`); Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1:** Build the OOM handler CS program per the Task 1 ABI: on TILER_OOM, hand the tiler the next pool chunk VA (in the expected register) and resume. Emit it into a dedicated handler BO. Host-test the handler CS encoding (opcodes + operands) against the grounded ABI. `cargo fmt`, `cargo test-host`, bare-metal check. Commit.

### Task 6 (path B): Wire the OOM handler into the fullscreen path

**Files:** Modify `src/drivers/mali/graphics.rs`; Test (compile-only for the cfg path).

- [ ] **Step 1:** In `fullscreen_bo_to_color`/`build_fullscreen_cs`: allocate the handler BO + `oom_fbd` (per Task 1) + chunk pool, map all into AS1, and emit `set_exception_handler(TILER_OOM, handler_addr_reg, handler_len_reg)` before RUN_FULLSCREEN (and clear it after, per `issue_fragment_jobs`). Add page-table-walk diagnostics for the new BOs and a dump of the handler registration.
- [ ] **Step 2:** `cargo check --target aarch64-unknown-none --no-default-features` (the gate) + `cargo test-host`. Commit.

### Task 7: Build, flash, hardware-verify

- [ ] **Step 1:** Build + pack the image (Global Constraints).
- [ ] **Step 2:** Hand to the user to flash + run `gpu fullscreen-clear 0xff0000`; capture the boot log.
- [ ] **Step 3:** Triage: pixels-change = done; else decode the new `DIAG_CS_FAULT`/exception vs the panthor table and the fault info, identify the next layer (chunk addressing, OOM handler ABI, geom_buf size), make ONE grounded change, re-iterate. Update memory + ledger each boot.

---

## Self-review notes

- **Grounding-first:** Task 1 is an explicit spike that resolves the A/B fork and the OOM ABI with file:line citations — the rest of the plan is conditioned on it (the controller updates Tasks 4-6 from the note if A is chosen). This is deliberate for a walled-reference driver bring-up; the alternative (guessing the OOM ABI to write fully-concrete tasks now) would violate the project's no-guess rule.
- **Risk:** the TILER_OOM handler CS ABI (Tasks 4-5) is the highest-uncertainty area; Task 1 Step 4 must extract it concretely before those tasks. If it cannot be grounded, STOP and escalate rather than guess.
- **Type consistency:** reuses the existing `tiler::*` + `pack_fullscreen_dcd` + `build_fullscreen_cs` interfaces; new params (`geom_buf_gpu_va`, handler regs) are introduced in the task that defines them.
- **Diagnostic-driven:** Task 7 keeps the one-grounded-change-per-boot loop that has been working.
