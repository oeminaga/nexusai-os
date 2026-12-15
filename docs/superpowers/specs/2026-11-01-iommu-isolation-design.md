# IOMMU DMA isolation (RK3588 NPU first) — design

Date: 2026-11-01. Status: draft, awaiting operator approval.

## Intent

Today every DMA-capable master can reach all of RAM. The NPU's IOMMU is
left in bypass (`rknpu/mod.rs` "1:1 PA addressing"; `job.rs`
`force_mmu_bypass_for_core`), and the VOP2 IOMMU is bypassed in `main.rs`.
For a HIPAA-bound image that is a blast-radius problem: a bad regcmd, a
firmware bug or a hostile descriptor can read or overwrite kernel memory,
keys and PHI. Goal: each master can reach only the buffers the kernel has
mapped for it, and everything else faults.

## Goals

- Deny-by-default per-master domains: unmapped IOVA faults.
- **Automatic activation on IOMMU-capable silicon.** No operator opt-in. A
  per-SoC capability table says which masters have an IOMMU; where one is
  present and probes healthy, isolation is on. Where the chip has none
  (QEMU virt, Raspberry Pi, AM62x profiles today), the code is a compile-
  or run-time no-op and existing behavior is unchanged.
- First master: RK3588/RK3588S NPU (two IOMMU banks per core at
  `0xFDAB9000` / `0xFDABA000`, bank list in `kernel/memory.rs`).
- Pure, host-testable core so the logic is covered by
  `tests/kernel_unit_tests.rs` / `tests/real_modules.rs` (no replicas).
- Faults are audited and stop the offending job.

## Non-goals

- VOP2, rkvdec, xHCI, GMAC isolation (follow-ups reusing the core).
- ARM SMMUv3 / QEMU virt emulation of an IOMMU.
- Protecting against physical access or side channels (out of scope per
  `SECURITY.md`).

## Anti-goals

- Silently breaking NPU inference: a mapping bug must not look like a
  working-but-slow system. A probe failure must be loud.
- A second parallel allocation path: NPU buffers keep coming from
  `rknpu/mem.rs`; mapping is layered on top.

## Parts

1. `src/kernel/iommu.rs` — pure core. Rockchip two-level tables (DTE page
   of 1024 entries → PTE page of 1024 entries, 4 KiB pages, 32-bit IOVA),
   `Domain { map, unmap, translate }`, deny-by-default, IOVA allocator.
2. `src/kernel/iommu_caps.rs` (or a table in the core) — SoC capability
   table: which masters have which IOMMU banks on the active profile.
3. `src/drivers/rknpu/iommu.rs` — register driver: set DTE address, zap
   TLB, enable paging with stall handling, fault status/IRQ decode, and a
   probe (register read-back sanity) before enabling. TRM-traceable
   offsets.
4. Wiring: `rknpu/mem.rs` maps each allocation into the core's domain and
   hands out IOVAs; `job.rs` replaces `force_mmu_bypass_for_core` with the
   enable path when isolation is active; regcmd/DMA addresses become IOVAs.
5. Faults: new `AuditAction` (29/30 are taken; take the next free value),
   job aborted, domain left faulted until reset.
6. CLI: `iommu status` (per-master state, mapped bytes, fault counts).

## Activation policy

- Cargo feature `iommu`, **default-on**, effective only under `soc-rk3588`
  (the capability table is empty elsewhere).
- Runtime: capability table says "present" → probe → enable. Probe failure
  falls back to today's bypass with a loud console line and an audit row.
  (My call: fail-open-with-alert rather than refusing to bring up the NPU,
  so a probe quirk cannot brick inference. A strict mode that fails closed
  is a small follow-up if the compliance owner wants it.)
- Kill switch for bring-up: `iommu off` at the console and a build-time
  `NEXUSAI_IOMMU=0`, both audited. This is for debugging, not for
  production images.

## Constraints

- `no_std`; no new dependencies. Page tables come from the frame
  allocator, below 4 GiB (the IOMMU's table pointer is 32-bit) — and
  interplay with `npu-high-dram-model-heap` must be checked: with an
  IOMMU, buffers above 4 GiB become reachable, which is a benefit but
  must not be assumed on the first pass.
- Keep existing memory-note comments; cite the TRM / mainline
  `rockchip-iommu.c` as reference for the register sequence.
- Compliance: new audit action and config change documented in the UCF
  (then `ucf_export.py --emit`); cite SOC 2 CC6.1, HIPAA 164.312(a)(1),
  IEC 62304 §5.5.2.

## Verification

- Host unit tests: map/unmap/translate, unmapped IOVA faults, overlap and
  alignment rejection, table exhaustion, IOVA allocator reuse.
- `cargo check` for `aarch64-unknown-none` with defaults and
  `--no-default-features`; fmt and clippy per `AGENTS.md`.
- QEMU has no Rockchip IOMMU, so the register driver is **not**
  exercised there; the capability table must yield a clean no-op (existing
  `make test-cli` must still pass).
- Board verification (Orange Pi 5B) is pending after code lands: enable,
  run `npu int8-selftest`, then a deliberate out-of-domain access to
  confirm the fault is raised and audited.

## Reference: mainline `drivers/iommu/rockchip-iommu.c` (read 2026-11-01)

Summary of the mainline driver, to be re-checked against the TRM and the
source before coding (the extract came via a summarising fetch, not a
verbatim read).

- Registers: DTE_ADDR 0x00, STATUS 0x04, COMMAND 0x08, PAGE_FAULT_ADDR
  0x0C, ZAP_ONE_LINE 0x10, INT_RAWSTAT 0x14, INT_CLEAR 0x18, INT_MASK
  0x1C, INT_STATUS 0x20, AUTO_GATING 0x24. Matches the offsets already
  used in `npu.rs` / `job.rs` (DTE +0x00, STATUS +0x04).
- Commands: 0 ENABLE_PAGING, 1 DISABLE_PAGING, 2 ENABLE_STALL,
  3 DISABLE_STALL, 4 ZAP_CACHE, 5 PAGE_FAULT_DONE, 6 FORCE_RESET.
- Enable order: stall → (optional) force reset using the 0xCAFEBABE DTE
  read-back check → per bank: write DTE_ADDR, ZAP_CACHE, INT_MASK=0x3,
  AUTO_GATING bit31 → ENABLE_PAGING (poll STATUS bit0) → DISABLE_STALL.
- Fault IRQ: read INT_STATUS and PAGE_FAULT_ADDR, STATUS bit5 = write
  fault, ZAP_CACHE then PAGE_FAULT_DONE, write INT_CLEAR.
- Format: 1024-entry DT and PT, 4 KiB pages. **v1** (`rockchip,iommu`):
  32-bit table/page addresses, tables must sit below 4 GiB. **v2**
  (`rockchip,rk3568-iommu`): 40-bit addresses via extension bits, PTE has
  a security bit.
- The upstream RK3588 NPU MMU nodes use `rockchip,rk3588-iommu` with
  fallback `rockchip,rk3568-iommu`, i.e. the **v2 format** (Tomeu
  Vizoso's rocket series; DTS patches on linux-rockchip, 2025). So the
  "tables below 4 GiB" and "32-bit IOVA" assumptions above are v1-only;
  the core must be parameterised by format version and the RK3588 profile
  should select v2. To be confirmed on the board by a DTE/PTE round trip.
- Mainline `rocket` (`drivers/accel/rocket/`) is a second reference for
  how an NPU driver sits on top of this IOMMU.

### Additional references (checked 2026-11-01)

- Bank map confirmed against the upstream DTS (v9 series): core0 two banks
  `0xFDAB9000`/`0xFDABA000`, core1 `0xFDACA000`, core2 `0xFDADA000`, each
  `0x100` bytes; IRQs GIC SPI 110/111/112; compatible
  `rockchip,rk3588-iommu` + fallback `rockchip,rk3568-iommu` (mainline
  match table has no rk3588 string, so it binds the v2 ops). Matches
  `RK3588_NPU_CORE_MMU_BANKS` in `kernel/memory.rs`.
- Vendor `drivers/rknpu/rknpu_iommu.c` (rockchip/armbian rk-6.1) writes no
  IOMMU registers: it is IOVA allocation + `iommu_map_sg` + multi-domain
  switching on top of the mainline driver, with IOVAs capped at 4 GiB.
  First version follows the 32-bit IOVA window and a single domain per
  core; multi-domain switching is out of scope.
- Generic API shape mirrored (names/semantics only, no code copied; Linux
  is GPL-2.0): prot flags READ=1 WRITE=2 (CACHE/NOEXEC/MMIO/PRIV later),
  domain ops map/unmap/iova_to_phys/flush, domain types BLOCKED /
  IDENTITY / UNMANAGED, aperture start/end, fault callback
  `(iova, read|write)`. BLOCKED is the natural post-fault state.

## Open risks

- The NPU core liveness blocker in `docs/npu-secure-firewall-task.md` may
  still affect board testing; its current status is unverified.
- RK3588 NPU IOMMU quirks (stall/zap ordering, per-bank DTE) are known
  only from mainline and captures; expect board iteration.

## Left to the builder

Module split details, IOVA window layout, exact audit action number, and
test fixtures.
