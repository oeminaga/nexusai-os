//! RAM accounting over the kernel's separate memory pools (2026-12-29).
//!
//! Below 4 GiB there are two pools that cannot lend to each other: the kernel
//! heap (every `Vec`, `Box` and NPU buffer) and the page-frame pool (process
//! pages).  Until 2026-12-29 "available" was their SUM and "largest block" was
//! the FRAME pool's tail, so a 32 GiB Orange Pi 5 Plus with 268 MiB of heap
//! left reported 764 MiB available in one 513 MiB block, and
//! `resource::would_admit` said yes to buffers the heap had to refuse.
//!
//! Pure leaf: no kernel deps, host-testable (`tests/kernel_unit_tests.rs`).

/// One pool.  `largest` = the biggest single allocation it can satisfy now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pool {
    pub total: u64,
    pub free: u64,
    pub largest: u64,
}

impl Pool {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }

    /// Room for one `bytes` allocation with `reserved` bytes left over.
    pub fn check(&self, bytes: u64, reserved: u64) -> Fit {
        if bytes > self.free.saturating_sub(reserved) {
            Fit::Full
        } else if bytes > self.largest {
            Fit::Fragmented
        } else {
            Fit::Yes
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    Yes,
    /// Not enough free bytes.
    Full,
    /// Enough in total, no single block that large.
    Fragmented,
}

/// Read-only RAM snapshot. All fields are bytes except `pressure_pct`.
#[derive(Clone, Copy, Debug)]
pub struct MemReport {
    /// Managed RAM below 4 GiB = page-frame pool + heap.
    pub total: u64,
    /// `total - free`.
    pub used: u64,
    /// Free bytes of both pools (raw, before committed/headroom).
    pub free: u64,
    /// Outstanding `resource::try_admit` reservations not yet released.
    pub committed: u64,
    /// What a new allocation may take: the HEAP's free bytes less
    /// `committed + headroom`.  Free page frames do not count.
    pub available: u64,
    /// Biggest single allocation possible: the heap's largest block.
    pub largest_contig: u64,
    /// `max(heap_pressure_percent, frame_pressure_percent)`, 0..=100.
    pub pressure_pct: u8,
    /// The reserved safety margin baked into `available`.
    pub headroom: u64,
}

pub fn compute(
    frames: Pool,
    heap: Pool,
    committed: u64,
    headroom: u64,
    pressure_pct: u8,
) -> MemReport {
    let total = frames.total.saturating_add(heap.total);
    let free = frames.free.saturating_add(heap.free);
    MemReport {
        total,
        used: total.saturating_sub(free),
        free,
        committed,
        available: heap.free.saturating_sub(committed.saturating_add(headroom)),
        largest_contig: heap.largest,
        pressure_pct,
        headroom,
    }
}

/// Can the global allocator satisfy one `bytes` allocation?  Follows its
/// routing: at or above `model_min` the model heap first (when there is one),
/// then the low heap.
pub fn admits(bytes: u64, heap: Pool, model: Option<Pool>, model_min: u64, reserved: u64) -> bool {
    (bytes >= model_min && model.is_some_and(|m| m.check(bytes, reserved) == Fit::Yes))
        || heap.check(bytes, reserved) == Fit::Yes
}

// ---------------------------------------------------------------------------
// Heap / page-pool boundary (2026-12-31)
// ---------------------------------------------------------------------------
//
// On RK3588 the heap and the page pool share low DRAM up to the scanout
// carve-out; the split was fixed (3/4 of low DRAM to the heap).  A 32 GiB
// Orange Pi 5 Plus showed 513 of 573 MiB of pages idle while the heap, which
// holds the NPU weights, was 77 % full.  Two ways to move the boundary, both
// decided here: a size baked into the image (`NEXUSAI_PAGE_POOL_MB`) and, on
// `page-pool-resize` builds, a move while running that hands unused pages to
// the heap.  The heap only ever GROWS while running: its high-water mark
// does not come back, so pages are given back at the next start.

const MIB: u64 = 1024 * 1024;

/// Smallest page pool: the 256 MiB the board ran with from 2026-08-23
/// (Python's 128 MiB heap plus camera, decoder and screen buffers).
pub const PAGE_POOL_MIN: u64 = 256 * MIB;
/// Largest page pool a build may ask for.
pub const PAGE_POOL_MAX: u64 = 1024 * MIB;
/// Kept free above what the pages hold now when the pool shrinks.
pub const PAGE_POOL_RESERVE: u64 = 64 * MIB;

/// Where the heap ends for a build that asks for a page pool of `pool_mb`.
/// `None` or a value that is no number of MiB in
/// [`PAGE_POOL_MIN`]..=[`PAGE_POOL_MAX`] keeps `default_end`; the result is
/// held to `ceiling` and never falls under `floor` (the linker's minimum).
pub fn heap_end_for_page_pool(
    default_end: u64,
    frames_top: u64,
    ceiling: u64,
    floor: u64,
    pool_mb: Option<u64>,
) -> u64 {
    let Some(mb) = pool_mb else {
        return default_end;
    };
    let pool = mb.saturating_mul(MIB);
    if !(PAGE_POOL_MIN..=PAGE_POOL_MAX).contains(&pool) {
        return default_end;
    }
    frames_top.saturating_sub(pool).min(ceiling).max(floor)
}

/// Decimal MiB from a build setting; `None` for anything else.
pub fn parse_pool_mb(s: &str) -> Option<u64> {
    if s.is_empty() || s.len() > 5 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.bytes().try_fold(0u64, |v, b| {
        v.checked_mul(10)?.checked_add(u64::from(b - b'0'))
    })
}

/// Why a running pool is not resized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeRefused {
    /// This build cannot move the boundary while running.
    NotThisBuild,
    /// Already that size.
    Same,
    /// Pages come back from the heap only at the next start.
    GrowNeedsRestart,
    /// Under [`PAGE_POOL_MIN`].
    BelowMinimum,
    /// Under what the pages hold now plus [`PAGE_POOL_RESERVE`].
    InUse,
    /// The heap would pass its ceiling.
    HeapCeiling,
}

/// Bytes the page pool hands to the heap to become `want` bytes large.
/// `total` / `untouched` = the pool's size and the part next to the heap that
/// no page was ever taken from; `heap_room` = how far the heap may still grow.
pub fn pages_to_give(
    resizable: bool,
    total: u64,
    untouched: u64,
    heap_room: u64,
    want: u64,
) -> Result<u64, ResizeRefused> {
    if !resizable {
        return Err(ResizeRefused::NotThisBuild);
    }
    // Sizes are typed and shown in whole MiB; the pool itself need not be one.
    if want / MIB == total / MIB {
        return Err(ResizeRefused::Same);
    }
    if want > total {
        return Err(ResizeRefused::GrowNeedsRestart);
    }
    if want < PAGE_POOL_MIN {
        return Err(ResizeRefused::BelowMinimum);
    }
    let give = total - want;
    if give.saturating_add(PAGE_POOL_RESERVE) > untouched {
        return Err(ResizeRefused::InUse);
    }
    if give > heap_room {
        return Err(ResizeRefused::HeapCeiling);
    }
    Ok(give)
}

/// The smallest size [`pages_to_give`] accepts now, in whole MiB (rounded up).
pub fn smallest_page_pool(total: u64, untouched: u64, heap_room: u64) -> u64 {
    let max_give = untouched
        .saturating_sub(PAGE_POOL_RESERVE)
        .min(heap_room)
        .min(total.saturating_sub(PAGE_POOL_MIN));
    let bytes = total - max_give;
    bytes.div_ceil(MIB) * MIB
}
