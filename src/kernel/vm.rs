use crate::arch::aarch64;
use crate::kernel::frame_allocator::PAGE_FRAMES;
use crate::kernel::memory::PAGE_SIZE_4K;
use core::sync::atomic::{AtomicBool, Ordering};

// Known TODOs deferred to a separate refactor session:
//
//   * TODO(vm-refcount): `ProcessPageTable::Drop` and `drop_l3_table` assume
//     unique ownership of every user frame.  Shared mappings (shm, copy-on-
//     write fork, etc.) require a per-frame refcount before they can be
//     reclaimed safely.  Currently the patch zeroes / cache-flushes each
//     frame on drop but does not detect aliasing.
//
//   * NOTE(vm-shm-pa, addressed 2026-08-05): `kernel::ipc::shm_map` now
//     installs per-process EL0 RW/NX mappings and returns the user VA
//     (`shm_va_for(id)`); the raw-PA fast path is restricted to PID_KERNEL
//     (identity-map kernel callers), and `sys_shm_map` explicitly refuses
//     kernel-context calls so a PA can never cross the syscall boundary.
//     Reclaim safety for the shared frames themselves still depends on
//     TODO(vm-refcount) above.
//
//   * NOTE(vm-copy-from-user, addressed): `kernel::uaccess::{copy_from_user,
//     copy_to_user}` provide range-validation + TTBR0 page-walks that refuse
//     unmapped or kernel-owned pointers. Pipe syscalls stage through them;
//     every remaining legacy buffer now proves the same mapping through
//     `validate_user_buffer` before a direct slice is constructed.
//
//   * TODO(vm-switch-ttbr): `aarch64::switch_ttbr0` issues `tlbi vmalle1`
//     (this-core only) and skips the invalidate when `ttbr0 == 0`.  The
//     scheduler integration is out-of-scope for this pass; a future change
//     should switch to `tlbi vmalle1is` and always invalidate even on the
//     null-TTBR0 path so peer cores drop the previous process's TLB entries.

const PAGE_TABLE_ENTRIES: usize = 512;

static PAGE_TABLES_READY: AtomicBool = AtomicBool::new(false);
const L2_BLOCK_SIZE: u64 = 0x20_0000;

const DESC_VALID_BLOCK: u64 = 0b01;
const DESC_VALID_TABLE: u64 = 0b11;
const DESC_VALID_PAGE: u64 = 0b11; // L3 page descriptor
const DESC_AF: u64 = 1 << 10;
const DESC_SH_INNER: u64 = 0b11 << 8;
const DESC_AP_RO_EL1: u64 = 1 << 7;
const DESC_AP_RW_EL1: u64 = 0;
/// AP = 01: EL1 R/W, EL0 R/W
const DESC_AP_EL0_RW: u64 = 1 << 6;
/// AP = 11: EL1 R/O, EL0 R/O
const DESC_AP_EL0_RO: u64 = (1 << 7) | (1 << 6);
const DESC_PXN: u64 = 1 << 53;
const DESC_UXN: u64 = 1 << 54;

/// First virtual address available for user-mode mappings (4 GiB — L1 index 4).
pub const USER_VA_START: usize = 0x1_0000_0000;

const MAIR_ATTR_DEVICE_N_GN_RN_E: u64 = 0x00;
// Normal Non-Cacheable: forces writes directly to RAM in QEMU TCG,
// avoiding TCG TLB aliasing issues with WB-WA on Apple Silicon hosts.
const MAIR_ATTR_NORMAL_WBWA: u64 = 0xFF;

const ATTR_INDEX_DEVICE: u64 = 0;
const ATTR_INDEX_NORMAL: u64 = 1;

#[repr(align(4096))]
struct L1Table([u64; PAGE_TABLE_ENTRIES]);

#[repr(align(4096))]
pub(crate) struct L2Table([u64; PAGE_TABLE_ENTRIES]);

/// Static L3 table used to express the 2 MiB block that contains the
/// kernel-stack guard page as 4 KiB pages, with the guard's L3 entry left
/// invalid.  Allocating this statically (rather than at runtime) lets us
/// install the guard *before* the MMU is enabled — no Break-Before-Make
/// rewrite of a live block is required, so secondary cores never observe
/// a transient invalid translation.
#[repr(align(4096))]
struct L3Table([u64; PAGE_TABLE_ENTRIES]);

// All page-table statics live in a dedicated `.page_tables` linker section
// placed LOW in the image (far below .bss/.boot_stack), so a stack overflow or
// forward .bss overrun can never overwrite them regardless of .bss size. (A
// base-anchored memset that, in plain .bss, landed on L2_LOW_DEVICE was zeroing
// 504/512 descriptors and faulting fs::init.) `cfg_attr(not apple)` keeps the
// host test target on its default placement.
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L1_TABLE: L1Table = L1Table([0; PAGE_TABLE_ENTRIES]);
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L2_LOW_DEVICE: L2Table = L2Table([0; PAGE_TABLE_ENTRIES]);
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L2_RAM_NORMAL: L2Table = L2Table([0; PAGE_TABLE_ENTRIES]);
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L2_HIGH_DEVICE_2: L2Table = L2Table([0; PAGE_TABLE_ENTRIES]); // 0x80000000–0xBFFFFFFF
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L2_HIGH_DEVICE_3: L2Table = L2Table([0; PAGE_TABLE_ENTRIES]); // 0xC0000000–0xFFFFFFFF
                                                                         // Extended RAM mapping for alt-models (qemu-hvf only): four additional
                                                                         // L2 tables covering VA 0x1_0000_0000 .. 0x5_0000_0000 (4 GiB → 20 GiB)
                                                                         // as Normal Cacheable.  Lets a heap larger than 4 GiB hold a 2 GB+ pack
                                                                         // (Phi-3.5 mini, Llama 3.2 3B, Qwen 2.5 3B).  Each table is 4 KiB; the
                                                                         // total cost of leaving them allocated even under TCG is 16 KiB BSS.
/// RK3588: the one high-DRAM GiB that holds the firmware holes (15..16 GiB on
/// 16/32 GB boards) is mapped in 2 MiB blocks so the holes stay unmapped.
#[cfg(feature = "soc-rk3588")]
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L2_RAM_FW_HOLE: L2Table = L2Table([0; PAGE_TABLE_ENTRIES]);
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L2_RAM_4: L2Table = L2Table([0; PAGE_TABLE_ENTRIES]); // 0x1_0000_0000–0x1_4000_0000
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L2_RAM_5: L2Table = L2Table([0; PAGE_TABLE_ENTRIES]); // 0x1_4000_0000–0x1_8000_0000
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L2_RAM_6: L2Table = L2Table([0; PAGE_TABLE_ENTRIES]); // 0x1_8000_0000–0x1_C000_0000
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L2_RAM_7: L2Table = L2Table([0; PAGE_TABLE_ENTRIES]); // 0x1_C000_0000–0x2_0000_0000
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L2_PCI_ECAM_HIGH: L2Table = L2Table([0; PAGE_TABLE_ENTRIES]); // 0x4010000000+
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L3_GUARD_BLOCK: L3Table = L3Table([0; PAGE_TABLE_ENTRIES]);
/// RK3588 Orange Pi 5 Plus: the first 2 MiB of DRAM split into pages so the
/// ONE non-secure page BL31 shares with us — the SCMI agent-0 channel at
/// 0x10F000 (`drivers/scmi_msg.rs`) — can be mapped Device while the secure
/// carve-out around it stays INVALID (2026-12-17).
#[cfg(all(
    feature = "soc-rk3588",
    feature = "board-orangepi-5-plus",
    not(feature = "board-orangepi-5b")
))]
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L3_SCMI_SHMEM_BLOCK: L3Table = L3Table([0; PAGE_TABLE_ENTRIES]);
/// Static L3 table for the 2 MiB block whose tail is zero-fill padding after
/// `__text_end`.  Pages before `__text_end` map as RX; pages from `__text_end`
/// to block-end map as RO+NX.  Any branch into the gap now raises EC=0x21
/// (instruction-fetch abort) with ELR pointing at the bad target and X30 still
/// holding the legitimate caller — instead of the silent EC=0x25 data abort
/// produced when the whole block was executable.
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut L3_TEXT_TAIL_BLOCK: L3Table = L3Table([0; PAGE_TABLE_ENTRIES]);

// Safety: these symbols are defined by the linker script at fixed addresses in the kernel image; taking their addresses is safe and they are never dereferenced directly.
unsafe extern "C" {
    static __text_start: u8;
    static __text_end: u8;
    static __rodata_start: u8;
    static __rodata_end: u8;
    static __data_start: u8;
    static __data_end: u8;
    static __bss_start: u8;
    static __bss_end: u8;
    static __heap_start: u8;
    static __heap_end: u8;
    static __boot_stack_start: u8;
    static __boot_stack_end: u8;
    static __stack_guard_start: u8;
    static __stack_guard_end: u8;
}

fn align_down(value: u64, align: u64) -> u64 {
    value & !(align - 1)
}

fn align_up(value: u64, align: u64) -> u64 {
    (value + align - 1) & !(align - 1)
}

/// Synchronise a freshly-written page-table entry with peer cores.
///
/// Clean the cache line that holds the descriptor at `pte_addr` to the Point
/// of Coherency (so the table walker on another CPU loads the new value, not a
/// stale copy from this core's L1), then broadcast a per-VA TLB invalidate to
/// the inner-shareable domain.  Pair with `dsb ish; isb` afterwards so the
/// completion is observed before any subsequent translation.
///
/// This is the canonical SMP pattern for "I just installed a new translation
/// for `va`": local-only `tlbi vae1` would leave secondary cores walking the
/// old table.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: page-table maintenance helper.
#[allow(clippy::inline_always)]
#[inline(always)]
unsafe fn pte_clean_and_invalidate_is(pte_addr: usize, va: usize) {
    let page = (va as u64) >> 12;
    unsafe {
        core::arch::asm!(
            "dc cvac, {pte}",
            "dsb ishst",
            "tlbi vae1is, {page}",
            "dsb ish",
            "isb",
            pte = in(reg) pte_addr,
            page = in(reg) page,
            options(nostack, preserves_flags)
        );
    }
}

fn l1_table_descriptor(next_level_base: u64) -> u64 {
    (next_level_base & 0x0000_FFFF_FFFF_F000) | DESC_VALID_TABLE
}

fn l2_block_descriptor(phys_base: u64, attr_index: u64, shareable: u64, xn: bool) -> u64 {
    l2_block_descriptor_with_ap(phys_base, attr_index, shareable, DESC_AP_RW_EL1, xn)
}

fn l2_block_descriptor_with_ap(
    phys_base: u64,
    attr_index: u64,
    shareable: u64,
    ap_bits: u64,
    xn: bool,
) -> u64 {
    let mut desc = DESC_VALID_BLOCK;
    desc |= phys_base & 0x0000_FFFF_FFE0_0000;
    desc |= (attr_index & 0b111) << 2;
    desc |= shareable;
    desc |= ap_bits;
    desc |= DESC_AF;
    if xn {
        desc |= DESC_PXN | DESC_UXN;
    }
    desc
}

fn overlaps(start_a: u64, end_a: u64, start_b: u64, end_b: u64) -> bool {
    start_a < end_b && start_b < end_a
}

/// RK3588 (Orange Pi 5) identity map.
///
/// Real RK3588 silicon has a fundamentally different physical layout from the
/// QEMU `virt` machine that the default `bootstrap_identity_map` targets:
///
///   * DRAM starts at physical `0x0` (QEMU: `0x4000_0000`).  The kernel links
///     and runs at `0x0048_0000`, i.e. inside the *first* L1 entry — which on
///     QEMU is the all-device low window.  A QEMU-style map would mark the
///     kernel's own text as device memory and fault on the first post-MMU
///     instruction fetch.
///   * The on-SoC peripherals (UART2 `0xFE66_0000`, GICv3 `0xFE60_0000`, CRU,
///     GPIO, VOP) all live in the window `[0xF000_0000, 0x1_0000_0000)`.
///
/// So the map is: DRAM `[0, 0xF000_0000)` as Normal cacheable, inner-shareable,
/// RW + executable; peripheral window `[0xF000_0000, 0x1_0000_0000)` as
/// Device-nGnRnE, RW + execute-never.  This is a flat first-boot map — the
/// per-section RO/NX permission split and the stack-overflow guard page that the
/// QEMU path installs are deferred to a later increment.  It reuses the same
/// four static L2 tables (one per GiB) and the identical MAIR/TCR + cache-flush
/// + enable sequence as the QEMU path; only the per-block attributes differ.
#[cfg(feature = "soc-rk3588")]
pub fn bootstrap_identity_map() {
    // RK3588 DRAM/peripheral boundary: everything below is cacheable DRAM,
    // everything above (up to 4 GiB) is the memory-mapped peripheral region.
    const RK3588_PERIPH_BASE: u64 = 0xF000_0000;
    // Safety: writes the static-mut page tables (L1_TABLE, L2_*) exactly once,
    // before any secondary core is released, so there is no concurrent access.
    // All indexing stays inside the 512-entry table arrays.
    unsafe {
        let l1 = core::ptr::addr_of_mut!(L1_TABLE.0) as *mut u64;
        core::ptr::write_bytes(l1, 0, PAGE_TABLE_ENTRIES);

        // Four 1-GiB L2 tables cover the whole 32-bit physical space
        // [0x0, 0x1_0000_0000).  Reused from the QEMU statics — on RK3588 the
        // "device" names no longer describe their contents, but the storage is
        // identical and reusing them avoids growing BSS.
        let l2_tables: [*mut u64; 4] = [
            core::ptr::addr_of_mut!(L2_LOW_DEVICE.0) as *mut u64, // 0x0000_0000
            core::ptr::addr_of_mut!(L2_RAM_NORMAL.0) as *mut u64, // 0x4000_0000
            core::ptr::addr_of_mut!(L2_HIGH_DEVICE_2.0) as *mut u64, // 0x8000_0000
            core::ptr::addr_of_mut!(L2_HIGH_DEVICE_3.0) as *mut u64, // 0xC000_0000
        ];

        for (l1_idx, &l2) in l2_tables.iter().enumerate() {
            core::ptr::write_bytes(l2, 0, PAGE_TABLE_ENTRIES);
            let gib_base = (l1_idx as u64) * 0x4000_0000;
            for j in 0..PAGE_TABLE_ENTRIES {
                let phys = gib_base + (j as u64) * L2_BLOCK_SIZE;
                let desc = if phys < crate::kernel::memory::BL31_SECURE_RESERVED_END as u64 {
                    // BL31's secure carve-out (TZRAM + SHM, 0x0..0x110000):
                    // leave the descriptor INVALID so the non-secure world
                    // cannot alias secure DRAM at all.
                    //
                    // `memory.rs` has said since the bl31-smp task that the
                    // kernel "must never map or allocate here", but only the
                    // frame allocator honoured it (via a debug_assert!, which
                    // is compiled out in release anyway) — this loop mapped
                    // the whole 32-bit space Normal-cacheable RW *executable*,
                    // carve-out included.  Board 2026-09-14 confirmed it:
                    //     nexusai: bl31_map=0x0000000000040000
                    // Accessing a PA with mismatched NS attributes is
                    // CONSTRAINED UNPREDICTABLE, and a dirty NS cache line
                    // landing on secure DRAM corrupts TF-A underneath EL3.
                    // That matches every symptom: PSCI CPU_ON succeeds during
                    // early boot ("psci cpu_on success for core 1/2/3") and
                    // every later SMC — including the side-effect-free
                    // PSCI_VERSION — dies with
                    //     TRAP_EC=0x21 ... ESR=0x86000004
                    // i.e. an instruction abort whose IFSC=0b000100 is a
                    // LEVEL 0 translation fault at the SMC's own address, the
                    // signature of returning from EL3 with a wrecked EL1
                    // translation regime.  An earlier run caught TF-A itself
                    // panicking inside its own image, at 0x5d420.
                    //
                    // Granularity: L2 blocks are 2 MiB, so this invalidates
                    // 0x0..0x200000 — the carve-out plus the slack above it.
                    // Nothing in the kernel lives there: .text starts at
                    // 0x480000 and the measured-boot handoff is at 0x47F000,
                    // both well clear.  Below the line is first-stage and TF-A
                    // territory (skeleton < 0x8000, bl_params @ 0xc000, BL31
                    // 0x40000..0x833a0), all of which run before the kernel or
                    // at EL3 under EL3's own translation.
                    //
                    // A stray kernel access down here now takes a clean
                    // translation fault instead of silently corrupting the
                    // secure world — which is what we want either way.
                    0
                } else if phys < RK3588_PERIPH_BASE {
                    // DRAM: Normal cacheable, inner-shareable, RW, executable.
                    l2_block_descriptor_with_ap(
                        phys,
                        ATTR_INDEX_NORMAL,
                        DESC_SH_INNER,
                        DESC_AP_RW_EL1,
                        false,
                    )
                } else {
                    // Peripheral window: Device-nGnRnE, RW, execute-never.
                    l2_block_descriptor_with_ap(phys, ATTR_INDEX_DEVICE, 0, DESC_AP_RW_EL1, true)
                };
                l2.add(j).write_volatile(desc);
            }
            l1.add(l1_idx)
                .write_volatile(l1_table_descriptor(l2 as u64));
        }

        // Kernel stack guard (2026-12-16): the QEMU map splits the 2 MiB block
        // holding `__stack_guard_*` into 4 KiB pages with the guard pages
        // INVALID; this flat RK3588 map never did, so a boot-stack overflow ran
        // silently into whatever sits below and `verify_stack_guard` reported
        // "verification failed" on every RK3588 board (5B and 5 Plus logs).
        // Same split here, reusing L3_GUARD_BLOCK (unused on this path).
        {
            let guard_va = core::ptr::addr_of!(__stack_guard_start) as u64;
            let guard_va_end = core::ptr::addr_of!(__stack_guard_end) as u64;
            let block = guard_va & !(L2_BLOCK_SIZE - 1);
            let gib = (block >> 30) as usize;
            if guard_va_end > guard_va && gib < l2_tables.len() && block < RK3588_PERIPH_BASE {
                let l2 = l2_tables[gib];
                let idx = ((block & 0x3FFF_FFFF) / L2_BLOCK_SIZE) as usize;
                let l3 = core::ptr::addr_of_mut!(L3_GUARD_BLOCK.0).cast::<u64>();
                for j in 0..PAGE_TABLE_ENTRIES {
                    let pa = block + (j as u64) * (PAGE_SIZE_4K as u64);
                    let in_guard = pa < guard_va_end && guard_va < pa + PAGE_SIZE_4K as u64;
                    l3.add(j).write_volatile(if in_guard {
                        0
                    } else {
                        l3_page_descriptor(
                            pa,
                            ATTR_INDEX_NORMAL,
                            DESC_SH_INNER,
                            DESC_AP_RW_EL1,
                            false,
                        )
                    });
                }
                l2.add(idx).write_volatile(l1_table_descriptor(l3 as u64));
            }
        }

        // SCMI channel page (5 Plus, 2026-12-17).  The carve-out loop above
        // left L2_LOW_DEVICE[0] (0x0..0x200000) INVALID; replace it with an L3
        // table that maps exactly one page, 0x10F000, Device-nGnRnE RW XN —
        // everything else in the block stays invalid, so the secure carve-out
        // [0, 0x10F000) is still unreachable.  The page itself is non-secure
        // (TF-A secures only [0, 1 MiB)); Device, never Normal-cacheable,
        // because a cacheable NS alias of memory BL31 touches is exactly what
        // corrupted it in 2026-09.  `l2_low_device_audit` reads 0 invalid
        // entries on this board from now on (entry 0 is a table).
        #[cfg(all(feature = "board-orangepi-5-plus", not(feature = "board-orangepi-5b")))]
        {
            let page = crate::drivers::scmi_msg::SHMEM_BASE;
            let l3 = core::ptr::addr_of_mut!(L3_SCMI_SHMEM_BLOCK.0).cast::<u64>();
            for j in 0..PAGE_TABLE_ENTRIES {
                let pa = (j as u64) * (PAGE_SIZE_4K as u64);
                l3.add(j).write_volatile(if pa == page {
                    l3_page_descriptor(pa, ATTR_INDEX_DEVICE, 0, DESC_AP_RW_EL1, true)
                } else {
                    0
                });
            }
            let s = l3 as usize;
            aarch64::flush_data_cache_range(s, s + core::mem::size_of::<L3Table>());
            l2_tables[0].write_volatile(l1_table_descriptor(l3 as u64));
        }

        // High DRAM [0x1_0000_0000, 0x4_0000_0000) as 1-GiB L1 BLOCK
        // descriptors (no L2 needed): Normal WB inner-shareable RW,
        // execute-never (data only — the kernel never runs from high DRAM).
        // Backs `allocator::MODEL_HEAP` for resident LLM packs and other
        // large CPU-only buffers; NOT DMA-visible (the NPU's DMA registers
        // and VOP2's fb address are 32-bit, so all DMA stays in low DRAM).
        // Bounded by the FITTED DDR (`highdram::map_top_l1_index`, from the
        // build-time NEXUSAI_RAM_GB env, default 8): the deployed 5B carries
        // 8 GB, so mapping the full [4, 16) GiB window would create
        // mapped-but-absent DRAM — the 2026-07-04 corruption hazard.
        // The block-descriptor encoding is identical at L1 and L2; the OA
        // mask in the helper keeps bits [47:21] and a 1-GiB-aligned base has
        // zero low bits, so reuse is exact.  (The QEMU-virt high-RAM map for
        // MoE packs lives in the `not(soc-rk3588)` variant below.)
        //
        // Dynamic since 2026-12-16 (Orange Pi 5 Plus, 32 GB, came up with
        // 3.4 GB usable): every RK3588 board, sized from the DDR blob's
        // PMU1GRF sys_reg words (`dram_size`), the build env only as the
        // fallback.  A GiB holding a firmware hole gets an L2 table whose hole
        // blocks stay INVALID (`highdram::RK3588_FW_HOLES`).
        #[cfg(feature = "soc-rk3588")]
        {
            const PMU1GRF_OS_REG2: usize = 0xFD58_A208;
            const PMU1GRF_OS_REG4: usize = 0xFD58_A210;
            let (r2a, r3a, r2b, r3b) = (
                (PMU1GRF_OS_REG2 as *const u32).read_volatile(),
                ((PMU1GRF_OS_REG2 + 4) as *const u32).read_volatile(),
                (PMU1GRF_OS_REG4 as *const u32).read_volatile(),
                ((PMU1GRF_OS_REG4 + 4) as *const u32).read_volatile(),
            );
            if let Some(g) = crate::kernel::dram_size::detected_ram_gib(r2a, r3a, r2b, r3b) {
                crate::kernel::highdram::set_fitted_gib(g);
            }
        }
        #[cfg(feature = "soc-rk3588")]
        for l1_idx in 4usize..crate::kernel::highdram::map_top_l1_index() {
            let phys = (l1_idx as u64) * 0x4000_0000;
            if crate::kernel::highdram::overlaps_fw_hole(phys as usize, 0x4000_0000) {
                let l2 = core::ptr::addr_of_mut!(L2_RAM_FW_HOLE.0) as *mut u64;
                for j in 0..PAGE_TABLE_ENTRIES {
                    let bphys = phys + (j as u64) * L2_BLOCK_SIZE;
                    let desc = if crate::kernel::highdram::overlaps_fw_hole(
                        bphys as usize,
                        L2_BLOCK_SIZE as usize,
                    ) {
                        0
                    } else {
                        l2_block_descriptor_with_ap(
                            bphys,
                            ATTR_INDEX_NORMAL,
                            DESC_SH_INNER,
                            DESC_AP_RW_EL1,
                            true,
                        )
                    };
                    l2.add(j).write_volatile(desc);
                }
                l1.add(l1_idx)
                    .write_volatile(l1_table_descriptor(l2 as u64));
                continue;
            }
            l1.add(l1_idx).write_volatile(l2_block_descriptor_with_ap(
                phys,
                ATTR_INDEX_NORMAL,
                DESC_SH_INNER,
                DESC_AP_RW_EL1,
                true,
            ));
        }

        // PCIe DBI space (0xA_4000_0000..0xA_8000_0000: pcie3x4 and the
        // three 5 Plus x1 controllers' DBI at 0xA_4080/40C0/4100_0000) as one
        // 1 GiB Device block, L1 index 41 (2026-12-16). Far above any fitted
        // DRAM the high map reaches on these boards.
        #[cfg(feature = "board-orangepi-5-plus")]
        if crate::kernel::highdram::map_top_l1_index() <= 41 {
            l1.add(41).write_volatile(l2_block_descriptor_with_ap(
                0xA_4000_0000,
                ATTR_INDEX_DEVICE,
                0,
                DESC_AP_RW_EL1,
                true,
            ));
        }

        let mair = MAIR_ATTR_DEVICE_N_GN_RN_E | (MAIR_ATTR_NORMAL_WBWA << 8);
        let t0sz_39bit_va: u64 = 25;
        let irgn0_wbwa: u64 = 0b01 << 8;
        let orgn0_wbwa: u64 = 0b01 << 10;
        let sh0_inner: u64 = 0b11 << 12;
        let tg0_4k: u64 = 0b00 << 14;
        let ips_40bit: u64 = 0b010 << 32;
        let tcr = t0sz_39bit_va | irgn0_wbwa | orgn0_wbwa | sh0_inner | tg0_4k | ips_40bit;

        // Flush every table we wrote to PoC before the first table walk; the
        // walker fetches descriptors through the inner-shareable domain and
        // must not see stale (zero) lines still parked in this core's L1.
        let l1_start = core::ptr::addr_of!(L1_TABLE.0) as usize;
        aarch64::flush_data_cache_range(l1_start, l1_start + core::mem::size_of::<L1Table>());
        for &l2 in l2_tables.iter() {
            let s = l2 as usize;
            aarch64::flush_data_cache_range(s, s + core::mem::size_of::<L2Table>());
        }

        let ttbr0 = core::ptr::addr_of!(L1_TABLE.0) as usize;
        aarch64::configure_translation_el1(ttbr0, tcr, mair);
        aarch64::enable_mmu_and_caches();

        PAGE_TABLES_READY.store(true, Ordering::Release);
        // Flush the flag to PoC so secondary cores (still MMU-off) observe it.
        let flag_addr = core::ptr::addr_of!(PAGE_TABLES_READY) as usize;
        aarch64::flush_data_cache_range(flag_addr, flag_addr + 1);

        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line("nexusai: MMU enabled (rk3588)");
    }
}

#[cfg(not(feature = "soc-rk3588"))]
pub fn bootstrap_identity_map() {
    // Safety: accesses static mut page tables (L1_TABLE, L2_*) and linker-defined symbols; called exactly once before secondary cores start, so no concurrent access is possible. All pointer arithmetic stays within the statically allocated table arrays.
    unsafe {
        let table_ptr = core::ptr::addr_of_mut!(L1_TABLE.0).cast::<u64>();
        core::ptr::write_bytes(table_ptr, 0, PAGE_TABLE_ENTRIES);

        let l2_low_ptr = core::ptr::addr_of_mut!(L2_LOW_DEVICE.0).cast::<u64>();
        let l2_ram_ptr = core::ptr::addr_of_mut!(L2_RAM_NORMAL.0).cast::<u64>();
        core::ptr::write_bytes(l2_low_ptr, 0, PAGE_TABLE_ENTRIES);
        core::ptr::write_bytes(l2_ram_ptr, 0, PAGE_TABLE_ENTRIES);

        for index in 0..PAGE_TABLE_ENTRIES {
            let phys = (index as u64) * L2_BLOCK_SIZE;
            l2_low_ptr.add(index).write_volatile(l2_block_descriptor(
                phys,
                ATTR_INDEX_DEVICE,
                0,
                true,
            ));
        }

        let text_start = align_down(core::ptr::addr_of!(__text_start) as u64, L2_BLOCK_SIZE);
        let text_end = align_up(core::ptr::addr_of!(__text_end) as u64, L2_BLOCK_SIZE);
        let rodata_start = align_down(core::ptr::addr_of!(__rodata_start) as u64, L2_BLOCK_SIZE);
        let rodata_end = align_up(core::ptr::addr_of!(__rodata_end) as u64, L2_BLOCK_SIZE);
        let data_start = align_down(core::ptr::addr_of!(__data_start) as u64, L2_BLOCK_SIZE);
        let data_end = align_up(core::ptr::addr_of!(__data_end) as u64, L2_BLOCK_SIZE);
        let bss_start = align_down(core::ptr::addr_of!(__bss_start) as u64, L2_BLOCK_SIZE);
        let bss_end = align_up(core::ptr::addr_of!(__bss_end) as u64, L2_BLOCK_SIZE);
        let heap_start = align_down(core::ptr::addr_of!(__heap_start) as u64, L2_BLOCK_SIZE);
        let heap_end = align_up(core::ptr::addr_of!(__heap_end) as u64, L2_BLOCK_SIZE);
        let stack_start = align_down(
            core::ptr::addr_of!(__boot_stack_start) as u64,
            L2_BLOCK_SIZE,
        );
        let stack_end = align_up(core::ptr::addr_of!(__boot_stack_end) as u64, L2_BLOCK_SIZE);

        // Stack-guard region (linker-defined).  The 2 MiB block that contains
        // it gets demoted to a 4 KiB L3 table so we can mark exactly the
        // guard's page as access-fault while keeping every neighbouring page
        // mapped normally.  Computed once here; consumed in the L2 loop below.
        let guard_va = core::ptr::addr_of!(__stack_guard_start) as u64;
        let guard_va_end = core::ptr::addr_of!(__stack_guard_end) as u64;
        let guard_block_start = align_down(guard_va, L2_BLOCK_SIZE);
        let guard_l2_idx = ((guard_block_start - 0x4000_0000) / L2_BLOCK_SIZE) as usize;

        // Detect the 2 MiB block whose tail is ELF zero-fill padding after
        // `__text_end`.  We split it into 4 KiB pages via L3_TEXT_TAIL_BLOCK
        // so the gap is mapped NX while actual text pages stay executable.
        // Round `__text_end` UP to the next page boundary so the last
        // partial page (which contains text bytes) remains executable.
        let raw_text_end_va = core::ptr::addr_of!(__text_end) as u64;
        let text_end_page = align_up(raw_text_end_va, PAGE_SIZE_4K as u64);
        let text_tail_block_base = align_down(raw_text_end_va, L2_BLOCK_SIZE);
        let text_tail_l2_idx = ((text_tail_block_base - 0x4000_0000) / L2_BLOCK_SIZE) as usize;
        // Only split if the gap exists (text doesn't reach the end of its block).
        let need_text_tail_split = text_end_page < text_tail_block_base + L2_BLOCK_SIZE;

        for index in 0..PAGE_TABLE_ENTRIES {
            let phys = 0x4000_0000u64 + (index as u64) * L2_BLOCK_SIZE;
            // FIXED: Calculating correct physical address for descriptors in L2_RAM (L1 index 1)
            // The table entry for L1[1] maps VA range 1GB-2GB.
            // L2_RAM_NORMAL[index] maps that 2MB block.

            // However, the content of the descriptor must be the output address (PA).
            // We want identity mapping for 0x4000_0000+, so PA = VA.
            // The loop below uses `phys` as PA base. This is correct if `phys` starts at 0x4000_0000.

            let block_start = phys;
            let block_end = phys + L2_BLOCK_SIZE;

            let is_text = overlaps(block_start, block_end, text_start, text_end);
            let is_rodata = overlaps(block_start, block_end, rodata_start, rodata_end);
            let is_data = overlaps(block_start, block_end, data_start, data_end);
            let is_bss = overlaps(block_start, block_end, bss_start, bss_end);
            let is_heap = overlaps(block_start, block_end, heap_start, heap_end);
            let is_stack = overlaps(block_start, block_end, stack_start, stack_end);

            let has_writable = is_data || is_bss || is_heap || is_stack;

            // Force RW/X for everything to debugging if needed, but let's stick to logic.
            // If the kernel grew, maybe rodata and data overlap in a single 2MB block?
            // If so, we must be careful not to mark it RO if it contains writable data.
            // But rodata comes before data.
            // Logic:
            // if block has ANY writable section (data/bss/heap), mark RW.
            // if block has text, mark Executable.
            // else RO (if only rodata).

            let (ap, xn) = if is_text && (has_writable || is_rodata) {
                // If text shares block with data/rodata, must be RW+X or RO+X?
                // If data is there, must be RW. Text needs X.
                (DESC_AP_RW_EL1, false)
            } else if is_text {
                (DESC_AP_RO_EL1, false)
            } else if is_rodata && has_writable {
                // rodata shares with data -> RW (NX)
                (DESC_AP_RW_EL1, true)
            } else if is_rodata {
                (DESC_AP_RO_EL1, true)
            } else {
                (DESC_AP_RW_EL1, true)
            };

            // The 2 MiB block that contains the stack-guard region is
            // promoted to a table descriptor pointing at L3_GUARD_BLOCK,
            // which describes the same physical range as 512 4 KiB pages
            // with the guard's page invalidated.  This is the
            // production-safe alternative to a runtime Break-Before-Make
            // rewrite of a live block descriptor.
            if index == guard_l2_idx {
                let l3_ptr = core::ptr::addr_of_mut!(L3_GUARD_BLOCK.0).cast::<u64>();
                core::ptr::write_bytes(l3_ptr, 0, PAGE_TABLE_ENTRIES);
                for j in 0..PAGE_TABLE_ENTRIES {
                    let page_pa = phys + (j as u64) * (PAGE_SIZE_4K as u64);
                    let page_end = page_pa + PAGE_SIZE_4K as u64;
                    // Pages that overlap the guard region are marked
                    // invalid (descriptor = 0 → translation fault on
                    // access — the kernel catches it as a stack overflow).
                    let in_guard = page_pa < guard_va_end && guard_va < page_end;
                    if in_guard {
                        l3_ptr.add(j).write_volatile(0);
                    } else {
                        l3_ptr.add(j).write_volatile(l3_page_descriptor(
                            page_pa,
                            ATTR_INDEX_NORMAL,
                            DESC_SH_INNER,
                            ap,
                            xn,
                        ));
                    }
                }
                l2_ram_ptr
                    .add(index)
                    .write_volatile(l1_table_descriptor(l3_ptr as u64));
                continue;
            }

            // Split the last text 2 MiB block at __text_end so pages in the
            // zero-fill gap are NX.  Any indirect branch into the gap will now
            // fault as EC=0x21 (instruction-fetch), revealing the true caller
            // via ELR + X30 instead of the opaque EC=0x25 data abort.
            if need_text_tail_split && index == text_tail_l2_idx {
                let l3_ptr = core::ptr::addr_of_mut!(L3_TEXT_TAIL_BLOCK.0).cast::<u64>();
                core::ptr::write_bytes(l3_ptr, 0, PAGE_TABLE_ENTRIES);
                for j in 0..PAGE_TABLE_ENTRIES {
                    let page_pa = phys + (j as u64) * (PAGE_SIZE_4K as u64);
                    // Pages up to text_end_page: executable, read-only.
                    // Pages from text_end_page to block-end: read-only, NX.
                    let page_xn = page_pa >= text_end_page;
                    l3_ptr.add(j).write_volatile(l3_page_descriptor(
                        page_pa,
                        ATTR_INDEX_NORMAL,
                        DESC_SH_INNER,
                        DESC_AP_RO_EL1,
                        page_xn,
                    ));
                }
                l2_ram_ptr
                    .add(index)
                    .write_volatile(l1_table_descriptor(l3_ptr as u64));
                continue;
            }

            l2_ram_ptr
                .add(index)
                .write_volatile(l2_block_descriptor_with_ap(
                    phys,
                    ATTR_INDEX_NORMAL,
                    DESC_SH_INNER,
                    ap,
                    xn,
                ));
        }

        // Map RAM region 2: 0x80000000–0xBFFFFFFF (L1 index 2)
        // Second 1 GiB of QEMU virt RAM (with -m 2048, RAM spans 0x40000000–0xBFFFFFFF).
        // Must be normal cached memory so GC heap and frame allocations work correctly.
        let l2_high2_ptr = core::ptr::addr_of_mut!(L2_HIGH_DEVICE_2.0).cast::<u64>();
        core::ptr::write_bytes(l2_high2_ptr, 0, PAGE_TABLE_ENTRIES);
        for index in 0..PAGE_TABLE_ENTRIES {
            let phys = 0x8000_0000u64 + (index as u64) * L2_BLOCK_SIZE;
            l2_high2_ptr
                .add(index)
                .write_volatile(l2_block_descriptor_with_ap(
                    phys,
                    ATTR_INDEX_NORMAL,
                    DESC_SH_INNER,
                    DESC_AP_RW_EL1,
                    true,
                ));
        }

        // Map L1 index 3: 0xC0000000–0xFFFFFFFF (3–4 GiB).
        //
        // On real SoC boards this range contains MMIO (RK3588 NPU 0xFDAB0000,
        // VOP2 0xFDD90000, SDIO 0xFE2D0000, BCM2711 display 0xFE400000, …),
        // so the default mapping is Device memory.
        //
        // Under `qemu-hvf` there is no physical MMIO in this window — QEMU
        // virt's RAM extends contiguously from 0x40000000 up to ram_size, so
        // 3–4 GiB is actually RAM when -m >= 3072.  Re-map it as Normal
        // Cacheable so the kernel heap can extend through this region (alt-
        // model packs like Phi-3.5 mini 2.2 GB do not fit in the single 1 GiB
        // L2_RAM_NORMAL block otherwise).
        let l2_high3_ptr = core::ptr::addr_of_mut!(L2_HIGH_DEVICE_3.0).cast::<u64>();
        core::ptr::write_bytes(l2_high3_ptr, 0, PAGE_TABLE_ENTRIES);
        for index in 0..PAGE_TABLE_ENTRIES {
            let phys = 0xC000_0000u64 + (index as u64) * L2_BLOCK_SIZE;
            #[cfg(feature = "extended-ram")]
            l2_high3_ptr
                .add(index)
                .write_volatile(l2_block_descriptor_with_ap(
                    phys,
                    ATTR_INDEX_NORMAL,
                    DESC_SH_INNER,
                    DESC_AP_RW_EL1,
                    true,
                ));
            #[cfg(not(feature = "extended-ram"))]
            l2_high3_ptr.add(index).write_volatile(l2_block_descriptor(
                phys,
                ATTR_INDEX_DEVICE,
                0,
                true,
            ));
        }

        // Map PCI high memory region: 0x4000000000-0x403FFFFFFF (full 1GB)
        // L1 index 256 (0x4000000000 >> 30 == 0x100)
        // This covers PCI ECAM at 0x4010000000 and PCI BARs in same region
        let l2_pci_ecam_ptr = core::ptr::addr_of_mut!(L2_PCI_ECAM_HIGH.0).cast::<u64>();
        core::ptr::write_bytes(l2_pci_ecam_ptr, 0, PAGE_TABLE_ENTRIES);

        for index in 0..PAGE_TABLE_ENTRIES {
            let phys = 0x40_0000_0000u64 + (index as u64) * L2_BLOCK_SIZE;
            l2_pci_ecam_ptr
                .add(index)
                .write_volatile(l2_block_descriptor(phys, ATTR_INDEX_DEVICE, 0, true));
        }

        // Extended RAM mapping (qemu-hvf only): L1 indices 4..=7 cover
        // VA 0x1_0000_0000 .. 0x2_0000_0000 (4 GiB → 8 GiB).  Required so
        // a 2 GB+ alt-model pack (Phi-3.5 mini 2.2 GB) + 800 MB KV cache
        // + scratch fit in the heap.  Without this, heap maxes out at
        // 4 GiB virtual which is ~3 GiB usable past `heap_start`, which
        // barely doesn't fit Phi-3.5.
        #[cfg(feature = "extended-ram")]
        {
            let ram4_ptr = core::ptr::addr_of_mut!(L2_RAM_4.0) as *mut u64;
            let ram5_ptr = core::ptr::addr_of_mut!(L2_RAM_5.0) as *mut u64;
            let ram6_ptr = core::ptr::addr_of_mut!(L2_RAM_6.0) as *mut u64;
            let ram7_ptr = core::ptr::addr_of_mut!(L2_RAM_7.0) as *mut u64;
            for (ptr, base) in [
                (ram4_ptr, 0x1_0000_0000u64),
                (ram5_ptr, 0x1_4000_0000u64),
                (ram6_ptr, 0x1_8000_0000u64),
                (ram7_ptr, 0x1_C000_0000u64),
            ] {
                core::ptr::write_bytes(ptr, 0, PAGE_TABLE_ENTRIES);
                for index in 0..PAGE_TABLE_ENTRIES {
                    let phys = base + (index as u64) * L2_BLOCK_SIZE;
                    ptr.add(index).write_volatile(l2_block_descriptor_with_ap(
                        phys,
                        ATTR_INDEX_NORMAL,
                        DESC_SH_INNER,
                        DESC_AP_RW_EL1,
                        true,
                    ));
                }
            }
        }

        // Link L2 tables into L1
        table_ptr.add(0).write_volatile(l1_table_descriptor(
            core::ptr::addr_of!(L2_LOW_DEVICE.0) as u64
        ));
        table_ptr.add(1).write_volatile(l1_table_descriptor(
            core::ptr::addr_of!(L2_RAM_NORMAL.0) as u64
        ));
        table_ptr.add(2).write_volatile(l1_table_descriptor(
            core::ptr::addr_of!(L2_HIGH_DEVICE_2.0) as u64,
        ));
        table_ptr.add(3).write_volatile(l1_table_descriptor(
            core::ptr::addr_of!(L2_HIGH_DEVICE_3.0) as u64,
        ));
        #[cfg(feature = "extended-ram")]
        {
            table_ptr
                .add(4)
                .write_volatile(l1_table_descriptor(core::ptr::addr_of!(L2_RAM_4.0) as u64));
            table_ptr
                .add(5)
                .write_volatile(l1_table_descriptor(core::ptr::addr_of!(L2_RAM_5.0) as u64));
            table_ptr
                .add(6)
                .write_volatile(l1_table_descriptor(core::ptr::addr_of!(L2_RAM_6.0) as u64));
            table_ptr
                .add(7)
                .write_volatile(l1_table_descriptor(core::ptr::addr_of!(L2_RAM_7.0) as u64));
            // MoE packs (2026-11-06): OLMoE-1B-7B is 4.3 GB resident — past
            // the extended-ram 8 GiB ceiling (L1 4..=7 above).  When the
            // fitted-RAM window exceeds it (NEXUSAI_RAM_GB > 8), cover
            // [8 GiB, 1 GiB + fitted) with whole-GiB L1 BLOCK descriptors —
            // no L2 tables needed.  QEMU `virt` RAM starts at 1 GiB, so a
            // 12 GiB guest tops at 13 GiB (index 13).  Default
            // NEXUSAI_RAM_GB=8 makes this loop empty, preserving the
            // pre-MoE map exactly.
            let ram_gib = crate::kernel::highdram::configured_ram_gib();
            let map_top = if ram_gib > 8 { ram_gib + 1 } else { 8 };
            for l1_idx in 8usize..map_top {
                let phys = (l1_idx as u64) * 0x4000_0000;
                table_ptr
                    .add(l1_idx)
                    .write_volatile(l2_block_descriptor_with_ap(
                        phys,
                        ATTR_INDEX_NORMAL,
                        DESC_SH_INNER,
                        DESC_AP_RW_EL1,
                        true,
                    ));
            }
        }
        table_ptr
            .add(256)
            .write_volatile(l1_table_descriptor(
                core::ptr::addr_of!(L2_PCI_ECAM_HIGH.0) as u64
            ));

        let mair = MAIR_ATTR_DEVICE_N_GN_RN_E | (MAIR_ATTR_NORMAL_WBWA << 8);

        let t0sz_39bit_va: u64 = 25;
        let irgn0_wbwa: u64 = 0b01 << 8;
        let orgn0_wbwa: u64 = 0b01 << 10;
        let sh0_inner: u64 = 0b11 << 12;
        let tg0_4k: u64 = 0b00 << 14;
        let ips_40bit: u64 = 0b010 << 32;
        let tcr = t0sz_39bit_va | irgn0_wbwa | orgn0_wbwa | sh0_inner | tg0_4k | ips_40bit;

        // Flush all page tables to PoC BEFORE enabling the MMU.  The very
        // first table walk after `enable_mmu_and_caches` must observe the
        // descriptors we just wrote with `write_volatile`; if those stores
        // are still parked in this core's L1 cache when the walker fetches
        // them through the IS domain, the walker can pick up zeroes and
        // raise a translation fault.  Flushing afterwards is a no-op for
        // the very first walk that immediately follows enable.
        let l1_start = core::ptr::addr_of!(L1_TABLE.0) as usize;
        aarch64::flush_data_cache_range(l1_start, l1_start + core::mem::size_of::<L1Table>());

        let l2_low_start = core::ptr::addr_of!(L2_LOW_DEVICE.0) as usize;
        aarch64::flush_data_cache_range(
            l2_low_start,
            l2_low_start + core::mem::size_of::<L2Table>(),
        );

        let l2_ram_start = core::ptr::addr_of!(L2_RAM_NORMAL.0) as usize;
        aarch64::flush_data_cache_range(
            l2_ram_start,
            l2_ram_start + core::mem::size_of::<L2Table>(),
        );

        let l2_high2_start = core::ptr::addr_of!(L2_HIGH_DEVICE_2.0) as usize;
        aarch64::flush_data_cache_range(
            l2_high2_start,
            l2_high2_start + core::mem::size_of::<L2Table>(),
        );

        let l2_high3_start = core::ptr::addr_of!(L2_HIGH_DEVICE_3.0) as usize;
        aarch64::flush_data_cache_range(
            l2_high3_start,
            l2_high3_start + core::mem::size_of::<L2Table>(),
        );

        let l2_pci_start = core::ptr::addr_of!(L2_PCI_ECAM_HIGH.0) as usize;
        aarch64::flush_data_cache_range(
            l2_pci_start,
            l2_pci_start + core::mem::size_of::<L2Table>(),
        );

        let l3_guard_start = core::ptr::addr_of!(L3_GUARD_BLOCK.0) as usize;
        aarch64::flush_data_cache_range(
            l3_guard_start,
            l3_guard_start + core::mem::size_of::<L3Table>(),
        );

        if need_text_tail_split {
            let l3_text_tail_start = core::ptr::addr_of!(L3_TEXT_TAIL_BLOCK.0) as usize;
            aarch64::flush_data_cache_range(
                l3_text_tail_start,
                l3_text_tail_start + core::mem::size_of::<L3Table>(),
            );
        }

        let ttbr0 = core::ptr::addr_of!(L1_TABLE.0) as usize;
        // HVF probe: 'P' = before configure_translation + enable_mmu
        core::ptr::write_volatile(0x0900_0000 as *mut u32, u32::from(b'P'));
        aarch64::configure_translation_el1(ttbr0, tcr, mair);
        aarch64::enable_mmu_and_caches();
        // HVF probe: 'Q' = after enable_mmu_and_caches
        core::ptr::write_volatile(0x0900_0000 as *mut u32, u32::from(b'Q'));
        // HVF probe: 'R' = previously emitted after the first flush; kept
        // here to preserve the boot trace ordering observers may rely on.
        core::ptr::write_volatile(0x0900_0000 as *mut u32, u32::from(b'R'));

        PAGE_TABLES_READY.store(true, Ordering::Release);

        // Flush the flag to PoC so secondary cores (still MMU-off) observe it.
        let flag_addr = core::ptr::addr_of!(PAGE_TABLES_READY) as usize;
        aarch64::flush_data_cache_range(flag_addr, flag_addr + 1);

        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line("nexusai: MMU enabled");
    }
}

/// Read back the raw L3 descriptor for a given slot in the text-tail split
/// table.  Call after `bootstrap_identity_map()` to verify the PXN/UXN bits
/// are actually set in the descriptor that was flushed to `PoC`.
/// Returns `0xDEAD_DEAD_DEAD_DEAD` if `idx >= PAGE_TABLE_ENTRIES`.
pub fn read_l3_tail_descriptor(idx: usize) -> u64 {
    if idx >= PAGE_TABLE_ENTRIES {
        return 0xDEAD_DEAD_DEAD_DEAD;
    }
    // Safety: L3_TEXT_TAIL_BLOCK is a valid static, idx is bounds-checked.
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(L3_TEXT_TAIL_BLOCK.0[idx])) }
}

// ── Dynamic L2 table pool ─────────────────────────────────────────────────────

/// Maximum number of additional 1-GiB virtual address regions that can be
/// mapped at runtime (each backed by its own L2 page table).
const MAX_DYNAMIC_L2_TABLES: usize = 8;

/// One dynamically allocated L2 page-table region.
pub struct DynamicL2Region {
    /// Virtual (= physical, identity-mapped) base address of the region.
    /// Must be 1 GiB-aligned so it maps to a single L1 entry.
    pub va_base: usize,
    /// The L2 page table that covers this 1 GiB region (512 × 2 MiB blocks).
    pub l2_table: L2Table,
    /// Whether this slot is occupied.
    pub used: bool,
}

// Safety: The pool is only accessed from single-threaded kernel context (or
// under explicit serialisation).  Using `static mut` is intentional here for
// bare-metal; callers must ensure no concurrent mutation.
#[cfg_attr(not(target_vendor = "apple"), link_section = ".page_tables")]
static mut DYNAMIC_L2_TABLES: [DynamicL2Region; MAX_DYNAMIC_L2_TABLES] = [const {
    DynamicL2Region {
        va_base: 0,
        l2_table: L2Table([0; PAGE_TABLE_ENTRIES]),
        used: false,
    }
}; MAX_DYNAMIC_L2_TABLES];

/// Map a contiguous physical region into virtual address space at runtime.
///
/// * `va_base`   — virtual base address; must be 1 GiB-aligned.
/// * `pa_base`   — physical base address of the region to map.
/// * `size`      — number of bytes to map (rounded up to 2 MiB blocks).
/// * `is_device` — `true` for MMIO regions (device-nGnRnE, non-executable);
///   `false` for normal RAM (inner-shareable write-back).
///
/// Returns `Err(())` if the pool is exhausted or the address is misaligned.
pub fn map_region(va_base: usize, pa_base: usize, size: usize, is_device: bool) -> Result<(), ()> {
    // Enforce 1 GiB alignment on the virtual base so it falls on an L1 boundary.
    if va_base & 0x3FFF_FFFF != 0 {
        return Err(());
    }
    if size == 0 {
        return Err(());
    }

    // Safety: single-core setup or explicitly serialised by the caller.
    unsafe {
        // Find an existing slot for this va_base, or allocate a fresh one.
        let slot = {
            let mut found: Option<usize> = None;
            for (i, item) in DYNAMIC_L2_TABLES
                .iter()
                .enumerate()
                .take(MAX_DYNAMIC_L2_TABLES)
            {
                if item.used && item.va_base == va_base {
                    found = Some(i);
                    break;
                }
            }
            if found.is_none() {
                for (i, item) in DYNAMIC_L2_TABLES
                    .iter_mut()
                    .enumerate()
                    .take(MAX_DYNAMIC_L2_TABLES)
                {
                    if !item.used {
                        item.used = true;
                        item.va_base = va_base;
                        // Zero the L2 table entries for this fresh slot.
                        let l2_ptr = core::ptr::addr_of_mut!(item.l2_table.0).cast::<u64>();
                        core::ptr::write_bytes(l2_ptr, 0, PAGE_TABLE_ENTRIES);
                        found = Some(i);
                        break;
                    }
                }
            }
            match found {
                Some(idx) => idx,
                None => return Err(()), // pool exhausted
            }
        };

        // Fill L2 entries for the physical range (2 MiB blocks).
        let l2_ptr = core::ptr::addr_of_mut!(DYNAMIC_L2_TABLES[slot].l2_table.0).cast::<u64>();
        let blocks = align_up(size as u64, L2_BLOCK_SIZE) / L2_BLOCK_SIZE;
        let base_l2_index = ((va_base as u64) & 0x3FFF_FFFF) / L2_BLOCK_SIZE; // 0 when va_base is 1GiB-aligned

        for b in 0..blocks {
            let idx = (base_l2_index + b) as usize;
            if idx >= PAGE_TABLE_ENTRIES {
                break;
            }
            let phys = pa_base as u64 + b * L2_BLOCK_SIZE;
            let desc = if is_device {
                l2_block_descriptor(phys, ATTR_INDEX_DEVICE, 0, true)
            } else {
                l2_block_descriptor(phys, ATTR_INDEX_NORMAL, DESC_SH_INNER, false)
            };
            l2_ptr.add(idx).write_volatile(desc);
        }

        // Point the L1 entry at this L2 table.
        let l1_index = va_base >> 30; // each L1 entry spans 1 GiB (2^30 bytes)
        let l1_ptr = core::ptr::addr_of_mut!(L1_TABLE.0).cast::<u64>();
        let l2_phys = core::ptr::addr_of!(DYNAMIC_L2_TABLES[slot].l2_table.0) as u64;
        l1_ptr
            .add(l1_index)
            .write_volatile(l1_table_descriptor(l2_phys));

        // Flush page-table writes to the Point of Coherency so secondary
        // cores observe them, then broadcast a TLB invalidate to the inner-
        // shareable domain (was `tlbi vmalle1` — single-core only — which
        // left peer cores with stale translations on SMP).
        let l1_entry_addr = l1_ptr.add(l1_index) as usize;
        crate::arch::aarch64::clean_data_cache_range(
            l1_entry_addr,
            l1_entry_addr + core::mem::size_of::<u64>(),
        );
        let l2_table_start = core::ptr::addr_of!(DYNAMIC_L2_TABLES[slot].l2_table.0) as usize;
        crate::arch::aarch64::clean_data_cache_range(
            l2_table_start,
            l2_table_start + core::mem::size_of::<L2Table>(),
        );
        core::arch::asm!(
            "dsb ishst",
            "tlbi vmalle1is",
            "dsb ish",
            "isb",
            options(nomem, nostack)
        );
    }

    Ok(())
}

/// Unmap a previously dynamically mapped region.
///
/// Clears the corresponding L1 entry and returns the pool slot to the free list.
/// Returns `Err(())` if no matching region is found.
pub fn unmap_region(va_base: usize) -> Result<(), ()> {
    // Safety: single-core setup or explicitly serialised by the caller.
    unsafe {
        let mut found = false;
        for item in DYNAMIC_L2_TABLES.iter_mut().take(MAX_DYNAMIC_L2_TABLES) {
            if item.used && item.va_base == va_base {
                // Clear the L1 entry.
                let l1_index = va_base >> 30;
                let l1_ptr = core::ptr::addr_of_mut!(L1_TABLE.0).cast::<u64>();
                l1_ptr.add(l1_index).write_volatile(0);

                // Zero and free the slot.
                let l2_ptr = core::ptr::addr_of_mut!(item.l2_table.0).cast::<u64>();
                core::ptr::write_bytes(l2_ptr, 0, PAGE_TABLE_ENTRIES);
                item.used = false;
                item.va_base = 0;

                found = true;
                break;
            }
        }

        if !found {
            return Err(());
        }

        // Inner-shareable broadcast invalidate so peer cores drop stale
        // translations for the unmapped range (was `tlbi vmalle1` — local
        // only — which permitted use-after-free on SMP).
        core::arch::asm!(
            "dsb ishst",
            "tlbi vmalle1is",
            "dsb ish",
            "isb",
            options(nomem, nostack)
        );
    }

    Ok(())
}

/// Returns `true` if the given virtual address is covered by either a static
/// bootstrap mapping or a dynamic L2 mapping installed via `map_region`.
pub fn is_mapped(va: usize) -> bool {
    // Safety: read-only inspection of the page tables.
    unsafe {
        let l1_index = va >> 30;
        if l1_index >= PAGE_TABLE_ENTRIES {
            return false;
        }
        let l1_ptr = core::ptr::addr_of!(L1_TABLE.0).cast::<u64>();
        let l1_entry = l1_ptr.add(l1_index).read_volatile();
        if l1_entry.trailing_zeros() >= 2 {
            return false; // invalid L1 entry
        }

        // Resolve to L2 entry.
        let l2_phys = (l1_entry & 0x0000_FFFF_FFFF_F000) as *const u64;
        let l2_index = (va >> 21) & 0x1FF;
        let l2_entry = l2_phys.add(l2_index).read_volatile();

        l2_entry & 0b01 != 0 // valid block descriptor
    }
}

pub fn bootstrap_secondary() {
    // CRITICAL: pre-MMU, HVF on Apple Silicon refuses LDXR / STXR
    // exclusives — Arm requires Normal memory for them, and with MMU
    // off every load is treated as Device-nGnRnE, so any atomic op
    // takes a synchronous-external abort with DFSC=0x35 ("synchronous
    // tag check fault" in HVF's encoding).  `AtomicBool::load(Acquire)`
    // compiles to LDARB on AArch64 (release-consistent load-acquire,
    // not LDXR) on some toolchains, but to LDXR / LDADD-style ops on
    // others, and we cannot guarantee which from no_std bare-metal.
    // The safe pre-MMU equivalent is a plain volatile byte read of
    // the AtomicBool's storage — that's an unambiguous LDRB which HVF
    // accepts on Device memory.  Synchronization is preserved by:
    //   (1) primary stores `true` via Release BEFORE invoking PSCI
    //       cpu_on (whose SMC ensures publication across cores);
    //   (2) the secondary's MMU bring-up below issues TLBI VMALLE1 +
    //       DSB SY + ISB, which is a full memory barrier; once MMU
    //       is on, subsequent reads of any Normal-memory location
    //       reflect the primary's published state.
    // So the volatile read need only confirm "primary got here";
    // ordering is provided by the subsequent barriers.
    unsafe {
        let ready_ptr = core::ptr::addr_of!(PAGE_TABLES_READY).cast::<u8>();
        while core::ptr::read_volatile(ready_ptr) == 0 {
            core::hint::spin_loop();
        }
    }
    // Safety: PAGE_TABLES_READY has been observed true via volatile
    // read; the primary completed bootstrap_identity_map() with a
    // store-release on PAGE_TABLES_READY before invoking PSCI cpu_on,
    // so L1_TABLE is fully initialised by the time we read it here.
    // Each secondary core executes this path independently with no
    // mutation of shared state.
    unsafe {
        let mair = MAIR_ATTR_DEVICE_N_GN_RN_E | (MAIR_ATTR_NORMAL_WBWA << 8);

        let t0sz_39bit_va: u64 = 25;
        let irgn0_wbwa: u64 = 0b01 << 8;
        let orgn0_wbwa: u64 = 0b01 << 10;
        let sh0_inner: u64 = 0b11 << 12;
        let tg0_4k: u64 = 0b00 << 14;
        let ips_40bit: u64 = 0b010 << 32;
        let tcr = t0sz_39bit_va | irgn0_wbwa | orgn0_wbwa | sh0_inner | tg0_4k | ips_40bit;

        let ttbr0 = core::ptr::addr_of!(L1_TABLE.0) as usize;
        aarch64::configure_translation_el1(ttbr0, tcr, mair);
        aarch64::enable_mmu_and_caches();
    }
}

// ── Per-process page tables ─────────────────────────────────────────────────
//
// Each user process gets its own L1 table (allocated from the frame
// allocator) pre-populated with the kernel's L1 entries.  Since the kernel
// entries use AP=00 (EL0 no access), user-mode code cannot touch kernel
// memory even though the mappings are present.  User-space regions are added
// via `map_user_block_2m` (2 MiB L2 block) or `map_user_page_4k` (4 KiB
// L3 page) with EL0-accessible AP bits.

/// Build an L3 page descriptor (4 KiB page).
fn l3_page_descriptor(
    phys_base: u64,
    attr_index: u64,
    shareable: u64,
    ap_bits: u64,
    xn: bool,
) -> u64 {
    let mut desc = DESC_VALID_PAGE;
    desc |= phys_base & 0x0000_FFFF_FFFF_F000;
    desc |= (attr_index & 0b111) << 2;
    desc |= shareable;
    desc |= ap_bits;
    desc |= DESC_AF;
    if xn {
        desc |= DESC_PXN | DESC_UXN;
    }
    desc
}

/// User-space permission flags for page table entries.
#[derive(Copy, Clone)]
pub struct UserMapFlags {
    pub writable: bool,
    pub executable: bool,
}

/// Per-process address space backed by a dedicated L1 page table.
///
/// Created via `ProcessPageTable::new()`, which copies the kernel's L1
/// entries into a freshly allocated table.  The TTBR0 value returned by
/// `ttbr0()` is stored in the `Process` struct and loaded into `TTBR0_EL1`
/// by the context switcher.
pub struct ProcessPageTable {
    /// Physical address of the process's L1 table.
    l1_phys: usize,
}

impl ProcessPageTable {
    /// Allocate a new L1 page table for a process, seeded with the kernel's
    /// existing mappings (which are EL0-inaccessible).
    pub fn new() -> Option<Self> {
        let l1_phys = PAGE_FRAMES.alloc_frame()?;

        // Safety: freshly allocated frame; no other references exist.
        unsafe {
            core::ptr::write_bytes(l1_phys as *mut u8, 0, PAGE_SIZE_4K);

            // Copy every non-zero L1 entry from the kernel's static table.
            let src = core::ptr::addr_of!(L1_TABLE.0).cast::<u64>();
            let dst = l1_phys as *mut u64;
            for i in 0..PAGE_TABLE_ENTRIES {
                let entry = src.add(i).read_volatile();
                if entry != 0 {
                    dst.add(i).write_volatile(entry);
                }
            }
        }

        Some(Self { l1_phys })
    }

    /// Physical address suitable for `TTBR0_EL1`.
    #[inline]
    pub fn ttbr0(&self) -> u64 {
        self.l1_phys as u64
    }

    /// Map a 2 MiB block at `va` → `pa` with user-accessible permissions.
    ///
    /// Both `va` and `pa` must be 2 MiB-aligned.  An L2 table is allocated
    /// on demand if the corresponding L1 slot is empty.
    pub fn map_user_block_2m(&self, va: usize, pa: usize, flags: UserMapFlags) -> Result<(), ()> {
        if va & 0x1F_FFFF != 0 || pa & 0x1F_FFFF != 0 {
            return Err(());
        }

        let l1_index = (va >> 30) & 0x1FF;
        let l2_index = (va >> 21) & 0x1FF;

        // Safety: page tables in frame-allocator memory, kernel context.
        unsafe {
            let l1_ptr = self.l1_phys as *mut u64;
            let l1_entry = l1_ptr.add(l1_index).read_volatile();

            let l2_phys = if l1_entry & 0b11 == DESC_VALID_TABLE {
                (l1_entry & 0x0000_FFFF_FFFF_F000) as usize
            } else if l1_entry == 0 {
                let l2 = PAGE_FRAMES.alloc_frame().ok_or(())?;
                core::ptr::write_bytes(l2 as *mut u8, 0, PAGE_SIZE_4K);
                l1_ptr
                    .add(l1_index)
                    .write_volatile(l1_table_descriptor(l2 as u64));
                // Clean the new L1 descriptor to PoC so peer cores see the
                // table linkage before we point a TLB walk at it.
                let l1_entry_addr = l1_ptr.add(l1_index) as usize;
                pte_clean_and_invalidate_is(l1_entry_addr, va);
                l2
            } else {
                return Err(()); // can't mix block/table at L1
            };

            let ap = if flags.writable {
                DESC_AP_EL0_RW
            } else {
                DESC_AP_EL0_RO
            };

            let desc = l2_block_descriptor_with_ap(
                pa as u64,
                ATTR_INDEX_NORMAL,
                DESC_SH_INNER,
                ap,
                !flags.executable,
            );

            let l2_ptr = l2_phys as *mut u64;
            l2_ptr.add(l2_index).write_volatile(desc);
            // Clean the L2 block descriptor to PoC and broadcast a per-VA
            // TLB invalidate so secondary cores drop any stale walk for
            // this 2 MiB region.  Without this the freshly-written PTE
            // can stay invisible behind another core's cache + TLB.
            let l2_entry_addr = l2_ptr.add(l2_index) as usize;
            pte_clean_and_invalidate_is(l2_entry_addr, va);
        }

        Ok(())
    }

    /// Map a single 4 KiB page at `va` → `pa` with user-accessible perms.
    ///
    /// L2 and L3 tables are allocated on demand.  If the L2 entry for the
    /// containing 2 MiB region is already a block descriptor the call fails.
    pub fn map_user_page_4k(&self, va: usize, pa: usize, flags: UserMapFlags) -> Result<(), ()> {
        if va & 0xFFF != 0 || pa & 0xFFF != 0 {
            return Err(());
        }

        let l1_index = (va >> 30) & 0x1FF;
        let l2_index = (va >> 21) & 0x1FF;
        let l3_index = (va >> 12) & 0x1FF;

        // Safety: page tables in frame-allocator memory, kernel context.
        unsafe {
            let l1_ptr = self.l1_phys as *mut u64;
            let l1_entry = l1_ptr.add(l1_index).read_volatile();

            // Ensure L1 → L2 table.
            let l2_phys = if l1_entry & 0b11 == DESC_VALID_TABLE {
                (l1_entry & 0x0000_FFFF_FFFF_F000) as usize
            } else if l1_entry == 0 {
                let l2 = PAGE_FRAMES.alloc_frame().ok_or(())?;
                core::ptr::write_bytes(l2 as *mut u8, 0, PAGE_SIZE_4K);
                l1_ptr
                    .add(l1_index)
                    .write_volatile(l1_table_descriptor(l2 as u64));
                let l1_entry_addr = l1_ptr.add(l1_index) as usize;
                pte_clean_and_invalidate_is(l1_entry_addr, va);
                l2
            } else {
                return Err(());
            };

            // Ensure L2 → L3 table (not a 2 MiB block).
            let l2_ptr = l2_phys as *mut u64;
            let l2_entry = l2_ptr.add(l2_index).read_volatile();

            let l3_phys = if l2_entry & 0b11 == DESC_VALID_TABLE {
                (l2_entry & 0x0000_FFFF_FFFF_F000) as usize
            } else if l2_entry == 0 {
                let l3 = PAGE_FRAMES.alloc_frame().ok_or(())?;
                core::ptr::write_bytes(l3 as *mut u8, 0, PAGE_SIZE_4K);
                // L2 → L3 table pointer uses the same format as L1 → L2.
                l2_ptr
                    .add(l2_index)
                    .write_volatile(l1_table_descriptor(l3 as u64));
                let l2_entry_addr = l2_ptr.add(l2_index) as usize;
                pte_clean_and_invalidate_is(l2_entry_addr, va);
                l3
            } else {
                return Err(()); // L2 is a block descriptor
            };

            let ap = if flags.writable {
                DESC_AP_EL0_RW
            } else {
                DESC_AP_EL0_RO
            };

            let desc = l3_page_descriptor(
                pa as u64,
                ATTR_INDEX_NORMAL,
                DESC_SH_INNER,
                ap,
                !flags.executable,
            );

            let l3_ptr = l3_phys as *mut u64;
            l3_ptr.add(l3_index).write_volatile(desc);
            // Clean the new L3 page descriptor to PoC and broadcast a per-VA
            // TLB invalidate to peer cores so they drop any stale walk for
            // this 4 KiB page.  Required for SMP coherency of newly-mapped
            // user pages.
            let l3_entry_addr = l3_ptr.add(l3_index) as usize;
            pte_clean_and_invalidate_is(l3_entry_addr, va);
        }

        Ok(())
    }

    /// Unmap a single 4 KiB page by zeroing its L3 entry, returning the
    /// previous physical address.  The TLB entry for `va` is invalidated.
    ///
    /// Does NOT free the underlying physical frame — callers that own the
    /// frame should use [`Self::unmap_and_free_user_page_4k`] or pass the
    /// returned PA to `PAGE_FRAMES.free_frame`.
    pub fn unmap_user_page_4k(&self, va: usize) -> Result<usize, ()> {
        if va & 0xFFF != 0 {
            return Err(());
        }

        let l1_index = (va >> 30) & 0x1FF;
        let l2_index = (va >> 21) & 0x1FF;
        let l3_index = (va >> 12) & 0x1FF;

        // Safety: page tables in frame-allocator memory, kernel context.
        let pa = unsafe {
            let l1_ptr = self.l1_phys as *const u64;
            let l1_entry = l1_ptr.add(l1_index).read_volatile();
            if l1_entry & 0b11 != DESC_VALID_TABLE {
                return Err(());
            }

            let l2_phys = (l1_entry & 0x0000_FFFF_FFFF_F000) as *const u64;
            let l2_entry = l2_phys.add(l2_index).read_volatile();
            if l2_entry & 0b11 != DESC_VALID_TABLE {
                return Err(());
            }

            let l3_phys = (l2_entry & 0x0000_FFFF_FFFF_F000) as usize;
            let l3_ptr = l3_phys as *mut u64;
            let l3_entry = l3_ptr.add(l3_index).read_volatile();
            if l3_entry & 0b11 != DESC_VALID_PAGE {
                return Err(());
            }
            let pa = (l3_entry & 0x0000_FFFF_FFFF_F000) as usize;
            l3_ptr.add(l3_index).write_volatile(0);
            // Clean the now-zero L3 descriptor to PoC and broadcast a per-VA
            // TLB invalidate to peer cores BEFORE the caller releases the
            // physical frame.  Without this, a secondary core could still
            // hold a valid TLB entry for `va` while the frame is reused —
            // a hardware-level use-after-free.
            let l3_entry_addr = l3_ptr.add(l3_index) as usize;
            pte_clean_and_invalidate_is(l3_entry_addr, va);
            pa
        };

        // pte_clean_and_invalidate_is() already issued
        // dsb ishst / tlbi vae1is / dsb ish / isb — no further TLB
        // maintenance is required here.

        Ok(pa)
    }

    /// Unmap and free a 4 KiB page in one step.  The physical frame is
    /// returned to the global frame allocator.
    pub fn unmap_and_free_user_page_4k(&self, va: usize) -> Result<(), ()> {
        let pa = self.unmap_user_page_4k(va)?;
        // Safety: pa was just unmapped from this address space and is owned
        // by the caller per the documented contract for user mappings.
        unsafe {
            PAGE_FRAMES.free_frame(pa);
        }
        Ok(())
    }
}

/// Non-owning page-table operations keyed by `TTBR0_EL1` physical address.
///
/// These helpers exist for callers that do NOT own a [`ProcessPageTable`]
/// instance but DO have the TTBR0 value (typically from `Process::ttbr0`).
/// The internal trick is to construct a temporary `ProcessPageTable` view
/// over the existing L1 table, perform the operation, then `mem::forget`
/// it so the `Drop` impl does NOT reclaim the address space — these
/// callers want a single-page edit, not a full teardown.
///
/// # Safety
///
/// `ttbr0` MUST be the L1 physical address of a live `ProcessPageTable`
/// owned by some `Process`.  Passing 0 short-circuits to `Err(())`.  The
/// caller MUST hold whatever lock serialises mutation of that process's
/// address space (typically `PROCESS_TABLE_LOCK` for `current_pid()`).
///
/// Used by `kernel::ipc::shm_map`/`shm_close` to install + tear down
/// SHM regions in the calling/granted process's user VA window without
/// owning the page-table instance.
pub unsafe fn map_user_page_4k_at_ttbr0(
    ttbr0: u64,
    va: usize,
    pa: usize,
    flags: UserMapFlags,
) -> Result<(), ()> {
    if ttbr0 == 0 {
        return Err(());
    }
    let pt = ProcessPageTable {
        l1_phys: ttbr0 as usize,
    };
    let result = pt.map_user_page_4k(va, pa, flags);
    core::mem::forget(pt);
    result
}

/// Unmap a 4 KiB page from the address space at `ttbr0` without reclaiming
/// the rest of the page table.  Returns the previous PA on success.
///
/// See [`map_user_page_4k_at_ttbr0`] for the safety contract — same
/// constraints, plus the caller must NOT free the returned PA if the
/// region is still live in another address space (SHM aliasing).  In the
/// SHM use case `shm_close` walks the ACL and calls this for each grantee
/// process before the owner returns the frames to the page allocator.
pub unsafe fn unmap_user_page_4k_at_ttbr0(ttbr0: u64, va: usize) -> Result<usize, ()> {
    if ttbr0 == 0 {
        return Err(());
    }
    let pt = ProcessPageTable {
        l1_phys: ttbr0 as usize,
    };
    let result = pt.unmap_user_page_4k(va);
    core::mem::forget(pt);
    result
}

/// First L1 index that user mappings may occupy (lower indices alias the
/// kernel's mappings and must never be torn down by a process exit).
const USER_L1_FIRST_IDX: usize = USER_VA_START >> 30;

impl Drop for ProcessPageTable {
    /// Reclaim every frame owned by this address space:
    ///   * user-mapped 4 KiB pages and 2 MiB blocks (above `USER_VA_START`),
    ///   * the L2 and L3 tables that describe them,
    ///   * the L1 table itself.
    ///
    /// The kernel's L1 entries (indices < `USER_L1_FIRST_IDX`) are shared
    /// with the global kernel page table and are *not* freed.
    ///
    /// Multi-mapped frames (e.g. shared memory) require reference counting,
    /// which this allocator does not yet provide — callers must ensure that
    /// the dropped page table holds the unique reference to every user
    /// frame it maps.
    ///
    /// Ordering note: the TLB is invalidated *before* any frame is returned
    /// to the global allocator.  If we freed first, a peer core could still
    /// translate a stale VA → PA mapping while the freed frame is being
    /// handed out to a new process — a hardware-level use-after-free that
    /// surfaces as cross-process PHI leakage.
    fn drop(&mut self) {
        // 1. Drop every translation this address space ever installed.
        //    The caller is documented to have switched TTBR0_EL1 to a safe
        //    value (kernel TTBR0) on every CPU before this runs; an inner-
        //    shareable broadcast guarantees peer-core TLBs match before any
        //    frame is recycled.
        crate::arch::aarch64::tlb_invalidate_all_e1();

        // 2. Now walk and free. Skip both the low kernel entries and every
        // high mapping still shared with the global L1 (extended RAM, PCI and
        // resident native modules). ProcessPageTable::new copies those entries;
        // their L2 tables and frames are not owned by this process.
        // Safety: we are the unique owner of l1_phys and walk only entries
        // that this address space allocated.
        unsafe {
            let l1_ptr = self.l1_phys as *mut u64;
            let kernel_l1 = core::ptr::addr_of!(L1_TABLE.0).cast::<u64>();
            for l1_idx in USER_L1_FIRST_IDX..PAGE_TABLE_ENTRIES {
                let l1_entry = l1_ptr.add(l1_idx).read_volatile();
                if l1_entry == 0 || l1_entry == kernel_l1.add(l1_idx).read_volatile() {
                    continue;
                }
                if l1_entry & 0b11 != DESC_VALID_TABLE {
                    // L1 block descriptors aren't used by our mappers; skip.
                    continue;
                }
                let l2_phys = (l1_entry & 0x0000_FFFF_FFFF_F000) as usize;
                self.drop_l2_table(l2_phys);
                // Clean+invalidate the L2 table's own cache lines to PoC
                // before reuse: a peer core's stale cached read of the now-
                // zeroed table would otherwise serve PHI from the previous
                // descriptor contents.
                clean_invalidate_frame(l2_phys);
                PAGE_FRAMES.free_frame(l2_phys);
            }
            // Finally free the L1 table itself.
            clean_invalidate_frame(self.l1_phys);
            PAGE_FRAMES.free_frame(self.l1_phys);
        }
    }
}

/// Clean+invalidate every cache line covering a 4 KiB frame to the Point of
/// Coherency.  Used before a frame is returned to the allocator so a stale
/// cached byte from another core cannot survive into the next allocation —
/// matters for medical-device PHI residue prevention.
#[inline]
unsafe fn clean_invalidate_frame(pa: usize) {
    crate::arch::aarch64::flush_data_cache_range(pa, pa + PAGE_SIZE_4K);
}

impl ProcessPageTable {
    /// Walk an L2 table, freeing every user frame it points to and every
    /// L3 sub-table.  Does NOT free the L2 table itself (the caller does
    /// that after returning).
    ///
    /// Safety: `l2_phys` must be a valid L2 table owned by this address
    /// space.
    unsafe fn drop_l2_table(&self, l2_phys: usize) {
        let l2_ptr = l2_phys as *mut u64;
        for l2_idx in 0..PAGE_TABLE_ENTRIES {
            // Safety: l2_phys is a page-table frame owned by this address
            // space (fn contract); l2_idx < PAGE_TABLE_ENTRIES keeps the
            // volatile read inside the 4 KiB table.
            let l2_entry = unsafe { l2_ptr.add(l2_idx).read_volatile() };
            if l2_entry == 0 {
                continue;
            }
            match l2_entry & 0b11 {
                // 2 MiB block: free the 512 frames covering the PA region.
                0b01 => {
                    let pa = (l2_entry & 0x0000_FFFF_FFE0_0000) as usize;
                    // Clean + invalidate the entire 2 MiB block to PoC so
                    // residual PHI in another core's cache cannot survive
                    // into the next allocation of these frames.
                    // Safety: pa is the base frame of the 2 MiB block being
                    // torn down; the allocator owns the frames after
                    // free_frames, and flush covers exactly the block.
                    unsafe {
                        crate::arch::aarch64::flush_data_cache_range(pa, pa + 512 * PAGE_SIZE_4K);
                        PAGE_FRAMES.free_frames(pa, 512);
                    }
                }
                // L3 table: walk it, free each page, then free the table.
                0b11 => {
                    let l3_phys = (l2_entry & 0x0000_FFFF_FFFF_F000) as usize;
                    // Safety: l3_phys comes from a valid table descriptor of
                    // this address space; clean_invalidate_frame /
                    // PAGE_FRAMES.free_frame carry their own contracts
                    // (frame-sized cache maintenance; allocator owns the frame).
                    unsafe {
                        self.drop_l3_table(l3_phys);
                        clean_invalidate_frame(l3_phys);
                        PAGE_FRAMES.free_frame(l3_phys);
                    }
                }
                _ => {}
            }
        }
    }

    /// Walk an L3 table and free every 4 KiB page mapped by it.  Does NOT
    /// free the L3 table itself (the caller does that after returning).
    ///
    /// Safety: `l3_phys` must be a valid L3 table owned by this address
    /// space.
    // 2026-10-29 (IEC 62304 §5.5.2): address-space method shape; the table walk needs no instance state beyond the argument.
    #[allow(clippy::unused_self)]
    unsafe fn drop_l3_table(&self, l3_phys: usize) {
        let l3_ptr = l3_phys as *mut u64;
        for l3_idx in 0..PAGE_TABLE_ENTRIES {
            // Safety: l3_phys is a valid L3 table owned by this address
            // space (fn Safety note above); the volatile read stays inside
            // the 4 KiB table.
            let l3_entry = unsafe { l3_ptr.add(l3_idx).read_volatile() };
            if l3_entry & 0b11 == DESC_VALID_PAGE {
                let pa = (l3_entry & 0x0000_FFFF_FFFF_F000) as usize;
                // Clean + invalidate to PoC before recycle; defends against
                // a peer core's stale cached PHI surviving into the next
                // allocation of this frame.
                // Safety: pa is the frame of a valid page descriptor being
                // torn down; the allocator owns it after free_frame.
                unsafe {
                    clean_invalidate_frame(pa);
                    PAGE_FRAMES.free_frame(pa);
                }
            }
        }
    }
}

/// Verify that the stack-guard region is mapped as access-fault.
///
/// The guard is installed by [`bootstrap_identity_map`] *before* the MMU is
/// enabled, so this function is purely a runtime sanity check — it walks
/// the static page tables and confirms the L3 entry covering
/// `__stack_guard_start` is invalid.  Returns `Err(())` if the guard's
/// containing 2 MiB block is still a block descriptor (i.e. the guard
/// install path didn't run) or the L3 entry is unexpectedly valid.
pub fn verify_stack_guard() -> Result<(), ()> {
    // Linker-provided guard region — taking the address of an extern static
    // is safe; we never dereference the symbol.
    let guard_va = core::ptr::addr_of!(__stack_guard_start) as u64;
    // This check was written for the QEMU-virt layout where the kernel sits in
    // GiB-1 (DRAM base 0x4000_0000). On rk3588 the kernel is mapped in GiB-0
    // (guard_va < 0x4000_0000), so a plain subtraction underflows and panics in
    // debug builds. checked_sub makes it fail closed: a guard below the GiB-1
    // RAM window means the dedicated guard page was never installed (the rk3588
    // bootstrap uses a flat 2 MiB map), so report "unverified" instead of panicking.
    // RK3588 (2026-12-16): the flat map now splits the guard block too, in
    // whichever of the four low GiB tables holds it.
    #[cfg(feature = "soc-rk3588")]
    let (l2_ptr, l2_idx) = {
        let gib = (guard_va >> 30) as usize;
        // Safety: taking addresses only; nothing is read or written here.
        let tables: [*const u64; 4] = unsafe {
            [
                core::ptr::addr_of!(L2_LOW_DEVICE.0).cast::<u64>(),
                core::ptr::addr_of!(L2_RAM_NORMAL.0).cast::<u64>(),
                core::ptr::addr_of!(L2_HIGH_DEVICE_2.0).cast::<u64>(),
                core::ptr::addr_of!(L2_HIGH_DEVICE_3.0).cast::<u64>(),
            ]
        };
        if gib >= tables.len() {
            return Err(());
        }
        (
            tables[gib],
            ((guard_va & 0x3FFF_FFFF) / L2_BLOCK_SIZE) as usize,
        )
    };
    #[cfg(not(feature = "soc-rk3588"))]
    let (l2_ptr, l2_idx) = {
        let Some(guard_off) = guard_va.checked_sub(0x4000_0000) else {
            return Err(());
        };
        let l2_idx = (guard_off / L2_BLOCK_SIZE) as usize;
        if l2_idx >= PAGE_TABLE_ENTRIES {
            return Err(());
        }
        // Safety: address only.
        (
            unsafe { core::ptr::addr_of!(L2_RAM_NORMAL.0).cast::<u64>() },
            l2_idx,
        )
    };
    // Safety: the kernel's page tables are stable after bootstrap.
    unsafe {
        let l2_entry = l2_ptr.add(l2_idx).read_volatile();
        if l2_entry & 0b11 != DESC_VALID_TABLE {
            return Err(()); // guard block not split — install never ran
        }
        let l3_phys = (l2_entry & 0x0000_FFFF_FFFF_F000) as *const u64;
        let l3_idx = ((guard_va & (L2_BLOCK_SIZE - 1)) / (PAGE_SIZE_4K as u64)) as usize;
        if l3_phys.add(l3_idx).read_volatile() & 0b11 != 0 {
            return Err(()); // guard page is mapped — should be invalid
        }
    }
    Ok(())
}

/// Linker-defined boundaries of the kernel-stack guard page (informational).
pub fn stack_guard_range() -> (usize, usize) {
    (
        core::ptr::addr_of!(__stack_guard_start) as usize,
        core::ptr::addr_of!(__stack_guard_end) as usize,
    )
}

/// Ensure the `.noinit` fault-ring region (linker `__noinit_start..__noinit_end`,
/// 8 KiB) is mapped read-write after MMU enable.
///
/// `bootstrap_identity_map` covers all of low DRAM — including `.noinit` — with
/// flat 2 MiB Normal read-write blocks, so the region is already mapped and
/// there is no L3 split table to reinstall page entries into. Nothing to do.
/// (The richer L3-aware implementation lived in the experimental stack-guard
/// page-table split, which was reverted because it corrupted the shared tables;
/// see `.state/vm.rs.wip-stackguard-l3-*` for that work to re-apply correctly.)
// 2026-10-29 (IEC 62304 §5.5.2): `Result` retained deliberately: deliberate
// no-op stub; the fallible shape belongs to the reverted stack-guard L3 work
// this signature is waiting for (see the note above).
#[allow(clippy::unnecessary_wraps)]
pub fn ensure_noinit_mapped() -> Result<(), ()> {
    Ok(())
}

/// Diagnostic: scan the GiB-0 L2 table (`L2_LOW_DEVICE`) for any INVALID block
/// descriptor. `bootstrap_identity_map` builds all 512 entries as valid Normal
/// 2 MiB blocks; an invalid one observed later means the LIVE page tables were
/// corrupted after boot. Returns `(invalid_count, first_invalid_index)` with
/// `first_invalid_index == 0xFFFF` when all entries are valid. Reads the table
/// memory directly (not via a translating access) so it cannot itself fault.
#[cfg(feature = "soc-rk3588")]
pub fn l2_low_device_audit() -> (u32, u32) {
    let mut invalid = 0u32;
    let mut first = 0xFFFFu32;
    unsafe {
        let base = core::ptr::addr_of!(L2_LOW_DEVICE.0) as *const u64;
        for i in 0..PAGE_TABLE_ENTRIES {
            let desc = core::ptr::read_volatile(base.add(i));
            if desc & 0b11 == 0 {
                invalid += 1;
                if first == 0xFFFF {
                    first = i as u32;
                }
            }
        }
    }
    (invalid, first)
}

/// Reclaim every frame owned by the address space whose L1 table sits at
/// physical address `ttbr0`.  Equivalent to dropping the [`ProcessPageTable`]
/// that owned the table — used by the process reaper to free a zombie's
/// address space.
///
/// Returns the number of frames returned to the global allocator (currently
/// always reported as 0 since the frame allocator does not track per-call
/// counts; callers that need exact accounting should snapshot
/// [`crate::kernel::frame_allocator::frame_stats`] before and after).
///
/// # Safety
///
/// `ttbr0` must be the L1 physical address of an [`ProcessPageTable`] that
/// is no longer referenced by any `TTBR0_EL1` value on any CPU and whose user
/// frames are owned exclusively by the dropped address space (i.e. no
/// shared-memory aliasing).  Concretely: the process must have been
/// scheduled off every core before this is called.
pub unsafe fn reclaim_address_space(ttbr0: u64) {
    if ttbr0 == 0 {
        return; // shared kernel page table — nothing to reclaim
    }
    let pt = ProcessPageTable {
        l1_phys: ttbr0 as usize,
    };
    drop(pt);
}

/// Return the physical address of the kernel's static L1 table.
pub fn kernel_ttbr0() -> u64 {
    // Safety: the table is a static and its address is stable.
    unsafe { core::ptr::addr_of!(L1_TABLE.0) as u64 }
}
