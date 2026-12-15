# RKNPU2 INT4 Capture + Wire — Follow-on Plan (host-buildable parts)

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development or superpowers:executing-plans. Steps use checkbox (`- [ ]`) tracking.

> **STATUS 2026-07-05 (host parts DONE, on main):** Tasks 1–4 implemented and
> host-verified (`cargo test-host` 1123 pass, `cargo check` + `--features
> rknpu-stub-blobs` clean, both python `--self-test`s pass). Deviations from the
> baseline plan, forced by Codex's mode-11 sweep work landing on top of 7b509f3:
> - **Task 2:** added `patch_blob_addrs` + `lookup_rknpu2_matvec_blob` and wired
>   the Q4 path to them, but did **NOT** rip the hardcoded `INT8_*_ADDR_BYTE`
>   consts out of the board-verified INT8 dispatcher (it now has chunked/grouped
>   3-core paths that also use them; migrating carried real regression risk for
>   zero behavior change since all 28 INT8 blobs now carry `.offsets`=170/242/458).
>   The consts remain *in use*, not dead. INT8 consolidation is a safe follow-up.
> - **Bug found + fixed:** the differential-diff (this tool AND the inline diff in
>   `rknpu_capture_int4.sh`) snapped diffs to a 4-byte grid via `(i//4)*4`, but the
>   address fields sit at `op*8+2` (170/242/458, **2 mod 4**), so snapping split
>   each 4-byte address across two words → AMBIG on every real capture. Both now
>   coalesce contiguous differing-byte runs (`tools/rknpu_diff_offsets.py`, single
>   source of truth; the capture script calls it). Page-align caveat documented.
> - **`.offsets` sidecars** generated for all 28 bundled mode-2 INT8 blobs (+ the
>   local mode-11 blob) so the now-data-driven registry keeps them dispatchable.
>
> Remaining = the hardware step only: run `tools/rknpu_capture_int4.sh` on an
> Orange Pi 5, `scp assets/rknpu_matvec/*_m10.*` back, rebuild → the Q4 path
> dispatches the captured blob (fail-closed to CPU if a blob lacks its sidecar).

**Goal:** Make captured INT4 (mode 10) RKNPU2 regcmd blobs usable by the kernel — by making the runtime address-patch **data-driven** (each blob carries its own input/weight/output patch offsets) instead of the INT8 path's hardcoded 170/242/458, then wiring the Q4 dispatch path to copy-into-scratch + patch like the INT8 path. All tasks here are **host-buildable and host-testable today**; the actual blob capture is the hardware step (`tools/rknpu_capture_int4.sh`, run on an Orange Pi 5).

**Why this is needed:** A captured INT4 blob bakes absolute input/weight/output DMA addresses (like INT8), but librknnrt's INT4 op layout differs from mtx512's INT8 layout, so the address fields are at *different* byte offsets. The kernel can't hardcode them — they must travel with the blob.

**Context (already on `main`, 7b509f3):**
- INT8 path: `src/drivers/npu.rs` `rknpu_run_llm_int8_matvec` copies the rodata blob into a stack scratch buffer and patches `INT8_INPUT_ADDR_BYTE=170`/`WEIGHT=242`/`OUTPUT=458` via `patch_le32`, then submits the scratch. `RknpuRegcmdBlob { rows, cols, row_bytes, mode, regcmd }`. `build.rs::generate_rknpu2_matvec_blobs` parses `<R>x<C>x<B>_m<mode>.rknnblob`.
- Q4 path: `rknpu_run_llm_q4_matvec` looks up mode-10 blobs but does NOT patch (latent bug) and passes fp16 I/O.
- Capture pipeline: `tools/rknpu_capture_int4.sh` (this session) emits `<name>_m10.rknnblob` + a `<name>_m10.offsets` sidecar (3 byte offsets discovered by differential diff).

---

## Task 1: Carry patch offsets on the blob + bake the `.offsets` sidecar

**Files:** Modify `src/drivers/npu.rs` (`RknpuRegcmdBlob`), `build.rs` (`generate_rknpu2_matvec_blobs`); Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: Write the failing host test** (local-mirror pattern). Add `mod rknpu_patch_offsets_tests` with a mirror `RknpuRegcmdBlob` that now has `in_off: u32, wt_off: u32, out_off: u32` (byte offsets of the 3 baked addresses; `u32::MAX` sentinel = "unknown/none"). Pin: a blob with `in_off=170, wt_off=242, out_off=458` reports those; a blob with all-`u32::MAX` reports `has_patch_offsets() == false`.

```rust
    #[derive(Clone, Copy)]
    struct RknpuRegcmdBlob { rows: u32, cols: u32, row_bytes: u32, mode: u32, in_off: u32, wt_off: u32, out_off: u32, regcmd: &'static [u8] }
    const NO_OFF: u32 = u32::MAX;
    fn has_patch_offsets(b: &RknpuRegcmdBlob) -> bool { b.in_off != NO_OFF && b.wt_off != NO_OFF && b.out_off != NO_OFF }

    #[test]
    fn blob_reports_patch_offsets() {
        let int8 = RknpuRegcmdBlob { rows: 2048, cols: 2048, row_bytes: 2048, mode: 2, in_off: 170, wt_off: 242, out_off: 458, regcmd: &[] };
        assert!(has_patch_offsets(&int8));
        assert_eq!((int8.in_off, int8.wt_off, int8.out_off), (170, 242, 458));
        let none = RknpuRegcmdBlob { rows: 0, cols: 0, row_bytes: 0, mode: 10, in_off: NO_OFF, wt_off: NO_OFF, out_off: NO_OFF, regcmd: &[] };
        assert!(!has_patch_offsets(&none));
    }
```
Run `cargo test-host blob_reports_patch_offsets` → FAIL first.

- [ ] **Step 2: Extend `RknpuRegcmdBlob`** in `src/drivers/npu.rs` with `pub in_off: u32, pub wt_off: u32, pub out_off: u32` and a `const RKNPU2_NO_PATCH_OFFSET: u32 = u32::MAX;` plus an inline `fn has_patch_offsets(&self) -> bool`.

- [ ] **Step 3: Update `build.rs`** to, for each `<name>.rknnblob`, look for a sibling `<name>.offsets` file containing three whitespace/comma-separated decimal byte offsets (`in wt out`). If present, emit those three values; if absent, emit `u32::MAX, u32::MAX, u32::MAX`. Update the generated `RknpuRegcmdBlob{...}` literal to include the three new fields. (The INT8 generator from the prior task should also emit a `.offsets` of `170 242 458` — add that one line to `tools/gen_int8_blobs.py` so INT8 blobs become data-driven too.)

- [ ] **Step 4: Run + commit.** `cargo test-host blob_reports_patch_offsets` PASS; `cargo check` Finished (the existing `RKNPU2_MATVEC_BLOBS` literal in any test/stub fixtures must be updated for the 3 new fields — fix those). Commit `feat(rknpu): carry per-blob address patch offsets + bake .offsets sidecar`.

---

## Task 2: Make the patch path data-driven (one path for INT8 + INT4)

**Files:** Modify `src/drivers/npu.rs`; Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: Failing test.** Mirror a `patch_blob_addrs(scratch: &mut [u8], b: &RknpuRegcmdBlob, in_pa, wt_pa, out_pa) -> Result<(),()>` that writes each PA at the blob's `in_off/wt_off/out_off` via `patch_le32`, returning `Err` if `!has_patch_offsets` or any offset+4 > len. Pin: patching a 896-byte buffer with offsets 170/242/458 lands the LE bytes correctly; a blob with `NO_OFF` returns `Err`.

- [ ] **Step 2: Implement** `fn patch_blob_addrs(...)` in `npu.rs` using the blob's offset fields (not the hardcoded `INT8_*_ADDR_BYTE` consts). Keep `patch_le32` as-is.

- [ ] **Step 3: Refactor `rknpu_run_llm_int8_matvec`** to call `patch_blob_addrs(&mut scratch, blob, input_pa, weight_pa, output_pa)` instead of the three hardcoded `patch_le32` calls. The looked-up `blob` (not just `regcmd`) must be in scope — change `lookup_rknpu2_matvec_regcmd` to return `Option<&RknpuRegcmdBlob>` (or add a sibling `lookup_rknpu2_matvec_blob`). Delete the now-unused `INT8_INPUT/WEIGHT/OUTPUT_ADDR_BYTE` consts (the values now live in the INT8 `.offsets`). Update the INT8 host tests accordingly.

- [ ] **Step 4: Run + commit.** `cargo test-host rknpu` all PASS; `cargo check` Finished. Commit `refactor(rknpu): data-driven address patching from per-blob offsets`.

---

## Task 3: Wire the Q4 (mode 10 / INT4) dispatch path with copy + patch

**Files:** Modify `src/drivers/npu.rs` (`rknpu_run_llm_q4_matvec`); Test `tests/kernel_unit_tests.rs`.

- [ ] **Step 1: Failing test.** Mirror a `q4_dispatch_precheck(caps_bits, rows, cols, row_bytes, blobs)` (INT4 cap bit `0x1`, mode `10`, AND the matching blob `has_patch_offsets`) and pin: returns false when caps lack INT4, when no mode-10 blob matches, OR when the matched blob lacks patch offsets (a captured blob with no `.offsets` sidecar must NOT be dispatched → fail closed to CPU).

- [ ] **Step 2: Implement.** Give `rknpu_run_llm_q4_matvec` the same shape as the INT8 dispatcher: precheck → lookup mode-10 **blob** → copy `regcmd` into a stack scratch → `patch_blob_addrs(&mut scratch, blob, input_pa, weight_pa, output_pa)` → cache-clean(scratch + input + weights) → `submit_and_wait(base, &scratch[..len], scratch_pa, input_pa, ...)` → check FAULT/DONE → cache-invalidate output. The Q4 weight tile + output buffer PAs come from the request (the fp16 I/O wiring stays; the weight PA is the Q4-packed tensor tile). Guard: if `!has_patch_offsets`, return `Err` (CPU fallback) — never submit an unpatched captured blob.

- [ ] **Step 3: Run + commit.** `cargo test-host rknpu` all PASS; `cargo check` Finished. Commit `feat(rknpu): wire Q4/INT4 dispatch with runtime address patching (fail-closed without offsets)`.

---

## Task 4: Host offset-discovery + verification tool

**Files:** Create `tools/rknpu_diff_offsets.py`; Test: a self-check mode.

- [ ] **Step 1: Write `tools/rknpu_diff_offsets.py`** — `python3 tools/rknpu_diff_offsets.py <blobA> <blobB>` where A and B are two captures of the SAME geometry with DIFFERENT buffer allocations (produced by `rknpu_capture_int4.sh`'s two passes). It asserts equal length, finds every **4-byte-aligned** run of differing bytes, and prints the differing offsets (these are the input/weight/output address fields). Emits a `<geom>.offsets` line (`in wt out`) when exactly 3 differing 4-byte fields are found; warns + lists all if not exactly 3 (some geometries may bake additional addresses). Include a `--self-test` that builds two synthetic 896-byte buffers identical except for 4-byte regions at 170/242/458 and confirms it recovers `170 242 458`.

- [ ] **Step 2: Run the self-test + commit.** `python3 tools/rknpu_diff_offsets.py --self-test` → prints `recovered: 170 242 458`. Commit `feat(rknpu): host tool to discover INT4 regcmd address patch offsets by differential diff`.

---

## Out of scope (hardware, Orange Pi 5)
- Run `tools/rknpu_capture_int4.sh` to capture the mode-10 INT4 blobs + `.offsets` from `librknnrt.so`.
- Validate an INT4 matvec end-to-end on real silicon (Phase C-equivalent).
- Optional: diff a captured INT4 blob vs. mtx512's int8 stream to recover the `proc_precision` constant + int4 layout → write a fully-open INT4 *generator* (removes the closed runtime entirely).
