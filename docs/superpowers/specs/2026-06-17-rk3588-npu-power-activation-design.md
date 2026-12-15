# RK3588 NPU Power Activation + On-Silicon INT8 Selftest

**Date:** 2026-06-17
**Status:** Design — pending review
**Owner:** Okyaz Eminaga
**Related memory:** `rknpu_int8_w8a8_hotpath_merged_2026_06_17.md`,
`rknpu_driver_port_2026_05_16.md`, `rknpu_regcmd_absolute_addresses_2026_05_31.md`
**Related spec:** `2026-06-16-rknpu2-rk3588-int8-boot-activation-design.md` (M1 — the
software offload path this builds on)

## 1. Summary & goal

Make the RK3588/RK3588S NPU **actually activate on real silicon** (Orange Pi 5B):
the boot probe must report `backend=rk3588` (not `stub`), and a **bit-exact INT8
matvec must execute on the NPU**, proven by a CLI selftest — with **no LLM runtime
or staged model needed on the board**.

M1 landed the full INT8 (w8a8) software offload path (tiled packing, dispatch,
22 bundled blobs, boot gate, visibility), host-validated and merged (faf2343).
But the first on-silicon boot showed `npu backend stub`: the RK3588 NPU silicon
block is **clocked but never powered** — there is no power-domain bring-up — so its
MMIO returns no valid ID and the probe falls back to Stub. This spec closes that
gap and proves real INT8 execution.

## 2. Background / current on-silicon state (verified by boot log)

- **NPU clocks + soft-reset ARE enabled at boot** — `cru_rk3588::enable_npu()`
  (`src/drivers/cru_rk3588.rs:250`) ungates `clk_npu`/`aclk_npu` (CLKGATE_CON[25]
  bits 0/1) and de-asserts SOFTRST_CON[25] bit 0. CRU base `0xFD7C_0000`.
- **NO NPU power-domain bring-up exists.** PMU base `0xFD8D_8000`. The codebase
  powers `PD_VOP` (`power_on_pd_vop`, `cru_rk3588.rs:417`) and `PD_VDPU`
  (`power_on_pd_vdpu`, `:491`) using a documented pattern, but there is no
  `power_on_pd_npu`. RK3588 gates the NPU behind `PD_NPUTOP` + `PD_NPU1`/`PD_NPU2`.
- **Probe** (`MmioNpuCore::probe`, `src/drivers/npu.rs:2262`) reads `NPU_ID@0x0000`,
  expects `0x3588_0001`, and returns `Unsupported` on mismatch. Unpowered silicon
  reads `0x0` ⇒ `Unsupported` ⇒ Stub. The `expected_id` and the generic register
  offsets (`reg_id=0x0000`, `reg_status=0x0010`) are **placeholders** not yet
  validated against the real RKNPU2 register map (`src/drivers/rknpu/regs.rs`).
- **The `npu` CLI verb is compiled into the board image** (`board-orangepi-5b`,
  boot log "uart cli ready") — `cli.rs` `name == b"npu"` → `write_npu_status`.
- **The board image (`make image-orangepi-5b`) has no LLM runtime** (`single_core`,
  no `agentic-os`) — fine: this effort needs only the CLI + NPU driver + a blob.

## 3. Non-goals (explicitly deferred)

- Full LLM inference on the board (needs an `agentic-os` image + multi-GB model
  staging + larger FS). The selftest is its prerequisite; that end-to-end path is
  a separate follow-on.
- NPU IOMMU setup, DVFS, multi-core (cores 1/2) — only what core-0 INT8 matvec
  needs. (`PD_NPU2`/core-2 powered only if trivially free; otherwise deferred.)
- INT4/Q4 silicon execution (still blocked on capture + precision constant).

## 4. Approach (chosen: boot-time bring-up + diagnostic CLI for HW iteration)

The `PD_NPU` PMU bit positions and the real NPU ID/version register are
**HW-validated unknowns**: derived from the rockchip-linux RK3588 reference, then
confirmed/iterated on the board. The design makes that iteration cheap by exposing
diagnostic CLI verbs, so a sequence tweak is informed by live register dumps
rather than blind reflashing.

## 5. Component design

### 5.1 `power_on_pd_npu()` — `src/drivers/cru_rk3588.rs`

Mirror `power_on_pd_vdpu` (`:491-568`) exactly, with NPU bits:
1. Enable parent/bus clocks the NPU domain needs (NPU clock gates already done in
   `enable_npu`; add any NPU AXI/root parents the reference shows).
2. Power-up domain logic: clear the `PD_NPUTOP` then `PD_NPU1` bits in
   `PMU_PWR_GATE_SFTCON[n]`; poll the corresponding `PWR_STATUS`/`REPAIR_STATUS`
   bit until the domain reads ON.
3. Memory power-cycle: gate → ~1 ms settle → ungate the NPU SRAM bits in
   `PMU_MEM_PWR_GATE_SFTCON[n]`; poll `MEM_PWR_STS` clear.
4. Release BIU bus-idle: clear the NPU `BIU_IDLE_SFTCON` bit; poll idle-ack clear.
- **Bit sourcing:** the `PD_NPUTOP`/`PD_NPU1`/`PD_NPU2` indices + PMU register
  offsets come from rockchip-linux `drivers/pmdomain/rockchip/pm-domains.c`
  (`rk3588_pm_domains[]`) and `dt-bindings/power/rk3588-power.h`. Recorded as named
  constants with a citation comment. **Validated on silicon (§7).**
- **Call site:** from `enable_npu()` BEFORE the clock-gate writes, so the domain is
  powered at boot. Bounded poll loops with timeout (no infinite hang if a bit is
  wrong) — on timeout, log and continue (probe then reports Stub, not a boot hang).

### 5.2 Probe instrumentation — `src/drivers/npu.rs`

- **Log the raw `reg_id` read** during probe (so the real NPU ID is visible on
  first boot — boot log + retained for `npu probe`).
- **Relax acceptance:** `0x0` or `0xFFFF_FFFF` ⇒ `Unsupported` (truly absent; correct
  on unpowered/QEMU — `soc-rk3588` already excludes QEMU). Any other value ⇒ treat
  as present; if `≠ expected_id`, log a one-line warning but PROCEED to the status
  check (don't hard-fail on the placeholder). This makes a powered NPU with a
  real-but-unexpected ID activate, and surfaces the true ID for correcting the
  constant.
- **Register-map correction:** confirm `reg_id`/`reg_status` offsets against the
  real RKNPU2 map (`src/drivers/rknpu/regs.rs` — the PC/INT/version registers). If
  the placeholder offsets are wrong, point the probe at the real version register.
  The `npu probe` dump (§5.4) drives this on silicon.

### 5.3 `npu_int8_selftest()` — `src/drivers/npu.rs` (compute proof)

- **Selftest blob:** a dedicated small geometry `64x64x64_m2.rknnblob` (rows=64,
  cols=64; satisfies rows%16==0, cols%32==0), generated by the host mtx512 tool.
  Add a `selftest` model entry to `tools/rknpu_int8_geometries.json` so
  `make gen-rknpu-int8-blobs` bakes it; build.rs bundles it like the rest.
- **Known data:** deterministic int8 weights `W[r][c]` and input `x[c]` from a
  fixed formula (small magnitudes so int32 accumulation is exact and hand-checkable).
- **Run:** pack `W` into the verified TILED layout
  (`(r/32)*32*cols + (c/32)*1024 + (c%32) + (r%32)*32`), `x` row-major; build
  `LlmInt8MatVecRequest`; call `rknpu_run_llm_int8_matvec(base, caps, req)`.
- **Check:** compute the CPU int32 triple-loop reference over row-major `W`,`x`;
  assert **bit-exact** equality with the NPU `output_int32[..64]`. Integer matmul is
  exact, so any mismatch is a real failure (also re-validates the tiling on silicon).
- **Return:** a `SelftestResult { ran: bool, passed: bool, npu_id: u32, mismatches:
  usize, first_expected: i32, first_got: i32 }` for the CLI to print.

### 5.4 Diagnostic CLI verbs — `src/kernel/cli.rs`

Extend the `npu` verb with a subcommand split (mirror the existing pattern):
- `npu` / `npu status` — existing `write_npu_status`.
- `npu probe` — re-run the probe; dump NPU_ID (raw), CRU CLKGATE_CON[25]/
  SOFTRST_CON[25], PMU power/mem/biu status for the NPU domain, and NPU_STATUS.
- `npu power-on` — re-run `power_on_pd_npu()` live; report each step's poll result.
- `npu int8-selftest` — run `npu_int8_selftest()`; print PASS/FAIL + `npu_id` +
  first/expected output + mismatch count.
All read-only-ish except `power-on` (re-runs the documented sequence). These are
the on-board iteration surface.

## 6. Data flow (selftest on silicon)

```
boot → enable_npu(): power_on_pd_npu() → clock gates → softrst deassert
     → init_global_backend() → probe(): read NPU_ID (logged)
         ├ 0x0/0xFFFFFFFF → Stub  (npu probe shows why)
         └ else → Rk3588 backend ACTIVE
shell: npu int8-selftest
     known int8 W (tiled) + x (row-major)
        → rknpu_run_llm_int8_matvec → NPU int32 out
     CPU int32 triple-loop (row-major W,x) → expected
     bit-exact compare → PASS/FAIL
```

## 7. Testing & verification

- **Host (`cargo test-host`):** selftest CPU-reference matmul + tiled-pack-then-
  matmul-through-index equality (mirror, reusing the M1 oracle pattern); probe
  relaxation predicate (0/0xFFFFFFFF→absent, else present); `power_on_pd_npu`
  register-offset/bit arithmetic (pure helpers; MMIO writes themselves are not
  host-testable). No `validate_hipaa` gates.
- **Bare-metal compile** (`cargo check --target aarch64-unknown-none`) +
  board build (`board-orangepi-5b`).
- **On-silicon (DoD):** flash `make image-orangepi-5b` → boot → `npu probe` shows a
  non-zero NPU_ID and the boot log shows `npu backend rk3588`; `npu int8-selftest`
  prints **PASS**. Iterate the `power_on_pd_npu` bits using `npu probe`/`npu power-on`
  dumps until probe succeeds and selftest passes.

## 8. Touch-point summary

| Area | File | Change |
|---|---|---|
| Power-domain bring-up | `src/drivers/cru_rk3588.rs` | add `power_on_pd_npu()`, call in `enable_npu()`; PMU NPU register/bit consts |
| Probe instrumentation | `src/drivers/npu.rs` | log raw NPU_ID; relax acceptance; correct reg map vs rknpu/regs.rs |
| Selftest | `src/drivers/npu.rs` | `npu_int8_selftest()` + `SelftestResult` |
| Selftest blob | `tools/rknpu_int8_geometries.json`, `assets/rknpu_matvec/64x64x64_m2.rknnblob` | add `selftest` geometry + generate/bundle |
| CLI verbs | `src/kernel/cli.rs` | `npu probe` / `npu power-on` / `npu int8-selftest` subcommands |
| Tests | `tests/kernel_unit_tests.rs` | selftest ref, probe-relax, pd-npu offset helpers |

## 9. Risks & mitigations

- **PD_NPU bits / PMU2 layout wrong** → NPU stays Stub. Mitigation: bounded polls
  (no boot hang), `npu probe`/`npu power-on` dumps to diagnose, iterate. This is the
  expected HW bring-up loop.
- **Real NPU ID/version register ≠ placeholder** → handled by logging + relaxation;
  correct the constant once observed.
- **Generic register-map offsets wrong** → the probe may read a non-ID register;
  `npu probe` dumping multiple offsets identifies the right one (cross-ref
  `rknpu/regs.rs`).
- **`cru_rk3588.rs` overlaps the parallel rkvdec session** (both touch RK3588
  power/clocks) → re-check branch state before each git action; if live HEAD-flips,
  isolate in a worktree (note: worktree needs the ignored `third_party/*` +
  `assets/video_raw.bin` symlinked, per the M1 session).
- **Powering only NPUTOP+NPU1** may be insufficient if the regcmd targets core 2 →
  the selftest geometry/blob targets core 0 (base `0xFDAB0000`); add `PD_NPU2` only
  if needed.
