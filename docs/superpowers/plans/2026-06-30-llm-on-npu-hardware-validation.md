# LLM-on-NPU Hardware Validation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.
>
> **NOTE:** Tasks 3–7 run on a **real Orange Pi 5B** over serial console. They are a hardware runbook, not host CI. Do not mark them done from a dev host.

**Goal:** Prove the already-merged INT8 w8a8 LLM matmul offload actually executes on RK3588S NPU silicon (it is currently host-tested only / HARDWARE-UNVERIFIED).

**Architecture:** The offload path is built: `matvec_q4 → MatvecOffload::run_int8` → `npu::rknpu2_run_llm_int8_matvec` → `rknpu::job::submit_and_wait`. This plan adds no new architecture; it instruments, builds the 5B image, boots on hardware, and confirms NPU dispatch via the `npu` CLI counters — fixing whatever the first boot exposes (power domain, probe, fault).

**Tech Stack:** Rust (`aarch64-unknown-none`), RK3588S RKNPU2, serial console, `make image-orangepi-5b`.

## Global Constraints

- Build for the 5B via `make image-orangepi-5b` (feature set `board-orangepi-5b,single_core`; `board-orangepi-5b` pulls `npu-rk3588s` and, via `display-native-rk3588s`, `soc-rk3588` — both required for `ENABLE_RK3588S_NPU_PROBE`).
- Do NOT use U-Boot — boot via the project skeleton (the `image-orangepi-5b` recipe already does this).
- Work on `main`; cargo fmt then normal commit; do not push unless asked.
- `cargo check` target is bare-metal; host tests use `cargo test-host`.
- The NPU selects a hardware backend when the MMIO probe returns `Ready | Busy | Fault` — a *faulting* NPU still counts as hardware-accelerated, so the LLM will attempt the int8 path even if the device later faults. A fault therefore shows up as `cpu_fallbacks` climbing, not as a CPU-only `mode`.

---

### Task 1: NPU self-test CLI verb — ALREADY IMPLEMENTED (verify only)

> **Status (2026-06-30): DONE in-tree, no code needed.** Discovered during execution:
> - `npu int8-selftest` → `drivers::npu::npu_int8_selftest()` (src/drivers/npu.rs:4449)
>   runs a real 64×64 int8 matvec on the NPU and **bit-exact compares vs a CPU
>   int32 reference**, printing `int8-selftest: PASS|FAIL npu_id=0x… rows=…
>   mismatches=… [first_expected=… first_got=…]`. This is a stronger check than the
>   `dispatched/fault` verb originally drafted here — it also covers Task 5.
> - Bundled blob `assets/rknpu_matvec/64x64x64_m2.rknnblob` exists for it.
> - Host tests exist: `npu_subcmd_tests` + `npu_selftest_fixture_tests` in
>   tests/kernel_unit_tests.rs.
> - `npu probe` (Task 3) and `npu power-on` (Task 4) also already exist.
>
> **Action:** confirm `cargo test-host npu_selftest_fixture_tests` and
> `cargo test-host npu_subcmd_tests` pass, then skip to Task 2. Use
> `npu int8-selftest` (not `npu selftest`) in the hardware tasks below.

**Files (original draft, superseded — kept for context):**
- Modify: `src/kernel/cli.rs` (add `npu selftest` subcommand near the existing `npu` handler around line 30274; reuse `write_npu_stats`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `drivers::npu::rknpu2_matvec_int8_blob_count()`, `crate::kernel::llm_engine::npu_matvec_stats()`.
- Produces: CLI verb `npu selftest` that runs ONE known-geometry int8 matvec through the global backend and prints `selftest: dispatched=<bool> mode=<m> offloads_delta=<n> fault=<bool>`.

- [ ] **Step 1: Write the failing host test for the self-test geometry picker**

A pure helper `npu_selftest_geometry()` returns a bundled int8 geometry `(rows, cols)` guaranteed 32-aligned and present in `assets/rknpu_matvec` (use `2048x2048`).

```rust
#[test]
fn npu_selftest_geometry_is_aligned_and_bundled() {
    let (rows, cols) = npu_selftest_geometry();
    assert_eq!(rows % 32, 0);
    assert_eq!(cols % 32, 0);
    assert_eq!((rows, cols), (2048, 2048));
}
```

- [ ] **Step 2: Run it, verify it fails**

Run: `cargo test-host npu_selftest_geometry_is_aligned_and_bundled`
Expected: FAIL (`npu_selftest_geometry` not defined).

- [ ] **Step 3: Implement `npu_selftest_geometry` + the `npu selftest` verb**

In `cli.rs`, add the const helper and a handler that: builds an all-1 int8 weight buffer for the geometry, an all-1 int8 input, calls `drivers::npu::with_global_backend(|b| ...)` to run `rknpu2_run_llm_int8_matvec`, snapshots `npu_matvec_stats()` before/after, and prints the result line. (Reimplement `npu_selftest_geometry` as a free fn in the test module per the test-pattern note in CLAUDE.md.)

- [ ] **Step 4: Run host test, verify pass**

Run: `cargo test-host npu_selftest`
Expected: PASS.

- [ ] **Step 5: Confirm bare-metal build**

Run: `cargo check 2>&1 | tail -1`
Expected: `Finished dev ...`.

- [ ] **Step 6: Commit**

```bash
cargo fmt
git add src/kernel/cli.rs tests/kernel_unit_tests.rs
git commit -m "feat(npu): npu selftest verb for on-silicon int8 matvec validation"
```

---

### Task 2: Build the 5B image with NPU blobs bundled

**Files:** none (build only).

- [ ] **Step 1: Confirm int8 blobs are bundled**

Run: `cargo check 2>&1 | grep "INT8 (mode 2)"`
Expected: `... N INT8 (mode 2) open-source blob(s) bundled — rknpu_run_llm_int8_matvec ready` with N ≥ 20.

- [ ] **Step 2: Build the flashable image**

Run: `make image-orangepi-5b`
Expected: ends with `image-orangepi-5b: <path to .img>`.

- [ ] **Step 3: Record the image path** in the boot log for Task 3.

---

### Task 3 (HARDWARE): Flash, boot, confirm the NPU probe sees silicon

**Files:** none (hardware runbook).

- [ ] **Step 1: Flash the image** to the SD card (`make flash-skeleton SKEL_DISK=/dev/rdiskNN` or the documented `flash` path), insert into the Orange Pi 5B, attach serial console.

- [ ] **Step 2: Boot and run** `npu probe`
Expected: `npu probe: id=0x<nonzero> clkgate25=0x... softrst25=0x... pmu_repair=0x...`. A nonzero `id` confirms the RKNPU2 MMIO + power domain responds.
**If id=0x0 or 0xFFFFFFFF:** power/clock domain not ungated — go to Task 4. Otherwise skip to Task 5.

---

### Task 4 (HARDWARE, conditional): Fix NPU power/clock ungating

**Files:**
- Modify: `src/drivers/cru_rk3588.rs` (NPU clk/reset ungate sequence used by `npu_power_diagnostics`)

- [ ] **Step 1:** Compare the kernel's NPU clkgate/softrst writes against the rockchip-linux BSP `rknpu` clock/reset enable order (per the "use existing resources" rule — port + verify, do not guess).
- [ ] **Step 2:** Apply the corrected ungate sequence before `auto_select` probes the NPU base.
- [ ] **Step 3:** Rebuild (`make image-orangepi-5b`), reflash, boot, re-run `npu probe` until `id` is nonzero.
- [ ] **Step 4: Commit** the ungate fix with the observed before/after register values in the message.

---

### Task 5 (HARDWARE): Run the NPU self-test

- [ ] **Step 1:** Run `npu selftest`
Expected: `selftest: dispatched=true mode=int8 offloads_delta=1 fault=false`.
- [ ] **Step 2 (branch — fault=true / dispatched=false):** Run `systematic-debugging`. Likely suspects in order: (a) `regcfg_amount = (len/8)-8` mismatch vs the actual blob op count → DONE never fires; (b) absolute-address patch offsets (`INT8_INPUT_ADDR_BYTE=170`/`WEIGHT=242`/`OUTPUT=458`) wrong for the captured blob layout; (c) DMA cache maintenance (clean/invalidate range) not reaching the device; (d) IRQ not routed → it should fall back to `poll_completion`, so a hang here means the poll budget is too low. Capture `npu` output and the `STATUS` register dump at each step.

---

### Task 6 (HARDWARE): Run a real LLM and confirm sustained offload

- [ ] **Step 1:** Reset counters reference: run `npu`, record `offloads=` / `cpu_fallbacks=`.
- [ ] **Step 2:** Run a short generation: `llm <a small prompt>` with tinyllama-1.1b (its 2048-dim layer matmuls match bundled geometries; lm_head at 32000 < 65535 also bundled).
- [ ] **Step 3:** Run `npu` again.
Expected: `offloads` increased by many (≈ 7 matmuls × layers × tokens); `mode=int8`. Some `cpu_fallbacks` are expected (norms/softmax/attention/RoPE never offload; non-aligned shapes fall back).
- [ ] **Step 4:** Record the offload:fallback ratio and tokens/sec in the boot log.

---

### Task 7 (HARDWARE): Fidelity + perf check, then update status

- [ ] **Step 1:** Generate the same prompt twice — once on a CPU-only build (temporarily force `Stub` backend or a non-soc build) and once on the NPU build — with greedy decoding (temp 0). Compare the first ~20 tokens. They should be identical or near-identical; large divergence indicates an int8 quant or dispatch bug, not just w8a8 rounding.
- [ ] **Step 2:** Compare tokens/sec NPU vs CPU. Record the speedup.
- [ ] **Step 3:** Update memory `rknpu_int8_w8a8_hotpath_merged_2026_06_17.md`: change "ONLY on-silicon DoD remains — HARDWARE-UNVERIFIED" to the observed result (PASS with numbers, or the specific failure + fix). Update `imaging_on_npu_2026_06_30.md`'s "HARDWARE-UNVERIFIED on real 5B" line accordingly.
- [ ] **Step 4: Commit** the memory + status-doc update.

---

## Self-Review

- **Coverage:** probe (T3), power fix (T4), single-matvec dispatch (T5), full-LLM sustained offload (T6), fidelity+perf+status (T7), with a host-CI instrumentation verb (T1) and build (T2). Covers "test NPU for LLM on real hardware."
- **No placeholders:** the only deliberately open values are hardware-observed register readings (T4/T5) — those are *measured*, not fabricated.
- **Type consistency:** `npu_selftest_geometry() -> (usize, usize)` and `npu_matvec_stats() -> (u64, u64, mode)` used consistently.
