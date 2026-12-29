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
