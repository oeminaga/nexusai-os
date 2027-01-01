use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::arch::aarch64;
use crate::kernel::memory;

/// A node in the free-list overlay.
///
/// When a frame is freed we write a `FreeNode` at the start of the physical
/// frame (it's unused memory anyway) and link it into the free list.  The
/// free list is kept sorted by address so multi-frame allocations can reuse
/// adjacent freed singletons.
#[repr(C)]
struct FreeNode {
    /// Next free node, or null.  Also serves as the linked-list link.
    next: usize,
}

/// Counter snapshot returned by [`FrameAllocator::stats`].
#[derive(Copy, Clone, Debug, Default)]
pub struct FrameStats {
    /// Cumulative frames handed out by `alloc_frame*`.
    pub frames_allocated: u64,
    /// Cumulative frames returned via `free_frame*`.
    pub frames_freed: u64,
    /// Number of OOM events (a request that couldn't be satisfied).
    pub oom_count: u64,
    /// Highest bump-pointer value observed.
    pub bump_high_water: usize,
    /// Current length of the free list.
    pub free_list_len: usize,
    /// Frame region start.
    pub region_start: usize,
    /// Frame region end (exclusive).
    pub region_end: usize,
    /// Bump pointer (next bump-allocation address).
    pub bump_ptr: usize,
}

/// Frame-allocator pressure thresholds (frames in use as a fraction of total
/// region capacity).  Same hysteresis rule as the heap allocator.
const FRAME_PRESSURE_HIGH_PCT: u64 = 80;
const FRAME_PRESSURE_LOW_PCT: u64 = 70;

pub struct FrameAllocator {
    next: AtomicUsize,
    end: AtomicUsize,
    /// Address-sorted free-list head (lowest physical address first).
    /// Address `0` means the list is empty.
    free_head: AtomicUsize,
    /// Spinlock protecting the free list and the bump pointer.
    ///
    /// A plain Treiber-stack CAS is insufficient here because the frame
    /// address is reused as the node itself: after a frame is popped and
    /// handed out (zeroed), a concurrent free of the *same* address creates
    /// an ABA scenario where a stale `next` is embedded in freshly written
    /// memory.  A lock eliminates the race without 128-bit atomics.
    lock: AtomicBool,
    // Accounting (best-effort, updated under the lock).
    frames_allocated: AtomicU64,
    frames_freed: AtomicU64,
    oom_count: AtomicU64,
    bump_high_water: AtomicUsize,
    free_list_len: AtomicUsize,
    region_start: AtomicUsize,
    pressure_latched: AtomicBool,
    oom_audit_emitted: AtomicBool,
    /// Pages are taken from the TOP of the region downwards
    /// (`page-pool-resize` builds, 2026-12-31).  The part no page was ever
    /// taken from then lies next to the heap, which ends where this region
    /// starts, and [`FrameAllocator::give_low`] can hand it over.
    top_down: AtomicBool,
}

impl FrameAllocator {
    pub const fn new() -> Self {
        Self {
            next: AtomicUsize::new(0),
            end: AtomicUsize::new(0),
            free_head: AtomicUsize::new(0),
            lock: AtomicBool::new(false),
            frames_allocated: AtomicU64::new(0),
            frames_freed: AtomicU64::new(0),
            oom_count: AtomicU64::new(0),
            bump_high_water: AtomicUsize::new(0),
            free_list_len: AtomicUsize::new(0),
            region_start: AtomicUsize::new(0),
            pressure_latched: AtomicBool::new(false),
            oom_audit_emitted: AtomicBool::new(false),
            top_down: AtomicBool::new(false),
        }
    }

    /// Returns Some(percent) once when the in-use ratio crosses
    /// `FRAME_PRESSURE_HIGH_PCT`, then re-arms only after dropping below
    /// `FRAME_PRESSURE_LOW_PCT`.  Caller must invoke this *outside* the lock.
    fn maybe_take_pressure_event(&self) -> Option<u8> {
        let region_bytes = self
            .end
            .load(Ordering::Relaxed)
            .saturating_sub(self.region_start.load(Ordering::Relaxed));
        let total_frames = (region_bytes / memory::PAGE_SIZE_4K) as u64;
        if total_frames == 0 {
            return None;
        }
        let in_use = self.frames_in_use();
        let pct = (in_use.saturating_mul(100) / total_frames) as u8;
        let latched = self.pressure_latched.load(Ordering::Acquire);
        if !latched && u64::from(pct) >= FRAME_PRESSURE_HIGH_PCT {
            if self
                .pressure_latched
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(pct);
            }
        } else if latched && u64::from(pct) < FRAME_PRESSURE_LOW_PCT {
            self.pressure_latched.store(false, Ordering::Release);
        }
        None
    }

    #[cold]
    #[inline(never)]
    fn record_oom_audit(&self, count: usize) {
        if !self.oom_audit_emitted.swap(true, Ordering::AcqRel) {
            crate::kernel::audit::audit_log(
                0,
                crate::kernel::audit::AuditAction::ConfigChange,
                "frame_oom",
                crate::kernel::audit::AuditResult::Failure,
                count as u32,
            );
        }
    }

    /// Acquire the spinlock with local IRQs masked.  Returns the prior DAIF.
    #[inline]
    fn acquire(&self) -> u64 {
        let daif = aarch64::save_and_disable_interrupts();
        while self
            .lock
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        daif
    }

    #[inline]
    fn release(&self, daif: u64) {
        self.lock.store(false, Ordering::Release);
        aarch64::restore_daif(daif);
    }

    pub fn init(&self) {
        let range = memory::frame_allocator_range();
        self.init_range(range.start, range.end, cfg!(feature = "page-pool-resize"));
    }

    /// Install `[start, end)`; `top_down` = take pages from the top (see the
    /// field).  Before the first allocation only.
    pub fn init_range(&self, start: usize, end: usize, top_down: bool) {
        let first = if top_down { end } else { start };
        self.top_down.store(top_down, Ordering::Release);
        self.next.store(first, Ordering::Release);
        self.end.store(end, Ordering::Release);
        self.region_start.store(start, Ordering::Release);
        self.bump_high_water.store(first, Ordering::Release);
    }

    pub fn is_top_down(&self) -> bool {
        self.top_down.load(Ordering::Relaxed)
    }

    /// Bytes next to the region's start that no page was ever taken from;
    /// 0 unless the region fills from the top.
    pub fn untouched_low(&self) -> usize {
        if !self.is_top_down() {
            return 0;
        }
        self.next
            .load(Ordering::Relaxed)
            .saturating_sub(self.region_start.load(Ordering::Relaxed))
    }

    /// Give the lowest `bytes` of the region away (to the heap, which ends
    /// there).  Only the part no page was ever taken from can go: every page
    /// in use and every page on the free list lies at or above the bump
    /// pointer.  Returns the new region start; `None` = nothing changed.
    pub fn give_low(&self, bytes: usize) -> Option<usize> {
        if bytes == 0 || bytes & (memory::PAGE_SIZE_4K - 1) != 0 || !self.is_top_down() {
            return None;
        }
        let daif = self.acquire();
        let start = self.region_start.load(Ordering::Relaxed);
        let new_start = start
            .checked_add(bytes)
            .filter(|&s| s <= self.next.load(Ordering::Relaxed));
        if let Some(s) = new_start {
            self.region_start.store(s, Ordering::Relaxed);
        }
        self.release(daif);
        new_start
    }

    pub fn stats(&self) -> FrameStats {
        FrameStats {
            frames_allocated: self.frames_allocated.load(Ordering::Relaxed),
            frames_freed: self.frames_freed.load(Ordering::Relaxed),
            oom_count: self.oom_count.load(Ordering::Relaxed),
            bump_high_water: self.bump_high_water.load(Ordering::Relaxed),
            free_list_len: self.free_list_len.load(Ordering::Relaxed),
            region_start: self.region_start.load(Ordering::Relaxed),
            region_end: self.end.load(Ordering::Relaxed),
            bump_ptr: self.next.load(Ordering::Relaxed),
        }
    }

    /// Frames currently in use (best-effort).
    pub fn frames_in_use(&self) -> u64 {
        self.frames_allocated
            .load(Ordering::Relaxed)
            .saturating_sub(self.frames_freed.load(Ordering::Relaxed))
    }

    pub fn alloc_frame(&self) -> Option<usize> {
        let daif = self.acquire();

        // Try the free list first.
        let head = self.free_head.load(Ordering::Relaxed);
        if head != 0 {
            // Safety: head is a valid pointer set under the lock.
            let next = unsafe { (*(head as *mut FreeNode)).next };
            self.free_head.store(next, Ordering::Relaxed);
            self.free_list_len.fetch_sub(1, Ordering::Relaxed);
            self.frames_allocated.fetch_add(1, Ordering::Relaxed);
            self.release(daif);
            // Zero the frame before handing it out (defends against info-leak
            // across process boundaries).
            // Safety: head is the frame just popped from the free list under the lock — exclusively ours until handed out; zeroing is the info-leak scrub.
            unsafe {
                core::ptr::write_bytes(head as *mut u8, 0, memory::PAGE_SIZE_4K);
            }
            if let Some(pct) = self.maybe_take_pressure_event() {
                emit_frame_pressure_event(pct);
            }
            return Some(head);
        }

        // Fall through to bump.
        let result = self.bump_alloc_locked(1);
        self.release(daif);
        if result.is_none() {
            self.record_oom_audit(1);
        } else if let Some(pct) = self.maybe_take_pressure_event() {
            emit_frame_pressure_event(pct);
        }
        result
    }

    pub fn alloc_frames(&self, count: usize) -> Option<usize> {
        if count == 0 {
            return None;
        }
        if count == 1 {
            return self.alloc_frame();
        }

        let daif = self.acquire();

        // Try to satisfy from sorted free list: scan for `count` consecutive
        // 4 KiB-aligned addresses.  This is the recovery path for systems
        // that have exited many processes; without it, multi-frame requests
        // can only succeed against the bump area which never shrinks.
        if let Some(addr) = self.find_consecutive_locked(count) {
            self.frames_allocated
                .fetch_add(count as u64, Ordering::Relaxed);
            self.release(daif);
            // Zero the run before handing it out.
            // Safety: addr..addr+count pages came from the free-list run found under the lock; zeroing is the handout scrub.
            unsafe {
                core::ptr::write_bytes(addr as *mut u8, 0, count * memory::PAGE_SIZE_4K);
            }
            if let Some(pct) = self.maybe_take_pressure_event() {
                emit_frame_pressure_event(pct);
            }
            return Some(addr);
        }

        let result = self.bump_alloc_locked(count);
        self.release(daif);
        if result.is_none() {
            self.record_oom_audit(count);
        } else if let Some(pct) = self.maybe_take_pressure_event() {
            emit_frame_pressure_event(pct);
        }
        result
    }

    /// Bump-allocate `count` frames.  Caller must hold the lock.
    fn bump_alloc_locked(&self, count: usize) -> Option<usize> {
        let bytes = count.checked_mul(memory::PAGE_SIZE_4K)?;
        let current = self.next.load(Ordering::Relaxed);
        if self.top_down.load(Ordering::Relaxed) {
            let Some(low) = current
                .checked_sub(bytes)
                .filter(|&l| l >= self.region_start.load(Ordering::Relaxed))
            else {
                self.oom_count.fetch_add(1, Ordering::Relaxed);
                return None;
            };
            self.next.store(low, Ordering::Relaxed);
            // Top-down the mark is the LOWEST address reached.
            if low < self.bump_high_water.load(Ordering::Relaxed) {
                self.bump_high_water.store(low, Ordering::Relaxed);
            }
            self.frames_allocated
                .fetch_add(count as u64, Ordering::Relaxed);
            return Some(low);
        }
        let next = current.checked_add(bytes)?;
        if next > self.end.load(Ordering::Relaxed) {
            self.oom_count.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        self.next.store(next, Ordering::Relaxed);
        if next > self.bump_high_water.load(Ordering::Relaxed) {
            self.bump_high_water.store(next, Ordering::Relaxed);
        }
        self.frames_allocated
            .fetch_add(count as u64, Ordering::Relaxed);
        Some(current)
    }

    /// Walk the address-sorted free list looking for `count` consecutive
    /// 4 KiB-aligned frame addresses.  Returns the start of the run on
    /// success and unlinks all `count` nodes.  Caller must hold the lock.
    fn find_consecutive_locked(&self, count: usize) -> Option<usize> {
        if count < 2 {
            return None;
        }
        let mut prev_link: *mut usize = self.free_head.as_ptr(); // pretend &free_head is a 'next' field
        let mut cur = self.free_head.load(Ordering::Relaxed);

        while cur != 0 {
            // Walk forward from `cur`, counting consecutive frames.
            let mut run_end = cur;
            let mut run_count = 1usize;
            // Safety: `cur` came from the free list, which only stores
            // valid frame-aligned addresses; `as *mut FreeNode` reads the
            // single `next` word at the start of the frame.
            let mut node_next = unsafe { (*(cur as *mut FreeNode)).next };
            while run_count < count && node_next != 0 && node_next == run_end + memory::PAGE_SIZE_4K
            {
                run_end = node_next;
                // Safety: node_next came from the free list (valid frame-aligned node); reads its link word.
                node_next = unsafe { (*(node_next as *mut FreeNode)).next };
                run_count += 1;
            }
            if run_count >= count {
                // Splice out the run [cur .. run_end] inclusive — link
                // prev_link directly to whatever followed run_end.
                // Safety: prev_link names the live link field from the walk above, under the lock.
                unsafe { *prev_link = node_next };
                self.free_list_len.fetch_sub(count, Ordering::Relaxed);
                return Some(cur);
            }
            // Advance.  `prev_link` points at the `next` field that links
            // *to* `cur`; for the next iteration, we want it to point at
            // the `next` field of `cur` (so re-linking past the next
            // candidate works).
            // Safety: cur is a valid free-list node.
            prev_link = unsafe { &raw mut (*(cur as *mut FreeNode)).next };
            cur = unsafe { (*(cur as *mut FreeNode)).next };
        }
        None
    }

    /// Free a single 4 KiB frame, inserting it into the address-sorted
    /// free list.
    ///
    /// # Safety
    ///
    /// The caller must ensure `addr` was previously returned by
    /// `alloc_frame*` and is page-aligned.  Double-free is undefined
    /// behaviour but is detected best-effort: if `addr` is already on
    /// the list, the duplicate insertion is silently dropped.
    pub unsafe fn free_frame(&self, addr: usize) {
        if addr == 0 || addr & (memory::PAGE_SIZE_4K - 1) != 0 {
            return;
        }
        let region_start = self.region_start.load(Ordering::Relaxed);
        let region_end = self.end.load(Ordering::Relaxed);
        if addr < region_start || addr >= region_end {
            return; // outside frame region — defensive
        }

        let daif = self.acquire();

        // Walk to the insertion point (sorted by address).  Detect duplicates.
        let mut prev_link: *mut usize = self.free_head.as_ptr();
        let mut cur = self.free_head.load(Ordering::Relaxed);
        while cur != 0 && cur < addr {
            // Safety: cur is a valid free-list node held under the lock.
            unsafe {
                prev_link = &raw mut (*(cur as *mut FreeNode)).next;
                cur = (*(cur as *mut FreeNode)).next;
            }
        }
        if cur == addr {
            // Already on the free list — silent double-free guard.
            self.release(daif);
            return;
        }
        // Insert.
        // Safety: addr is a frame being freed (fn contract — owned by the
        // caller until now), so its first words can host the FreeNode link;
        // prev_link names a live link field from the walk above. Both under
        // the allocator lock.
        unsafe {
            let node = addr as *mut FreeNode;
            (*node).next = cur;
            *prev_link = addr;
        }
        self.free_list_len.fetch_add(1, Ordering::Relaxed);
        self.frames_freed.fetch_add(1, Ordering::Relaxed);
        self.release(daif);
        // Allow the pressure latch to re-arm on sustained free workloads.
        let _ = self.maybe_take_pressure_event();
    }

    /// Free a contiguous run of `count` frames starting at `addr`.  Equivalent
    /// to N calls to [`free_frame`] but cheaper (one lock acquisition).
    ///
    /// # Safety
    ///
    /// Same contract as [`free_frame`] applied to every frame in the run.
    pub unsafe fn free_frames(&self, addr: usize, count: usize) {
        if count == 0 {
            return;
        }
        // Splice the whole run in with ONE walk (2026-12-09, detection
        // service: freeing three 4K frame buffers - ~24k frames - one
        // sorted insert at a time walked the list once per frame, quadratic,
        // and `detect off` took over a minute under QEMU).  Falls back to
        // the per-frame path (which drops duplicates) when the run is not
        // wholly inside the region or overlaps a frame already on the list.
        let page = memory::PAGE_SIZE_4K;
        let end = count.checked_mul(page).and_then(|b| addr.checked_add(b));
        let region_start = self.region_start.load(Ordering::Relaxed);
        let region_end = self.end.load(Ordering::Relaxed);
        if let Some(end) = end {
            if addr != 0 && addr & (page - 1) == 0 && addr >= region_start && end <= region_end {
                let daif = self.acquire();
                let mut prev_link: *mut usize = self.free_head.as_ptr();
                let mut cur = self.free_head.load(Ordering::Relaxed);
                while cur != 0 && cur < addr {
                    // Safety: cur is a valid free-list node held under the lock.
                    unsafe {
                        prev_link = &raw mut (*(cur as *mut FreeNode)).next;
                        cur = (*(cur as *mut FreeNode)).next;
                    }
                }
                if cur == 0 || cur >= end {
                    // Safety: the run is owned by the caller (fn contract),
                    // so each frame's first word can host its FreeNode link;
                    // prev_link names a live link field from the walk, all
                    // under the allocator lock.  Nodes are linked in address
                    // order, the last one to `cur`, keeping the list sorted.
                    unsafe {
                        for i in 0..count {
                            let node = (addr + i * page) as *mut FreeNode;
                            (*node).next = if i + 1 < count {
                                addr + (i + 1) * page
                            } else {
                                cur
                            };
                        }
                        *prev_link = addr;
                    }
                    self.free_list_len.fetch_add(count, Ordering::Relaxed);
                    self.frames_freed.fetch_add(count as u64, Ordering::Relaxed);
                    self.release(daif);
                    let _ = self.maybe_take_pressure_event();
                    return;
                }
                self.release(daif);
            }
        }
        for i in 0..count {
            // Safety: the fn-level contract applies to every frame in the
            // run (see # Safety above).
            unsafe { self.free_frame(addr + i * memory::PAGE_SIZE_4K) };
        }
    }
}

pub static PAGE_FRAMES: FrameAllocator = FrameAllocator::new();

/// Convenience: snapshot global frame counters.
pub fn frame_stats() -> FrameStats {
    PAGE_FRAMES.stats()
}

/// Emit a frame-pressure audit event + UART log.  Out-of-band relative to
/// the allocator's own spinlock — the audit subsystem and UART driver take
/// their own locks.
#[cold]
#[inline(never)]
fn emit_frame_pressure_event(pct: u8) {
    let mut uart = crate::drivers::uart::Uart::new();
    let _ = core::fmt::write(&mut uart, format_args!("nexusai-frames: pressure {pct}%\n"));
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::ConfigChange,
        "frame_pressure",
        crate::kernel::audit::AuditResult::Failure,
        u32::from(pct),
    );
}
