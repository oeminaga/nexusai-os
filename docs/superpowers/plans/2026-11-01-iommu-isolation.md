# IOMMU DMA Isolation (RK3588 NPU) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Confine the RK3588 NPU's DMA to buffers the kernel has mapped, automatically on IOMMU-capable silicon, with audited faults.

**Architecture:** A pure, host-tested page-table/domain core (`kernel/iommu.rs`, Rockchip v1+v2 formats), a pure activation-policy module, and a register driver written against a small `Bank` trait so the enable/fault sequences are host-testable with a fake. `rknpu/mem.rs` and `job.rs` are wired to map buffers and replace the forced-bypass path when the policy says "isolated".

**Tech Stack:** Rust `no_std` (core/alloc), existing `kernel::frame_allocator`, `kernel::audit`, host tests in `tests/kernel_unit_tests.rs`.

**Spec:** `docs/superpowers/specs/2026-11-01-iommu-isolation-design.md`

## Global Constraints

- `no_std`, no new dependencies; pure logic must compile for the host test crate via `#[path]` (no `alloc` of device memory inside the pure core — tables are supplied through a trait).
- Cargo feature `iommu`, default-on, effective only with `soc-rk3588`; elsewhere a no-op.
- Probe failure → fall back to today's bypass with console line + audit row (fail-open-with-alert). Kill switch: console `iommu off`, build env `NEXUSAI_IOMMU=0`, both audited.
- RK3588 NPU banks (`kernel/memory.rs` `RK3588_NPU_CORE_MMU_BANKS`): core0 `0xFDAB9000`/`0xFDABA000`, core1 `0xFDACA000`, core2 `0xFDADA000`; IRQ SPI 110/111/112. A zero entry means no bank — never touch it.
- Registers: DTE_ADDR 0x00, STATUS 0x04, COMMAND 0x08, PAGE_FAULT_ADDR 0x0C, ZAP_ONE_LINE 0x10, INT_RAWSTAT 0x14, INT_CLEAR 0x18, INT_MASK 0x1C, INT_STATUS 0x20, AUTO_GATING 0x24. Commands: 0 ENABLE_PAGING, 1 DISABLE_PAGING, 2 ENABLE_STALL, 3 DISABLE_STALL, 4 ZAP_CACHE, 5 PAGE_FAULT_DONE, 6 FORCE_RESET. STATUS bits: 0 paging, 1 fault, 2 stall, 5 fault-is-write. INT mask 0x3.
- Tables: 1024-entry DT and PT, 4 KiB pages. DTE/PTE format is a parameter (`V1`: 32-bit, bits 31:12; `V2`: 40-bit with extension bits, PTE security bit). RK3588 profile selects `V2` (to be confirmed on the board).
- First version: one domain per core, 32-bit IOVA window, `READ`/`WRITE` only.
- Mirror Linux API names/semantics only; copy no GPL code. Keep dated, "why"-style comments; cite TRM / mainline `rockchip-iommu.c`, SOC 2 CC6.1, HIPAA 164.312(a)(1), IEC 62304 §5.5.2.
- New `AuditAction` takes the next free value after 30 (`SystemReset`): `IommuFault = 31`, name `IOMMU_FAULT`.
- Run before each commit: `cargo fmt --check`; host tests with `--target host-tuple`; `cargo check --target aarch64-unknown-none --no-default-features`.

## Review Focus

- Unaligned or zero-length map/unmap requests → rejected, no partial mapping left behind.
- Overlapping map of an already-mapped IOVA → rejected (never silently remapped).
- Unmap of a never-mapped range → error/zero, tables unchanged.
- Page-table page allocation failure mid-map → previously mapped pages in that call rolled back.
- Core with a zero bank entry (cores 1/2 second slot) → never accessed by driver or probe.
- Probe fails on one bank of a two-bank core → whole core falls back to bypass, not half-enabled.
- Fault during a job → job aborted, domain BLOCKED, audit row written once (no IRQ storm re-logging).
- Non-RK3588 build/profile → `decide` returns Bypass with reason `NoHardware`, zero MMIO touched.

---

### Task 1: Pure IOMMU core

**Files:**
- Create: `src/kernel/iommu.rs`
- Modify: `tests/kernel_unit_tests.rs` (add `#[path = "../src/kernel/iommu.rs"] mod iommu;` beside the other pure modules, and tests)
- Modify: `src/kernel/mod.rs` (declare `pub mod iommu;`)

**Interfaces:**
- Produces:
  - `pub enum Format { V1, V2 }`
  - `pub const PROT_READ: u8 = 1; pub const PROT_WRITE: u8 = 2;`
  - `pub trait PageAlloc { fn alloc_page(&mut self) -> Option<u64>; fn free_page(&mut self, pa: u64); fn write_u32(&mut self, pa: u64, idx: usize, v: u32); fn read_u32(&self, pa: u64, idx: usize) -> u32; }` (table pages are 4 KiB; `pa` is the page's physical address)
  - `pub enum IommuError { Unaligned, ZeroLen, Overlap, NotMapped, OutOfWindow, NoMemory, Blocked }`
  - `pub struct Domain { … }` with `Domain::new<A: PageAlloc>(fmt: Format, window: (u32, u32), a: &mut A) -> Result<Domain, IommuError>`, `dte_base(&self) -> u64`, `map<A>(&mut self, a: &mut A, iova: u32, pa: u64, len: usize, prot: u8) -> Result<(), IommuError>`, `unmap<A>(&mut self, a: &mut A, iova: u32, len: usize) -> Result<usize, IommuError>`, `translate<A>(&self, a: &A, iova: u32, write: bool) -> Result<u64, IommuError>`, `block(&mut self)`, `is_blocked(&self) -> bool`, `mapped_bytes(&self) -> usize`.

- [ ] **Step 1: Write failing tests** in `tests/kernel_unit_tests.rs` using an in-memory `FakePages` (HashMap page→[u32;1024]) implementing `PageAlloc`: `map_then_translate_roundtrip` (map 3 pages at 0x1000_0000→PA 0x8000_0000, translate each + offset), `unmapped_iova_denied`, `write_to_readonly_denied`, `unaligned_and_zero_len_rejected`, `overlap_rejected_and_tables_unchanged`, `unmap_returns_len_and_denies_afterwards`, `unmap_unmapped_is_error`, `alloc_failure_rolls_back_partial_map` (allocator that fails after N pages; assert `mapped_bytes()==0` and no leaked pages), `out_of_window_rejected`, `blocked_domain_denies_everything`, `v1_vs_v2_pte_encoding` (V1 PTE for PA 0x8000_1000 RW = `0x8000_1007`; V2 PTE for PA 0x1_8000_1000 encodes bits 35:32 in 11:8 and has valid/read/write bits 0/1/2).
- [ ] **Step 2: Run** `cargo test --locked --target host-tuple --test kernel_unit_tests iommu` — Expected: FAIL (module missing).
- [ ] **Step 3: Implement** `src/kernel/iommu.rs` per the interfaces. DT index = `iova >> 22`, PT index = `(iova >> 12) & 0x3ff`; DTE valid bit 0 + PT address; PTE flags bit0 valid, bit1 read, bit2 write; map is all-or-nothing (record newly allocated PT pages, free them on failure and clear written PTEs).
- [ ] **Step 4: Run** the same command — Expected: PASS.
- [ ] **Step 5: Commit** `feat(iommu): pure Rockchip page-table domain core with host tests`.

### Task 2: Capability table and activation policy

**Files:**
- Create: `src/kernel/iommu_caps.rs`
- Modify: `tests/kernel_unit_tests.rs`, `src/kernel/mod.rs`

**Interfaces:**
- Consumes: `iommu::Format`.
- Produces:
  - `pub struct MasterCaps { pub banks: [usize; 2], pub irq: u32, pub format: Format }`
  - `pub fn npu_caps(soc_rk3588: bool) -> Option<[MasterCaps; 3]>` (None off RK3588; banks equal `RK3588_NPU_CORE_MMU_BANKS`, passed in as a parameter so the module stays pure: `npu_caps(soc_rk3588: bool, banks: [[usize; 2]; 3])`)
  - `pub enum Mode { Isolated, Bypass(BypassReason) }`, `pub enum BypassReason { NoHardware, DisabledByBuild, DisabledByOperator, ProbeFailed }`
  - `pub fn decide(has_hw: bool, build_enabled: bool, operator_off: bool, probe_ok: bool) -> Mode`

- [ ] **Step 1: Write failing tests**: `decide_precedence` (NoHardware > DisabledByBuild > DisabledByOperator > ProbeFailed > Isolated, one assertion per combination), `npu_caps_none_off_rk3588`, `npu_caps_matches_bank_map` (core1/core2 second slot stays 0; irq 110/111/112; format V2).
- [ ] **Step 2: Run** `cargo test --locked --target host-tuple --test kernel_unit_tests iommu_caps` — Expected: FAIL.
- [ ] **Step 3: Implement** the functions above.
- [ ] **Step 4: Run** — Expected: PASS.
- [ ] **Step 5: Commit** `feat(iommu): capability table and activation policy`.

### Task 3: Register driver sequences over a `Bank` trait

**Files:**
- Create: `src/drivers/rknpu/iommu.rs`
- Modify: `src/drivers/rknpu/mod.rs` (declare module, `#[cfg(feature = "iommu")]`), `tests/kernel_unit_tests.rs` (pull in the file via `#[path]`; the file must keep MMIO behind the trait so it compiles on the host)

**Interfaces:**
- Consumes: `iommu::Domain::dte_base`.
- Produces:
  - `pub trait Bank { fn read(&self, off: usize) -> u32; fn write(&mut self, off: usize, v: u32); fn delay_us(&mut self, us: u32); }`
  - `pub struct MmioBank(usize)` (volatile impl, aarch64 only) and register/command constants from Global Constraints.
  - `pub fn probe<B: Bank>(b: &mut B) -> bool` — writes `0xCAFEBABE` to DTE_ADDR, reads back, then restores; false on mismatch.
  - `pub fn enable<B: Bank>(banks: &mut [B], dte: u32) -> Result<(), EnableError>` — mainline order: stall → per bank DTE_ADDR, ZAP_CACHE, INT_MASK=0x3 → ENABLE_PAGING (poll STATUS bit0, bounded) → DISABLE_STALL; on any timeout leaves paging disabled and returns `EnableError::Timeout`.
  - `pub fn disable<B: Bank>(banks: &mut [B])` — stall, DISABLE_PAGING, INT_MASK=0, DTE_ADDR=0, un-stall.
  - `pub struct FaultInfo { pub iova: u32, pub write: bool }`; `pub fn take_fault<B: Bank>(b: &mut B) -> Option<FaultInfo>` — reads INT_STATUS, PAGE_FAULT_ADDR, STATUS bit5, then ZAP_CACHE, PAGE_FAULT_DONE, INT_CLEAR; `None` when INT_STATUS is 0.

- [ ] **Step 1: Write failing tests** with a `FakeBank` that records `(op, off, val)`: `enable_sequence_order` (asserts the recorded command order matches mainline: ENABLE_STALL, DTE_ADDR write, ZAP_CACHE, INT_MASK=3, ENABLE_PAGING, DISABLE_STALL), `enable_timeout_leaves_paging_off` (fake never sets STATUS bit0 → `Err(Timeout)` and a DISABLE_PAGING was issued), `probe_detects_dead_bank` (fake ignoring writes → false), `take_fault_decodes_write_and_acks_once` (INT_STATUS=1, fault addr 0x1234_5000, STATUS bit5 → `FaultInfo{iova:0x1234_5000,write:true}`; second call returns None; ack writes present), `disable_zeros_dte`.
- [ ] **Step 2: Run** `cargo test --locked --target host-tuple --test kernel_unit_tests rknpu_iommu` — Expected: FAIL.
- [ ] **Step 3: Implement** per interfaces; poll loops bounded (1000 µs per mainline) via `delay_us`.
- [ ] **Step 4: Run** — Expected: PASS; also `cargo check --target aarch64-unknown-none --no-default-features --features soc-rk3588,iommu`.
- [ ] **Step 5: Commit** `feat(rknpu): iommu register sequences behind a Bank trait`.

### Task 4: Wire into NPU memory, job path, audit and feature

**Files:**
- Modify: `Cargo.toml` (add `iommu = []` to features and to `default`), `src/kernel/audit.rs` (add `IommuFault = 31`, name `"IOMMU_FAULT"` beside lines 109–165 patterns; extend any exhaustive match/`from_u8`), `src/drivers/rknpu/mem.rs` (`DmaBuffer` gains `iova() -> u32`; under isolation `alloc_coherent` maps the buffer into the core's domain and `iova()` returns the IOVA, otherwise `iova() == pa()`), `src/drivers/rknpu/job.rs` (replace `force_mmu_bypass_for_core` calls at lines ~513, 660, 706, 759 with `iommu_prepare_core(core)`, which enables paging when `Mode::Isolated` and falls back to the old bypass otherwise; regcmd/PC_DATA_ADDR/DMA addresses use `iova()`), `src/drivers/rknpu/irq.rs` (fault IRQ SPI 110/111/112 → `take_fault`, audit `IommuFault`, domain `block()`, abort job), `build.rs` (read `NEXUSAI_IOMMU`, default on), `tools/compliance/` UCF source (new control rows) then `python3 tools/compliance/ucf_export.py --emit`.
- Test: `tests/real_modules.rs` or `kernel_unit_tests.rs` for the audit enum.

**Interfaces:**
- Consumes: Tasks 1–3 (`Domain`, `decide`, `enable`, `take_fault`).
- Produces: `pub fn iommu_prepare_core(core: usize)`, `pub fn iommu_mode() -> iommu_caps::Mode`, `pub fn iommu_set_operator_off(off: bool)` (audited `ConfigChange`).

- [ ] **Step 1: Write failing test** `audit_iommu_fault_value_and_name` (value 31, string `"IOMMU_FAULT"`, round-trips through whatever conversion `AuditAction` already has).
- [ ] **Step 2: Run** `cargo test --locked --target host-tuple --tests audit` — Expected: FAIL.
- [ ] **Step 3: Implement** the audit variant, then the wiring: per-core `Domain` stored in a lock-guarded static; mapping happens in `alloc_coherent` after the existing 4 KiB alignment, with IOVAs bump-allocated from a 32-bit window (reuse freed ranges is out of scope); probe failure logs one console line via `console_log::status_note` and writes a `ConfigChange` audit row, then keeps today's bypass.
- [ ] **Step 4: Run** `cargo test --locked --target host-tuple --tests`, `cargo check --target aarch64-unknown-none` (default features) and `--no-default-features` — Expected: PASS, no new warnings under the clippy command from `AGENTS.md`.
- [ ] **Step 5: Commit** `feat(rknpu): isolate NPU DMA behind the IOMMU on RK3588`.

### Task 5: CLI, docs and non-regression

**Files:**
- Modify: `src/kernel/cli.rs` (verb `iommu status|off|on`; `status` prints mode, reason, per-core banks, mapped bytes, fault count; `off`/`on` call `iommu_set_operator_off`, audited), `HANDBOOK.md` (short section — note the RAG budget limit in memory: replace/trim rather than grow), `docs/architecture/rknpu-llm-offload.md` (one paragraph), `docs/PRODUCTION_READINESS.md` (note board verification pending).
- Test: existing `make test-cli`.

**Interfaces:**
- Consumes: `iommu_mode`, `iommu_set_operator_off`.

- [ ] **Step 1: Write failing test**: add an `iommu status` expectation to the `test-cli` scenario (on QEMU it must print `mode=bypass reason=NoHardware`).
- [ ] **Step 2: Run** `make test-cli` — Expected: FAIL on the new expectation.
- [ ] **Step 3: Implement** the CLI verb; ensure `off`/`on` are not recorded with secrets (no secrets involved) and are audited.
- [ ] **Step 4: Run** `make test-cli` and `cargo test --locked --target host-tuple --tests` — Expected: PASS. Then board checklist (documented, not run here): `iommu status` shows `mode=isolated`; `npu int8-selftest` passes; a deliberate out-of-window access raises an `IOMMU_FAULT` audit row and stops the job.
- [ ] **Step 5: Commit** `feat(cli): iommu status/on/off and docs`.

---

**Self-review notes:** spec coverage — core (T1), capability/auto-activation + kill switch + fail-open (T2, T4, T5), register driver (T3), wiring + faults + audit + UCF (T4), CLI + verification (T5). Signatures are consistent across tasks (`Domain::dte_base` feeds `enable`; `decide` feeds `iommu_mode`). Open items inherited from the spec (v2 confirmation, NPU liveness) are board-side and stay pending.
