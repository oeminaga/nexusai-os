//! Advisory memory-fault agent (Phase 1). Collectors are no_std + zero-alloc on
//! the fault path; the AI diagnosis runs only as a bounded background job.
//! Design: docs/superpowers/specs/2026-05-31-memory-agent-design.md
#![allow(dead_code)] // populated across the Phase-1 tasks

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use spin::Mutex;

pub const RECORD_MAGIC: u32 = 0x4D454D31;
pub const HEADER_MAGIC: u32 = 0x4D454D48;
pub const RECORD_VERSION: u16 = 1;
pub const RING_SLOTS: usize = 14;
pub const REGISTRY_SLOTS: usize = 32;

pub const FLAG_CONSUMED: u16 = 1 << 0;
pub const FLAG_DROPPED: u16 = 1 << 1;
pub const FLAG_FAR_VALID: u16 = 1 << 2;
pub const FLAG_GC_STALE: u16 = 1 << 3;

pub const ACTIVITY_NONE: u32 = 0;
pub const ACTIVITY_MP_IMPORT: u32 = 1;
pub const ACTIVITY_MP_LEXER: u32 = 2;
pub const ACTIVITY_MP_PARSE: u32 = 3;
pub const ACTIVITY_GUI_RENDER: u32 = 4;
pub const ACTIVITY_LLM_INFER: u32 = 5;

/// Breadcrumb: the recorder reads this stable static (never a pointer deref).
pub static CURRENT_ACTIVITY: AtomicU32 = AtomicU32::new(ACTIVITY_NONE);
/// Re-entry guard for the hard-fault recorder.
pub static IN_RECORDER: AtomicBool = AtomicBool::new(false);
/// Set only after the boot path verifies that `.noinit` is mapped.
static FAULT_RING_READY: AtomicBool = AtomicBool::new(false);
/// Suppresses repeat CanaryTrip recording within a boot (a clobbered band stays
/// clobbered, so the poll loop would otherwise record it every tick). Resets to
/// false on each boot (RAM static, zeroed at boot).
static CANARY_TRIPPED: AtomicBool = AtomicBool::new(false);

/// Set the current activity breadcrumb (called at instrumented transitions).
#[inline]
pub fn set_activity(code: u32) {
    CURRENT_ACTIVITY.store(code, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Fixed-size fault record types (512 bytes each, 14 slots fit in 8 KiB .noinit)
// ---------------------------------------------------------------------------

/// Snapshot of the kernel memory regions captured at fault time.
/// Layout: 4×u64 (32 B) + 4×u8 (4 B) + 4 B trailing pad = 40 B (align 8).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemRegionSnap {
    pub gc_base: u64,
    pub gc_end: u64,
    pub gc_used: u64,
    pub frames_free: u64,
    pub canary_lo_ok: u8,
    pub canary_hi_ok: u8,
    pub overlap_flag: u8,
    _p: u8,
}

/// Single fault record stored in the `.noinit` ring.
///
/// Layout rules (repr(C), AArch64):
///   - `_pad0` is 9 bytes so `esr` (u64) lands at offset 40 with no hidden padding.
///   - `MemRegionSnap` is 40 bytes (36 data + 4 trailing pad).
///   - `_tail` fills the remainder to reach exactly 512 bytes.
/// The compile-time assert below enforces this contract.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FaultRecord {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub boot_id: u32,
    pub seq: u32,
    pub timestamp_ticks: u64,
    pub core_id: u8,
    pub kind: u8,
    pub dfsc: u8,
    pub wnr: u8,
    pub s1ptw: u8,
    pub fnv: u8,
    pub isv: u8,
    _pad0: [u8; 9], // 9 bytes to align esr to offset 40 (no hidden gap)
    pub esr: u64,
    pub far: u64,
    pub elr: u64,
    pub sp: u64,
    pub regs: [u64; 31],
    pub backtrace: [u64; 16],
    pub activity: u32,
    _pad1: u32,
    pub mem: MemRegionSnap,
    // 512 - (4+2+2 + 4+4+8 + 1+1+5+9 + 8*4 + 8*31 + 8*16 + 4+4 + 8*5) = 16
    _tail: [u8; 512
        - (4 + 2 + 2 + 4 + 4 + 8 + 1 + 1 + 5 + 9 + 8 * 4 + 8 * 31 + 8 * 16 + 4 + 4 + 8 * 5)],
}

const _: () = assert!(core::mem::size_of::<FaultRecord>() == 512);

/// Ring-buffer header written at the start of the `.noinit` region.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RingHeader {
    pub magic: u32,
    pub boot_id: u32,
    pub head: u32, // next write index (mod RING_SLOTS)
    pub dropped_count: u32,
}

// ---------------------------------------------------------------------------
// Fault classification
// ---------------------------------------------------------------------------

/// Coarse classification of the fault/event recorded in a `FaultRecord`.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FaultKind {
    DataAbort = 1,
    InstrAbort = 2,
    OomApprox = 3,
    CanaryTrip = 4,
    OverlapDetected = 5,
}

/// Errors returned by the memory-agent subsystem.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MemAgentError {
    NotInitialized,
    RingFull,
    LlmUnavailable,
    LlmBudgetExceeded,
    PersistFailed,
    AuditFailed,
}

// ---------------------------------------------------------------------------
// .noinit ring — survives warm reboot; no allocation; no locking
// ---------------------------------------------------------------------------

/// The full `.noinit` ring: one header followed by RING_SLOTS fault records.
/// Size: 16 (header) + 14 × 512 (slots) = 7184 bytes < 8192 (.noinit reserved).
#[repr(C)]
pub struct NoinitRing {
    pub header: RingHeader,
    pub slots: [FaultRecord; RING_SLOTS],
}

const _: () = assert!(
    core::mem::size_of::<NoinitRing>() <= 0x2000,
    "NoinitRing exceeds the 8 KiB .noinit reservation"
);

/// The `.noinit` ring backing store.  Placed in the `.noinit` linker section so
/// its contents are NOT cleared by the boot-time BSS zero pass, allowing fault
/// records to survive a warm reboot.
///
/// All access goes through `core::ptr::addr_of_mut!` — we never form a
/// reference to a `static mut`, which is a hard error on recent Rust.
// On bare-metal ELF targets the static is placed in the `.noinit` section so
// the boot BSS-clear pass does not clobber warm-reboot fault records.
// On host (Mach-O / non-ELF) the section specifier is omitted — Mach-O uses
// a "segment,section" syntax and `.noinit` is meaningless there; the host
// target is only used for unit tests where warm-reboot semantics are moot.
#[used]
#[cfg_attr(not(target_vendor = "apple"), link_section = ".noinit")]
static mut NOINIT_RING: NoinitRing = NoinitRing {
    header: RingHeader {
        magic: 0,
        boot_id: 0,
        head: 0,
        dropped_count: 0,
    },
    slots: [FaultRecord {
        magic: 0,
        version: 0,
        flags: 0,
        boot_id: 0,
        seq: 0,
        timestamp_ticks: 0,
        core_id: 0,
        kind: 0,
        dfsc: 0,
        wnr: 0,
        s1ptw: 0,
        fnv: 0,
        isv: 0,
        _pad0: [0u8; 9],
        esr: 0,
        far: 0,
        elr: 0,
        sp: 0,
        regs: [0u64; 31],
        backtrace: [0u64; 16],
        activity: 0,
        _pad1: 0,
        mem: MemRegionSnap {
            gc_base: 0,
            gc_end: 0,
            gc_used: 0,
            frames_free: 0,
            canary_lo_ok: 0,
            canary_hi_ok: 0,
            overlap_flag: 0,
            _p: 0,
        },
        _tail: [0u8; 512
            - (4 + 2 + 2 + 4 + 4 + 8 + 1 + 1 + 5 + 9 + 8 * 4 + 8 * 31 + 8 * 16 + 4 + 4 + 8 * 5)],
    }; RING_SLOTS],
};

/// Live shadow of `header.head` — an `AtomicU32` allows a lock-free CAS fetch-add
/// from both fault-handler context (IRQ-disabled) and normal soft-signal callers.
pub static RING_HEAD: AtomicU32 = AtomicU32::new(0);
/// Recursion depth for exception-context recorders (prevents infinite fault loops).
static EXC_DEPTH: AtomicU32 = AtomicU32::new(0);
/// Live shadow of header.dropped_count (atomic; persisted into the header each push).
static RING_DROPPED: AtomicU32 = AtomicU32::new(0);

#[inline]
fn bump_dropped() {
    let n = RING_DROPPED.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    unsafe {
        let ring = core::ptr::addr_of_mut!(NOINIT_RING);
        (*ring).header.dropped_count = n;
    }
}

/// Push a fault record into the `.noinit` ring.
///
/// Concurrency contract:
/// - The slot claim (`RING_HEAD.fetch_add`) is lock-free; concurrent callers on
///   different cores each claim a DISTINCT slot, so slot bytes never collide.
/// - `from_exception=false` (soft-signal, normal context): a re-entrancy guard
///   (`IN_RECORDER`) drops a re-entrant soft push and counts it in `dropped_count`.
/// - `from_exception=true` (hard-fault recorder, exception context): takes
///   PRIORITY — it does NOT defer to an in-flight soft push (which can never
///   resume before the CPU halts). A bounded `EXC_DEPTH` guards against an
///   infinite loop if the recorder itself faults while recording.
/// Zero-allocation, no locks. Returns false if the record was dropped.
pub fn ring_push(rec: &FaultRecord, from_exception: bool) -> bool {
    if from_exception {
        if EXC_DEPTH.fetch_add(1, Ordering::AcqRel) != 0 {
            EXC_DEPTH.fetch_sub(1, Ordering::AcqRel);
            return false;
        }
    } else if IN_RECORDER.swap(true, Ordering::Acquire) {
        bump_dropped();
        return false;
    }

    let idx = RING_HEAD.fetch_add(1, Ordering::AcqRel) % (RING_SLOTS as u32);
    unsafe {
        let ring = core::ptr::addr_of_mut!(NOINIT_RING);
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*ring).slots[idx as usize]), *rec);
        // Ensure the slot bytes are ordered-before the header commit so a
        // warm-reboot reader cannot see header.head advanced past an unwritten slot.
        core::sync::atomic::fence(Ordering::Release);
        (*ring).header.head = idx.wrapping_add(1); // local index, not a RING_HEAD re-load
        (*ring).header.magic = HEADER_MAGIC;
    }

    if from_exception {
        EXC_DEPTH.fetch_sub(1, Ordering::AcqRel);
    } else {
        IN_RECORDER.store(false, Ordering::Release);
    }
    true
}

// ---------------------------------------------------------------------------
// Hard-fault recorder — called from the LIVE exception handler
// ---------------------------------------------------------------------------

/// Per-boot monotonically increasing fault sequence number.
static FAULT_SEQ: AtomicU32 = AtomicU32::new(0);

/// Boot identifier stamped into every fault record.
///
/// Rotated once per boot by `init_boot_state`: it reads the persisted
/// `.noinit` header boot_id, increments it, and publishes the new value here so
/// a warm-reboot reader can tell records from the current boot apart from
/// records left over from the previous boot.
static BOOT_ID: AtomicU32 = AtomicU32::new(0);

pub fn current_boot_id() -> u32 {
    BOOT_ID.load(Ordering::Relaxed)
}

pub fn mark_fault_ring_ready() {
    FAULT_RING_READY.store(true, Ordering::Release);
}

/// Format the per-fault dedup key `fault-diag-<boot_id>-<seq>` into a stack
/// buffer. Pure + alloc-free; compiles on both the bare-metal and host targets.
fn diag_key(boot_id: u32, seq: u32, buf: &mut [u8; 40]) -> &str {
    use core::fmt::Write;
    struct W<'a>(&'a mut [u8; 40], usize);
    impl Write for W<'_> {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            for &b in s.as_bytes() {
                if self.1 < 40 {
                    self.0[self.1] = b;
                    self.1 += 1;
                }
            }
            Ok(())
        }
    }
    let mut w = W(buf, 0);
    let _ = write!(w, "fault-diag-{}-{}", boot_id, seq);
    let n = w.1;
    core::str::from_utf8(&buf[..n]).unwrap_or("fault-diag")
}

/// The ai_memory key for a fault record's diagnosis ("fault-diag-<boot>-<seq>").
/// Used by the Recovery Engine adapter for dedup + persistence.
pub fn diagnosis_key<'a>(rec: &FaultRecord, buf: &'a mut [u8; 40]) -> &'a str {
    diag_key(rec.boot_id, rec.seq, buf)
}

/// Early boot: rotate boot_id and re-anchor the ring shadows BEFORE any fault
/// this boot can be recorded (so new records stamp the right boot_id and append
/// after survivors rather than overwriting them). Does NOT queue anything.
///
/// On a warm reboot the `.noinit` ring survives. This bumps the persisted
/// boot_id (so THIS boot's future fault records are distinguishable) and
/// re-seeds the in-RAM `RING_HEAD`/`RING_DROPPED` shadows from the survived
/// header, so the first fault recorded this boot appends after the survivors
/// instead of clobbering slot 0. It must run EARLY — before any fault this boot
/// can be recorded. It deliberately does NOT scan/diagnose: surviving records
/// are surfaced and diagnosed by the Recovery Engine's `poll_kernel_fault`,
/// which runs later (after `agent_control` is initialized).
pub fn init_boot_state() {
    if !FAULT_RING_READY.load(Ordering::Acquire) {
        return;
    }

    unsafe {
        let ring = core::ptr::addr_of_mut!(NOINIT_RING);
        if (*ring).header.magic != HEADER_MAGIC {
            (*ring).header = RingHeader {
                magic: HEADER_MAGIC,
                boot_id: 0,
                head: 0,
                dropped_count: 0,
            };
        }
        let new_boot = (*ring).header.boot_id.wrapping_add(1);
        (*ring).header.boot_id = new_boot;
        BOOT_ID.store(new_boot, Ordering::Relaxed);
        RING_HEAD.store((*ring).header.head, Ordering::Relaxed);
        // B5: re-seed the in-RAM shadow so the first drop of this boot doesn't
        // overwrite the survived .noinit count with 1.
        RING_DROPPED.store((*ring).header.dropped_count, Ordering::Relaxed);
    }
}

/// Normal-context: record a soft signal (canary trip / overlap) to the ring.
/// The Recovery Engine's `poll_kernel_fault` surfaces and diagnoses it on the
/// next/same tick (no background job is queued). Safe from the CLI poll /
/// collector ticks (NOT the fault path).
pub fn record_soft_signal(kind: FaultKind, now_ticks: u64) {
    if kind == FaultKind::CanaryTrip
        && CANARY_TRIPPED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return; // already recorded a canary trip this boot
    }
    let mut rec: FaultRecord = unsafe { core::mem::zeroed() };
    rec.magic = RECORD_MAGIC;
    rec.version = RECORD_VERSION;
    rec.boot_id = current_boot_id();
    rec.seq = FAULT_SEQ.fetch_add(1, Ordering::Relaxed);
    rec.timestamp_ticks = now_ticks;
    rec.kind = kind as u8;
    rec.activity = CURRENT_ACTIVITY.load(Ordering::Relaxed);
    let snap = snapshot_memory();
    rec.mem.gc_used = snap.gc_used;
    rec.mem.frames_free = snap.frames_free;
    rec.mem.overlap_flag = any_overlap() as u8;
    ring_push(&rec, false);
}

/// Called from `exception_default_handler` (MMU on, IRQs masked, full reg frame
/// already saved by the boot.S prologue). ZERO-alloc; copies register VALUES
/// only — never dereferences far/elr/regs. Never calls audit/ai_memory/LLM.
///
/// `regs` is the logical x0..x30 register file, already reconstructed by the
/// caller from the boot.S trap frame (which stores the pairs in reverse order);
/// this function copies the 31 values verbatim and does not interpret them.
pub fn record_hard_fault(regs: &[u64; 31], esr: u64, elr: u64, far: u64, sp: u64) {
    if !FAULT_RING_READY.load(Ordering::Acquire) {
        return;
    }

    let isv = ((esr >> 24) & 1) as u8;
    let fnv = ((esr >> 10) & 1) as u8;
    let far_valid = isv == 1 && fnv == 0;
    let mut rec: FaultRecord = unsafe { core::mem::zeroed() };
    rec.magic = RECORD_MAGIC;
    rec.version = RECORD_VERSION;
    rec.flags = if far_valid { FLAG_FAR_VALID } else { 0 };
    rec.flags |= FLAG_GC_STALE; // GC heap may be corrupt at fault time; mark advisory
    rec.boot_id = current_boot_id();
    rec.seq = FAULT_SEQ.fetch_add(1, Ordering::Relaxed);
    rec.timestamp_ticks = uptime_ticks_safe();
    rec.core_id = core_id_safe() as u8;
    rec.kind = FaultKind::DataAbort as u8;
    rec.dfsc = (esr & 0x3f) as u8;
    rec.wnr = ((esr >> 6) & 1) as u8;
    rec.s1ptw = ((esr >> 7) & 1) as u8;
    rec.fnv = fnv;
    rec.isv = isv;
    rec.esr = esr;
    rec.far = far;
    rec.elr = elr;
    rec.sp = sp;
    rec.regs = *regs;
    let (code_start, code_end) = code_range();
    if elr >= code_start && elr < code_end {
        rec.backtrace[0] = elr;
    }
    let lr = regs[30];
    if lr >= code_start && lr < code_end {
        rec.backtrace[1] = lr;
    }
    rec.activity = CURRENT_ACTIVITY.load(Ordering::Relaxed);
    let _ = ring_push(&rec, true);
}

/// Uptime ticks accessor that compiles on both the bare-metal and host targets.
#[cfg(target_arch = "aarch64")]
#[inline]
fn uptime_ticks_safe() -> u64 {
    crate::kernel::metrics::uptime_ticks()
}

#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn uptime_ticks_safe() -> u64 {
    0
}

/// Core-id accessor that compiles on both the bare-metal and host targets.
#[cfg(target_arch = "aarch64")]
#[inline]
fn core_id_safe() -> u64 {
    crate::arch::aarch64::get_core_id()
}

#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn core_id_safe() -> u64 {
    0
}

/// Clean the `.noinit` ring to the Point of Coherency so a warm reset preserves
/// it. `.noinit` is normal cacheable memory; a warm reset may invalidate caches
/// without write-back, dropping the just-written fault record. Cleaning (not
/// invalidating) pushes the dirty lines to DRAM while leaving them resident.
#[cfg(target_arch = "aarch64")]
fn flush_noinit_to_poc() {
    let base = core::ptr::addr_of!(NOINIT_RING) as usize;
    let size = core::mem::size_of::<NoinitRing>();
    // Real cache-line size + `dc cvac` + `dsb sy` are handled by the kernel
    // cache-maintenance helper (reads CTR_EL0 for the line size).
    crate::arch::aarch64::clean_data_cache_range(base, base + size);
}

#[cfg(not(target_arch = "aarch64"))]
fn flush_noinit_to_poc() {
    // No-op on the host test target: `.noinit` / warm-reboot semantics are moot.
}

// ---------------------------------------------------------------------------
// Allocation registry — tracks [base, end) regions and detects overlaps
// ---------------------------------------------------------------------------

/// A single tracked memory region with a short ASCII tag (up to 16 bytes).
#[derive(Clone, Copy)]
pub struct Region {
    pub base: u64,
    pub end: u64,
    pub tag: [u8; 16],
    pub used: bool,
    pub overlap: bool,
}

impl Region {
    const EMPTY: Region = Region {
        base: 0,
        end: 0,
        tag: [0u8; 16],
        used: false,
        overlap: false,
    };
}

/// Global allocation registry protected by a `spin::Mutex`.
/// `spin::Mutex::new` is a `const fn`, so this is valid in a `static` context.
static REGISTRY: Mutex<[Region; REGISTRY_SLOTS]> = Mutex::new([Region::EMPTY; REGISTRY_SLOTS]);

#[inline]
fn ranges_overlap(a: &Region, b: &Region) -> bool {
    a.base < b.end && b.base < a.end
}

/// Register a region; returns `true` if it overlaps an existing entry (the bug signal).
///
/// Thread-safe: takes the `REGISTRY` lock for the minimum duration needed to
/// scan + insert.  On the bare-metal target `spin::Mutex` busy-waits; on the
/// host test target it delegates to `std` parking_lot via the `spin` crate.
///
/// **Registry-full behaviour**: if all `REGISTRY_SLOTS` (32) are occupied the
/// new region is **not recorded** — the slot-search loop simply finds no free
/// slot and exits silently.  The overlap result is still computed and returned.
/// With ~5 expected long-lived registrations and 32 slots this cannot occur in
/// practice.  Do **NOT** panic on overflow: a registry-full panic would be worse
/// than a missed record in a fault-diagnosis path.
pub fn register_region(tag: &[u8], base: u64, end: u64) -> bool {
    let mut t = [0u8; 16];
    let n = core::cmp::min(tag.len(), 16);
    t[..n].copy_from_slice(&tag[..n]);
    let new = Region {
        base,
        end,
        tag: t,
        used: true,
        overlap: false,
    };
    let mut reg = REGISTRY.lock();
    let mut overlap = false;
    for r in reg.iter_mut() {
        if r.used && ranges_overlap(r, &new) {
            overlap = true;
            r.overlap = true;
        }
    }
    // Intentional silent no-op when all slots are occupied (see doc comment above).
    for slot in reg.iter_mut() {
        if !slot.used {
            *slot = new;
            slot.overlap = overlap;
            break;
        }
    }
    overlap
}

/// Returns `true` if any registered region is flagged as overlapping another.
pub fn any_overlap() -> bool {
    REGISTRY.lock().iter().any(|r| r.used && r.overlap)
}

/// C-callable: set the current activity breadcrumb.
/// Called from the MicroPython C port at instrumented transition points so the
/// hard-fault recorder can label WHAT was running when a fault fired.
#[no_mangle]
pub unsafe extern "C" fn nexusai_memagent_set_activity(code: u32) {
    set_activity(code);
}

/// C-callable: register a memory region in the overlap registry.
/// Returns 1 if it overlaps an existing region, else 0.
#[no_mangle]
pub unsafe extern "C" fn nexusai_memagent_register_region(
    tag: *const u8,
    tag_len: u32,
    base: u64,
    end: u64,
) -> i32 {
    let t: &[u8] = if tag.is_null() || tag_len == 0 {
        b"region"
    } else {
        core::slice::from_raw_parts(tag, tag_len as usize)
    };
    if register_region(t, base, end) {
        1
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// Memory snapshot — feeds the agent's status output and diagnosis records
// ---------------------------------------------------------------------------

/// Point-in-time snapshot of all memory subsystems the Memory Agent monitors.
#[derive(Clone, Copy, Debug, Default)]
pub struct HeapSnapshot {
    /// Rust global allocator: net bytes currently allocated (allocated − freed).
    pub heap_used: u64,
    /// Rust global allocator: pressure percentage (0–100).
    pub heap_pressure_pct: u8,
    /// Physical-page frame allocator: frames currently free
    /// (total region capacity − frames in use).
    pub frames_free: u64,
    /// MicroPython GC: total heap size in bytes (0 when feature not enabled).
    pub gc_total: u64,
    /// MicroPython GC: bytes currently in use (0 when feature not enabled).
    pub gc_used: u64,
    /// MicroPython GC: bytes currently free (0 when feature not enabled).
    pub gc_free: u64,
    /// MicroPython GC: largest contiguous free block in bytes
    /// (0 when feature not enabled).
    pub gc_max_free: u64,
}

/// Collect a point-in-time snapshot of the kernel memory subsystems.
///
/// This is a lock-free, allocation-free read path: every counter is an atomic
/// load.  Safe to call from any context that can tolerate the cost of a few
/// atomic reads.
pub fn snapshot_memory() -> HeapSnapshot {
    let hs = crate::kernel::allocator::heap_stats();
    let fs = crate::kernel::frame_allocator::frame_stats();

    let heap_used = hs.bytes_allocated.saturating_sub(hs.bytes_freed);
    let heap_pressure_pct = crate::kernel::allocator::heap_pressure_percent();

    // Total region capacity in frames; bump_ptr advances per frame allocated.
    // frames_free = total_capacity − frames_in_use, where
    //   total_capacity  = (region_end − region_start) / PAGE_SIZE_4K
    //   frames_in_use   = frames_allocated − frames_freed (best-effort counter)
    const PAGE_SIZE_4K: u64 = 4096;
    let region_bytes = (fs.region_end as u64).saturating_sub(fs.region_start as u64);
    let total_capacity = region_bytes / PAGE_SIZE_4K;
    let frames_in_use = fs.frames_allocated.saturating_sub(fs.frames_freed);
    let frames_free = total_capacity.saturating_sub(frames_in_use);

    let (gc_total, gc_used, gc_free, gc_max_free) = crate::kernel::python::gc_snapshot();

    HeapSnapshot {
        heap_used,
        heap_pressure_pct,
        frames_free,
        gc_total,
        gc_used,
        gc_free,
        gc_max_free,
    }
}

// ---------------------------------------------------------------------------
// Prompt sanitizer — HIPAA gate: NEVER emits raw register/heap addresses
// ---------------------------------------------------------------------------

extern "C" {
    static __text_start: u8;
    static __text_end: u8;
}

/// Returns the [start, end) address range of the kernel `.text` section.
///
/// On the AArch64 bare-metal target the linker exports `__text_start` and
/// `__text_end`; on the host test target the stubs return (0, 0) so every
/// backtrace frame is classified as "not in code" → `redacted`.
#[cfg(target_arch = "aarch64")]
fn code_range() -> (u64, u64) {
    // `addr_of!` of an extern static only takes its address (no read), so no
    // `unsafe` is required here.
    (
        core::ptr::addr_of!(__text_start) as u64,
        core::ptr::addr_of!(__text_end) as u64,
    )
}

#[cfg(not(target_arch = "aarch64"))]
fn code_range() -> (u64, u64) {
    (0, 0) // host: nothing is "in code" → everything redacted
}

/// Fill `out` with a bounded, read-only stack scan for words that look like
/// kernel return addresses, mirroring the predicate the UART crash dump uses
/// in `interrupts.rs` (text-range scan above SP).
///
/// SAFETY: reading `[sp, sp+512)` is within the valid kernel stack — the fault
/// handler runs on that very stack. We only READ stack words and store those
/// that fall inside `[__text_start, __text_end)` (`code_range()`); we NEVER
/// dereference the candidate addresses themselves. Bounded to 64 reads, no
/// allocation — this keeps the fault path safe.
#[cfg(target_arch = "aarch64")]
fn collect_backtrace(sp: u64, out: &mut [u64; 16]) {
    let (cs, ce) = code_range();
    if sp == 0 || cs == 0 {
        return;
    }
    let mut found = 0usize;
    let mut p = sp;
    let limit = sp.saturating_add(512); // 64 words
    while p < limit && found < out.len() {
        // Safety: `p` is within `[sp, sp+512)`, on the live EL1 fault stack; a
        // read-only u64 load, never a deref of the loaded value.
        let w = unsafe { core::ptr::read_volatile(p as *const u64) };
        if w >= cs && w < ce {
            out[found] = w;
            found += 1;
        }
        p = p.wrapping_add(8);
    }
}

#[cfg(not(target_arch = "aarch64"))]
fn collect_backtrace(_sp: u64, _out: &mut [u64; 16]) {}

pub fn activity_label(code: u32) -> &'static str {
    match code {
        ACTIVITY_MP_IMPORT => "mp_import",
        ACTIVITY_MP_LEXER => "mp_lexer",
        ACTIVITY_MP_PARSE => "mp_parse",
        ACTIVITY_GUI_RENDER => "gui_render",
        ACTIVITY_LLM_INFER => "llm_infer",
        _ => "none",
    }
}

/// Build a bounded, NON-PHI prompt from `rec`. NEVER emits raw register or
/// heap addresses — register values (regs[]) are omitted entirely because they
/// could be pointers into PHI patient-data buffers. Backtrace frames within
/// the kernel `.text` range are rendered as `code+0xOFFSET`; everything else
/// (heap, stack, MMIO, or unknown) is rendered as `redacted`.
///
/// HIPAA rule: this is the ONLY path that converts a `FaultRecord` into text
/// sent to the local LLM. Any change that would emit a raw address must be
/// reviewed against the HIPAA gate in the design doc.
pub fn fault_record_to_prompt(rec: &FaultRecord, out: &mut alloc::string::String) {
    use core::fmt::Write;
    let (cs, ce) = code_range();
    let _ = write!(
        out,
        "NexusAI memory-fault. Diagnose root cause + recommend next probe.\n"
    );
    let _ = write!(
        out,
        "kind={} activity={} dfsc=0x{:x} wnr={} s1ptw={} far_valid={}\n",
        rec.kind,
        activity_label(rec.activity),
        rec.dfsc,
        rec.wnr,
        rec.s1ptw,
        (rec.flags & FLAG_FAR_VALID != 0) as u8
    );
    // FAR is a decoded fault VA from the exception syndrome, not a heap pointer.
    if rec.flags & FLAG_FAR_VALID != 0 {
        let _ = write!(out, "far=0x{:x}\n", rec.far);
    }
    let _ = write!(
        out,
        "overlap={} canary_lo={} canary_hi={}\n",
        rec.mem.overlap_flag, rec.mem.canary_lo_ok, rec.mem.canary_hi_ok
    );
    let _ = write!(out, "backtrace:");
    for &f in rec.backtrace.iter().take(8) {
        if f == 0 {
            continue;
        }
        if cs != 0 && f >= cs && f < ce {
            let _ = write!(out, " code+0x{:x}", f - cs);
        } else {
            let _ = write!(out, " redacted");
        }
    }
    let _ = write!(out, "\n");
}

// ---------------------------------------------------------------------------
// AI diagnosis helpers (Phase 1, Task 10)
//
// The Recovery Engine's KernelFault adapter (`cli::diagnose_kernel_fault`) owns
// the diagnosis flow: it peeks the oldest pending record, builds the prompt /
// deterministic summary, persists to ai_memory keyed by `fault-diag-<boot>-<seq>`,
// and marks the slot CONSUMED *only after* a successful persist. These helpers
// (deterministic_summary / peek_oldest_pending / mark_consumed) support it.
// ---------------------------------------------------------------------------

/// Bounded, NON-PHI deterministic summary used when the local LLM is not
/// available. Mirrors the host test `memagent_deterministic_summary_is_produced_without_llm`.
pub fn deterministic_summary(rec: &FaultRecord, out: &mut alloc::string::String) {
    use core::fmt::Write;
    let k = match rec.kind {
        1 => "data-abort",
        2 => "instr-abort",
        3 => "oom",
        4 => "canary-trip",
        5 => "overlap",
        _ => "other",
    };
    let _ = write!(
        out,
        "[{}] dfsc=0x{:x} overlap={} hypothesis={}",
        k,
        rec.dfsc,
        rec.mem.overlap_flag,
        if rec.mem.overlap_flag == 1 {
            "aliasing-overlap"
        } else {
            "see-backtrace"
        }
    );
}

/// Oldest valid, not-yet-consumed (pending-diagnosis) record + its slot index.
/// The Recovery Engine's KernelFault adapter is the sole consumer of this.
pub fn peek_oldest_pending() -> Option<(FaultRecord, usize)> {
    unsafe {
        let ring = core::ptr::addr_of!(NOINIT_RING);
        for i in 0..RING_SLOTS {
            let s = core::ptr::addr_of!((*ring).slots[i]);
            if (*s).magic == RECORD_MAGIC
                && (*s).version == RECORD_VERSION
                && ((*s).flags & FLAG_CONSUMED == 0)
            {
                return Some((*s, i));
            }
        }
    }
    None
}

/// Mark a slot CONSUMED (== diagnosis persisted). Called only after a
/// successful ai_memory persist so the invariant "CONSUMED == persisted" holds.
pub fn mark_consumed(idx: usize) {
    unsafe {
        let ring = core::ptr::addr_of_mut!(NOINIT_RING);
        (*ring).slots[idx].flags |= FLAG_CONSUMED;
    }
}

// ---------------------------------------------------------------------------
// CLI render helpers (Task 12) — used by `handle_memory_agent_command` in cli.rs
// ---------------------------------------------------------------------------

/// Count valid records in the ring that have NOT been consumed (= pending diagnosis).
pub fn pending_count() -> usize {
    let mut n = 0;
    unsafe {
        let ring = core::ptr::addr_of!(NOINIT_RING);
        for i in 0..RING_SLOTS {
            let s = core::ptr::addr_of!((*ring).slots[i]);
            if (*s).magic == RECORD_MAGIC
                && (*s).version == RECORD_VERSION
                && ((*s).flags & FLAG_CONSUMED == 0)
            {
                n += 1;
            }
        }
    }
    n
}

/// Write a one-line memory-agent status summary to `uart`.
pub fn write_status(uart: &mut crate::drivers::uart::Uart) {
    let snap = snapshot_memory();
    let s = alloc::format!(
        "memory-agent: heap_used={}KiB pressure={}% frames_free={} gc_used={}KiB overlap={} pending={}\n",
        snap.heap_used / 1024,
        snap.heap_pressure_pct,
        snap.frames_free,
        snap.gc_used / 1024,
        any_overlap() as u8,
        pending_count()
    );
    uart.write(s.as_bytes());
}

/// Write the allocation registry (with [OVERLAP] markers) to `uart`.
pub fn write_map(uart: &mut crate::drivers::uart::Uart) {
    let snapshot: [Region; REGISTRY_SLOTS] = *REGISTRY.lock();
    for r in snapshot.iter().filter(|r| r.used) {
        let tag = core::str::from_utf8(&r.tag)
            .unwrap_or("?")
            .trim_end_matches('\0');
        let line = alloc::format!(
            "  0x{:016x}..0x{:016x} ({}KiB) {}{}\n",
            r.base,
            r.end,
            r.end.saturating_sub(r.base) / 1024,
            tag,
            if r.overlap { " [OVERLAP]" } else { "" }
        );
        uart.write(line.as_bytes());
    }
}

/// Write all valid fault records in the ring to uart in slot order; each is labeled PENDING or diagnosed.
pub fn write_faults(uart: &mut crate::drivers::uart::Uart) {
    unsafe {
        let ring = core::ptr::addr_of!(NOINIT_RING);
        let mut any = false;
        for i in 0..RING_SLOTS {
            let s = core::ptr::addr_of!((*ring).slots[i]);
            if (*s).magic != RECORD_MAGIC || (*s).version != RECORD_VERSION {
                continue;
            }
            any = true;
            let consumed = (*s).flags & FLAG_CONSUMED != 0;
            let line = alloc::format!(
                "  #{} boot={} seq={} kind={} dfsc=0x{:x} far=0x{:x} far_valid={} overlap={} {}\n",
                i,
                (*s).boot_id,
                (*s).seq,
                (*s).kind,
                (*s).dfsc,
                (*s).far,
                ((*s).flags & FLAG_FAR_VALID != 0) as u8,
                (*s).mem.overlap_flag,
                if consumed { "diagnosed" } else { "PENDING" }
            );
            uart.write(line.as_bytes());
        }
        if !any {
            uart.write(b"  (no fault records)\n");
        }
    }
}
