# RK3588 NPU Power Activation + On-Silicon INT8 Selftest — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Power up the RK3588 NPU at boot so the probe reports `backend=rk3588`, and prove real INT8 compute on the Orange Pi 5B via a bit-exact `npu int8-selftest` — no LLM/model needed on the board.

**Architecture:** Add `power_on_pd_npu()` (PMU power-domain bring-up mirroring the existing `power_on_pd_vdpu`) called at boot; instrument the NPU probe to log the raw ID and relax the placeholder-ID hard-fail; add a dedicated 64×64 selftest blob + a `npu_int8_selftest()` that runs a known matvec through `rknpu_run_llm_int8_matvec` and compares to a CPU int32 reference; expose `npu probe` / `npu power-on` / `npu int8-selftest` CLI verbs for on-board iteration.

**Tech Stack:** Rust (no_std bare-metal aarch64), RK3588 CRU/PMU MMIO, host C mtx512 INT8 generator, Make.

## Global Constraints

- Default build target `aarch64-unknown-none`; host tests use `cargo test-host` (alias `--target aarch64-apple-darwin`). Test file `tests/kernel_unit_tests.rs`; kernel algorithms are mirrored locally in tests (cannot import from `[[bin]]`).
- The board image is `make image-orangepi-5b` → `board-orangepi-5b,single_core` (no LLM runtime). The CLI + NPU driver + CRU bring-up + bundled blobs ARE compiled in. Single-core is fine — the matvec is one `submit_and_wait`.
- No `validate_hipaa()` gates on the NPU/inference path.
- RK3588 MMIO: CRU base `0xFD7C_0000`, PMU base `0xFD8D_8000`. CRU clock-gate writes use the write-enable-high convention `(1<<(bit+16)) | (level<<bit)`. NPU clocks/softrst already enabled in `enable_npu()` (CLKGATE_CON[25] bits 0/1, SOFTRST_CON[25] bit 0).
- Weights for INT8 are TILED `(rows/32,cols/32,32,32)`: `idx = (r/32)*32*cols + (c/32)*1024 + (c%32) + (r%32)*32` (`INT8_K_TILE=INT8_N_TILE=32`). Input/output row-major. `RKNPU2_INT8_MODE = 2`. Blob filename `<rows>x<cols>x<row_bytes>_m2.rknnblob`, `row_bytes==cols`.
- Bounded poll loops only (cap ~1_000_000 spins, `core::hint::spin_loop()`); on timeout return `false`/log and continue — NEVER an unbounded loop in the boot path (must not hang the board).
- Commit footer: `Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>`. `cargo fmt` before each commit; re-check branch state (`git rev-parse --abbrev-ref HEAD` + `git status --short`) before each git action (a parallel rkvdec session may touch `cru_rk3588.rs`).

---

## File Structure

| File | Responsibility | Action |
|---|---|---|
| `src/drivers/cru_rk3588.rs` | RK3588 clock/power bring-up | add `power_on_pd_npu()` + `npu_power_diagnostics()`; call in `enable_npu()` |
| `src/drivers/npu.rs` | NPU probe + selftest | instrument/relax `probe()`; add `last_npu_id()`, `npu_int8_selftest()`, `selftest_fixture()` |
| `tools/rknpu_int8_geometries.json` | INT8 blob geometries | add `selftest` 64×64 entry |
| `assets/rknpu_matvec/64x64x64_m2.rknnblob` | selftest blob | generate + commit |
| `src/kernel/cli.rs` | `npu` verb | split subcommands: `probe`/`power-on`/`int8-selftest` |
| `tests/kernel_unit_tests.rs` | host tests | probe-relax predicate, selftest fixture self-consistency, pd-npu poll-cap helper |

---

## Task 1: `power_on_pd_npu()` — PMU power-domain bring-up

**Files:**
- Modify: `src/drivers/cru_rk3588.rs` (add `power_on_pd_npu`, call in `enable_npu` ~:251; add NPU PMU bit consts)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: `pub fn power_on_pd_npu() -> bool` (true = domain came up; false = a poll timed out). Called from `enable_npu()`.

**Reference sourcing (do this first — it is the implementation, not a placeholder):** the RK3588 NPU power domains and their PMU bit positions come from rockchip-linux `drivers/pmdomain/rockchip/pm-domains.c` (`rk3588_pm_domains[]` — entries `RK3588_PD_NPU`/`NPUTOP`/`NPU1`/`NPU2`, each giving `pwr`, `status`, `mem`, `req`/`idle` masks) and `include/dt-bindings/power/rk3588-power.h`. The PMU **register offsets** are already proven in this repo by `power_on_pd_vdpu` (pwr_gate_con `0x140`, sftcon `0x14c`, repair_status `0x290`, mem_pwr_sftcon `0x1a0`, mem_pwr_sts `0x1f8`, biu_idle_sftcon `0x10c`, biu_idle_ack/sts `0x118`/`0x120`, globals `0x204/0x208/0x20c/0x128/0x12c`). Fill the NPU bit numbers as named consts; **the on-board `npu power-on`/`npu probe` (Task 5) is the validator** — expect a tweak-and-retest loop.

- [ ] **Step 1: Add a host-testable poll-cap helper + test** in `tests/kernel_unit_tests.rs` (`mod pd_npu_pollcap_tests`) — the only pure logic in this task (the MMIO writes are not host-testable):

```rust
#[cfg(test)]
mod pd_npu_pollcap_tests {
    // Mirror of the bounded-poll decision used in power_on_pd_npu: returns
    // false (timeout) once spins exceeds CAP, true if the condition cleared.
    fn poll_ok(condition_clears_at: u32, cap: u32) -> bool {
        let mut spins = 0u32;
        loop {
            if spins >= condition_clears_at { return true; }
            spins += 1;
            if spins > cap { return false; }
        }
    }
    #[test]
    fn times_out_past_cap_and_succeeds_within() {
        assert!(poll_ok(5, 1_000_000));      // clears quickly
        assert!(!poll_ok(2_000_000, 1_000)); // never clears within cap
    }
}
```

- [ ] **Step 2: Run it**

Run: `cargo test-host pd_npu_pollcap_tests 2>&1 | tail -5`
Expected: PASS.

- [ ] **Step 3: Implement `power_on_pd_npu()`** in `src/drivers/cru_rk3588.rs` (place near `power_on_pd_vdpu`). Mirror `power_on_pd_vdpu` exactly; fill the NPU bit consts from the reference above. Template (replace the `PD_NPU_*` bit values with the reference-sourced numbers; the structure is final):

```rust
// RK3588 NPU power-domain bits — sourced from rockchip-linux rk3588_pm_domains[]
// (PD_NPUTOP + PD_NPU1 cover core-0 at 0xFDAB0000). VALIDATE on-board via
// `npu power-on`/`npu probe`; adjust if the domain never reports ON.
const PD_NPUTOP_PWR_BIT: u32 = /* from reference */ 0; // pwr_gate_con[0] / sftcon[0]
const PD_NPUTOP_STS_BIT: u32 = /* from reference */ 0; // repair_status (0x290)
const PD_NPUTOP_MEM_BIT: u32 = /* from reference */ 0; // mem_pwr_sftcon (0x1a0)
const PD_NPUTOP_MEM_STS_BIT: u32 = /* from reference */ 0; // mem_pwr_sts (0x1f8)
const PD_NPUTOP_BIU_BIT: u32 = /* from reference */ 0; // biu_idle_sftcon (0x10c)
const PD_NPU1_PWR_BIT: u32 = /* from reference */ 0;
const PD_NPU1_STS_BIT: u32 = /* from reference */ 0;
const PD_NPU1_MEM_BIT: u32 = /* from reference */ 0;
const PD_NPU1_MEM_STS_BIT: u32 = /* from reference */ 0;
const PD_NPU1_BIU_BIT: u32 = /* from reference */ 0;

/// Power up the RK3588 NPU power domain (NPUTOP + NPU1, core-0). Returns false
/// if any step's bounded poll times out (caller/probe then reports Stub — no hang).
pub fn power_on_pd_npu() -> bool {
    const CAP: u32 = 1_000_000;
    // Globals: HW self-repair + auto-BIU (idempotent; same as pd_vop/pd_vdpu).
    pmu_w(0x204, 0xffff_ffff);
    pmu_w(0x208, 0xffff_ffff);
    pmu_w(0x20c, 0xffff_ffff);
    pmu_w(0x128, 0xffff_ffff);
    pmu_w(0x12c, 0xffff_ffff);
    // Power up each sub-domain top→core, mirroring power_on_pd_vdpu steps 2-4.
    if !power_on_one_domain(
        PD_NPUTOP_PWR_BIT, PD_NPUTOP_STS_BIT, PD_NPUTOP_MEM_BIT,
        PD_NPUTOP_MEM_STS_BIT, PD_NPUTOP_BIU_BIT, CAP,
    ) { return false; }
    if !power_on_one_domain(
        PD_NPU1_PWR_BIT, PD_NPU1_STS_BIT, PD_NPU1_MEM_BIT,
        PD_NPU1_MEM_STS_BIT, PD_NPU1_BIU_BIT, CAP,
    ) { return false; }
    true
}

/// One power domain's bring-up: power-logic → poll on → mem power-cycle → BIU idle.
/// Extracted so NPUTOP and NPU1 share the exact pd_vdpu-proven sequence.
fn power_on_one_domain(
    pwr_bit: u32, sts_bit: u32, mem_bit: u32, mem_sts_bit: u32, biu_bit: u32, cap: u32,
) -> bool {
    // 2. power-logic on (clear HW + SW power-down)
    pmu_w(0x140, 1u32 << (pwr_bit + 16));
    pmu_w(0x14c, 1u32 << (pwr_bit + 16));
    let mut spins = 0u32;
    while pmu_r(0x290) & (1 << sts_bit) == 0 {
        spins += 1; if spins > cap { return false; } core::hint::spin_loop();
    }
    // 3. memory power-cycle: gate → ~1ms settle → ungate → wait up
    pmu_w(0x1a0, (1u32 << (mem_bit + 16)) | (1u32 << mem_bit));
    let mut d = 0u32; while d < 500_000 { d += 1; core::hint::spin_loop(); }
    pmu_w(0x1a0, 1u32 << (mem_bit + 16));
    spins = 0;
    while pmu_r(0x1f8) & (1 << mem_sts_bit) != 0 {
        spins += 1; if spins > cap { return false; } core::hint::spin_loop();
    }
    // 4. de-assert BIU bus-idle
    pmu_w(0x10c, 1u32 << (biu_bit + 16));
    spins = 0;
    while (pmu_r(0x118) & (1 << biu_bit)) != 0 || (pmu_r(0x120) & (1 << biu_bit)) != 0 {
        spins += 1; if spins > cap { return false; } core::hint::spin_loop();
    }
    true
}
```

- [ ] **Step 4: Wire into `enable_npu()`** — `src/drivers/cru_rk3588.rs:251`. Power the domain BEFORE the clock gates:

```rust
pub fn enable_npu() {
    let _ = power_on_pd_npu(); // power domain first; bounded polls, never hangs
    clk_enable(25, 0); // clk_npu
    clk_enable(25, 1); // aclk_npu
    softrst_deassert(25, 0);
}
```

- [ ] **Step 5: Compile + host test**

Run: `cargo check --target aarch64-unknown-none 2>&1 | tail -1` → `Finished`
Run: `cargo test-host pd_npu_pollcap_tests 2>&1 | tail -3` → PASS

- [ ] **Step 6: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add src/drivers/cru_rk3588.rs tests/kernel_unit_tests.rs
git commit -m "feat(rk3588): power_on_pd_npu — NPU power-domain bring-up at boot

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 2: Probe instrumentation — log raw NPU_ID + relax the placeholder hard-fail

**Files:**
- Modify: `src/drivers/npu.rs` (`MmioNpuCore::probe`, add `last_npu_id` retention + accessor)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces: `pub fn last_npu_id() -> u32` (raw NPU_ID read by the most recent global-backend probe; `0` if never probed). `probe()` now accepts a powered device whose ID differs from the placeholder.

- [ ] **Step 1: Write the probe-decision predicate test** (`mod probe_id_relax_tests`):

```rust
#[cfg(test)]
mod probe_id_relax_tests {
    #[derive(PartialEq, Debug)]
    enum Present { Absent, PresentExpected, PresentUnexpected }
    // Mirror of the relaxed probe ID rule: 0 / 0xFFFFFFFF = absent (unpowered/no
    // device); any other value = present (warn if != expected, still proceed).
    fn classify(id: u32, expected: Option<u32>) -> Present {
        if id == 0 || id == 0xFFFF_FFFF { return Present::Absent; }
        match expected {
            Some(e) if e == id => Present::PresentExpected,
            _ => Present::PresentUnexpected,
        }
    }
    #[test]
    fn relaxed_rule() {
        assert_eq!(classify(0, Some(0x3588_0001)), Present::Absent);
        assert_eq!(classify(0xFFFF_FFFF, Some(0x3588_0001)), Present::Absent);
        assert_eq!(classify(0x3588_0001, Some(0x3588_0001)), Present::PresentExpected);
        assert_eq!(classify(0x1234_5678, Some(0x3588_0001)), Present::PresentUnexpected);
        assert_eq!(classify(0x1234_5678, None), Present::PresentUnexpected);
    }
}
```

- [ ] **Step 2: Run it** → PASS

Run: `cargo test-host probe_id_relax_tests 2>&1 | tail -3`

- [ ] **Step 3: Add a `last_npu_id` static + accessor** in `src/drivers/npu.rs` (near the global-backend statics):

```rust
use core::sync::atomic::AtomicU32;
static LAST_NPU_ID: AtomicU32 = AtomicU32::new(0);

/// Raw value read from the NPU ID register by the most recent probe (0 = never
/// probed / absent). Surfaced by the `npu probe` CLI verb to discover the real ID.
pub fn last_npu_id() -> u32 {
    LAST_NPU_ID.load(Ordering::Acquire)
}
```

- [ ] **Step 4: Rewrite `MmioNpuCore::probe()`** (`src/drivers/npu.rs:2262`) to log + relax:

```rust
fn probe(&mut self) -> NpuState {
    let id = self.read_reg(self.map.reg_id);
    LAST_NPU_ID.store(id, Ordering::Release);
    // 0 / all-ones = no device (unpowered, or QEMU which soc-rk3588 already excludes).
    if id == 0 || id == 0xFFFF_FFFF {
        return NpuState::Unsupported;
    }
    // Present. If an expected ID was set and differs, the placeholder is wrong —
    // proceed anyway (don't hard-fail) so a powered NPU activates; the real ID is
    // retained in LAST_NPU_ID for correcting the constant.
    let status = self.read_reg(self.map.reg_status);
    if status & self.map.status_fault != 0 {
        NpuState::Fault
    } else if status & self.map.status_busy != 0 {
        NpuState::Busy
    } else if status & self.map.status_ready != 0 {
        NpuState::Ready
    } else {
        // Present but no ready bit yet — treat as Ready-to-accept on RK3588 (the
        // status-bit map is itself a placeholder; conservative Busy would mask a
        // working device). Report Busy only if the device is actively running.
        NpuState::Ready
    }
}
```

(Note: the previous `expected_id`-mismatch → `Unsupported` is removed. `Rk3588Npu` keeps `expected_id: Some(0x3588_0001)` as documentation of the *guessed* value; it no longer gates. Add a comment at the `expected_id` field in `Rk3588Npu::new()` noting it is advisory post-relax.)

- [ ] **Step 5: Compile + host tests**

Run: `cargo check --target aarch64-unknown-none 2>&1 | tail -1` → `Finished`
Run: `cargo test-host probe_id_relax_tests 2>&1 | tail -3` → PASS
Run: `cargo test-host 2>&1 | grep "test result:" | tail -3` → no failures

- [ ] **Step 6: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add src/drivers/npu.rs tests/kernel_unit_tests.rs
git commit -m "feat(npu): probe logs raw NPU_ID + relaxes placeholder ID hard-fail

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 3: Selftest blob — 64×64 INT8 geometry

**Files:**
- Modify: `tools/rknpu_int8_geometries.json` (add `selftest` entry)
- Create: `assets/rknpu_matvec/64x64x64_m2.rknnblob` (generated + committed)

**Interfaces:**
- Produces: a bundled mode-2 blob with `rows=64, cols=64, row_bytes=64` so `lookup_rknpu2_matvec_regcmd(64,64,64,2)` returns it and `int8_dispatch_precheck` passes for the selftest.

- [ ] **Step 1: Add the geometry** to `tools/rknpu_int8_geometries.json` (in the `geometries` array):

```json
{ "model": "selftest", "rows": 64, "cols": 64, "row_bytes": 64, "mode": 2 },
```

- [ ] **Step 2: Generate the blobs**

Run: `make gen-rknpu-int8-blobs 2>&1 | tail -10`
Expected: writes `assets/rknpu_matvec/64x64x64_m2.rknnblob` (64%16==0, 64%32==0 → passes generator constraints) alongside the existing 22.

- [ ] **Step 3: Verify it bundles**

Run: `ls assets/rknpu_matvec/64x64x64_m2.rknnblob && cargo check --target aarch64-unknown-none 2>&1 | grep -i "int8.*blob" | tail -1`
Expected: file exists; build reports 23 INT8 blobs bundled.

- [ ] **Step 4: Run host suite (no regressions from the new blob)**

Run: `cargo test-host 2>&1 | grep "test result:" | tail -3` → no failures

- [ ] **Step 5: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
git add tools/rknpu_int8_geometries.json assets/rknpu_matvec/64x64x64_m2.rknnblob
git commit -m "feat(rknpu): add 64x64 INT8 selftest regcmd blob

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 4: `npu_int8_selftest()` — bit-exact NPU-vs-CPU proof

**Files:**
- Modify: `src/drivers/npu.rs` (add `SelftestResult`, `selftest_fixture()`, `npu_int8_selftest()`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `rknpu_run_llm_int8_matvec`, `LlmInt8MatVecRequest`, `INT8_K_TILE/N_TILE`, `Rk3588Npu`'s `core.map.base` + `precision_caps`, `last_npu_id`.
- Produces: `pub struct SelftestResult { pub ran: bool, pub passed: bool, pub npu_id: u32, pub rows: usize, pub mismatches: usize, pub first_expected: i32, pub first_got: i32 }` and `pub fn npu_int8_selftest() -> SelftestResult` (runs on the active global backend; `ran=false` if backend isn't RK3588).

- [ ] **Step 1: Write the fixture self-consistency test** (`mod npu_selftest_fixture_tests`) — verifies the known data + tiled-pack + CPU reference are internally correct (the NPU run itself is on-silicon only):

```rust
#[cfg(test)]
mod npu_selftest_fixture_tests {
    // Mirror of selftest_fixture: deterministic int8 W[r][c], x[c], CPU int32 ref.
    const ROWS: usize = 64;
    const COLS: usize = 64;
    fn w_val(r: usize, c: usize) -> i8 { (((r * 7 + c * 3) % 11) as i32 - 5) as i8 }
    fn x_val(c: usize) -> i8 { ((c % 7) as i32 - 3) as i8 }
    fn tiled_index(r: usize, c: usize, cols: usize) -> usize {
        (r / 32) * 32 * cols + (c / 32) * 1024 + (c % 32) + (r % 32) * 32
    }
    #[test]
    fn tiled_pack_matches_rowmajor_reference() {
        // pack W into tiled buffer, then matmul THROUGH the tiled index; compare
        // to a row-major int32 reference. Proves the fixture is self-consistent.
        let mut tiled = vec![0i8; ROWS * COLS];
        for r in 0..ROWS { for c in 0..COLS { tiled[tiled_index(r, c, COLS)] = w_val(r, c); } }
        let x: Vec<i8> = (0..COLS).map(x_val).collect();
        for r in 0..ROWS {
            let mut acc_ref = 0i32;
            let mut acc_tiled = 0i32;
            for c in 0..COLS {
                acc_ref += w_val(r, c) as i32 * x[c] as i32;
                acc_tiled += tiled[tiled_index(r, c, COLS)] as i32 * x[c] as i32;
            }
            assert_eq!(acc_ref, acc_tiled, "row {r}");
        }
    }
}
```

- [ ] **Step 2: Run it** → PASS

Run: `cargo test-host npu_selftest_fixture_tests 2>&1 | tail -3`

- [ ] **Step 3: Implement** in `src/drivers/npu.rs` (the fixture helper + the bare-metal selftest):

```rust
pub struct SelftestResult {
    pub ran: bool,
    pub passed: bool,
    pub npu_id: u32,
    pub rows: usize,
    pub mismatches: usize,
    pub first_expected: i32,
    pub first_got: i32,
}

const SELFTEST_ROWS: usize = 64;
const SELFTEST_COLS: usize = 64;
#[inline] fn selftest_w(r: usize, c: usize) -> i8 { (((r * 7 + c * 3) % 11) as i32 - 5) as i8 }
#[inline] fn selftest_x(c: usize) -> i8 { ((c % 7) as i32 - 3) as i8 }
#[inline] fn selftest_tiled_index(r: usize, c: usize, cols: usize) -> usize {
    (r / 32) * 32 * cols + (c / 32) * 1024 + (c % 32) + (r % 32) * 32
}

/// Run a known 64x64 INT8 matvec on the NPU and compare to a CPU int32 reference.
/// Bit-exact (integer matmul). Runs only when the global backend is RK3588(s).
pub fn npu_int8_selftest() -> SelftestResult {
    let id = last_npu_id();
    let mut res = SelftestResult {
        ran: false, passed: false, npu_id: id, rows: SELFTEST_ROWS,
        mismatches: 0, first_expected: 0, first_got: 0,
    };
    with_global_backend(|backend| {
        // Resolve the RK3588 MMIO base + caps; bail (ran=false) on any other backend.
        let (base, caps) = match backend {
            NpuBackend::Rk3588(d) => (d.core.map.base, d.core.map.precision_caps),
            NpuBackend::Rk3588s(d) => (d.core.map.base, d.core.map.precision_caps),
            _ => return,
        };
        res.ran = true;
        // Build tiled weights + row-major input.
        let mut weights = [0i8; SELFTEST_ROWS * SELFTEST_COLS];
        for r in 0..SELFTEST_ROWS {
            for c in 0..SELFTEST_COLS {
                weights[selftest_tiled_index(r, c, SELFTEST_COLS)] = selftest_w(r, c);
            }
        }
        let mut input = [0i8; SELFTEST_COLS];
        for c in 0..SELFTEST_COLS { input[c] = selftest_x(c); }
        let mut out = [0i32; SELFTEST_ROWS];
        let mut req = LlmInt8MatVecRequest {
            weights_int8: &weights,
            w_scale: 1.0,
            input_int8: &input,
            a_scale: 1.0,
            rows: SELFTEST_ROWS,
            cols: SELFTEST_COLS,
            row_bytes: SELFTEST_COLS,
            output_int32: &mut out,
        };
        if rknpu_run_llm_int8_matvec(base, &caps, &mut req).is_err() {
            return; // ran=true, passed=false (dispatch failed: blob/HW/geometry)
        }
        // CPU int32 reference over row-major W,x; bit-exact compare.
        let mut mism = 0usize;
        let mut first_exp = 0i32;
        let mut first_got = 0i32;
        for r in 0..SELFTEST_ROWS {
            let mut acc = 0i32;
            for c in 0..SELFTEST_COLS { acc += selftest_w(r, c) as i32 * selftest_x(c) as i32; }
            if acc != out[r] {
                if mism == 0 { first_exp = acc; first_got = out[r]; }
                mism += 1;
            }
        }
        res.mismatches = mism;
        res.first_expected = first_exp;
        res.first_got = first_got;
        res.passed = mism == 0;
    });
    res
}
```

(If borrow/visibility friction arises accessing `d.core.map` from `npu_int8_selftest` — `core`/`map` are private — add a small `pub(crate) fn rk3588_base_caps(&self) -> (usize, PrecisionCaps)` on `Rk3588Npu`/`Rk3588sNpu` and use it instead of touching fields directly. Report which you did.)

- [ ] **Step 4: Compile + host tests**

Run: `cargo check --target aarch64-unknown-none 2>&1 | tail -1` → `Finished`
Run: `cargo test-host npu_selftest_fixture_tests 2>&1 | tail -3` → PASS
Run: `cargo test-host 2>&1 | grep "test result:" | tail -3` → no failures

- [ ] **Step 5: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add src/drivers/npu.rs tests/kernel_unit_tests.rs
git commit -m "feat(npu): npu_int8_selftest — bit-exact NPU-vs-CPU 64x64 INT8 proof

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 5: CLI verbs — `npu probe` / `npu power-on` / `npu int8-selftest` + diagnostics

**Files:**
- Modify: `src/drivers/cru_rk3588.rs` (add `npu_power_diagnostics()`)
- Modify: `src/drivers/npu.rs` (add `read_npu_status_reg()` if not already reachable)
- Modify: `src/kernel/cli.rs` (split the `npu` verb)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `cru_rk3588::power_on_pd_npu` (T1), `npu::last_npu_id`/`npu_int8_selftest` (T2,T4), existing `write_bytes`/`write_u64`/`write_byte_char`, `split_once_space`.
- Produces: `cru_rk3588::npu_power_diagnostics() -> NpuPowerDiag { clkgate25: u32, softrst25: u32, pmu_repair: u32, pmu_mem_sts: u32, pmu_biu_sts: u32 }`.

- [ ] **Step 1: Write a tiny formatter test** (`mod npu_subcmd_tests`) for the selftest result line:

```rust
#[cfg(test)]
mod npu_subcmd_tests {
    fn fmt(passed: bool, id: u32, mism: usize) -> String {
        format!("int8-selftest: {} npu_id=0x{:08x} mismatches={}",
                if passed { "PASS" } else { "FAIL" }, id, mism)
    }
    #[test]
    fn formats_pass_and_fail() {
        assert_eq!(fmt(true, 0x35880001, 0), "int8-selftest: PASS npu_id=0x35880001 mismatches=0");
        assert_eq!(fmt(false, 0, 64), "int8-selftest: FAIL npu_id=0x00000000 mismatches=64");
    }
}
```

- [ ] **Step 2: Run it** → PASS

Run: `cargo test-host npu_subcmd_tests 2>&1 | tail -3`

- [ ] **Step 3: Add `npu_power_diagnostics()`** in `src/drivers/cru_rk3588.rs`:

```rust
pub struct NpuPowerDiag {
    pub clkgate25: u32,
    pub softrst25: u32,
    pub pmu_repair: u32,
    pub pmu_mem_sts: u32,
    pub pmu_biu_sts: u32,
}

/// Snapshot the CRU/PMU registers relevant to NPU power for the `npu probe` dump.
pub fn npu_power_diagnostics() -> NpuPowerDiag {
    NpuPowerDiag {
        clkgate25: cru_read(CLKGATE_CON_BASE + 25 * 4),
        softrst25: cru_read(SOFTRST_CON_BASE + 25 * 4),
        pmu_repair: pmu_r(0x290),
        pmu_mem_sts: pmu_r(0x1f8),
        pmu_biu_sts: pmu_r(0x118),
    }
}
```

- [ ] **Step 4: Split the `npu` verb** in `src/kernel/cli.rs`. Replace the `} else if name == b"npu" { write_npu_status(uart); ` block with subcommand dispatch:

```rust
} else if name == b"npu" {
    let (sub, _rest) = crate::kernel::console_predicates::split_once_space(args);
    if sub.is_empty() || sub == b"status" {
        write_npu_status(uart);
    } else if sub == b"probe" {
        write_npu_probe(uart);
    } else if sub == b"power-on" {
        let ok = drivers::cru_rk3588::power_on_pd_npu();
        write_bytes(uart, if ok { b"npu power-on: domain reported ON\r\n" }
                          else { b"npu power-on: a poll timed out (see npu probe)\r\n" });
    } else if sub == b"int8-selftest" {
        write_npu_int8_selftest(uart);
    } else {
        write_bytes(uart, b"npu: usage: npu [status|probe|power-on|int8-selftest]\r\n");
    }
```

Then add the two writer fns near `write_npu_status` (use `write_bytes`/`write_u64`/`write_byte_char`; for hex, format the u32 nibble-by-nibble or reuse an existing hex writer if present — check for `write_hex`/`write_hex_u32` first and use it, else add a local nibble loop):

```rust
fn write_npu_probe(uart: &mut drivers::uart::Uart) {
    let d = drivers::cru_rk3588::npu_power_diagnostics();
    write_bytes(uart, b"npu probe: id=");
    write_u64(uart, drivers::npu::last_npu_id() as u64);
    write_bytes(uart, b" clkgate25=");
    write_u64(uart, d.clkgate25 as u64);
    write_bytes(uart, b" softrst25=");
    write_u64(uart, d.softrst25 as u64);
    write_bytes(uart, b" pmu_repair=");
    write_u64(uart, d.pmu_repair as u64);
    write_bytes(uart, b" pmu_mem_sts=");
    write_u64(uart, d.pmu_mem_sts as u64);
    write_bytes(uart, b" pmu_biu_sts=");
    write_u64(uart, d.pmu_biu_sts as u64);
    uart.write_byte(b'\r'); uart.write_byte(b'\n');
}

fn write_npu_int8_selftest(uart: &mut drivers::uart::Uart) {
    let r = drivers::npu::npu_int8_selftest();
    if !r.ran {
        write_bytes(uart, b"int8-selftest: SKIPPED (NPU backend not active; run when npu probe shows a live id)\r\n");
        return;
    }
    write_bytes(uart, if r.passed { b"int8-selftest: PASS" } else { b"int8-selftest: FAIL" });
    write_bytes(uart, b" npu_id=");
    write_u64(uart, r.npu_id as u64);
    write_bytes(uart, b" rows=");
    write_u64(uart, r.rows as u64);
    write_bytes(uart, b" mismatches=");
    write_u64(uart, r.mismatches as u64);
    if !r.passed {
        write_bytes(uart, b" first_expected=");
        write_u64(uart, r.first_expected as i64 as u64);
        write_bytes(uart, b" first_got=");
        write_u64(uart, r.first_got as i64 as u64);
    }
    uart.write_byte(b'\r'); uart.write_byte(b'\n');
}
```

(Decimal output via `write_u64` is fine; if a hex writer exists, prefer it for `id`/register values for readability — check and use it, report which.)

- [ ] **Step 5: Compile + host tests + full sweep**

Run: `cargo check --target aarch64-unknown-none 2>&1 | tail -1` → `Finished`
Run: `cargo test-host 2>&1 | grep "test result:" | tail -3` → no failures

- [ ] **Step 6: Commit**

```bash
git rev-parse --abbrev-ref HEAD && git status --short
cargo fmt
git add src/drivers/cru_rk3588.rs src/drivers/npu.rs src/kernel/cli.rs tests/kernel_unit_tests.rs
git commit -m "feat(npu): npu probe/power-on/int8-selftest CLI verbs + power diagnostics

Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>"
```

---

## Task 6: On-silicon bring-up + verification (USER hardware loop)

**Files:** none (hardware).

- [ ] **Step 1: Build + flash**

```
make image-orangepi-5b
sudo make flash-image IMAGE=.state/rk3588-boot/nexusai-5b.img DEVICE=/dev/diskNN FLASH_CONFIRM=1
```
(`make flash-list` to find the SD device.)

- [ ] **Step 2: Boot + read the NPU lines.** Expect `nexusai: npu backend rk3588` (if power-up + probe succeeded). If still `stub`, continue to Step 3.

- [ ] **Step 3: Diagnose from the CLI (no reflash needed to inspect).**
  - `npu probe` → read `id=` (the real NPU ID; non-zero means the block is alive), and `pmu_repair`/`pmu_mem_sts`/`pmu_biu_sts` (which power step didn't complete).
  - `npu power-on` → re-run the sequence; see if it reports ON.
  - If a poll never clears, the `PD_NPU_*` bit consts (Task 1) are wrong → correct them from the rockchip reference using the observed register values, rebuild/reflash.

- [ ] **Step 4: Prove compute.** `npu int8-selftest` → expect `int8-selftest: PASS npu_id=0x… mismatches=0`. That is the definition of done: the NPU executed a bit-exact INT8 matvec.

- [ ] **Step 5: Record the real NPU_ID** observed, and update `Rk3588Npu::new()`'s `expected_id` constant + (if needed) the `reg_id`/`reg_status` offsets to the validated values; re-commit. Update memory with the on-silicon result.

---

## Self-Review

**Spec coverage:**
- §5.1 `power_on_pd_npu` + boot call → Task 1. ✓
- §5.2 probe instrumentation (log + relax + reg-map correction) → Task 2 (correction finalized in Task 6 Step 5 once the real ID is observed — correct sequencing, since the true values are HW-revealed). ✓
- §5.3 selftest blob + `npu_int8_selftest` (tiled known data, bit-exact) → Tasks 3 + 4. ✓
- §5.4 CLI verbs + diagnostics → Task 5. ✓
- §7 testing (host predicates/fixtures + on-silicon DoD) → per-task host tests + Task 6. ✓
- Non-goals (no LLM/model on board, no IOMMU/DVFS, no INT4) respected — nothing in the plan adds them. ✓

**Placeholder scan:** Task 1's `PD_NPU_*` bit consts are reference-sourced HW values with a precise derivation instruction + on-board validation loop (Task 6) — a genuine datasheet dependency, not a vague "TODO." Everything else has complete code. No "add error handling"/"similar to" placeholders.

**Type consistency:** `power_on_pd_npu()->bool` (T1) consumed in T5 CLI; `last_npu_id()->u32` (T2) consumed in T4/T5; `npu_int8_selftest()->SelftestResult` (T4) consumed in T5; `NpuPowerDiag` fields (T5 Step 3) match their use in `write_npu_probe`; `LlmInt8MatVecRequest` fields match the M1 dossier; `INT8_K_TILE/N_TILE`, `RKNPU2_INT8_MODE` consistent. The tiled index in T4 fixture, T4 impl, and the M1 oracle are identical.

**Risk note for the implementer:** Task 1's PMU bits are the load-bearing unknown — implement the structure exactly, source the bits from the cited rockchip files, and expect Task 6 to iterate. Do NOT block Tasks 2–5 on Task 1 being silicon-correct; they're independent and host-testable. Selftest `passed` can only be confirmed on the board (Task 6).
