# Mali-G610 AS0 Page-Table Wiring Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Wire GPU AS0 + per-section ARM_64_LPAE_S1 page tables so the on-die Cortex-M7 MCU can fetch `mali_csffw.bin` at its firmware-specified VAs, getting boot past `McuBootFailed`.

**Architecture:** Pure, host-tested descriptor/index/config helpers in `mali/mmu.rs` (the AP/XN/nG leaf encoding our `block_desc` lacks, `pte_index`, `transcfg`, `memattr`) + a `#[cfg(target_os = "none")]` multi-level table walk (`map_mcu_sections`) that allocates table pages and installs `sec.va → bo.pa` + the existing `program_as0`, wired into `mali/mod.rs` Step 5.

**Tech Stack:** Rust `no_std` (bare-metal `aarch64-unknown-none`); host tests on `aarch64-apple-darwin` via `#[path]`-mounted modules in `tests/kernel_unit_tests.rs`; ARM_64_LPAE_S1 (4K) page tables; RK3588 Mali-G610 (mainline panthor reference).

## Global Constraints

- Reference is mainline **panthor** (the RK3588 G610 driver Armbian ships): `panthor_mmu.c`, `panthor_mmu_regs.h`, `panthor_gpu_regs.h`, `io-pgtable-arm.c`. Transcribe + verify exact values; never guess.
- Pure logic must be crate-free and compile on the host; all MMIO/DRAM-allocating code behind `#[cfg(target_os = "none")]` (existing `mmu.rs` split).
- 4K pages only (no 2M blocks). VA/PA bits read from `GPU_MMU_FEATURES` at runtime, never hardcoded.
- Sections map at their **fixed `sec.va`** (firmware-specified), NOT a bump-allocated gpu_va.
- GPU bring-up must never block boot (caller is `let _ = mali::init`).
- NEVER touch user WIP files: `scripts/prepare_board_images.sh`, `src/drivers/{usb_xhci,vga,vop2_rk3588}.rs`, `src/main.rs`. Path-scoped `git add` only; work on `main`, no branches; do not push unless asked.
- `cargo fmt -- <explicit path>` only; never bare `cargo fmt` (would churn user WIP).
- Host tests: `cargo test-host`. Bare-metal check: `cargo check --target aarch64-unknown-none --features board-orangepi-5b,mali-csf`.

## Exact constants (from the panthor rk3588 driver — use verbatim)

- Leaf PTE bits: `VALID=1<<0`, `PAGE_BIT=1<<1` (page/table type → `0b11`), `AttrIndx=idx<<2`, `AP_UNPRIV=1<<6`, `AP_RDONLY=1<<7`, `SH_IS=0b11<<8`, `AF=1<<10`, `nG=1<<11`, `XN=0b11<<53`, `ADDR_MASK=0x0000_FFFF_FFFF_F000`.
- FW IFACE flags (`fw.rs`): `RD=1<<0`, `WR=1<<1`, `EX=1<<2`.
- `transcfg = PTW_MEMATTR_WB(2<<24) | PTW_RA(1<<30) | ADRMODE_AARCH64_4K(6) | INA_BITS(55-va_bits)(x<<6) [| PTW_SH_OS(2<<28) if coherent]`.
- `STANDARD_MAIR = 0xf404ff44` (io-pgtable ARM-LPAE S1: NC=0x44@idx0, WBRWA=0xff@idx1, DEVICE=0x04@idx2, INC_OWBRWA=0xf4@idx3).
- `AS_MEMATTR_AARCH64`: `INNER_OUTER_NC=1<<6`, `INNER_OUTER_WB=2<<6`, `SH_MIDGARD_INNER=0<<4`, `SH_CPU_INNER=1<<4`, `INNER_ALLOC_EXPL(w,r)=(3<<2)|(w?1:0)|(r?2:0)`.
- `MEMATTR_IDX_NC=0`, `MEMATTR_IDX_CACHE=1`.
- `GPU_MMU_FEATURES=0x14`; `VA_BITS = x & 0xFF`; `PA_BITS = (x>>8) & 0xFF`.
- `AS_FAULTADDRESS = 0x20` (relative to `MMU_AS0_BASE`; new).
- Pre-computed: `memattr() == 0x4c4c4c4c9c4c9f4c`; `transcfg(48,true) == 0x620001c6`; `transcfg(48,false) == 0x420001c6`.

---

### Task 1: Pure descriptor / index / config helpers in `mmu.rs`

**Files:**
- Modify: `src/drivers/mali/mmu.rs` (add pure fns + constants alongside existing `block_desc`/`table_desc`)
- Test: `tests/kernel_unit_tests.rs` (mali::mmu module already mounted at line ~44)

**Interfaces:**
- Consumes: existing `mmu::ADDR_MASK`, `mmu::VALID`, `mmu::AF`, `mmu::table_desc`.
- Produces:
  - `pub fn page_pte(pa: u64, sec_flags: u32, memattr_idx: u64) -> u64`
  - `pub fn pte_index(va: u64, level: u8) -> usize`
  - `pub fn transcfg(va_bits: u32, coherent: bool) -> u64`
  - `pub fn mair_to_memattr(mair: u64, coherent: bool) -> u64`
  - `pub fn memattr() -> u64`
  - `pub const MEMATTR_IDX_CACHE: u64 = 1; pub const MEMATTR_IDX_NC: u64 = 0;`
  - `pub const STANDARD_MAIR: u64 = 0xf404ff44;`
  - flag consts `pub const FW_RD: u32 = 1<<0; FW_WR = 1<<1; FW_EX = 1<<2;` (mirror of fw.rs IFACE flags, kept local so mmu.rs has no fw dependency)

- [ ] **Step 1: Write the failing tests**

In `tests/kernel_unit_tests.rs`, inside the existing test module area, add:

```rust
#[test]
fn page_pte_rdonly_is_readonly_nonexec() {
    // RD only (no WR, no EX): AP_RDONLY set, AP_UNPRIV clear, XN set.
    let pte = mali::mmu::page_pte(0x1000_0000, mali::mmu::FW_RD, mali::mmu::MEMATTR_IDX_CACHE);
    assert_ne!(pte & (1 << 7), 0, "AP_RDONLY must be set");
    assert_eq!(pte & (1 << 6), 0, "AP_UNPRIV must be clear");
    assert_ne!(pte & (0b11 << 53), 0, "XN must be set (non-exec)");
    assert_ne!(pte & (1 << 10), 0, "AF set");
    assert_ne!(pte & (1 << 11), 0, "nG set");
    assert_eq!(pte & (0b11 << 8), 0b11 << 8, "SH inner-shareable");
    assert_eq!(pte & 0b11, 0b11, "valid + page type");
    assert_eq!((pte >> 2) & 0b111, 1, "AttrIndx == CACHE");
    assert_eq!(pte & 0x0000_FFFF_FFFF_F000, 0x1000_0000, "output addr");
}

#[test]
fn page_pte_rw_and_exec_bits() {
    // RW (RD|WR): AP_UNPRIV set, AP_RDONLY clear.
    let rw = mali::mmu::page_pte(0x2000_0000, mali::mmu::FW_RD | mali::mmu::FW_WR, mali::mmu::MEMATTR_IDX_CACHE);
    assert_ne!(rw & (1 << 6), 0, "AP_UNPRIV set for writable");
    assert_eq!(rw & (1 << 7), 0, "AP_RDONLY clear for writable");
    // EX (RD|EX): XN must be clear (executable).
    let ex = mali::mmu::page_pte(0x2000_0000, mali::mmu::FW_RD | mali::mmu::FW_EX, mali::mmu::MEMATTR_IDX_CACHE);
    assert_eq!(ex & (0b11 << 53), 0, "XN clear for executable");
    assert_ne!(ex & (1 << 7), 0, "EX-but-not-WR is read-only");
}

#[test]
fn pte_index_levels() {
    // FW base 0x0400_0000: L0=0, L1=0, L2=32, L3=0.
    assert_eq!(mali::mmu::pte_index(0x0400_0000, 0), 0);
    assert_eq!(mali::mmu::pte_index(0x0400_0000, 1), 0);
    assert_eq!(mali::mmu::pte_index(0x0400_0000, 2), 32);
    assert_eq!(mali::mmu::pte_index(0x0400_0000, 3), 0);
    // Shared region 0x4400_0000 crosses into L1 index 1.
    assert_eq!(mali::mmu::pte_index(0x4400_0000, 1), 1);
}

#[test]
fn transcfg_and_memattr_values() {
    assert_eq!(mali::mmu::transcfg(48, true), 0x620001c6);
    assert_eq!(mali::mmu::transcfg(48, false), 0x420001c6);
    assert_eq!(mali::mmu::memattr(), 0x4c4c_4c4c_9c4c_9f4c);
    // CACHE index byte (idx 1) must encode write-back (INNER_OUTER_WB = 2<<6).
    assert_eq!((mali::mmu::memattr() >> 8) & 0xc0, 0x80, "CACHE idx = WB");
    // NC index byte (idx 0) must encode non-cacheable (1<<6).
    assert_eq!(mali::mmu::memattr() & 0xc0, 0x40, "NC idx = NC");
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test-host page_pte_ pte_index_ transcfg_and_memattr 2>&1 | tail -20`
Expected: FAIL — `no function 'page_pte' in mali::mmu` (and the others).

- [ ] **Step 3: Add the pure helpers + constants to `mmu.rs`**

Add to `src/drivers/mali/mmu.rs` (after the existing `table_desc`, all PURE — no cfg gate):

```rust
// ── ARM_64_LPAE_S1 leaf-descriptor bits (io-pgtable-arm.c) ───────────────────
const PTE_AP_UNPRIV: u64 = 1 << 6; // AP[1]: accessible unprivileged (=> RW)
const PTE_AP_RDONLY: u64 = 1 << 7; // AP[2]: read-only
const PTE_NG: u64 = 1 << 11; // non-global
const PTE_XN: u64 = 0b11 << 53; // UXN|PXN: execute-never

/// FW IFACE entry flags (mirror of fw.rs CSF_FW_BINARY_IFACE_ENTRY_*; kept local
/// so mmu.rs has no dependency on fw.rs for the pure descriptor encoding).
pub const FW_RD: u32 = 1 << 0;
pub const FW_WR: u32 = 1 << 1;
pub const FW_EX: u32 = 1 << 2;

/// MEMATTR attribute indices (must match the byte order built by `memattr`).
pub const MEMATTR_IDX_NC: u64 = 0;
pub const MEMATTR_IDX_CACHE: u64 = 1;

/// AS_TRANSCFG fields (panthor_mmu_regs.h).
const TRANSCFG_ADRMODE_AARCH64_4K: u64 = 6;
const TRANSCFG_PTW_MEMATTR_WB: u64 = 2 << 24;
const TRANSCFG_PTW_SH_OS: u64 = 2 << 28;
const TRANSCFG_PTW_RA: u64 = 1 << 30;

/// AS_MEMATTR_AARCH64 fields (panthor_mmu_regs.h).
const MEMATTR_SH_MIDGARD_INNER: u8 = 0 << 4;
const MEMATTR_SH_CPU_INNER: u8 = 1 << 4;
const MEMATTR_INNER_OUTER_NC: u8 = 1 << 6;
const MEMATTR_INNER_OUTER_WB: u8 = 2 << 6;

/// Standard io-pgtable ARM_64_LPAE_S1 MAIR (NC@0, WBRWA@1, DEVICE@2, INC_OWBRWA@3).
pub const STANDARD_MAIR: u64 = 0xf404_ff44;

#[inline]
fn memattr_alloc_expl(w: bool, r: bool) -> u8 {
    (3 << 2) | (if w { 1 } else { 0 }) | (if r { 2 } else { 0 })
}

/// Complete ARM_64_LPAE_S1 last-level (L3) page descriptor for a FW section page.
/// Encodes AP (RW/RO from WR), XN (from absence of EX), nG, AF, SH, AttrIndx —
/// mirroring io-pgtable-arm.c `arm_lpae_prot_to_pte`. Supersedes `block_desc`.
pub fn page_pte(pa: u64, sec_flags: u32, memattr_idx: u64) -> u64 {
    let mut pte = (pa & ADDR_MASK)
        | ((memattr_idx & 0b111) << 2)
        | SH_INNER
        | AF
        | PTE_NG
        | PAGE_OR_TABLE
        | VALID;
    // AP: read-only iff readable and not writable; else read/write (unpriv).
    if (sec_flags & FW_RD) != 0 && (sec_flags & FW_WR) == 0 {
        pte |= PTE_AP_RDONLY;
    } else {
        pte |= PTE_AP_UNPRIV;
    }
    // XN: execute-never unless the section is executable.
    if (sec_flags & FW_EX) == 0 {
        pte |= PTE_XN;
    }
    pte
}

/// 9-bit table index for `level` (0=L0 .. 3=L3) of a 4K-granule 48-bit walk.
pub fn pte_index(va: u64, level: u8) -> usize {
    let shift = 12 + 9 * (3 - level as u32);
    ((va >> shift) & 0x1FF) as usize
}

/// AS_TRANSCFG value for a 4K AArch64 page-table walk (panthor_mmu.c).
pub fn transcfg(va_bits: u32, coherent: bool) -> u64 {
    let mut t = TRANSCFG_PTW_MEMATTR_WB
        | TRANSCFG_PTW_RA
        | TRANSCFG_ADRMODE_AARCH64_4K
        | (((55 - va_bits) as u64) << 6);
    if coherent {
        t |= TRANSCFG_PTW_SH_OS;
    }
    t
}

/// Port of panthor_mmu.c `mair_to_memattr`: CPU MAIR -> Mali AS_MEMATTR.
pub fn mair_to_memattr(mair: u64, coherent: bool) -> u64 {
    let mut memattr: u64 = 0;
    let mut i = 0;
    while i < 8 {
        let in_attr = (mair >> (8 * i)) as u8;
        let outer = in_attr >> 4;
        let inner = in_attr & 0xf;
        let out_attr: u8 = if (outer & 3) == 0 || (outer & 4) == 0 || (inner & 4) == 0 {
            MEMATTR_INNER_OUTER_NC | MEMATTR_SH_MIDGARD_INNER | memattr_alloc_expl(false, false)
        } else {
            let mut a = MEMATTR_INNER_OUTER_WB
                | memattr_alloc_expl(inner & 1 != 0, inner & 2 != 0);
            a |= if coherent { MEMATTR_SH_CPU_INNER } else { MEMATTR_SH_MIDGARD_INNER };
            a
        };
        memattr |= (out_attr as u64) << (8 * i);
        i += 1;
    }
    memattr
}

/// AS_MEMATTR for our coherent FW mappings (standard MAIR, coherent walk).
pub fn memattr() -> u64 {
    mair_to_memattr(STANDARD_MAIR, true)
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test-host page_pte_ pte_index_ transcfg_and_memattr 2>&1 | tail -20`
Expected: PASS (4 tests). If `memattr()` mismatches `0x4c4c4c4c9c4c9f4c`, re-derive against the ported `mair_to_memattr` (the port is the source of truth; fix the expected only if the port is provably correct).

- [ ] **Step 5: Verify bare-metal still builds + commit**

Run: `cargo check --target aarch64-unknown-none --features board-orangepi-5b,mali-csf 2>&1 | grep -E "^error|Finished" | tail -2`
Expected: `Finished`.

```bash
cargo fmt -- src/drivers/mali/mmu.rs
git add src/drivers/mali/mmu.rs tests/kernel_unit_tests.rs
git commit -m "feat(mali): pure ARM_64_LPAE_S1 page_pte/pte_index/transcfg/memattr (panthor-grounded)

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>"
```

---

### Task 2: HW-gated multi-level table walk `map_mcu_sections`

**Files:**
- Modify: `src/drivers/mali/mem.rs` (add `MappedSection` + a `zero`/`read`/`write` BO helper)
- Modify: `src/drivers/mali/mmu.rs` (add `#[cfg(target_os = "none")]` `map_mcu_sections`)

**Interfaces:**
- Consumes: `mmu::{page_pte, pte_index, table_desc, MEMATTR_IDX_CACHE, ADDR_MASK, VALID}`, `mem::{Bo, GpuVaAllocator, alloc_bo}`.
- Produces:
  - `pub struct MappedSection { pub va: u64, pub pa: u64, pub map_size: u32, pub flags: u32 }` (in `mem.rs`)
  - `#[cfg(target_os = "none")] pub fn map_mcu_sections(tbl_alloc: &mut GpuVaAllocator, sections: &[MappedSection]) -> Result<u64, MaliError>` (in `mmu.rs`) — returns the L0 table physical address.

- [ ] **Step 1: Add `MappedSection` to `mem.rs`**

Add to `src/drivers/mali/mem.rs` (pure struct, no cfg gate):

```rust
/// A firmware section joined with its DRAM backing: map `va -> pa` for
/// `map_size` bytes with `flags` (fw.rs IFACE RD/WR/EX). `va` is the
/// firmware-specified address the MCU expects — NOT a bump-allocated gpu_va.
#[derive(Copy, Clone, Debug)]
pub struct MappedSection {
    pub va: u64,
    pub pa: u64,
    pub map_size: u32,
    pub flags: u32,
}
```

- [ ] **Step 2: Add `map_mcu_sections` to `mmu.rs`**

Add to `src/drivers/mali/mmu.rs` in the `#[cfg(target_os = "none")]` region (next to `program_as0`):

```rust
#[cfg(target_os = "none")]
use super::mem::{alloc_bo, Bo, GpuVaAllocator, MappedSection};

/// Allocate a zeroed 4K page-table BO and register it for later PA->cpu_va lookup.
#[cfg(target_os = "none")]
fn alloc_table(
    tbl_alloc: &mut GpuVaAllocator,
    tables: &mut [Bo],
    n: &mut usize,
) -> Result<Bo, MaliError> {
    if *n >= tables.len() {
        return Err(MaliError::FirmwareBad);
    }
    let bo = alloc_bo(tbl_alloc, 0x1000).ok_or(MaliError::FirmwareBad)?;
    // Zero the table so absent entries read as invalid (bit0 = 0).
    unsafe {
        let p = bo.cpu_va as *mut u64;
        for i in 0..512 {
            p.add(i).write_volatile(0);
        }
    }
    tables[*n] = bo;
    *n += 1;
    Ok(bo)
}

#[cfg(target_os = "none")]
fn read_entry(tbl: &Bo, idx: usize) -> u64 {
    unsafe { (tbl.cpu_va as *const u64).add(idx).read_volatile() }
}

#[cfg(target_os = "none")]
fn write_entry(tbl: &Bo, idx: usize, v: u64) {
    unsafe { (tbl.cpu_va as *mut u64).add(idx).write_volatile(v) }
}

#[cfg(target_os = "none")]
fn table_by_pa(tables: &[Bo], pa: u64) -> Option<Bo> {
    tables.iter().copied().find(|b| b.pa == pa)
}

/// Build a fresh ARM_64_LPAE_S1 page-table tree mapping every section's
/// `va -> pa` (4K pages) with per-section AP/XN/AttrIndx, returning the L0
/// table physical address for `program_as0`.
///
/// `tbl_alloc` backs the table pages (its gpu_va output is unused — tables are
/// referenced by PA in descriptors). Up to 32 table pages (covers FW + shared).
#[cfg(target_os = "none")]
pub fn map_mcu_sections(
    tbl_alloc: &mut GpuVaAllocator,
    sections: &[MappedSection],
) -> Result<u64, MaliError> {
    let mut tables: [Bo; 32] = [Bo::null(); 32];
    let mut n_tables = 0usize;
    let l0 = alloc_table(tbl_alloc, &mut tables, &mut n_tables)?;

    for sec in sections {
        let mut off: u64 = 0;
        while off < sec.map_size as u64 {
            let va = sec.va + off;
            let pa = sec.pa + off;
            let mut tbl = l0;
            // Walk/allocate L0 -> L1 -> L2.
            for level in 0..3u8 {
                let idx = pte_index(va, level);
                let entry = read_entry(&tbl, idx);
                tbl = if (entry & VALID) == 0 {
                    let child = alloc_table(tbl_alloc, &mut tables, &mut n_tables)?;
                    write_entry(&tbl, idx, table_desc(child.pa));
                    child
                } else {
                    table_by_pa(&tables[..n_tables], entry & ADDR_MASK)
                        .ok_or(MaliError::FirmwareBad)?
                };
            }
            // L3 leaf.
            write_entry(&tbl, pte_index(va, 3), page_pte(pa, sec.flags, MEMATTR_IDX_CACHE));
            off += 0x1000;
        }
    }
    Ok(l0.pa)
}
```

- [ ] **Step 3: Verify bare-metal builds + host build clean**

Run: `cargo check --target aarch64-unknown-none --features board-orangepi-5b,mali-csf 2>&1 | grep -E "^error|Finished" | tail -3`
Expected: `Finished` (no errors). If `MaliError::FirmwareBad` is missing, confirm it exists in `power.rs` (it does — `FirmwareAbsent`/`FirmwareBad` are defined).

Run: `cargo test-host 2>&1 | tail -2`
Expected: all tests pass (this task adds no host tests; confirms the pure `MappedSection`/`mmu` changes still compile on host — `map_mcu_sections` is cfg-excluded there).

- [ ] **Step 4: Commit**

```bash
cargo fmt -- src/drivers/mali/mmu.rs src/drivers/mali/mem.rs
git add src/drivers/mali/mmu.rs src/drivers/mali/mem.rs
git commit -m "feat(mali): map_mcu_sections — build AS0 page tables for FW sections

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>"
```

---

### Task 3: Wire Step 5 in `mod.rs` + `AS_FAULTADDRESS` + fault diagnostic

**Files:**
- Modify: `src/drivers/mali/regs.rs` (add `AS_FAULTADDRESS`)
- Modify: `src/drivers/mali/mod.rs` (Step 5: build `MappedSection`s at `sec.va`, call `map_mcu_sections` + `program_as0`; AS-fault diagnostic)

**Interfaces:**
- Consumes: `mmu::{map_mcu_sections, transcfg, memattr, program_as0}`, `mem::{MappedSection, alloc_bo, GpuVaAllocator}`, `fw::{parse_header, sections, load_and_boot, global_init}`, `regs::{MMU_AS0_BASE, AS_FAULTSTATUS, AS_FAULTADDRESS}`, `GPU_MMU_FEATURES=0x14`.
- Produces: a fully wired `mali::init` Step 5 (no new public API).

- [ ] **Step 1: Add `AS_FAULTADDRESS` to `regs.rs`**

In `src/drivers/mali/regs.rs`, after `AS_FAULTSTATUS` (0x1C):

```rust
pub const AS_FAULTADDRESS_LO: usize = 0x20; // AS fault VA low (panthor_mmu_regs.h)
pub const AS_FAULTADDRESS_HI: usize = 0x24;
```

- [ ] **Step 2: Rewrite Step 5 in `mod.rs`**

Replace the existing Step 5 block in `src/drivers/mali/mod.rs` (the `for sec in hdr.sections(blob)` loop that bump-allocates and the two following lines `let ver = fw::load_and_boot(...)` / `fw::global_init(base)?`) with:

```rust
    // ── Step 5: Firmware section mapping + AS0 + MCU boot + global-init ────────
    let blob = blobs::csf_firmware().ok_or(power::MaliError::FirmwareAbsent)?;
    let hdr = fw::parse_header(blob).map_err(|_| power::MaliError::FirmwareBad)?;

    // Back each FW section with coherent DRAM and record sec.va -> bo.pa.
    // (gpu BO allocator window is scratch for the BO backing; section placement
    // uses the firmware-specified sec.va, not a bump-allocated address.)
    let mut bo_alloc = mem::GpuVaAllocator::new(0x0400_0000, 0x0400_0000);
    let mut section_bos: [mem::Bo; 16] = [mem::Bo::null(); 16];
    let mut mapped: [mem::MappedSection; 16] = [mem::MappedSection {
        va: 0,
        pa: 0,
        map_size: 0,
        flags: 0,
    }; 16];
    let mut n_sec = 0usize;
    for sec in hdr.sections(blob) {
        if n_sec >= section_bos.len() {
            return Err(power::MaliError::FirmwareBad);
        }
        let bo = mem::alloc_bo(&mut bo_alloc, sec.map_size as usize)
            .ok_or(power::MaliError::FirmwareBad)?;
        section_bos[n_sec] = bo;
        mapped[n_sec] = mem::MappedSection {
            va: sec.va as u64,
            pa: bo.pa,
            map_size: sec.map_size,
            flags: sec.flags,
        };
        n_sec += 1;
    }

    // Build AS0 page tables (sec.va -> bo.pa) and activate them.
    let mmu_features = unsafe { ((base + 0x14) as *const u32).read_volatile() };
    let va_bits = mmu_features & 0xFF;
    let mut tbl_alloc = mem::GpuVaAllocator::new(0x1000_0000, 0x0100_0000); // table backing scratch
    let l0_pa = mmu::map_mcu_sections(&mut tbl_alloc, &mapped[..n_sec])?;
    mmu::program_as0(base, l0_pa, mmu::transcfg(va_bits, true), mmu::memattr())?;
    let _ = write!(uart, "mali: AS0 programmed (l0={:#x}, va_bits={})\n", l0_pa, va_bits);

    let ver = match fw::load_and_boot(base, &section_bos[..n_sec], blob) {
        Ok(v) => v,
        Err(e) => {
            // An AS fault localizes a bad/missing mapping for the next iteration.
            unsafe {
                let fs = ((base + regs::MMU_AS0_BASE + regs::AS_FAULTSTATUS) as *const u32)
                    .read_volatile();
                let fa_lo = ((base + regs::MMU_AS0_BASE + regs::AS_FAULTADDRESS_LO)
                    as *const u32)
                    .read_volatile();
                let fa_hi = ((base + regs::MMU_AS0_BASE + regs::AS_FAULTADDRESS_HI)
                    as *const u32)
                    .read_volatile();
                let _ = write!(
                    uart,
                    "mali: MCU boot failed ({:?}); AS_FAULTSTATUS={:#010x} FAULTADDR={:#010x}{:08x}\n",
                    e, fs, fa_hi, fa_lo
                );
            }
            return Err(e);
        }
    };
    fw::global_init(base)?;
    let _ = write!(uart, "mali: MCU booted, glb_version={:#x}\n", ver);
```

(Keep the existing Step 6 compute self-test block unchanged below this.)

- [ ] **Step 3: Verify bare-metal builds**

Run: `cargo check --target aarch64-unknown-none --features board-orangepi-5b,mali-csf 2>&1 | grep -E "^error|Finished" | tail -3`
Expected: `Finished`. Fix any unused-import warnings for `mmu`/`mem`/`regs` if introduced.

Run: `cargo test-host 2>&1 | tail -2`
Expected: all host tests pass (unchanged).

- [ ] **Step 4: Commit**

```bash
cargo fmt -- src/drivers/mali/mod.rs src/drivers/mali/regs.rs
git add src/drivers/mali/mod.rs src/drivers/mali/regs.rs
git commit -m "feat(mali): wire AS0 page tables in init Step 5 + AS-fault diagnostic

Map FW sections at their fixed sec.va (fixes bump-allocated-gpu_va bug),
program AS0 with panthor transcfg/memattr, dump AS_FAULTSTATUS/FAULTADDRESS
on MCU boot failure. Read va_bits from GPU_MMU_FEATURES.

Co-Authored-By: Claude Opus 4.8 <noreply@anthropic.com>"
```

---

### Task 4: On-silicon boot verification (HARDWARE — manual, by maintainer)

**Files:** none (build + flash + observe).

This task is the on-silicon DoD; it requires the Orange Pi 5B and is run by the maintainer, not a subagent.

- [ ] **Step 1: Build the diagnostic image** (temp flags, reverted after build)

```bash
# USB-off (clean BL31 boot) + enable mali-csf
perl -0pi -e 's/pub const ENABLE_USB_DWC3: bool = cfg!\(any\(\n    feature = "usb-host",\n    feature = "board-orangepi-5-ultra",\n    feature = "board-orangepi-ai-station"\n\)\);/pub const ENABLE_USB_DWC3: bool = false;/' src/kernel/memory.rs
perl -ni -e 'if (/^board-orangepi-5b = / && !/mali-csf/) { s/"gpu-mali-rk3588"\]/"gpu-mali-rk3588", "mali-csf"]/; } print' Cargo.toml
make image-orangepi-5b-bl31
git checkout -- src/kernel/memory.rs Cargo.toml   # revert temp flags BEFORE flashing
```

- [ ] **Step 2: Flash + boot**

```bash
diskutil unmountDisk /dev/disk4 && sudo dd if=.state/rk3588-boot/nexusai-5b-bl31.img of=/dev/rdisk4 bs=4m && sync && diskutil eject /dev/disk4
```

- [ ] **Step 3: Observe the boot log**

Expected lines:
```
mali: GPU_ID=0xa8670005
mali: AS0 programmed (l0=0x..., va_bits=...)
```
Then ONE of:
- `mali: MCU booted, glb_version=0x...` → **SUCCESS** (done criterion met).
- `mali: MCU boot failed (...); AS_FAULTSTATUS=0x... FAULTADDR=0x...` → page tables wrong; the fault address localizes which mapping; iterate on `map_mcu_sections` / section flags.

- [ ] **Step 4: Record outcome** in a memory file and update `MEMORY.md`.

---

## Self-Review

**1. Spec coverage:**
- `page_pte` AP/XN/nG → Task 1 ✓. `pte_index` → Task 1 ✓. `transcfg`/`memattr` (+`mair_to_memattr`) → Task 1 ✓. `map_mcu_sections` walk → Task 2 ✓. `MappedSection` → Task 2 ✓. `sec.va` placement bug-fix → Task 3 ✓. `program_as0` reuse → Task 3 ✓. `GPU_MMU_FEATURES` va_bits read → Task 3 ✓. `AS_FAULTADDRESS` + fault diagnostic → Task 3 ✓. Host tests → Task 1 ✓. Silicon boot DoD → Task 4 ✓. Constants pinned → Global Constraints ✓.

**2. Placeholder scan:** No TBD/TODO; all code blocks complete; the only deferred value (`memattr` hex) is pre-computed (`0x4c4c4c4c9c4c9f4c`) with a fallback rule (port is source of truth).

**3. Type consistency:** `MappedSection { va:u64, pa:u64, map_size:u32, flags:u32 }` used identically in Tasks 2 & 3. `map_mcu_sections(&mut GpuVaAllocator, &[MappedSection]) -> Result<u64, MaliError>` matches its call site. `page_pte(u64,u32,u64)`, `pte_index(u64,u8)->usize`, `transcfg(u32,bool)`, `memattr()` consistent across Tasks 1–3. `FW_RD/WR/EX` (mmu.rs) align with `fw.rs` IFACE flag values (1<<0/1<<1/1<<2). `AS_FAULTADDRESS_LO/HI` (Task 3 regs.rs) used in the Task 3 diagnostic.
