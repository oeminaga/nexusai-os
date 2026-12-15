//! GPU MMU: ARM_64_LPAE_S1 descriptor builder (PURE) + AS programming (#[cfg none], Task 10).
//! Source: panthor `panthor_mmu.c` (io-pgtable ARM_64_LPAE_S1, 4K/2M).

// ── Hardware half: AS register programming (bare-metal only) ─────────────────
#[cfg(target_os = "none")]
use super::{power::MaliError, regs};

#[cfg(target_os = "none")]
use super::mem::{alloc_bo, Bo, GpuVaAllocator, MappedSection};

#[cfg(target_os = "none")]
unsafe fn wr(base: usize, off: usize, v: u32) {
    ((base + off) as *mut u32).write_volatile(v);
}

#[cfg(target_os = "none")]
unsafe fn rd(base: usize, off: usize) -> u32 {
    ((base + off) as *const u32).read_volatile()
}

/// Program AS0 with the top-level page-table PA + Valhall LPAE config.
///
/// Writes `TRANSTAB`, `TRANSCFG`, `MEMATTR` to AS0, issues `AS_COMMAND=UPDATE`,
/// then polls `AS_STATUS & AS_STATUS_ACTIVE` with a bounded spin (≤1 000 000
/// iterations). Returns `MaliError::AsUpdateTimeout` on poll exhaustion.
///
/// Silicon-verified 2026-06-29 (AS0 in the MCU-boot path, AS1 for group VMs —
/// see the `mali::init` banner). `AS_TRANSCFG` offset 0x30 verified against
/// panthor_mmu_regs.h (`AS_TRANSCFG(as) = MMU_AS(as) + 0x30`) 2026-10-25.
#[cfg(target_os = "none")]
pub fn program_as(
    base: usize,
    as_idx: u32,
    transtab_pa: u64,
    transcfg: u64,
    memattr: u64,
) -> Result<(), MaliError> {
    let asb = base + regs::MMU_AS0_BASE + (as_idx as usize) * regs::AS_STRIDE;
    unsafe {
        wr(asb, regs::AS_TRANSTAB_LO, transtab_pa as u32);
        wr(asb, regs::AS_TRANSTAB_HI, (transtab_pa >> 32) as u32);
        wr(asb, regs::AS_TRANSCFG_LO, transcfg as u32);
        wr(asb, regs::AS_TRANSCFG_HI, (transcfg >> 32) as u32);
        wr(asb, regs::AS_MEMATTR_LO, memattr as u32);
        wr(asb, regs::AS_MEMATTR_HI, (memattr >> 32) as u32);
        wr(asb, regs::AS_COMMAND, regs::AS_CMD_UPDATE);
        for _ in 0..1_000_000 {
            if (rd(asb, regs::AS_STATUS) & regs::AS_STATUS_ACTIVE) == 0 {
                if as_idx == 1 {
                    // Every AS1 reprogram replaces the whole mapping — any
                    // persistent BlitContext built on the previous table is
                    // now stale.  Bump the generation so `kernel::glaccel`
                    // knows to rebuild its context before the next present.
                    AS1_PROGRAM_GENERATION.fetch_add(1, Ordering::AcqRel);
                }
                return Ok(());
            }
            core::hint::spin_loop();
        }
    }
    Err(MaliError::AsUpdateTimeout)
}

/// AS1 (application VM) reprogram generation counter — bumped on every
/// successful `program_as(as_idx=1)`.  Lets the persistent blit context
/// (`kernel::glaccel`) detect one-shot compute ops clobbering its mapping.
#[cfg(target_os = "none")]
pub static AS1_PROGRAM_GENERATION: AtomicU32 = AtomicU32::new(0);

#[cfg(target_os = "none")]
use core::sync::atomic::{AtomicU32, Ordering};

/// Program AS0 (MCU firmware VM). Thin wrapper over [`program_as`] for slot 0.
#[cfg(target_os = "none")]
pub fn program_as0(
    base: usize,
    transtab_pa: u64,
    transcfg: u64,
    memattr: u64,
) -> Result<(), MaliError> {
    program_as(base, 0, transtab_pa, transcfg, memattr)
}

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
        // Cache mode = flags bits[4:3] (NONE=0, CACHED=1, UNCACHED_COHERENT=2,
        // CACHED_COHERENT=3). kbase DOWNGRADES the coherent modes on a non-coherent
        // system (RK3588 has no CPU<->GPU ACE coherency, and bare-metal we do manual
        // cache maintenance ≡ COHERENCY_NONE): CACHED_COHERENT→UNCACHED_COHERENT→NONE
        // and UNCACHED_COHERENT→NONE. So ONLY plain CACHED(1) stays cached; modes
        // 0/2/3 are non-cacheable. This is critical for the SHARED global-interface
        // section (CACHED_COHERENT) — it MUST be NC or the MCU's control->version
        // write stays in GPU cache, never reaches DRAM, and the MCU's own view of
        // the interface is incoherent so it never completes boot.
        let cache_mode = (sec.flags >> 3) & 0x3;
        let memattr_idx = if cache_mode == 1 {
            MEMATTR_IDX_CACHE
        } else {
            MEMATTR_IDX_NC
        };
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
            write_entry(&tbl, pte_index(va, 3), page_pte(pa, sec.flags, memattr_idx));
            off += 0x1000;
        }
    }
    // CRITICAL: the GPU MMU page-table walker is a non-coherent DMA reader on
    // RK3588 — it reads descriptors from DRAM. We wrote every table through the
    // CACHED CPU mapping (alloc_coherent), so without a clean-to-DRAM the walker
    // sees stale/garbage descriptors (neither the zero-init nor our writes have
    // reached DRAM) → ADDRESS_SIZE/translation fault on the MCU's first access.
    // Flush every table page (DC CIVAC + DSB SY) before AS0 is activated.
    for t in &tables[..n_tables] {
        crate::arch::aarch64::flush_data_cache_range(t.cpu_va, t.cpu_va + 0x1000);
    }
    Ok(l0.pa)
}

/// Build a fresh ARM_64_LPAE_S1 page-table tree mapping each BO's
/// `gpu_va -> pa` (4K pages, RD+WR, non-executable, NON-CACHEABLE) for a GROUP
/// (command-stream) address space, returning the L0 table PA for [`program_as`].
///
/// Job BOs are CPU-written then GPU-read; we map them NC (MEMATTR_IDX_NC) and the
/// caller does explicit DC CIVAC before submit, so the GPU's non-coherent reads
/// observe DRAM rather than stale CPU cache. Mirrors [`map_mcu_sections`]
/// deliberately (kept separate so the HW-verified MCU mapping path is untouched).
///
/// `tbl_alloc` backs the table pages (up to 32, covers a handful of small BOs).
#[cfg(target_os = "none")]
pub fn map_bos(
    tbl_alloc: &mut GpuVaAllocator,
    bos: &[Bo],
    exec_bos: &[Bo],
) -> Result<u64, MaliError> {
    // Page-table page pool (4 KiB each). map_bos uses 4 KiB-page L3 tables → one L3 per 2 MiB of
    // mapped VA. A 4K blit maps ~66 MiB (rt 33 MiB + a 33 MiB source range) ≈ 37 L3 tables; cap at
    // 96 for headroom (double-buffered 4K ≈ 99 MiB → ~52). [Bo;32] silently failed the 4K blit
    // (alloc_table → None → FirmwareBad). 96 × 4 KiB = 384 KiB of the 16 MiB tbl pool.
    let mut tables: [Bo; 96] = [Bo::null(); 96];
    let mut n_tables = 0usize;
    let l0 = alloc_table(tbl_alloc, &mut tables, &mut n_tables)?;

    // Two passes: regular job BOs (read+write, NEVER executable, non-cacheable), then shader
    // code BOs (read-only + EXECUTABLE). The GPU shader cores FETCH instructions from the
    // shader binaries; an execute-never mapping faults PERMISSION_FAULT with ACCESS_TYPE=EXECUTE
    // (HW-confirmed 2026-06-28: ASx_FAULTSTATUS=0x1CB at the VS code page). exec_bos is mapped
    // second so it wins if a BO appears in both lists (same VA→PA, exec PTE overwrites).
    for (slice, flags) in [(bos, FW_RD | FW_WR), (exec_bos, FW_RD | FW_EX)] {
        for bo in slice {
            if bo.len == 0 {
                continue;
            }
            let mut off: u64 = 0;
            while off < bo.len as u64 {
                let va = bo.gpu_va + off;
                let pa = bo.pa + off;
                let mut tbl = l0;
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
                write_entry(&tbl, pte_index(va, 3), page_pte(pa, flags, MEMATTR_IDX_NC));
                off += 0x1000;
            }
        }
    }
    // Clean every table page to DRAM before the GPU MMU walker (non-coherent DMA
    // reader on RK3588) reads the descriptors — same invariant as map_mcu_sections.
    for t in &tables[..n_tables] {
        crate::arch::aarch64::flush_data_cache_range(t.cpu_va, t.cpu_va + 0x1000);
    }
    Ok(l0.pa)
}

pub const INVALID_DESC: u64 = 0;

const ADDR_MASK: u64 = 0x0000_FFFF_FFFF_F000; // output address [47:12]
const VALID: u64 = 1 << 0;
const PAGE_OR_TABLE: u64 = 1 << 1; // 0b11 = page (L3) / table (L0-L2); 0b01 = block
const AF: u64 = 1 << 10; // access flag
const SH_INNER: u64 = 0b11 << 8; // inner-shareable

/// L3 page (or last-level) descriptor mapping `pa` with memory-attribute index.
pub fn block_desc(pa: u64, memattr_idx: u64) -> u64 {
    (pa & ADDR_MASK) | ((memattr_idx & 0b111) << 2) | SH_INNER | AF | PAGE_OR_TABLE | VALID
}

/// Table descriptor pointing at the next-level table at `next_table_pa`.
pub fn table_desc(next_table_pa: u64) -> u64 {
    (next_table_pa & ADDR_MASK) | PAGE_OR_TABLE | VALID
}

// ── ARM_64_LPAE_S1 leaf-descriptor bits (io-pgtable-arm.c) ───────────────────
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
    // AP[2:1] = bits[7:6]. The GPU MCU accesses memory as UNPRIVILEGED, so bit 6
    // (unprivileged-access-enable) MUST be set for both RW and RO — kbase
    // get_mmu_flags: ENTRY_ACCESS_RW = 1<<6 (0b01), ENTRY_ACCESS_RO = 3<<6 (0b11).
    // Our previous RO = 1<<7 (0b10 = read-only, PRIVILEGED-ONLY) denied the MCU's
    // unprivileged read of its RD-only vector table → PERMISSION_FAULT at L3.
    if (sec_flags & FW_WR) != 0 {
        pte |= 1 << 6; // RW, unprivileged-accessible
    } else if (sec_flags & FW_RD) != 0 {
        pte |= 3 << 6; // RO, unprivileged-accessible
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
            let mut a = MEMATTR_INNER_OUTER_WB | memattr_alloc_expl(inner & 1 != 0, inner & 2 != 0);
            a |= if coherent {
                MEMATTR_SH_CPU_INNER
            } else {
                MEMATTR_SH_MIDGARD_INNER
            };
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
