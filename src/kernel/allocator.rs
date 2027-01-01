use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use crate::arch::aarch64;
use crate::kernel::memory;

#[inline]
fn align_up(value: usize, align: usize) -> usize {
    debug_assert!(
        align.is_power_of_two(),
        "align_up: align must be a power of two"
    );
    let mask = align.wrapping_sub(1);
    value.wrapping_add(mask) & !mask
}

/// Size of the in-band header stored immediately before every allocation
/// payload.  Two `usize` words: `[block_size, owner_tag]`.
///
/// Word 2 was `_reserved` until 2026-10-24: it now carries the OWNER TAG —
/// the service index (`supervisor::ServiceId` as u8) of the task that was
/// dispatched when the allocation happened, or [`OWNER_UNATTRIBUTED`].  The
/// tag is written at alloc time and read back at dealloc time, so a free
/// from ANY context (different task, IRQ, other core) still debits the
/// original owner's bucket.  This powers the per-service MEM column of the
/// `htop` verb — until then services rendered `-` because nothing
/// attributed heap bytes to callers at all.
const HDR: usize = 2 * core::mem::size_of::<usize>(); // 16 bytes on 64-bit

/// Number of attribution buckets: the 8 supervisor services + one
/// kernel/unattributed catch-all (boot code, IRQ context, LLM mailbox
/// workers — everything outside a tagged scheduler dispatch).
pub const OWNER_BUCKETS: usize = 9;
/// Bucket index for allocations made outside a tagged task dispatch.
pub const OWNER_UNATTRIBUTED: u8 = 8;

#[allow(clippy::declare_interior_mutable_const)]
const ATOMIC_OWNER_INIT: AtomicU8 = AtomicU8::new(OWNER_UNATTRIBUTED);
#[allow(clippy::declare_interior_mutable_const)]
const ATOMIC_U64_ZERO: AtomicU64 = AtomicU64::new(0);

/// Per-CPU "who is running" tag, set by the scheduler around each task
/// dispatch.  Per-CPU slots (indexed by MPIDR Aff0) because cores 0/2/3
/// dispatch concurrently — a single global would misattribute cross-core.
static CURRENT_OWNER: [AtomicU8; 8] = [ATOMIC_OWNER_INIT; 8];
/// Live (allocated-not-yet-freed) payload bytes per owner bucket.
static OWNER_IN_USE: [AtomicU64; OWNER_BUCKETS] = [ATOMIC_U64_ZERO; OWNER_BUCKETS];

#[inline]
fn current_owner() -> u8 {
    CURRENT_OWNER[aarch64::current_cpu_idx()].load(Ordering::Relaxed)
}

/// Scheduler hook: tag every allocation until the next call with `owner`.
/// Values >= `OWNER_BUCKETS` clamp into the unattributed bucket.
pub fn set_current_owner(owner: u8) {
    CURRENT_OWNER[aarch64::current_cpu_idx()].store(owner, Ordering::Relaxed);
}

/// Live bytes attributed to one bucket (0..=8; out-of-range clamps to the
/// unattributed bucket).  Read by the `htop` verb per supervisor service.
pub fn owner_in_use_bytes(bucket: usize) -> u64 {
    OWNER_IN_USE[bucket.min(OWNER_UNATTRIBUTED as usize)].load(Ordering::Relaxed)
}

/// Clamp an arbitrary tag to a valid bucket index — the scheduler's CPU
/// ledger and the dealloc path share this one clamp.
#[inline]
pub fn owner_bucket_of(tag: usize) -> usize {
    if tag < OWNER_BUCKETS {
        tag
    } else {
        // Corrupt header word: never underflow a service bucket for a tag
        // we did not write — charge the catch-all instead.
        OWNER_UNATTRIBUTED as usize
    }
}

/// Minimum free block payload size — must hold `[blk_size, next]` for the
/// free-list overlay.  A split-off remainder smaller than this is left
/// attached to the parent allocation rather than being added to the free list.
const MIN_FREE_PAYLOAD: usize = HDR;

/// Smallest cut a shrinking `realloc` gives back (`resize_in_place`).
const SHRINK_SPLIT_MIN: usize = 1024;

/// Blocks below this size are moved by a growing `realloc`, not extended.
const GROW_IN_PLACE_MIN: usize = 1024;

/// Bytes from a free block's payload `cur` to the first `align`-aligned
/// payload that can be carved inside it: 0 when `cur` is already aligned,
/// otherwise at least `HDR + MIN_FREE_PAYLOAD` so the leading remainder can
/// stay a free block (its links) followed by the carved block's header.
/// `None` on address overflow.
fn aligned_lead(cur: usize, align: usize) -> Option<usize> {
    let mut payload = cur.checked_add(align - 1)? & !(align - 1);
    while payload != cur && payload - cur < HDR + MIN_FREE_PAYLOAD {
        payload = payload.checked_add(align)?;
    }
    Some(payload - cur)
}

/// Snapshot of allocator counters returned by [`LinkedListAllocator::stats`].
#[derive(Copy, Clone, Debug, Default)]
pub struct HeapStats {
    /// Cumulative bytes carved from the bump area or recycled from the free list
    /// (payload only; excludes the 16-byte header).
    pub bytes_allocated: u64,
    /// Cumulative bytes returned to the free list via `dealloc`.
    pub bytes_freed: u64,
    /// Number of successful `alloc` calls.
    pub alloc_count: u64,
    /// Number of `dealloc` calls.
    pub free_count: u64,
    /// Number of times `alloc` returned null because the heap was exhausted.
    pub oom_count: u64,
    /// Frees refused because the pointer was not a live block of this heap
    /// (double free, foreign pointer, damaged header).  Anything but 0 is a
    /// kernel bug.
    pub bad_free_count: u64,
    /// Highest bump-pointer value observed (i.e. peak working-set in the bump
    /// region; freed-and-recycled blocks are not subtracted).
    pub bump_high_water: usize,
    /// Heap region start (linker `__heap_start`).
    pub heap_start: usize,
    /// Heap region end (`__heap_end` or dynamic value from boot).
    pub heap_end: usize,
}

/// A free-list allocator backed by a bump region.
///
/// Each live allocation carries a 16-byte header immediately *before* the
/// returned pointer:
///
/// ```text
///    [block_size: usize | _: usize][payload ...]
///                                  ^ ptr returned to caller
/// ```
///
/// When a block is freed its payload area is used to hold the free-list link:
///
/// ```text
///    [block_size: usize | _: usize][blk_size_copy: usize | next_payload: usize | ...]
/// ```
///
/// The free list is searched best-fit; the smallest block that satisfies
/// the request is chosen so that large blocks remain available for large
/// requests.  When the chosen block is significantly larger than the
/// request the remainder is split off and returned to the free list.  If
/// no free block fits, a fresh region is carved from the bump area.  A
/// spin-lock with IRQ-disable guards both the free list and the bump
/// pointer so concurrent callers (including IRQ context) can't corrupt
/// state and can't deadlock against themselves.
/// Heap-pressure thresholds (in-use bytes as a fraction of total heap size).
/// Values picked so an 80%/70% hysteresis pair fires once on the way up and
/// re-arms only after consumption falls back below 70%.
const PRESSURE_HIGH_PCT: u64 = 80;
const PRESSURE_LOW_PCT: u64 = 70;

/// Console warning level (2026-12-14, owner request).  The 80 % crossing
/// above is still AUDITED (`memory_pressure`) and is the first half of the
/// HTTPS back-off (`https_heap_low`), but it no longer prints: on the 5B
/// LLM image the low heap sits near 80 % with the models resident, so the
/// line appeared on every boot and said nothing.  The console now shows heap
/// use once at login (`login_line`); a warning line is written to the
/// console LOG only (never printed) at this level, which the
/// operator can change (`mem warn <pct>`, RAM-only) and a build can bake
/// (`NEXUSAI_HEAP_WARN_PCT`).
pub const PRESSURE_WARN_DEFAULT_PCT: u8 = 85;
/// Accepted range for the warning level.  The lower bound keeps it from
/// firing on an idle system, the upper bound keeps a warning possible.
pub const PRESSURE_WARN_MIN_PCT: u8 = 50;
pub const PRESSURE_WARN_MAX_PCT: u8 = 99;
/// The warning re-arms once use falls this many points below the level.
const PRESSURE_WARN_HYSTERESIS_PCT: u8 = 10;

/// Decimal value of the build setting, or the default when it is absent,
/// not a number or outside the accepted range.
const fn baked_warn_pct(text: Option<&str>) -> u8 {
    let Some(text) = text else {
        return PRESSURE_WARN_DEFAULT_PCT;
    };
    let b = text.as_bytes();
    if b.is_empty() || b.len() > 2 {
        return PRESSURE_WARN_DEFAULT_PCT;
    }
    let mut v: u8 = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] < b'0' || b[i] > b'9' {
            return PRESSURE_WARN_DEFAULT_PCT;
        }
        v = v * 10 + (b[i] - b'0');
        i += 1;
    }
    if v < PRESSURE_WARN_MIN_PCT || v > PRESSURE_WARN_MAX_PCT {
        return PRESSURE_WARN_DEFAULT_PCT;
    }
    v
}

static PRESSURE_WARN_PCT: AtomicU8 =
    AtomicU8::new(baked_warn_pct(option_env!("NEXUSAI_HEAP_WARN_PCT")));

/// The level at which the console warns about heap use.
pub fn pressure_warn_pct() -> u8 {
    PRESSURE_WARN_PCT.load(Ordering::Relaxed)
}

/// Change the warning level for this boot.  `false` = outside
/// `PRESSURE_WARN_MIN_PCT..=PRESSURE_WARN_MAX_PCT`, nothing changed.
pub fn set_pressure_warn_pct(pct: u8) -> bool {
    if !(PRESSURE_WARN_MIN_PCT..=PRESSURE_WARN_MAX_PCT).contains(&pct) {
        return false;
    }
    PRESSURE_WARN_PCT.store(pct, Ordering::Relaxed);
    true
}

/// The warning rule, kept pure for the host tests: `(warn now, latch after)`.
/// One warning per episode; the latch opens again only after use fell
/// `PRESSURE_WARN_HYSTERESIS_PCT` points below the level.
pub const fn warn_step(pct: u8, warn: u8, latched: bool) -> (bool, bool) {
    if !latched && pct >= warn {
        (true, true)
    } else if latched && pct < warn.saturating_sub(PRESSURE_WARN_HYSTERESIS_PCT) {
        (false, false)
    } else {
        (false, latched)
    }
}

/// The heap line shown once when a console or SSH session opens.
pub fn login_line(pct: u8, warn: u8, out: &mut impl core::fmt::Write) {
    use core::fmt::Write as _;
    let _ = write!(out, "memory: heap {pct}% used");
    if pct >= warn {
        let _ = write!(out, " - above the warning level ({warn}%)");
    }
}

pub struct LinkedListAllocator {
    /// Heap region start, cached at `init()` so the hot path never re-resolves
    /// linker symbols (which would otherwise prevent host-side unit tests
    /// that link without the kernel linker script).
    heap_start: AtomicUsize,
    bump: AtomicUsize,
    end: AtomicUsize,
    free_head: AtomicUsize, // payload address of first free block, 0 = none
    lock: AtomicBool,
    // Accounting (best-effort, updated under the lock).
    bytes_allocated: AtomicU64,
    bytes_freed: AtomicU64,
    alloc_count: AtomicU64,
    free_count: AtomicU64,
    oom_count: AtomicU64,
    bad_free_count: AtomicU64,
    bump_high_water: AtomicUsize,
    /// Latched while the allocator is above the high-water threshold; reset
    /// when usage falls below the low-water threshold.  Used to emit a single
    /// audit event per pressure episode rather than spamming on every alloc.
    pressure_latched: AtomicBool,
    /// Latched while the console warning for this episode has been printed
    /// (`warn_step`).
    warn_latched: AtomicBool,
    /// One-shot OOM audit gate: ensures the FDA audit chain records OOM
    /// at most once per boot (the message is loud — heap is exhausted —
    /// and the audit log doesn't need a flood).
    oom_audit_emitted: AtomicBool,
    /// When set, exhaustion is counted but NOT logged/audited.  Used by
    /// `MODEL_HEAP`: the dual-heap router tries it first for big
    /// allocations and falls back to the low heap, so a full model region
    /// is a routing decision, not an incident.
    quiet_oom: AtomicBool,
    /// When set, `dealloc` gives freed space back to the bump tail: a freed
    /// block that ends at the bump pointer retreats the bump, and a heap
    /// whose last live block was just freed resets to pristine.  Used by
    /// `MODEL_HEAP` (2026-11-14): without it the window only ever shrank
    /// between reboots — every model switch left the tail where the
    /// biggest-ever layout had pushed it, and "largest allocatable" was
    /// max(one free-list block, a stranded tail) even with NOTHING loaded
    /// (board: a 2.86 GiB pack refused in an empty 4 GiB window).  Off for
    /// the low heap, whose long-lived DMA/driver blocks make it moot.
    reclaim_tail: AtomicBool,
}

impl LinkedListAllocator {
    pub const fn new() -> Self {
        Self {
            heap_start: AtomicUsize::new(0),
            bump: AtomicUsize::new(1),
            end: AtomicUsize::new(0),
            free_head: AtomicUsize::new(0),
            lock: AtomicBool::new(false),
            bytes_allocated: AtomicU64::new(0),
            bytes_freed: AtomicU64::new(0),
            alloc_count: AtomicU64::new(0),
            free_count: AtomicU64::new(0),
            oom_count: AtomicU64::new(0),
            bad_free_count: AtomicU64::new(0),
            bump_high_water: AtomicUsize::new(0),
            pressure_latched: AtomicBool::new(false),
            warn_latched: AtomicBool::new(false),
            oom_audit_emitted: AtomicBool::new(false),
            quiet_oom: AtomicBool::new(false),
            reclaim_tail: AtomicBool::new(false),
        }
    }

    /// Turn the `gap` bytes at `at` (the old bump pointer — above every
    /// free-list node) into a free block, merging it into the last free
    /// block when that one ends exactly here.  A corrupt list leaves the gap
    /// as dead bytes (the pre-2026-11-14 behaviour) rather than linking into
    /// it.
    ///
    /// # Safety
    /// Caller holds the allocator lock and owns `[at, at + gap)`;
    /// `gap >= HDR + MIN_FREE_PAYLOAD` and `at` is usize-aligned.
    unsafe fn free_gap_at_top(&self, at: usize, gap: usize) {
        let heap_start = self.heap_start.load(Ordering::Relaxed);
        let heap_end = self.end.load(Ordering::Relaxed);
        let payload = at + HDR;
        let mut size = gap - HDR;
        // Find the last node (highest address) and the slot linking to it.
        let mut last: usize = 0;
        let mut cur = self.free_head.load(Ordering::Relaxed);
        let mut hops = 0usize;
        while cur != 0 {
            if cur < heap_start || cur.saturating_add(HDR) > heap_end || hops >= 1_000_000 {
                return;
            }
            last = cur;
            // Safety: bounds-checked free node, under the allocator lock.
            cur = unsafe { *(cur as *const usize).add(1) };
            hops += 1;
        }
        if last != 0 {
            let lp = last as *mut usize;
            // Safety: `last` is a bounds-checked free node, under the lock.
            let last_size = unsafe { *lp };
            if last + last_size == at {
                // Adjacent: grow the last free block over the gap.
                size = last_size + gap;
                // Safety: header/overlay of a free block this allocator owns.
                unsafe {
                    *lp = size;
                    *((last - HDR) as *mut usize) = size;
                }
                return;
            }
        }
        // Safety: fresh tail bytes owned by the caller; `at` is usize-aligned.
        unsafe {
            let hdr = at as *mut usize;
            *hdr = size;
            *hdr.add(1) = OWNER_UNATTRIBUTED as usize;
            let p = payload as *mut usize;
            *p = size;
            *p.add(1) = 0;
            if last == 0 {
                self.free_head.store(payload, Ordering::Relaxed);
            } else {
                *(last as *mut usize).add(1) = payload;
            }
        }
    }

    pub fn init(&self) {
        let h = memory::heap_range();
        self.heap_start.store(h.start, Ordering::Release);
        self.bump.store(h.start, Ordering::Release);
        self.end.store(h.end, Ordering::Release);
        self.bump_high_water.store(h.start, Ordering::Release);
    }

    /// Install an explicit heap range (no linker symbols).  Used for the
    /// high-DRAM `MODEL_HEAP` region at boot and by host-side unit tests.
    pub fn init_with_range(&self, start: usize, end: usize) {
        self.heap_start.store(start, Ordering::Release);
        self.bump.store(start, Ordering::Release);
        self.end.store(end, Ordering::Release);
        self.bump_high_water.store(start, Ordering::Release);
    }

    /// Move the end of the region up to `new_end` (the page pool handed that
    /// memory over, `resource::resize_page_pool`).  The untouched tail grows;
    /// no block moves.  `false` = not above the present end, nothing changed.
    pub fn grow_end(&self, new_end: usize) -> bool {
        let daif = self.acquire();
        let grew = new_end > self.end.load(Ordering::Relaxed);
        if grew {
            self.end.store(new_end, Ordering::Release);
        }
        self.release(daif);
        grew
    }

    /// Suppress the OOM UART/audit noise (exhaustion still counted).
    pub fn set_quiet_oom(&self, quiet: bool) {
        self.quiet_oom.store(quiet, Ordering::Release);
    }

    /// Enable bump-tail reclamation on free (see the `reclaim_tail` field).
    pub fn set_reclaim_tail(&self, on: bool) {
        self.reclaim_tail.store(on, Ordering::Release);
    }

    /// True once a range was installed via `init`/`init_with_range`.
    #[inline]
    pub fn is_initialized(&self) -> bool {
        self.end.load(Ordering::Acquire) != 0
    }

    /// True when `addr` falls inside this allocator's region.  Used by the
    /// dual-heap router to send `dealloc` back to the owning instance.
    #[inline]
    pub fn contains(&self, addr: usize) -> bool {
        let start = self.heap_start.load(Ordering::Acquire);
        let end = self.end.load(Ordering::Acquire);
        end != 0 && addr >= start && addr < end
    }

    /// Direct allocation helper used by boot diagnostics in main.rs.
    pub fn alloc(&self, size: usize, align: usize) -> Option<*mut u8> {
        if size == 0 || align == 0 || !align.is_power_of_two() {
            return None;
        }
        let layout = alloc::alloc::Layout::from_size_align(size, align).ok()?;
        // Safety: layout has been validated above (non-zero size, power-of-two alignment); the returned pointer, if non-null, points to a live allocation of the requested layout.
        let ptr = unsafe { <Self as GlobalAlloc>::alloc(self, layout) };
        if ptr.is_null() {
            None
        } else {
            Some(ptr)
        }
    }

    /// Snapshot the heap counters.  Cheap (atomic loads only); takes no lock.
    pub fn stats(&self) -> HeapStats {
        HeapStats {
            bytes_allocated: self.bytes_allocated.load(Ordering::Relaxed),
            bytes_freed: self.bytes_freed.load(Ordering::Relaxed),
            alloc_count: self.alloc_count.load(Ordering::Relaxed),
            free_count: self.free_count.load(Ordering::Relaxed),
            oom_count: self.oom_count.load(Ordering::Relaxed),
            bad_free_count: self.bad_free_count.load(Ordering::Relaxed),
            bump_high_water: self.bump_high_water.load(Ordering::Relaxed),
            heap_start: self.heap_start.load(Ordering::Relaxed),
            heap_end: self.end.load(Ordering::Relaxed),
        }
    }

    /// Largest allocation this heap can satisfy today: the bigger of the
    /// largest free-list block's payload and the never-touched bump tail.
    /// Takes the allocator spin-lock (IRQ-masked) — model-load admission
    /// only, never a hot path.  Used by `resource::try_admit` to measure
    /// the pool a big allocation will ACTUALLY come from (board 2026-11-10:
    /// a 2158 MiB `MoE` pack was refused on the low-DRAM frame allocator's
    /// 601 MiB contig while the high-DRAM `MODEL_HEAP` had 3.6 GiB free).
    pub fn largest_allocatable(&self) -> usize {
        self.alloc_survey().0
    }

    /// (`largest_satisfiable`, `bump_tail`, `largest_free_list_block`, free-list
    /// nodes walked).  The split exists for alloc-failure forensics: a null
    /// alloc with a big number here means the survey and the real walk
    /// disagree — i.e. free-list corruption or a tail-accounting bug
    /// (board 2026-11-10: 4 MiB staging alloc refused with 464 MiB free).
    pub fn alloc_survey(&self) -> (usize, usize, usize, usize) {
        if !self.is_initialized() {
            return (0, 0, 0, 0);
        }
        let daif = self.acquire();
        let heap_start = self.heap_start.load(Ordering::Relaxed);
        let heap_end = self.end.load(Ordering::Relaxed);
        let tail = heap_end.saturating_sub(self.bump.load(Ordering::Relaxed));
        let mut largest_free = 0usize;
        let mut cur = self.free_head.load(Ordering::Relaxed);
        // Corruption guard: the alloc walk bounds-checks each node; mirror
        // it and stop at the first bad node instead of following it.
        let mut hops = 0usize;
        while cur != 0 && hops < 1_000_000 {
            if cur < heap_start || cur.saturating_add(HDR) > heap_end {
                break;
            }
            let p = cur as *const usize;
            // Safety: free-list walk under the allocator spin-lock with IRQs
            // masked; the node was bounds-checked against the heap window.
            let blk_size = unsafe { *p };
            largest_free = largest_free.max(blk_size);
            // Safety: as above.
            cur = unsafe { *p.add(1) };
            hops += 1;
        }
        self.release(daif);
        (tail.max(largest_free), tail, largest_free, hops)
    }

    /// What [`Self::largest_allocatable`] WOULD return if the live blocks
    /// whose payload pointers are listed in `payloads` were freed — without
    /// freeing anything.  `payloads` MUST be sorted ascending (duplicates
    /// and out-of-order entries are skipped); pointers outside this heap
    /// are ignored, so a caller can pass every buffer a model owns and let
    /// the heap window filter them.
    ///
    /// Mirrors `dealloc` exactly: two blocks merge when
    /// `payload + size + HDR == next_payload`; on heaps with `reclaim_tail`
    /// a run that reaches the bump pointer rejoins the tail, and freeing
    /// the LAST live block resets the whole window to pristine.
    ///
    /// Exists for model-switch admission (board 2026-11-13: a 2.86 GiB `MoE`
    /// pack was refused a contiguous block in the 4 GiB `MODEL_HEAP` because
    /// the parked planner sat between two freed holes).  The loader asks
    /// "does evicting the planner PROVABLY produce the block?" before it
    /// evicts — an eviction that cannot help is never taken.  Takes the
    /// allocator spin-lock (IRQ-masked); admission only, never a hot path.
    pub fn largest_allocatable_if_freed(&self, payloads: &[usize]) -> usize {
        if !self.is_initialized() {
            return 0;
        }
        let heap_start = self.heap_start.load(Ordering::Relaxed);
        let heap_end = self.end.load(Ordering::Relaxed);

        let daif = self.acquire();
        let bump = self.bump.load(Ordering::Relaxed);
        let tail = heap_end.saturating_sub(bump);
        let reclaim = self.reclaim_tail.load(Ordering::Acquire);
        let live_blocks = self
            .alloc_count
            .load(Ordering::Relaxed)
            .saturating_sub(self.free_count.load(Ordering::Relaxed));
        let mut hyp_live = 0u64; // listed blocks that are live today
        let mut best = 0usize;
        // Current coalesced run: payload of its first block .. end of its last.
        let mut run_start = 0usize;
        let mut run_end = 0usize;
        let mut cur = self.free_head.load(Ordering::Relaxed);
        let mut hi = 0usize;
        let mut last_hyp = 0usize;
        let mut hops = 0usize;
        loop {
            // Same corruption guard as `alloc_survey`: a bad node ends the
            // free-list walk instead of being followed.
            if cur != 0
                && (cur < heap_start || cur.saturating_add(HDR) > heap_end || hops >= 1_000_000)
            {
                cur = 0;
            }
            // Skip listed pointers that are not ours, not below the bump
            // (never allocated), duplicated or out of order.
            while hi < payloads.len() {
                let p = payloads[hi];
                if p >= heap_start.saturating_add(HDR) && p < bump && p > last_hyp {
                    break;
                }
                hi += 1;
            }
            let next_hyp = payloads.get(hi).copied();
            // Merge the address-sorted free list with the sorted
            // hypothetical frees, lowest address first.
            let (payload, size) = if cur != 0 && next_hyp.is_none_or(|h| cur <= h) {
                let p = cur as *const usize;
                // Safety: free-list walk under the allocator spin-lock with
                // IRQs masked; the node was bounds-checked just above.
                let (size, next) = unsafe { (*p, *p.add(1)) };
                if next_hyp == Some(cur) {
                    // Caller listed an already-free block: not a live one.
                    last_hyp = cur;
                    hi += 1;
                }
                let this = cur;
                cur = next;
                hops += 1;
                (this, size)
            } else if let Some(this) = next_hyp {
                last_hyp = this;
                hi += 1;
                hyp_live += 1;
                // Safety: `this` is the payload of a LIVE block of this heap
                // (caller contract, bounds-checked above); its header word at
                // `this - HDR` was written by `alloc` and holds the size.
                let size = unsafe { *((this - HDR) as *const usize) };
                (this, size)
            } else {
                break;
            };
            let Some(end) = payload.checked_add(size).filter(|&e| e <= heap_end) else {
                // Implausible size (stale pointer / corrupt header): a run
                // cannot be trusted across it.
                run_start = 0;
                continue;
            };
            if run_start != 0 && run_end + HDR == payload {
                run_end = end;
            } else {
                run_start = payload;
                run_end = end;
            }
            best = best.max(run_end - run_start);
            // With tail reclamation a run that reaches the bump pointer
            // rejoins the tail: the next allocation starts at the run's
            // first payload and may extend to the end of the heap.
            if reclaim && run_end == bump {
                best = best.max(heap_end - run_start);
            }
        }
        self.release(daif);
        if reclaim && live_blocks != 0 && hyp_live == live_blocks {
            // The listed blocks are EVERYTHING still live: freeing them
            // empties the heap, which resets it to one pristine region
            // (alignment gaps included).
            return heap_end - heap_start;
        }
        tail.max(best)
    }

    /// Bytes currently in use (best-effort; treats split overhead as in-use).
    pub fn bytes_in_use(&self) -> u64 {
        self.bytes_allocated
            .load(Ordering::Relaxed)
            .saturating_sub(self.bytes_freed.load(Ordering::Relaxed))
    }

    /// Acquire the spin-lock with local IRQs masked.  Returns the prior DAIF
    /// value, which the caller must pass back to [`Self::release`].
    fn acquire(&self) -> u64 {
        // Disable IRQs FIRST so that an IRQ that arrives mid-spin can't try
        // to take the same lock and deadlock against this very core.
        let daif = aarch64::save_and_disable_interrupts();
        while self
            .lock
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        daif
    }

    fn release(&self, daif: u64) {
        self.lock.store(false, Ordering::Release);
        aarch64::restore_daif(daif);
    }

    /// Resize a live block without moving it; `false` = the caller must move
    /// it, nothing was changed.
    ///
    /// Until 2026-12-29 every `Vec` growth took a new block, copied and freed
    /// the old one: a buffer that doubles needed up to three times its size
    /// and left a hole behind, on a heap that sits near full with models
    /// loaded.  A block can now grow into the free block after it or into the
    /// untouched tail, and a shrink gives the end of the block back.
    ///
    /// # Safety
    /// `ptr` is a live block of THIS heap, owned by the caller.
    pub unsafe fn resize_in_place(&self, ptr: *mut u8, new_size: usize) -> bool {
        let addr = ptr as usize;
        if new_size == 0
            || new_size > isize::MAX as usize
            || !self.contains(addr)
            || addr < self.heap_start.load(Ordering::Relaxed) + HDR
        {
            return false;
        }
        let want = align_up(new_size.max(MIN_FREE_PAYLOAD), HDR);
        let hdr = (addr - HDR) as *mut usize;

        let daif = self.acquire();
        // Safety: header of the caller's live block, read under the lock.
        let (size, owner) = unsafe { (*hdr, *hdr.add(1)) };

        if want <= size {
            // Shrink.  Split only when it returns a worthwhile piece: a free
            // node per trimmed string would slow every later list walk.
            let cut = size - want;
            if cut < SHRINK_SPLIT_MIN {
                self.release(daif);
                return true;
            }
            let tail = addr + want + HDR;
            let tail_size = cut - HDR;
            // Safety: all of [addr, addr + size) belongs to the caller; the
            // tail header lies inside it, word-aligned.
            unsafe {
                *hdr = want;
                *((tail - HDR) as *mut usize) = tail_size;
                *((tail - HDR) as *mut usize).add(1) = owner;
            }
            // The tail is freed below as a block of its own.  Its header is
            // no longer payload, and the live-block count must match.
            self.alloc_count.fetch_add(1, Ordering::Relaxed);
            self.bytes_freed.fetch_add(HDR as u64, Ordering::Relaxed);
            self.release(daif);
            owner_debit(owner, HDR);
            // Safety: a well-formed live block made above, owned by nobody else.
            unsafe {
                <Self as GlobalAlloc>::dealloc(
                    self,
                    tail as *mut u8,
                    Layout::from_size_align_unchecked(tail_size, HDR),
                );
            }
            return true;
        }

        // Grow.  Small blocks move: the list walk below costs more than the copy.
        let grown = if size < GROW_IN_PLACE_MIN {
            None
        } else if addr + size == self.bump.load(Ordering::Relaxed) {
            self.grow_into_tail(addr, want)
        } else {
            // Safety: live block of this heap, lock held.
            unsafe { self.grow_into_next(addr, size, want) }
        };
        let Some(final_size) = grown else {
            self.release(daif);
            return false;
        };
        // Safety: the block now owns `final_size` bytes.
        unsafe { *hdr = final_size };
        let more = (final_size - size) as u64;
        self.bytes_allocated.fetch_add(more, Ordering::Relaxed);
        OWNER_IN_USE[owner_bucket_of(owner)].fetch_add(more, Ordering::Relaxed);
        self.release(daif);
        self.report_pressure();
        true
    }

    /// The block at `addr` ends at the bump pointer: take the rest from the
    /// tail.  Lock held.
    fn grow_into_tail(&self, addr: usize, want: usize) -> Option<usize> {
        let new_end = addr.checked_add(want)?;
        if new_end > self.end.load(Ordering::Relaxed) {
            return None;
        }
        self.bump.store(new_end, Ordering::Relaxed);
        self.bump_high_water.fetch_max(new_end, Ordering::Relaxed);
        Some(want)
    }

    /// Take what is missing from the free block directly after `addr`.
    /// Returns the block's new size.
    ///
    /// # Safety
    /// Lock held; `addr` is a live block of `size` bytes in this heap.
    unsafe fn grow_into_next(&self, addr: usize, size: usize, want: usize) -> Option<usize> {
        let heap_start = self.heap_start.load(Ordering::Relaxed);
        let heap_end = self.end.load(Ordering::Relaxed);
        let target = addr + size + HDR;
        let mut link: *mut usize = core::ptr::null_mut(); // null = `free_head`
        let mut cur = self.free_head.load(Ordering::Relaxed);
        while cur != 0 && cur < target {
            if cur < heap_start || cur.saturating_add(HDR) > heap_end {
                return None; // corrupt list: leave it alone
            }
            // Safety: bounds-checked free node, lock held.
            link = unsafe { (cur as *mut usize).add(1) };
            // Safety: as above.
            cur = unsafe { *link };
        }
        if cur != target || cur.saturating_add(HDR) > heap_end {
            return None;
        }
        // Safety: `cur` is a bounds-checked free node, lock held.
        let (next_size, next_after) =
            unsafe { (*(cur as *const usize), *(cur as *const usize).add(1)) };
        let avail = size + HDR + next_size;
        if avail < want {
            return None;
        }
        let left = avail - want;
        let (final_size, successor) = if left >= HDR + MIN_FREE_PAYLOAD {
            let rest = addr + want + HDR;
            let rest_size = left - HDR;
            // Safety: [addr + want, addr + avail) is free space owned by the
            // allocator; the values it overlaps were read above.
            unsafe {
                let h = (rest - HDR) as *mut usize;
                *h = rest_size;
                *h.add(1) = OWNER_UNATTRIBUTED as usize;
                let p = rest as *mut usize;
                *p = rest_size;
                *p.add(1) = next_after;
            }
            (want, rest)
        } else {
            (avail, next_after)
        };
        if link.is_null() {
            self.free_head.store(successor, Ordering::Relaxed);
        } else {
            // Safety: `next` field of a free node visited above, lock held.
            unsafe { *link = successor };
        }
        Some(final_size)
    }

    /// False for a block that cannot be live (2026-12-29).  A double free used
    /// to link the block to ITSELF, and the next list walk span forever with
    /// interrupts masked; a damaged size merged live memory into the free
    /// list.  Leaking the block is the safe outcome.
    ///
    /// # Safety
    /// Lock held.  `pred_link` is null or the `next` field of the
    /// bounds-checked free node before `addr`; `next` is the one after, or 0.
    unsafe fn may_be_live(
        &self,
        addr: usize,
        size: usize,
        pred_link: *mut usize,
        next: usize,
    ) -> bool {
        if !pred_link.is_null() {
            let pred = (pred_link as usize) - core::mem::size_of::<usize>();
            // Safety: bounds-checked free node (contract).
            let pred_size = unsafe { *(pred as *const usize) };
            if pred.saturating_add(pred_size).saturating_add(HDR) > addr {
                return false;
            }
        }
        let block_end = addr.saturating_add(size);
        size >= MIN_FREE_PAYLOAD
            && size.is_multiple_of(core::mem::size_of::<usize>())
            && block_end <= self.bump.load(Ordering::Relaxed)
            && (next == 0 || block_end.saturating_add(HDR) <= next)
    }

    /// Count a refused free and report the first one of the boot.  Outside
    /// the lock, like `record_oom`.
    #[cold]
    #[inline(never)]
    fn record_bad_free(&self, addr: usize) {
        if self.bad_free_count.fetch_add(1, Ordering::Relaxed) != 0 {
            return;
        }
        let mut uart = crate::drivers::uart::Uart::new();
        let _ = core::fmt::write(
            &mut uart,
            format_args!(
                "nexusai-allocator: refused a free of 0x{addr:x}: not a live block (double free or damaged header); further ones are only counted\n"
            ),
        );
        crate::kernel::audit::audit_log(
            0,
            crate::kernel::audit::AuditAction::ConfigChange,
            "memory_bad_free",
            crate::kernel::audit::AuditResult::Failure,
            0,
        );
    }

    /// Log an OOM event to the kernel UART and bump the counter.  Called
    /// while the spin-lock is *not* held to avoid recursive locking via
    /// the audit subsystem (which itself may allocate during boot).
    ///
    /// Rate-limited (2026-08-28): a stuck alloc-retry loop (the NPU
    /// weight-staging path retried per layer per token before the sticky
    /// latch existed) printed ~170 lines/token at full UART cost and
    /// drowned the actual console.  The first event always prints; after
    /// that only every 1024th, with the counter still exact.
    #[cold]
    #[inline(never)]
    fn record_oom(&self, size: usize, align: usize, bump: usize, end: usize) {
        let count = self.oom_count.fetch_add(1, Ordering::Relaxed) + 1;
        if self.quiet_oom.load(Ordering::Acquire) {
            return; // MODEL_HEAP full = routing decision; router falls back low.
        }
        if count != 1 && !count.is_multiple_of(1024) {
            return;
        }
        let mut uart = crate::drivers::uart::Uart::new();
        let _ = core::fmt::write(
            &mut uart,
            format_args!(
                "nexusai-allocator: OOM! size={} align={} bump={} end={} oom_count={}{}\n",
                size,
                align,
                bump,
                end,
                count,
                if count == 1 {
                    " (further OOMs rate-limited to every 1024th)"
                } else {
                    ""
                },
            ),
        );
        // Audit at most once per boot — OOM is a critical signal but the
        // audit chain shouldn't fill with duplicates if a runaway loop
        // keeps requesting memory.  Production HIPAA / FDA compliance
        // requires the event be present in the immutable chain.
        if !self.oom_audit_emitted.swap(true, Ordering::AcqRel) {
            crate::kernel::audit::audit_log(
                0, // user_id 0 = system
                crate::kernel::audit::AuditAction::ConfigChange,
                "memory_oom",
                crate::kernel::audit::AuditResult::Failure,
                size as u32,
            );
        }
    }

    /// Returns Some(percent) if the in-use ratio crossed the high-water
    /// threshold and should be reported.  Updates the latch atomically so
    /// only one caller emits the event.  Caller must invoke this *outside*
    /// the spin-lock (the audit subsystem takes its own lock).
    fn maybe_take_pressure_event(&self) -> Option<u8> {
        let pct = self.pressure_pct()?;
        let latched = self.pressure_latched.load(Ordering::Acquire);
        if !latched && u64::from(pct) >= PRESSURE_HIGH_PCT {
            // Try to be the one that emits.
            if self
                .pressure_latched
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(pct);
            }
        } else if latched && u64::from(pct) < PRESSURE_LOW_PCT {
            // Re-arm the latch for the next pressure episode.
            self.pressure_latched.store(false, Ordering::Release);
        }
        None
    }

    /// In-use share of this heap, `None` before it is initialised.
    fn pressure_pct(&self) -> Option<u8> {
        let total = self
            .end
            .load(Ordering::Relaxed)
            .saturating_sub(self.heap_start.load(Ordering::Relaxed)) as u64;
        if total == 0 {
            return None;
        }
        let in_use = self.bytes_in_use();
        // Avoid overflow: pct = in_use * 100 / total, but in_use can be huge.
        Some((in_use.saturating_mul(100) / total).min(100) as u8)
    }

    /// Returns Some(percent) when the console warning for this episode is
    /// due.  Same contract as `maybe_take_pressure_event`: outside the lock,
    /// one caller wins.
    fn maybe_take_warn_event(&self) -> Option<u8> {
        let pct = self.pressure_pct()?;
        let latched = self.warn_latched.load(Ordering::Acquire);
        let (warn, after) = warn_step(pct, pressure_warn_pct(), latched);
        if after == latched {
            return None;
        }
        if self
            .warn_latched
            .compare_exchange(latched, after, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            && warn
        {
            return Some(pct);
        }
        None
    }

    /// Both pressure reports after an allocation; outside the spin-lock.
    fn report_pressure(&self) {
        if let Some(pct) = self.maybe_take_pressure_event() {
            emit_pressure_event(pct);
        }
        if let Some(pct) = self.maybe_take_warn_event() {
            emit_pressure_warning(pct);
        }
    }
}

// Safety: `LinkedListAllocator` contains only atomic fields and a spin-lock
// that serialises all mutable state; no interior mutability violates `Sync`.
unsafe impl GlobalAlloc for LinkedListAllocator {
    // Safety: the spin-lock (acquire/release with IRQ-mask) serialises all access to the bump pointer and free list; raw pointer arithmetic stays within the heap region [bump, end); header reads/writes are at usize-aligned addresses guaranteed by align_up with align >= size_of::<usize>().
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() == 0 {
            return core::ptr::NonNull::<u8>::dangling().as_ptr();
        }
        // Payload must be large enough to hold free-list metadata when the
        // block is later freed, and every internal block size must be a
        // usize multiple: the split path derives the tail header address as
        // `best_cur + size + HDR`, so a non-multiple size (e.g. a 20-byte
        // String growth from format!) puts the tail header at a misaligned
        // address and the `*tail_hdr` usize store becomes a misaligned
        // dereference — a debug-assertion panic on dev builds (the silent
        // RK3588 console-freeze root cause, 2026-07-02) and UB-adjacent on
        // release. Rounding restores the alignment invariant the header
        // reads/writes rely on.
        //
        // The granule is HDR (16), not usize, since 2026-12-29: a block of
        // 8 mod 16 bytes left an 8-byte dead gap before the next 16-aligned
        // one, and blocks on both sides of such a gap could never merge
        // again - an empty heap stayed cut into pieces.
        let size = align_up(layout.size().max(MIN_FREE_PAYLOAD), HDR);
        let align = layout.align().max(HDR);

        let daif = self.acquire();

        // ── best-fit free-list search ─────────────────────────────────────────
        // Free blocks store: payload[0] = blk_size, payload[1] = next_payload.
        // We walk the entire list to find the smallest block that fits and
        // that already satisfies the alignment.  Best-fit reduces fragmentation
        // versus first-fit for workloads with mixed allocation sizes.
        let heap_start = self.heap_start.load(Ordering::Relaxed);
        let heap_end = self.end.load(Ordering::Relaxed);
        let mut prev: *mut usize = core::ptr::null_mut();
        let mut cur = self.free_head.load(Ordering::Relaxed);

        let mut best_prev: *mut usize = core::ptr::null_mut();
        let mut best_cur: usize = 0;
        let mut best_size: usize = usize::MAX;
        // Bytes between the chosen block's payload and the aligned payload
        // carved inside it (0 = the block is already aligned).
        let mut best_lead: usize = 0;

        while cur != 0 {
            // Bounds-check the free-list node before dereferencing it.  A
            // corrupted or recycled pointer that falls outside the heap would
            // be UB to follow.
            if cur < heap_start || cur.saturating_add(HDR) > heap_end {
                if prev.is_null() {
                    self.free_head.store(0, Ordering::Relaxed);
                } else {
                    // Safety: free-list walk under the allocator spin-lock with IRQ mask; cur/prev were bounds-checked against the heap window above.
                    unsafe { *prev = 0 };
                }
                break;
            }
            let p = cur as *mut usize;
            // Safety: free-list walk under the allocator spin-lock with IRQ mask; cur/prev were bounds-checked against the heap window above.
            let blk_size = unsafe { *p };
            // Safety: free-list walk under the allocator spin-lock with IRQ mask; cur/prev were bounds-checked against the heap window above.
            let next = unsafe { *p.add(1) };

            // Candidates: any block that can hold an aligned payload of
            // `size`.  When the block's own payload is not aligned, the
            // payload is carved INSIDE it and the leading remainder stays a
            // free block in place (2026-11-14) — so it must be able to host
            // a header plus the free-list links, hence the step past any
            // remainder smaller than that.  Before this, a misaligned block
            // was skipped outright: freed NPU staging buffers could not be
            // reused by the next model's page-aligned buffers and every
            // model switch ate fresh bump tail until staging OOMed (board).
            let lead = aligned_lead(cur, align);
            if let Some(lead) = lead {
                if lead <= blk_size && blk_size - lead >= size && blk_size < best_size {
                    best_prev = prev;
                    best_cur = cur;
                    best_size = blk_size;
                    best_lead = lead;
                    // Exact fit — stop early.
                    if lead == 0 && blk_size == size {
                        break;
                    }
                }
            }

            // Safety: free-list walk under the allocator spin-lock with IRQ mask; cur/prev were bounds-checked against the heap window above.
            prev = unsafe { p.add(1) };
            cur = next;
        }

        if best_cur != 0 {
            let bp = best_cur as *mut usize;
            // Safety: free-list walk under the allocator spin-lock with IRQ mask; cur/prev were bounds-checked against the heap window above.
            let next_after = unsafe { *bp.add(1) };
            // The link slot that must point at whatever replaces the chosen
            // block in the ADDRESS-ORDERED list: the predecessor's `next`
            // (or the list head) when the whole block is taken, the leading
            // remainder's `next` when the payload is carved inside it.
            let mut link: *mut usize = best_prev;
            // The payload handed out and the bytes available from it to the
            // end of the chosen block.
            let payload = best_cur + best_lead;
            let avail = best_size - best_lead;
            if best_lead != 0 {
                // Leading remainder stays free, in place, shrunk to end just
                // before the new block's header.
                let lead_size = best_lead - HDR;
                // Safety: block header/overlay writes within the free block this allocator owns, under the spin-lock with IRQ mask; `best_lead >= HDR + MIN_FREE_PAYLOAD` (aligned_lead).
                unsafe {
                    *bp = lead_size;
                    *((best_cur - HDR) as *mut usize) = lead_size;
                    link = bp.add(1);
                }
            }

            // ── splitting ─────────────────────────────────────────────────
            // If the chosen block is much larger than needed, carve a tail
            // free block from the leftover.  Tail must be at least
            // `HDR + MIN_FREE_PAYLOAD` so it can host its own header + a
            // future free-list link.  The tail takes the chosen block's
            // place in the list (it sorts exactly where the block did), so
            // the list stays address-ordered — the old push-to-head broke
            // the ordering `dealloc` relies on to find merge neighbours.
            let leftover = avail - size;
            let (final_size, successor) = if leftover >= HDR + MIN_FREE_PAYLOAD {
                let tail_payload = payload + size + HDR;
                let tail_payload_size = leftover - HDR;
                // Write tail header.
                let tail_hdr = (tail_payload - HDR) as *mut usize;
                // Safety: block header write within a block this allocator owns, under the spin-lock with IRQ mask (see dealloc/alloc contract).
                unsafe {
                    *tail_hdr = tail_payload_size;
                    // Free block: no owner (word 1 is only read on dealloc of
                    // a LIVE block, and alloc re-stamps it on reuse).
                    *tail_hdr.add(1) = OWNER_UNATTRIBUTED as usize;
                    // Free-list overlay (size copy + next).
                    let tp = tail_payload as *mut usize;
                    *tp = tail_payload_size;
                    *tp.add(1) = next_after;
                }
                (size, tail_payload)
            } else {
                (avail, next_after)
            };
            if link.is_null() {
                self.free_head.store(successor, Ordering::Relaxed);
            } else {
                // Safety: `link` is the `next` field of a bounds-checked free node (the predecessor or the leading remainder), under the spin-lock.
                unsafe { *link = successor };
            }
            // This block's header: the size it now owns.
            // Safety: block header write within a block this allocator owns, under the spin-lock with IRQ mask (see dealloc/alloc contract).
            unsafe { *((payload - HDR) as *mut usize) = final_size };
            let best_cur = payload;

            self.bytes_allocated
                .fetch_add(final_size as u64, Ordering::Relaxed);
            self.alloc_count.fetch_add(1, Ordering::Relaxed);
            // Owner tag into header word 1 (the recycled block may still
            // carry the previous owner's tag — always overwrite).
            let owner = current_owner();
            unsafe {
                // Safety: `best_cur` is the payload of a block this allocator
                // just detached with HDR header bytes before it, so the tag
                // word is in-bounds writable heap.
                *((best_cur - HDR) as *mut usize).add(1) = owner as usize;
            }
            OWNER_IN_USE[owner_bucket_of(owner as usize)]
                .fetch_add(final_size as u64, Ordering::Relaxed);
            self.release(daif);
            self.report_pressure();
            return best_cur as *mut u8;
        }

        // ── bump allocation ───────────────────────────────────────────────────
        let bump = self.bump.load(Ordering::Relaxed);
        // Place payload so there are HDR bytes before it for the header.
        let mut payload = align_up(bump + HDR, align);
        // Alignment gap between the bump pointer and this block's header.
        // Left as dead bytes it can never be reused AND it stops the blocks
        // on either side from merging once both are free (2026-11-14).  For
        // coarse alignments make it big enough to be a free block of its
        // own (stepping one alignment unit when it is too small); fine
        // alignments (< 64) keep the historic few dead bytes — a free-list
        // node per small allocation would cost more than it returns.
        let mut gap = payload - HDR - bump;
        if align >= 64 && gap != 0 && gap < HDR + MIN_FREE_PAYLOAD {
            if let Some(stepped) = payload.checked_add(align) {
                payload = stepped;
                gap += align;
            }
        }
        let Some(new_end) = payload.checked_add(size) else {
            let end = self.end.load(Ordering::Relaxed);
            self.release(daif);
            self.record_oom(size, align, bump, end);
            return core::ptr::null_mut();
        };
        let end_v = self.end.load(Ordering::Relaxed);
        if new_end > end_v {
            self.release(daif);
            self.record_oom(size, align, bump, end_v);
            return core::ptr::null_mut();
        }
        self.bump.store(new_end, Ordering::Relaxed);
        if align >= 64 && gap >= HDR + MIN_FREE_PAYLOAD {
            // Safety: [bump, bump + gap) is untouched tail this allocator
            // just claimed, under the spin-lock with IRQ mask.
            unsafe { self.free_gap_at_top(bump, gap) };
        }
        // Track high-water mark.
        let prev_hw = self.bump_high_water.load(Ordering::Relaxed);
        if new_end > prev_hw {
            self.bump_high_water.store(new_end, Ordering::Relaxed);
        }

        // Write header immediately before payload.  payload - HDR is at least
        // usize-aligned because payload is `align`-aligned (align >= size_of::<usize>())
        // and HDR is a multiple of size_of::<usize>().
        let hdr = (payload - HDR) as *mut usize;
        let owner = current_owner();
        // Safety: block header write within a block this allocator owns, under the spin-lock with IRQ mask (see dealloc/alloc contract).
        unsafe {
            *hdr = size;
            *hdr.add(1) = owner as usize;
        }

        self.bytes_allocated
            .fetch_add(size as u64, Ordering::Relaxed);
        self.alloc_count.fetch_add(1, Ordering::Relaxed);
        OWNER_IN_USE[owner_bucket_of(owner as usize)].fetch_add(size as u64, Ordering::Relaxed);
        self.release(daif);
        self.report_pressure();
        payload as *mut u8
    }

    // Safety: ptr was returned by alloc() and is non-null; the 16-byte header immediately before ptr was written by alloc() and remains valid until this dealloc() call; the spin-lock with IRQ-mask serialises concurrent free-list mutations.
    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        if ptr.is_null() {
            return;
        }
        let addr = ptr as usize;
        let heap_start = self.heap_start.load(Ordering::Acquire);
        // A header must lie inside this heap before it is read (2026-12-29).
        if addr < heap_start.saturating_add(HDR)
            || addr >= self.end.load(Ordering::Acquire)
            || !addr.is_multiple_of(core::mem::size_of::<usize>())
        {
            self.record_bad_free(addr);
            return;
        }

        let daif = self.acquire();

        // Recover block size from header placed during allocation.
        // Safety: the header word at ptr - HDR is inside this heap (checked above); for a live block it was written by alloc().
        let mut size = unsafe { *((addr - HDR) as *const usize) };
        // Bytes this call actually returns, captured BEFORE the successor
        // merge folds an already-free neighbour (and its header) into `size`.
        // Adding the merged size double-counted the neighbour — freeing two
        // adjacent 64-B blocks in reverse order recorded 208 B freed vs 128 B
        // allocated — so bytes_in_use / heap_pressure_percent under-reported
        // heap use and resource::admit_inputs over-estimated free heap
        // (2026-09-29, found by the first real-module test, CI gap plan Task 11).
        let freed_payload = size;

        // ── Address-ordered insertion with bidirectional coalescing ───────
        // Walk the free list (sorted by address) to find the insertion point,
        // then merge with the predecessor and/or successor if they are
        // physically adjacent.  This prevents unbounded free-list growth from
        // repeated alloc/dealloc cycles of varying sizes.

        let mut prev_next_ptr: *mut usize = core::ptr::null_mut(); // → 'next' field of predecessor
                                                                   // The link slot that points AT the predecessor (null = `free_head`);
                                                                   // needed to unlink a predecessor-merged block for tail reclamation.
        let mut pred_link: *mut usize = core::ptr::null_mut();
        let mut walk_clean = true;
        let mut cur = self.free_head.load(Ordering::Relaxed);

        let heap_start2 = self.heap_start.load(Ordering::Relaxed);
        let heap_end2 = self.end.load(Ordering::Relaxed);
        while cur != 0 && cur < addr {
            if cur < heap_start2 || cur.saturating_add(HDR) > heap_end2 {
                walk_clean = false;
                break; // corrupt — stop walk
            }
            let p = cur as *mut usize;
            pred_link = prev_next_ptr;
            // Safety: free-list walk under the allocator spin-lock with IRQ mask; cur/prev were bounds-checked against the heap window above.
            prev_next_ptr = unsafe { p.add(1) };
            // Safety: free-list walk under the allocator spin-lock with IRQ mask; cur/prev were bounds-checked against the heap window above.
            cur = unsafe { *p.add(1) };
        }

        // `cur` is the successor (first free block with address > addr), or 0.
        let mut next = cur;

        // Safety: lock held; the predecessor slot was bounds-checked by the walk above.
        if !unsafe {
            self.may_be_live(addr, size, prev_next_ptr, if walk_clean { next } else { 0 })
        } {
            self.release(daif);
            self.record_bad_free(addr);
            return;
        }

        // Owner attribution: the tag in header word 1 was written by alloc,
        // so a free from any context (other task, IRQ, other core) debits
        // the ORIGINAL owner's bucket, not the freer's.
        // Safety: header of the live block validated above.
        let owner_tag = unsafe { *((addr - HDR) as *const usize).add(1) };
        owner_debit(owner_tag, freed_payload);

        // Try merge with successor.
        if next != 0 && addr + size + HDR == next {
            // Safety: free-list walk under the allocator spin-lock with IRQ mask; cur/prev were bounds-checked against the heap window above.
            let succ_size = unsafe { *(next as *const usize) };
            // Safety: free-list walk under the allocator spin-lock with IRQ mask; cur/prev were bounds-checked against the heap window above.
            let succ_next = unsafe { *((next as *mut usize).add(1)) };
            size += HDR + succ_size;
            next = succ_next;
        }

        // Write freed block metadata.
        let p = addr as *mut usize;
        // Safety: block header write within a block this allocator owns, under the spin-lock with IRQ mask (see dealloc/alloc contract).
        unsafe {
            *p = size;
            *p.add(1) = next;
            // Update header so future dealloc reads the correct merged size.
            *((addr - HDR) as *mut usize) = size;
        }

        // Link from predecessor (or set as new head).
        if prev_next_ptr.is_null() {
            self.free_head.store(addr, Ordering::Relaxed);
        } else {
            // Safety: free-list walk under the allocator spin-lock with IRQ mask; cur/prev were bounds-checked against the heap window above.
            unsafe { *prev_next_ptr = addr };
        }

        // The (possibly merged) block this free produced, and the link slot
        // that points at it (null = `free_head`).
        let mut final_addr = addr;
        let mut final_size = size;
        let mut final_link = prev_next_ptr;

        // Try merge with predecessor.
        if !prev_next_ptr.is_null() {
            let prev_addr = (prev_next_ptr as usize) - core::mem::size_of::<usize>();
            // Safety: free-list walk under the allocator spin-lock with IRQ mask; cur/prev were bounds-checked against the heap window above.
            let prev_size = unsafe { *(prev_addr as *const usize) };
            if prev_addr + prev_size + HDR == addr {
                let merged = prev_size + HDR + size;
                // Safety: block header write within a block this allocator owns, under the spin-lock with IRQ mask (see dealloc/alloc contract).
                unsafe {
                    *(prev_addr as *mut usize) = merged;
                    *((prev_addr as *mut usize).add(1)) = next;
                    *((prev_addr - HDR) as *mut usize) = merged;
                }
                final_addr = prev_addr;
                final_size = merged;
                final_link = pred_link;
            }
        }

        self.bytes_freed
            .fetch_add(freed_payload as u64, Ordering::Relaxed);
        let frees = self.free_count.fetch_add(1, Ordering::Relaxed) + 1;

        // ── Bump-tail reclamation (opt-in, see `reclaim_tail`) ────────────
        if self.reclaim_tail.load(Ordering::Acquire) {
            if self.alloc_count.load(Ordering::Relaxed) == frees {
                // That was the LAST live block (both counters only move
                // under this lock, one step per successful alloc/free):
                // nothing in the window is owned by anyone, so return it to
                // pristine.  This also erases alignment-padding gaps that
                // address-adjacent coalescing can never bridge.
                self.free_head.store(0, Ordering::Relaxed);
                self.bump
                    .store(self.heap_start.load(Ordering::Relaxed), Ordering::Relaxed);
            } else if walk_clean
                && next == 0
                && final_addr + final_size == self.bump.load(Ordering::Relaxed)
            {
                // The block is the topmost thing below the bump pointer:
                // unlink it and retreat the bump to its header, so the
                // space rejoins the untouched tail as ONE region.
                if final_link.is_null() {
                    self.free_head.store(0, Ordering::Relaxed);
                } else {
                    // Safety: `final_link` is the `next` field of a
                    // bounds-checked free node visited by the walk above,
                    // still under the allocator spin-lock.
                    unsafe { *final_link = 0 };
                }
                self.bump.store(final_addr - HDR, Ordering::Relaxed);
            }
        }
        self.release(daif);
        // dealloc may push us back below the low-water mark — re-arm latch.
        let _ = self.maybe_take_pressure_event();
        let _ = self.maybe_take_warn_event();
    }

    // Safety: `ptr` is a live block of this heap (GlobalAlloc contract); a refused resize leaves it untouched and moves it with alloc + copy + dealloc.
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // Safety: forwarded contract.
        if unsafe { self.resize_in_place(ptr, new_size) } {
            return ptr;
        }
        // Safety: `new_size` is non-zero and valid for `layout.align()` (contract).
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        // Safety: fresh allocation, then a copy between disjoint live blocks.
        unsafe {
            let new = <Self as GlobalAlloc>::alloc(self, new_layout);
            if !new.is_null() {
                core::ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
                <Self as GlobalAlloc>::dealloc(self, ptr, layout);
            }
            new
        }
    }
}

/// Debit `bytes` from the owner bucket `tag`.  Saturating: a corrupt tag or
/// size must not underflow the counter into u64 space.
fn owner_debit(tag: usize, bytes: usize) {
    let _ =
        OWNER_IN_USE[owner_bucket_of(tag)].fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
            Some(v.saturating_sub(bytes as u64))
        });
}

/// Emit the heap-pressure audit event.  Called from outside the allocator
/// spinlock (the audit subsystem takes its own lock; nesting it under the
/// allocator's lock would risk priority inversion).  It printed a UART line
/// until 2026-12-14; the console line is `emit_pressure_warning` now.
#[cold]
#[inline(never)]
fn emit_pressure_event(pct: u8) {
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::ConfigChange,
        "memory_pressure",
        crate::kernel::audit::AuditResult::Failure,
        u32::from(pct),
    );
}

/// The heap warning, once per episode at `pressure_warn_pct`.  LOG ONLY
/// since 2026-12-14 (owner request, same day it was added): it goes to
/// `/var/log/console.log` through the console tee and is never printed -
/// the operator sees heap use at login (`login_line`) and with `mem warn`.
/// Formatted on the stack: this runs on the allocation path, so it must
/// not allocate.  Outside the allocator spinlock, like the audit event.
#[cold]
#[inline(never)]
fn emit_pressure_warning(pct: u8) {
    struct Line {
        buf: [u8; 80],
        len: usize,
    }
    impl core::fmt::Write for Line {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let n = s.len().min(self.buf.len() - self.len);
            self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
            self.len += n;
            Ok(())
        }
    }
    let warn = pressure_warn_pct();
    let mut line = Line {
        buf: [0; 80],
        len: 0,
    };
    let _ = core::fmt::write(
        &mut line,
        format_args!("nexusai-allocator: warning: heap {pct}% used (warning level {warn}%)"),
    );
    // ASCII only, so the bytes are valid UTF-8 at any cut.
    if let Ok(text) = core::str::from_utf8(&line.buf[..line.len]) {
        // Host test crates mount this file without the console log.
        #[cfg(target_os = "none")]
        crate::kernel::console_log::tee_line(text);
        #[cfg(not(target_os = "none"))]
        let _ = text;
    }
}

/// Low-DRAM heap: the DMA-visible, u32-addressable region every device
/// master (NPU regcmd/weights, VOP2 scanout, RGA, RKVDEC) can reach.
pub static BOOT_ALLOCATOR: LinkedListAllocator = LinkedListAllocator::new();

/// High-DRAM model region (rk3588 16-GB boards): backs resident LLM packs
/// and other large CPU-only buffers.  Uninitialised (and therefore inert)
/// everywhere else — see `main.rs` boot init + `vm.rs` for the 1-GiB L1
/// block mapping.  NOT DMA-visible: PAs here exceed 32 bits.
pub static MODEL_HEAP: LinkedListAllocator = LinkedListAllocator::new();

/// Allocations at or above this size route to `MODEL_HEAP` first.  Chosen
/// so every DMA consumer stays in low DRAM — NPU weight staging peaks at
/// ~98 MiB/tensor and the 4K GUI framebuffer (VOP2 direct scanout) is
/// ~33 MiB — while model packs (≥ ~650 MiB) and multi-hundred-MiB KV/work
/// buffers go high.  A buffer that MUST be device-visible should be
/// allocated via an explicit DMA path (e.g. `rknpu::mem::alloc_coherent`,
/// which double-checks PA ≤ `u32::MAX`), never by relying on this threshold.
pub const MODEL_REGION_MIN_BYTES: usize = 128 * 1024 * 1024;

/// Global allocator: a thin router over the two regions.  Big allocations
/// prefer the high-DRAM `MODEL_HEAP` (when initialised) and fall back to
/// the low heap; everything else goes low.  `dealloc` routes by address.
pub struct DualHeap;

// Safety: both inner allocators are `Sync` (atomics + spin-lock); routing
// adds no shared mutable state.
unsafe impl GlobalAlloc for DualHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() >= MODEL_REGION_MIN_BYTES && MODEL_HEAP.is_initialized() {
            // Safety: forwarded layout; MODEL_HEAP owns a disjoint region.
            let p = unsafe { <LinkedListAllocator as GlobalAlloc>::alloc(&MODEL_HEAP, layout) };
            if !p.is_null() {
                return p;
            }
            // Model region exhausted (quiet) — fall back to the low heap.
        }
        // Safety: forwarded layout.
        unsafe { <LinkedListAllocator as GlobalAlloc>::alloc(&BOOT_ALLOCATOR, layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if MODEL_HEAP.contains(ptr as usize) {
            // Safety: ptr was produced by MODEL_HEAP (regions are disjoint).
            unsafe { <LinkedListAllocator as GlobalAlloc>::dealloc(&MODEL_HEAP, ptr, layout) }
        } else {
            // Safety: ptr was produced by BOOT_ALLOCATOR.
            unsafe { <LinkedListAllocator as GlobalAlloc>::dealloc(&BOOT_ALLOCATOR, ptr, layout) }
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // In place first, in the heap that owns the block.  A low block that
        // grows past the routing threshold moves to the model heap instead.
        let owner = if MODEL_HEAP.contains(ptr as usize) {
            Some(&MODEL_HEAP)
        } else if new_size < MODEL_REGION_MIN_BYTES || !MODEL_HEAP.is_initialized() {
            Some(&BOOT_ALLOCATOR)
        } else {
            None
        };
        // Safety: `ptr` is a live block of the heap chosen by its address.
        if owner.is_some_and(|h| unsafe { h.resize_in_place(ptr, new_size) }) {
            return ptr;
        }
        // Safety: `new_size` is non-zero and valid for `layout.align()` (contract).
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        // Safety: routed allocation, copy between disjoint blocks, routed free.
        unsafe {
            let new = self.alloc(new_layout);
            if !new.is_null() {
                core::ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
                self.dealloc(ptr, layout);
            }
            new
        }
    }
}

// Only the bare-metal image installs DualHeap as the global allocator
// (2026-09-29, CI gap plan Task 11): host builds — the never-executed host
// stub of the kernel bin and tests/real_modules.rs, which mounts this file —
// keep the system allocator so the real LinkedListAllocator can be tested.
#[cfg_attr(target_os = "none", global_allocator)]
pub static GLOBAL_HEAP: DualHeap = DualHeap;

/// Convenience: snapshot global (low-DRAM) heap counters.
pub fn heap_stats() -> HeapStats {
    BOOT_ALLOCATOR.stats()
}

/// Snapshot the high-DRAM model-region counters (all-zero when the region
/// is not initialised on this board).
pub fn model_heap_stats() -> HeapStats {
    MODEL_HEAP.stats()
}

/// Best-effort heap pressure percentage using the allocator's current
/// in-use accounting against the configured heap span.
pub fn heap_pressure_percent() -> u8 {
    let stats = heap_stats();
    let total = stats.heap_end.saturating_sub(stats.heap_start) as u64;
    if total == 0 {
        return 0;
    }
    let in_use = stats.bytes_allocated.saturating_sub(stats.bytes_freed);
    ((in_use.saturating_mul(100) / total) as u8).min(100)
}

/// Free block an outbound HTTPS request must find on a heap past the
/// high-water threshold: its response cap, held up to three times while the
/// buffer grows and the body is copied out, plus as much again for the TLS
/// session.  64 MiB at the client's 16 MiB cap, 4 MiB for a web search.
pub const fn https_room(max_response: usize) -> usize {
    max_response.saturating_mul(4)
}

/// The HTTPS back-off rule, kept pure for the host tests: `true` = refuse.
///
/// Until 2026-12-28 the percentage decided alone.  A resident model fills
/// the low heap on purpose (NPU staging stops at 384 MiB free), so on the
/// 5 Plus every HTTPS request was refused at 85 % with 414 MiB free.  The
/// percentage still comes first: a small heap below it is never refused for
/// being smaller than the room.
pub const fn https_room_low(pct: u8, largest_block: usize, max_response: usize) -> bool {
    pct as u64 >= PRESSURE_HIGH_PCT && largest_block < https_room(max_response)
}

/// `https_room_low` for the main heap.  The block survey (allocator lock)
/// is taken only past the threshold.
pub fn https_heap_low(max_response: usize) -> bool {
    heap_pressure_high()
        && https_room_low(
            heap_pressure_percent(),
            BOOT_ALLOCATOR.largest_allocatable(),
            max_response,
        )
}

/// Returns true once heap usage reaches the allocator's high-water threshold.
pub fn heap_pressure_high() -> bool {
    u64::from(heap_pressure_percent()) >= PRESSURE_HIGH_PCT
}
