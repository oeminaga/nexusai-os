//! High-DRAM model-heap range policy (pure math, host-tested).
//!
//! The RK3588 boards map DRAM above the 32-bit boundary at
//! [`HIGH_DRAM_BASE`] = 4 GiB.  How much of it EXISTS depends on the
//! fitted DDR: the deployed Orange Pi 5B carries 8 GB, the 16-GB variant
//! goes to [`HIGH_DRAM_ABS_CEILING`].  The 2026-07-04 board corruption
//! (wild free-list pointer, LLM stuck on scalar CPU) came from
//! initialising `allocator::MODEL_HEAP` over the full [4 GiB, 16 GiB)
//! window on hardware where the upper half has no DRAM behind the
//! mapping — this module is the clamp that makes that impossible, and
//! `main.rs` additionally sweep-validates the clamped window before the
//! allocator touches it.
//!
//! RAM size comes from the build-time env `NEXUSAI_RAM_GB` (baked via
//! `option_env!`), defaulting to [`DEFAULT_RAM_GIB`] = 8 — the deployed
//! board.  Overstating it is the one configuration error the sweep
//! cannot always catch cleanly (absent DRAM may abort on first touch),
//! so the default is the SMALLER fitted size, never 16.

/// First byte of high DRAM on RK3588 (the 32-bit physical boundary).
pub const HIGH_DRAM_BASE: usize = 0x1_0000_0000;

/// Absolute end of the L1 high-DRAM mapping window (16 GiB) — the most
/// any RK3588 variant fits.
pub const HIGH_DRAM_ABS_CEILING: usize = 0x4_0000_0000;

/// Fitted DDR when `NEXUSAI_RAM_GB` is not set at build time.
pub const DEFAULT_RAM_GIB: usize = 8;

/// Decimal parse without `str::parse`'s error plumbing; `None` on empty
/// or non-digit input so a typo'd env falls back to the safe default.
fn parse_gib(s: &str) -> Option<usize> {
    if s.is_empty() || s.len() > 3 {
        return None;
    }
    let mut v = 0usize;
    for b in s.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v * 10 + usize::from(b - b'0');
    }
    Some(v)
}

/// Fitted DDR size in GiB, from the build-time `NEXUSAI_RAM_GB` env.
pub fn configured_ram_gib() -> usize {
    match option_env!("NEXUSAI_RAM_GB") {
        Some(s) => parse_gib(s).unwrap_or(DEFAULT_RAM_GIB),
        None => DEFAULT_RAM_GIB,
    }
}

/// The usable high-DRAM window for a board with `ram_bytes` of DDR:
/// `[4 GiB, min(ram_bytes, 16 GiB))`, or `None` when the board has no
/// DRAM above the 32-bit boundary at all.
pub fn range_for_ram(ram_bytes: usize) -> Option<(usize, usize)> {
    let end = ram_bytes.min(HIGH_DRAM_ABS_CEILING);
    if end > HIGH_DRAM_BASE {
        Some((HIGH_DRAM_BASE, end))
    } else {
        None
    }
}

/// The configured board's high-DRAM window (see [`range_for_ram`]).
pub fn configured_range() -> Option<(usize, usize)> {
    range_for_ram(configured_ram_gib() << 30)
}

/// Allocate `len` zeroed `f32` elements from an EXPLICIT allocator instance
/// rather than the global `DualHeap` router — the exact inverse of how
/// `drivers::rknpu::mem::alloc_coherent` pins DMA buffers to the low-heap
/// `BOOT_ALLOCATOR`.  Motivation (board 2026-10-02 low-heap OOM): buffers
/// that are big but CPU-only — the f32 KV caches, 25–59 MB per model at
/// ctx 2048 — fall UNDER the router's 128 MiB `MODEL_REGION_MIN_BYTES`
/// threshold and would land low, where they were 168 MB of the fill that
/// OOM'd the planner's last staging alloc with 2 MB free.  Callers pass
/// `&allocator::MODEL_HEAP` to pin them high.
///
/// The returned `Vec` keeps ordinary Vec semantics for all readers; its
/// `Drop`/realloc goes through the GLOBAL allocator, which routes by
/// ADDRESS (`allocator::DualHeap::dealloc`), so a MODEL_HEAP-backed Vec is
/// freed back to the `MODEL_HEAP`.  Generic over the allocator so host unit
/// tests can drive it with `std::alloc::System`; the kernel call sites pass
/// the `MODEL_HEAP` only after `is_initialized()`.
pub fn alloc_zeroed_f32_from<A: core::alloc::GlobalAlloc>(
    heap: &A,
    len: usize,
) -> Option<alloc::vec::Vec<f32>> {
    if len == 0 {
        return Some(alloc::vec::Vec::new());
    }
    let layout = core::alloc::Layout::array::<f32>(len).ok()?;
    // SAFETY: `layout` is valid; a null return is handled below.
    let ptr = unsafe { heap.alloc_zeroed(layout) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` owns `len` contiguous zeroed, properly aligned f32
    // slots allocated with exactly this layout; the Vec never exceeds that
    // capacity without going through the global allocator's realloc, which
    // frees this block by address (see above).
    // 2026-10-29 (IEC 62304 §5.5.2): len == capacity is deliberate — this
    // Vec is a fixed view over the arena allocation; growth must reallocate
    // (and thus fail loudly) rather than scribble past the carve-out.
    #[allow(clippy::same_length_and_capacity)]
    Some(unsafe { alloc::vec::Vec::from_raw_parts(ptr.cast::<f32>(), len, len) })
}

/// Byte-buffer twin of [`alloc_zeroed_f32_from`] (2026-11-07): the `MoE` Q4
/// expert-slice cache stages ~1 MiB raw pack slices — far under the `DualHeap`
/// router's 128 MiB `MODEL_REGION_MIN_BYTES` threshold, so a plain `Vec<u8>`
/// would land in the LOW heap (bump, never frees) where every LRU eviction
/// would leak until reboot.  Pinning to `&allocator::MODEL_HEAP` keeps the
/// cache in the high window whose free list genuinely reclaims evicted
/// slices.  Same Vec-from-raw-parts contract as the f32 helper (IEC 62304
/// §5.5.2: len == capacity, a fixed view over the arena allocation).
pub fn alloc_zeroed_u8_from<A: core::alloc::GlobalAlloc>(
    heap: &A,
    len: usize,
) -> Option<alloc::vec::Vec<u8>> {
    if len == 0 {
        return Some(alloc::vec::Vec::new());
    }
    let layout = core::alloc::Layout::array::<u8>(len).ok()?;
    // SAFETY: `layout` is valid; a null return is handled below.
    let ptr = unsafe { heap.alloc_zeroed(layout) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` owns `len` contiguous zeroed bytes allocated with exactly
    // this layout; the Vec never exceeds that capacity (len == capacity) and
    // its Drop goes through the global allocator, which routes the dealloc
    // back to `heap` by address.
    #[allow(clippy::same_length_and_capacity)]
    Some(unsafe { alloc::vec::Vec::from_raw_parts(ptr, len, len) })
}

/// Exclusive upper L1 index (1-GiB granules) for the high-DRAM identity
/// map: `vm::bootstrap_identity_map` maps L1 entries `4..this`.  Equals 4
/// (empty range) when the board has nothing above 4 GiB, so the mapping
/// never exceeds the fitted DDR — mapped-but-absent DRAM is exactly the
/// hazard the 2026-07-04 incident traced to.
pub fn map_top_l1_index() -> usize {
    // Dynamic since 2026-12-16: the fitted size the DDR blob reports (see
    // `set_fitted_gib`), the build env only as a fallback.  Every fitted GiB
    // is mapped - the heap clamp below keeps the allocator off the firmware
    // holes, and `vm.rs` leaves the hole blocks themselves unmapped.
    map_top_for_gib(fitted_ram_gib())
}

/// One past the last L1 (1 GiB) index mapped for a board with `gib` fitted:
/// the fitted size, held to [`DRAM_MAP_MAX_GIB`] and to what this kernel's
/// page tables reach ([`PAGE_TABLE_REACH_GIB`]).
pub fn map_top_for_gib(gib: usize) -> usize {
    gib.clamp(4, DRAM_MAP_MAX_GIB.min(PAGE_TABLE_REACH_GIB))
}

/// Software ceiling on mapped DRAM: 4 TiB (owner decision 2026-12-16; also
/// `dram_size`'s plausibility ceiling).  What a board can actually reach is
/// lower: the RK3588 fits at most 32 GiB, its Cortex-A76/A55 cores have a
/// 40-bit physical address space (1 TiB), and this kernel's page tables
/// start at L1 (39-bit VA, [`PAGE_TABLE_REACH_GIB`]).  Going past 512 GiB
/// needs an L0 level in `vm.rs` - no RK3588 board needs it.
pub const DRAM_MAP_MAX_GIB: usize = 4096;

/// GiB one L1 table (512 x 1 GiB entries, 39-bit VA) can map.
pub const PAGE_TABLE_REACH_GIB: usize = 512;

/// DRAM the boot firmware keeps for itself below the 16 GiB line.  Read off
/// the Orange Pi 5 Plus' U-Boot bank list (board 2026-12-16, 32 GB):
/// `0x100000000-0x3fc000000`, `0x3fc500000-0x3fff00000`, `0x400000000-...`,
/// i.e. two holes.  Never mapped (`vm.rs`), never in the heap.
pub const RK3588_FW_HOLES: [(usize, usize); 2] = [
    (0x3_FC00_0000, 0x3_FC50_0000),
    (0x3_FFF0_0000, 0x4_0000_0000),
];

/// Whether `[phys, phys + len)` touches a firmware hole.
pub fn overlaps_fw_hole(phys: usize, len: usize) -> bool {
    RK3588_FW_HOLES
        .iter()
        .any(|&(lo, hi)| phys < hi && phys + len > lo)
}

/// The model-heap window for a board with `ram_bytes` fitted: the LARGEST
/// hole-free stretch of [4 GiB, fitted), held to what the page tables map.
/// The heap is one contiguous range, so on a 32 GB board it takes the 16 GiB
/// above the firmware holes rather than the 11.9 GiB below them
/// (board 2026-12-16: `mem` showed model 12224 MiB of 32 GiB).
pub fn heap_range_for_ram(ram_bytes: usize) -> Option<(usize, usize)> {
    let top = ram_bytes.min(PAGE_TABLE_REACH_GIB << 30);
    let mut best: Option<(usize, usize)> = None;
    let mut start = HIGH_DRAM_BASE;
    let mut consider = |lo: usize, hi: usize| {
        if hi > lo && best.is_none_or(|(b, e)| hi - lo > e - b) {
            best = Some((lo, hi));
        }
    };
    for &(lo, hi) in &RK3588_FW_HOLES {
        if lo >= top {
            break;
        }
        consider(start, lo);
        start = start.max(hi);
    }
    consider(start, top);
    best
}

/// Fitted DDR decoded at boot (GiB); 0 = not detected yet.
static FITTED_GIB: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Record the fitted size read from the DDR blob's `sys_reg` words.  Called by
/// `vm::bootstrap_identity_map` before the high-DRAM map is built.
pub fn set_fitted_gib(gib: usize) {
    FITTED_GIB.store(gib, core::sync::atomic::Ordering::Relaxed);
}

/// Fitted DDR in GiB: the boot-time detection when it succeeded, else the
/// build-time `NEXUSAI_RAM_GB` (default 8).
pub fn fitted_ram_gib() -> usize {
    match FITTED_GIB.load(core::sync::atomic::Ordering::Relaxed) {
        0 => configured_ram_gib(),
        g => g,
    }
}
