# Mali-G610 faithful panvk render-pass port — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Give the GPU a panvk-faithful render-pass structure — a per-subqueue context BO in CS reg r90:r91, a root-CS preamble, and two concurrent CS streams (VERTEX_TILER + FRAGMENT) that hand off via an on-GPU sync-object array — so `RUN_FULLSCREEN` finally generates geometry and the first pixel lands at VOP2 `0xE0000000`.

**Architecture:** Keep the proven CPU-packed descriptors (tiler ctx, FBD, DCD), the heap desc + zeroed heap-set context + host-polled TILER_OOM responder, and FLUSH_CACHE2. ADD the missing panvk machinery: subqueue context BOs (VT+FRAG) loaded into r90:r91, a persistent root preamble (SET_SB_ENTRY + HEAP_SET), two CS streams bound to CSG slots 0/1, and the VT→FRAG sync handoff (SYNC_ADD64 / SYNC_WAIT64 on a syncobj array).

**Tech Stack:** Rust `no_std` AArch64 kernel; Mali CSF v10; descriptor packers generated from `v10.xml`; grounding via the gitlab API.

## Global Constraints

- Work on `main`. PATH-SCOPED `git add` only. NEVER edit `src/main.rs`, `src/drivers/vop2_rk3588.rs`, `src/kernel/python.rs`, `src/drivers/usb_xhci.rs`.
- Ground every CSF value against CURRENT mesa via the gitlab API (HTML walled, API open): `API=https://gitlab.freedesktop.org/api/v4/projects/176/repository`; fetch `curl -s "$API/files/<url-enc-path>/raw?ref=main"`. panthor: `curl -s https://raw.githubusercontent.com/torvalds/linux/master/drivers/gpu/drm/panthor/<f>`.
- `cargo fmt -- <explicit paths>`; host tests `cargo test-host`; bare-metal `cargo check --target aarch64-unknown-none --no-default-features --features mali-csf`.
- Build+flash: `NEXUSAI_FS_KEY_SEED_PATH=.state/fs_key_seed.bin NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac make kernel-bin BOARD_FEATURE=board-orangepi-5b,single_core,mali-csf` then `python3 tools/rk3588_make_sdimage.py .state/rk3588-boot/nexusai-5b-skel.img .state/kernel.bin .state/rk3588-boot/nexusai-5b.img`; flash `sudo dd if=.state/rk3588-boot/nexusai-5b.img of=/dev/rdiskN bs=1m`.
- Commit messages end with: `Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>`.

## Established facts (do not re-derive)

- panvk_cs_subqueue_context (v10 offsets): `syncobjs`@0(u64), `iter_sb`@8(u32), `last_error`@12, `reg_dump_addr`@16(u64), `render.desc_ringbuf`@24(24B), `render.tiler_heap`@48(u64=TILER_HEAP desc VA), `render.geom_buf`@56(u64). Context VA → CS reg pair **r90:r91** (`PANVK_CS_REG_SUBQUEUE_CTX_START=90`).
- sync array: `panvk_cs_sync64{u64 seqno; u32 error; u32 pad}` (16B, slot-stride 64). VT=slot0, FRAG=slot1.
- Root preamble per subqueue: `MOVE64 r90 ← ctx_va`; `SET_SB_ENTRY{ep=3, other=0}`; (VT+FRAG) `MOVE64 r66 ← heap_ctx_va` + `HEAP_SET r66`.
- v10 encodings: SYNC_WAIT64 op=0x35 (ErrorReject@0, Condition@28[GREATER=1], Data/ref-reg@32, Address/base-reg@40, Opcode@56); SYNC_ADD64 op=0x33 already in tree; LOAD_MULTIPLE op=0x14 (Offset@0:16, Mask@16:16, Address@40:8, BaseReg@48:8); STORE_MULTIPLE op=0x15 (same layout); FLUSH_CACHE2 op=0x24, SET_SB_ENTRY op=0x17, HEAP_SET op=0x30, HEAP_OPERATION op=0x31 — all in tree.
- Already in tree (keep): `tiler::pack_*`, `pack_fullscreen_dcd`, the heap desc + heap_set_ctx + OOM responder, `build_fullscreen_cs`, FLUSH_CACHE2, CSG endpoint masks (shader_present/popcount), `gpu fullscreen-clear` CLI verb, the post-stall dumps.
- Sync handoff (simplified one-shot): init `syncobjs[VT].seqno = 0`; VT `SYNC_ADD64 +1` → 1; FRAG `SYNC_WAIT64(GREATER, ref=0, syncobjs[VT])` passes when seqno>0. (panvk inits seqno=1 + ref via progress_seqno; the 0/0 scheme is the faithful-equivalent for a single pass.)

---

### Task 1: SYNC_WAIT64 (+ subqueue-ctx register const) in CsBuilder

**Files:** Modify `src/drivers/mali/csf.rs`; Test `tests/kernel_unit_tests.rs`.

**Interfaces:**
- Produces: `csf::CsBuilder::sync_wait64(&mut self, addr_reg: u8, ref_reg: u8)` (cond=GREATER, error_reject=0); `csf::OP_SYNC_WAIT64 = 0x35`; `csf::SUBQUEUE_CTX_REG = 90`.

- [ ] **Step 1:** Add `pub const OP_SYNC_WAIT64: u8 = 0x35;` and `pub const SUBQUEUE_CTX_REG: u8 = 90;` near the other opcode consts.
- [ ] **Step 2:** Write the failing host test `csf_sync_wait64_encoding`:

```rust
#[test]
fn csf_sync_wait64_encoding() {
    use mali::csf;
    let mut words = [0u64; 1];
    let mut cb = csf::CsBuilder::new(&mut words);
    cb.sync_wait64(48, 50); // addr in r48:r49, ref value in r50
    // SYNC_WAIT64: opcode 0x35, Condition GREATER(1)@28, Data(ref)@32=50, Address(base)@40=48.
    assert_eq!(words[0] >> 56, 0x35, "opcode=SYNC_WAIT64");
    assert_eq!((words[0] >> 40) & 0xFF, 48, "Address base reg=48");
    assert_eq!((words[0] >> 32) & 0xFF, 50, "Data ref reg=50");
    assert_eq!((words[0] >> 28) & 0xF, 1, "Condition=GREATER(1)");
    assert_eq!(words[0] & 0x1, 0, "Error Reject=0");
}
```

- [ ] **Step 3:** Run it red: `cargo test-host csf_sync_wait64_encoding` → FAIL (no `sync_wait64`).
- [ ] **Step 4:** Implement:

```rust
/// SYNC_WAIT64 (opcode 0x35): block the CS until the u64 at [addr_reg:addr_reg+1] is GREATER
/// than the value in ref_reg. v10.xml CS SYNC_WAIT64: Error Reject@0, Condition@28 (GREATER=1),
/// Data(ref reg)@32, Address(base reg)@40, Opcode@56. Synchronous (no scoreboard fields).
pub fn sync_wait64(&mut self, addr_reg: u8, ref_reg: u8) {
    const COND_GREATER: u64 = 1;
    self.push(
        ((OP_SYNC_WAIT64 as u64) << 56)
            | ((addr_reg as u64) << 40)
            | ((ref_reg as u64) << 32)
            | (COND_GREATER << 28),
    );
}
```

- [ ] **Step 5:** Run green: `cargo test-host csf_sync_wait64_encoding` → PASS. `cargo fmt -- src/drivers/mali/csf.rs tests/kernel_unit_tests.rs`. `cargo check --target aarch64-unknown-none --no-default-features --features mali-csf`. Commit.

---

### Task 2: Subqueue-context BO builder + sync-object array

**Files:** Modify `src/drivers/mali/graphics.rs` (or new `src/drivers/mali/subqueue.rs`); Test `tests/kernel_unit_tests.rs`.

**Interfaces:**
- Produces: `pub const SUBQUEUE_CTX_SIZE: usize = 192;` `pub fn pack_subqueue_context(syncobjs_va: u64, tiler_heap_desc_va: u64, geom_buf_encoded: u64, out: &mut [u8])` — writes syncobjs@0, iter_sb@8=3 (SB_ITER(0)), tiler_heap@48, geom_buf@56, rest 0. `pub const SYNC64_STRIDE: usize = 64;` (per-subqueue slot stride in the sync array).

- [ ] **Step 1:** Write the failing test `mali_pack_subqueue_context_layout`:

```rust
#[test]
fn mali_pack_subqueue_context_layout() {
    let mut buf = [0u8; 192];
    mali_graphics::pack_subqueue_context(0xAAAA_0000, 0xBBBB_0000, 0xBBBB_1010, &mut buf);
    assert_eq!(u64::from_le_bytes(buf[0..8].try_into().unwrap()), 0xAAAA_0000, "syncobjs@0");
    assert_eq!(u32::from_le_bytes(buf[8..12].try_into().unwrap()), 3, "iter_sb@8 = SB_ITER(0)=3");
    assert_eq!(u64::from_le_bytes(buf[48..56].try_into().unwrap()), 0xBBBB_0000, "render.tiler_heap@48");
    assert_eq!(u64::from_le_bytes(buf[56..64].try_into().unwrap()), 0xBBBB_1010, "render.geom_buf@56");
}
```

- [ ] **Step 2:** Run red. **Step 3:** Implement `pack_subqueue_context` (zero the 192 bytes; write the four fields at their offsets; `iter_sb=3`). Add `SUBQUEUE_CTX_SIZE=192`, `SYNC64_STRIDE=64`. **Step 4:** Run green. **Step 5:** `cargo fmt`, bare-metal check, commit.

---

### Task 3: VERTEX_TILER CS builder (root preamble + tiler pass + SYNC_ADD64)

**Files:** Modify `src/drivers/mali/graphics.rs`; Test `tests/kernel_unit_tests.rs`.

**Interfaces:**
- Consumes: Task 1 `sync_wait64`/consts; `csf::CsBuilder` existing ops (`mov`, `set_sb_entry`, `heap_set`, `vt_start`, `endpt_idvs_tiler_fragment`, `run_fullscreen`, `vt_end_deferred`, `finish_tiling`, `sync_add64`); `tiler::ENDPOINT_SB_SLOT`.
- Produces: `pub struct VtCs { vt_ctx_va, heap_set_ctx_va, tiler_ctx_va, dcd_va, syncobjs_va, width, height }` and `pub fn build_vt_cs(p: &VtCs, words: &mut [u64]) -> usize`.

- [ ] **Step 1:** Write the failing test asserting the VT root preamble at words [0..4]: `[0]=MOVE64 r90 ← vt_ctx` (`words[0]>>56==0x01 && (words[0]>>48)&0xFF==90`), `[1]` (high half of the r90:r91 MOVE — if `cb.mov` emits MOVE48 only for ≤48-bit, then r91 is 0 from the move; assert the MOVE48 form: `(words[0]>>48)&0xFF==90` and bits[47:0]=vt_ctx), `[2]=SET_SB_ENTRY 0x17` , `[3]=MOVE r66 ← heap_set_ctx`, `[4]=HEAP_SET r66` (`words[4]>>56==0x30`). Then assert the SYNC_ADD64 tail signals `syncobjs` (slot 0): the last instruction is `SYNC_ADD64` (`>>56==0x33`).
  > NOTE: confirm whether r90:r91 needs a full 64-bit load (two MOVE32) — ground `cs_move64_to` for a >32-bit ctx VA; tiler heap/ctx VAs are ~0x11xxxxxx (fits 48 bits → single MOVE48, r91 stays 0 which is correct for a <4 GiB VA). Use `cb.mov(90, vt_ctx_va)`.
- [ ] **Step 2:** Run red. **Step 3:** Implement `build_vt_cs`: emit root preamble (`mov(90,vt_ctx)`, `set_sb_entry(3,0)`, `mov(66,heap_set_ctx)`, `heap_set(66)`); then the tiler pass (reuse the body of `build_fullscreen_cs` up to FINISH_TILING: `mov(40,tiler_ctx)`, `mov32(56,flags)`, scissor, `mov(44,dcd)`, `set_sb_entry`(already in preamble — do NOT repeat), `vt_start`, `endpt_idvs_tiler_fragment`, `run_fullscreen(0,44)`, `vt_end_deferred(1<<ENDPOINT_SB_SLOT, DEFERRED_SYNC)`, `finish_tiling`); then `mov(48, syncobjs_va)`, `mov(50,1)`, `sync_add64(48,50)`. **Step 4:** Run green. **Step 5:** fmt, bare-metal, commit.

---

### Task 4: FRAGMENT CS builder (root preamble + SYNC_WAIT64 + fragment + FLUSH_CACHE2 + completion SYNC_ADD64)

**Files:** Modify `src/drivers/mali/graphics.rs`; Test `tests/kernel_unit_tests.rs`.

**Interfaces:**
- Consumes: Task 1 `sync_wait64`; existing `mov/mov32/endpt_fragment/run_fragment/finish_fragment/flush_cache2/sync_add64/wait`.
- Produces: `pub struct FragCs { frag_ctx_va, heap_set_ctx_va, fbd_va, vt_syncobj_va, frag_syncobj_va, width, height }` and `pub fn build_frag_cs(p: &FragCs, words: &mut [u64]) -> usize`.

- [ ] **Step 1:** Write the failing test: root preamble (`MOVE r90 ← frag_ctx`, `SET_SB_ENTRY`, `MOVE r66 ← heap_set_ctx`, `HEAP_SET`), then `MOVE r48 ← vt_syncobj_va`, `MOVE r50 ← 0` (ref), `SYNC_WAIT64 r48,r50` (`>>56==0x35`), then `MOVE r40 ← fbd|flags`, BBOX MOV32s, `ENDPT fragment (0x02)`, `RUN_FRAGMENT (0x07)`, `FLUSH_CACHE2 (0x24)`, and the completion `SYNC_ADD64` to `frag_syncobj_va`.
- [ ] **Step 2:** Run red. **Step 3:** Implement `build_frag_cs` per that sequence (`mov(90,frag_ctx)`, `set_sb_entry(3,0)`, `mov(66,heap_set_ctx)`, `heap_set(66)`, `mov(48,vt_syncobj_va)`, `mov(50,0)`, `sync_wait64(48,50)`, `mov(40,fbd|FBD_POINTER_FLAGS_1RT)`, `mov32(42,0)`, `mov32(43,bbox_max)`, `endpt_fragment()`, `run_fragment()`, `mov(52,0)`+`flush_cache2(1,1,52,2)`+`wait(1<<2)`, `mov(48,frag_syncobj_va)`, `mov(50,1)`, `sync_add64(48,50)`, `error_barrier()`). **Step 4:** green. **Step 5:** fmt, bare-metal, commit.

---

### Task 5: Two-stream CSG submission (`run_group_render`)

**Files:** Modify `src/drivers/mali/csf.rs`; Test (bare-metal compile only — `#[cfg(target_os="none")]`).

**Interfaces:**
- Consumes: VT+FRAG CS word slices; the per-stream BOs.
- Produces: `pub fn run_group_render(base, as_id, vt_ring/in/out, frag_ring/in/out, suspend, protm, vt_words, frag_words, tiler_heap_chunk_gpu_va, frag_syncobj_va, uart) -> Result<(), MaliError>`.

- [ ] **Step 1 (grounding):** From panthor `panthor_fw.h`/`panthor_sched.c` confirm the CS-stream-slot layout in the CSG (cs_in/cs_out per stream = `cs_in_va + stream_idx*stream_stride`; the per-stream ringbuf input/output QIF pages). Record offsets in a comment. (`stream_stride` observed = 0x0C; `stream_num`=8.)
- [ ] **Step 2:** Implement `run_group_render` by generalizing `run_group_clear`: program CS slot 0 (VT) and CS slot 1 (FRAG) — each with its ringbuf base/size + QIF input/output page + `CS_IN_REQ` STATE_START — bind both to the CSG, ring both CS doorbells (+ the CSG/global doorbell), then poll: service TILER_OOM on the VT stream (existing responder logic, watching VT's `cs_out`), and wait the host completion on `frag_syncobj_va` (poll the FRAG syncobj seqno≥1). On timeout, dump both streams' extract + the syncobj array.
- [ ] **Step 3:** `cargo check --target aarch64-unknown-none --no-default-features --features mali-csf`. Commit. (No host test; this is MMIO-gated. Keep the logic minimal and mirror `run_group_clear`.)

---

### Task 6: Wire `fullscreen_bo_to_color` to the two-subqueue path + flash

**Files:** Modify `src/drivers/mali/graphics.rs`.

- [ ] **Step 1:** Allocate + map (AS1) the new BOs: `syncobjs_bo` (128 B, zeroed → seqno 0), `vt_ctx_bo` + `frag_ctx_bo` (192 B each), two extra ring/in/out BO sets for the FRAG stream (VT reuses the existing ring set). Pack the two subqueue contexts via `pack_subqueue_context(syncobjs_va, heap_desc_va, geom_buf_encoded, ...)` (VT and FRAG identical content for MVP). Add all to the `bos` mapping list + PTW diagnostics.
- [ ] **Step 2:** Build `vt_words` via `build_vt_cs` and `frag_words` via `build_frag_cs` (syncobjs slot0 = syncobjs_va; FRAG waits syncobjs_va (VT slot0), signals syncobjs_va+SYNC64_STRIDE (FRAG slot1)). Call `csf::run_group_render(...)`. Keep the post-stall dumps (now per-stream + the syncobj array).
- [ ] **Step 3:** `cargo fmt`, `cargo test-host mali_`, `cargo check` (default + mali-csf). Commit.
- [ ] **Step 4:** Hand to the user: build + pack + flash + `gpu fullscreen-clear 0xff0000`. Triage: geom_buf non-zero → tiler generated geometry (subqueue ctx was the unlock) → chunk binned → FRAG runs → pixels change. Else decode per-stream extract + syncobj seqnos and iterate one grounded change.

---

## Self-review notes

- **Spec coverage:** subqueue ctx (T2), r90:r91 + root preamble (T3/T4), sync handoff SYNC_ADD64/WAIT64 (T1/T3/T4), two streams (T5), wiring + BOs (T6). FLUSH_CACHE2/heap/OOM/CPU-packed descriptors reused (not re-implemented).
- **Risk:** the two-stream CSG binding (T5) is the highest-uncertainty piece — T5 Step 1 grounds the per-stream iface offsets before coding. If the FRAG stream can't be bound cleanly, fallback: keep VT+FRAG in one stream but with the subqueue context (r90:r91) + root preamble set up (tests whether the subqueue ctx alone unblocks geometry, isolating that variable).
- **Faithful-equivalent simplifications (documented):** host-polled OOM instead of the FW exception handler; single chunk instead of pre-linked initial chunks; sync seqno 0/0 scheme instead of 1/progress-seqno; CPU-packed tiler ctx instead of GPU-side LOAD/STORE build. Each preserves the observable tiler→fragment behavior for one fullscreen primitive.
- **Type consistency:** `build_vt_cs`/`build_frag_cs`/`run_group_render`/`pack_subqueue_context` signatures are used consistently across T3/T4/T5/T6.
