# Mali-G610 AS0 Page-Table Wiring for MCU Firmware Fetch — Design

**Date:** 2026-06-20
**Status:** Approved (design); ready for implementation plan
**Sub-project of:** Mali-G610 OpenGL/GPU-accel effort (M0 walking-skeleton)

## Goal

Wire the GPU MMU address space 0 (AS0) and per-section page tables so the on-die
Cortex-M7 MCU can fetch `mali_csffw.bin` from DRAM at the virtual addresses the
firmware binary specifies. Until this lands, `fw::load_and_boot` returns
`McuBootFailed` by design (the MCU cannot read firmware it cannot address).

**Done criterion:** boot past `McuBootFailed` to MCU boot-done, **or** a clean
`AS_FAULTSTATUS` / `AS_FAULTADDRESS` diagnostic (an AS fault means the page
tables are wrong — which is exactly the signal needed to iterate). The compute
self-test (Step 6, app VM) is explicitly **out of scope** for this task.

## Grounding (authoritative sources)

The RK3588 Mali-G610 is driven by mainline **panthor** (the driver Armbian ships
for the Orange Pi 5 family). All register layouts, the page-table format, and the
AS programming sequence are transcribed from, and must match:

- `drivers/gpu/drm/panthor/panthor_mmu.c` — AS enable sequence, `transcfg`/
  `memattr` derivation, `io_pgtable_cfg` (format `ARM_64_LPAE_S1`, `pgsize_bitmap
  = SZ_4K | SZ_2M`, `ias = va_bits`, `oas = pa_bits`).
- `drivers/gpu/drm/panthor/panthor_mmu_regs.h` — AS register offsets + the
  `AS_TRANSCFG_*` / `AS_MEMATTR_AARCH64_*` / `AS_COMMAND_*` / `AS_STATUS_*`
  encodings (values listed under "Constants" below).
- `drivers/gpu/drm/panthor/panthor_gpu_regs.h` — `GPU_MMU_FEATURES = 0x14`,
  `VA_BITS = x & GENMASK(7,0)`, `PA_BITS = (x >> 8) & GENMASK(7,0)`.
- `drivers/iommu/io-pgtable-arm.c` — `arm_lpae_prot_to_pte` (the AP/XN/nG/AttrIndx
  leaf-descriptor encoding) and the standard ARM-LPAE MAIR.
- `drivers/gpu/drm/panthor/panthor_fw.c` / `panthor_fw.h` — FW binary IFACE entry
  flags (RD/WR/EX) and the fixed per-section VA layout the MCU expects.

Principle (project rule): transcribe + verify against these refs; do not guess.

## Architecture (Approach A: pure descriptor/index logic + HW-gated walk)

Two layers, matching the existing split in `mmu.rs` ("PURE builders" + a
`#[cfg(target_os = "none")]` AS-programming half):

### Pure layer (`src/drivers/mali/mmu.rs`, host-testable)

- `page_pte(pa: u64, sec_flags: u32, memattr_idx: u64) -> u64`
  Complete `ARM_64_LPAE_S1` last-level (L3) page descriptor. Replaces the
  incomplete `block_desc` (which today sets only AttrIndx/SH/AF/valid). Encodes,
  per `arm_lpae_prot_to_pte`:
  - `nG` (bit 11) — always.
  - AP (bits 7:6): `AP_RDONLY` (bit 7) when `RD && !WR`; otherwise `AP_UNPRIV`
    (bit 6) = read/write.
  - `XN` (bits 54:53 = 0b11) when the section is **not** executable (`!EX`).
  - `AF` (bit 10), `SH_IS` (bits 9:8 = 0b11, inner-shareable), `AttrIndx`
    (`memattr_idx << 2`), `TYPE_PAGE` (bits 1:0 = 0b11), `VALID`.
  - Output address: `pa & 0x0000_FFFF_FFFF_F000`.
- `pte_index(va: u64, level: u8) -> usize` — 9-bit table index for level 0..3
  (`(va >> (12 + 9*(3-level))) & 0x1FF`).
- `transcfg(va_bits: u32, coherent: bool) -> u64`
  `= AS_TRANSCFG_PTW_MEMATTR_WB | AS_TRANSCFG_PTW_RA |
     AS_TRANSCFG_ADRMODE_AARCH64_4K | AS_TRANSCFG_INA_BITS(55 - va_bits)`
  `| (coherent ? AS_TRANSCFG_PTW_SH_OS : 0)` — exactly panthor_mmu.c.
- `memattr() -> u64` — the Mali `AS_MEMATTR` value built from the standard
  ARM-LPAE MAIR via panthor's `mair_to_memattr`, exposing two indices used by
  this task: `MEMATTR_IDX_CACHE` (inner/outer write-back) and `MEMATTR_IDX_NC`
  (non-cacheable). All FW sections are coherent DRAM → mapped `CACHE`.
- `table_desc` (exists) — next-level table descriptor.

### HW-gated layer (`src/drivers/mali/mmu.rs`, `#[cfg(target_os = "none")]`)

- `map_mcu_sections(va_alloc: &mut GpuVaAllocator, sections: &[MappedSection])
   -> Result<u64 /*l0_table_pa*/, MaliError>`
  - Allocate the L0 table page (one 4K coherent BO, zeroed).
  - For each section, for each 4K page in `[sec.va, sec.va + sec.map_size)`:
    walk L0→L1→L2 from the L0 table, allocating an intermediate table BO
    (`alloc_bo`, 4K, zeroed) and installing `table_desc` whenever a level is
    absent; at L3 write `page_pte(sec.pa + offset, sec.flags, MEMATTR_IDX_CACHE)`.
  - Descriptors are written through each table BO's `cpu_va`; the parent
    descriptor stores the child BO's `pa`.
  - Return the L0 BO's `pa`.
- `program_as0(base, l0_pa, transcfg, memattr)` (exists) — writes
  `AS_TRANSTAB`/`AS_TRANSCFG`/`AS_MEMATTR`, issues `AS_COMMAND_UPDATE`, polls
  `AS_STATUS_AS_ACTIVE` clear (bounded).

`MappedSection { va: u64, pa: u64, map_size: u32, flags: u32 }` — the join of an
`fw::FwSection` (va/map_size/flags) with its backing `Bo` (pa).

### Caller (`src/drivers/mali/mod.rs` Step 5)

1. Read `va_bits`/`pa_bits` from `GPU_MMU_FEATURES` (`base + 0x14`).
2. For each `hdr.sections(blob)`: `alloc_bo` for `sec.map_size`; build a
   `MappedSection { va: sec.va, pa: bo.pa, map_size, flags: sec.flags }`.
3. `let l0 = mmu::map_mcu_sections(&mut tbl_alloc, &mapped)?;`
4. `mmu::program_as0(base, l0, mmu::transcfg(va_bits, coherent), mmu::memattr())?;`
   (`coherent = true` — backing is `alloc_coherent`).
5. Print `mali: AS0 programmed (l0=…, va_bits=…)`.
6. `fw::load_and_boot(base, &section_bos, blob)` (copies FW bytes into each
   `bo.cpu_va`; MCU then fetches via AS0).

## ⚠️ Bug fixed by this task: section placement

Today's Step 5 bump-allocates `bo.gpu_va` from the `mcu_va` `GpuVaAllocator` and
would map *that* address. This is wrong: CSF firmware sections have **fixed
required VAs** (`sec.va` from the binary) — the MCU expects each section at
exactly that address (and `sec.is_shared()` keys off `sec.va ==
CSF_MCU_SHARED_REGION_START`). The design maps **`sec.va` → `bo.pa`**; the
`GpuVaAllocator` is repurposed to hand out **table-page backing only**, not
section placement.

## Data flow

```
hdr.sections(blob)
  └─ per section: alloc_bo() → coherent DRAM (pa, cpu_va)
        └─ MappedSection { va = sec.va, pa = bo.pa, map_size, flags }
              └─ map_mcu_sections(): install sec.va → bo.pa in L0..L3 (AS0 tables)
                    └─ program_as0(base, l0_pa, transcfg, memattr): activate AS0
                          └─ load_and_boot(): copy FW bytes into bo.cpu_va
                                └─ MCU fetches firmware at sec.va via its MMU
```

## Constants (exact, from the panthor rk3588 driver)

- `GPU_MMU_FEATURES = 0x14`; `VA_BITS = x & 0xFF`; `PA_BITS = (x >> 8) & 0xFF`.
- AS register offsets (relative to `MMU_AS0_BASE`, already in `regs.rs`):
  `TRANSTAB 0x00, MEMATTR 0x08, LOCKADDR 0x10, COMMAND 0x18, FAULTSTATUS 0x1C,
   FAULTADDRESS 0x20, STATUS 0x28, TRANSCFG 0x30, FAULTEXTRA 0x38`.
  (`AS_FAULTADDRESS = 0x20` is **new** — add to `regs.rs` for the diagnostic;
  the `AS_TRANSCFG = 0x30` CONFIRM anchor is now **confirmed**.)
- `AS_COMMAND_UPDATE = 1`; `AS_STATUS_AS_ACTIVE = BIT(0)`.
- `AS_TRANSCFG_ADRMODE_AARCH64_4K = 6`; `INA_BITS(x) = x << 6`;
  `PTW_MEMATTR_WB = 2 << 24`; `PTW_SH_OS = 2 << 28`; `PTW_RA = BIT(30)`.
- `AS_MEMATTR_AARCH64`: `INNER_OUTER_WB = 2 << 6`, `INNER_OUTER_NC = 1 << 6`,
  `SH_MIDGARD_INNER = 0 << 4`, `INNER_ALLOC_EXPL(w,r) = (3 << 2) | ...`. The
  64-bit `memattr` is `mair_to_memattr(standard_arm_lpae_mair, coherent=true)`;
  its exact value is computed in the plan from these and asserted by a host test.
- Leaf PTE bits (`io-pgtable-arm.c`): `nG = 1<<11`, `AP_UNPRIV = 1<<6`,
  `AP_RDONLY = 1<<7`, `AF = 1<<10`, `SH_IS = 3<<8`, `XN = 3<<53`,
  `TYPE_PAGE = 0b11`, `ATTRINDX_SHIFT = 2`.
- FW IFACE flags (`fw.rs`, from panthor): `RD = 1<<0`, `WR = 1<<1`, `EX = 1<<2`.

## Error handling

- `alloc_bo` / table-page exhaustion → `MaliError::FirmwareBad`.
- `program_as0` poll timeout → `MaliError::AsUpdateTimeout` (existing).
- After `load_and_boot`, on MCU-boot failure dump `AS_FAULTSTATUS` +
  `AS_FAULTADDRESS` (+ `AS_FAULTEXTRA`): a non-zero fault address localizes the
  bad/missing mapping for the next iteration.
- GPU bring-up failure never blocks boot (caller is `let _ = mali::init`).

## Testing

**Host (pure, `tests/kernel_unit_tests.rs`, reimplement-locally pattern):**
- `page_pte`: RD-only → `AP_RDONLY` set, `AP_UNPRIV` clear; RW → `AP_UNPRIV` set,
  `AP_RDONLY` clear; EX → `XN` clear; non-EX → `XN` set; all → `AF | nG | SH_IS |
  TYPE_PAGE | VALID` set and `AttrIndx == memattr_idx << 2`; output addr masked
  to `[47:12]`.
- `pte_index`: known VAs decode to the expected L0/L1/L2/L3 indices (incl. the
  shared-region VA crossing into a different L1 entry).
- `transcfg`: equals `(2<<24)|(1<<30)|6|((55-va_bits)<<6)` (+`2<<28` coherent).
- `memattr`: equals the computed Mali AS_MEMATTR for the standard MAIR.

**Silicon (HW-gated, boot banner):** `mali: AS0 programmed (l0=…)` then MCU
boot-done, **or** the `AS_FAULTSTATUS`/`AS_FAULTADDRESS` diagnostic. Flashed via
`make image-orangepi-5b-bl31` with temp flags (USB-off + `mali-csf`).

## Out of scope (YAGNI)

- 2M block mappings (4K pages only).
- App-VM mappings + compute self-test (Step 6) — separate follow-on.
- A general `PageTable`/VM abstraction, AS LOCK/FLUSH/unmap, multiple address
  spaces — only AS0 + build-once mapping for M0.
- Fixing the RK806 SPI2 read path (separate, non-blocking issue).
