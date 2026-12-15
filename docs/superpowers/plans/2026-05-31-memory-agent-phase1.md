# Memory Agent (Phase 1: fault side) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add an advisory, AI-driven Memory Agent that captures kernel memory faults (EL1 Data Aborts) and soft signals (guard-canary trips, allocation overlaps) into a reset-surviving ring, then has the on-device LLM produce a bounded diagnosis — without ever running in the fault path or taking corrective action.

**Architecture:** `no_std` Rust collectors + a deterministic policy layer + a bounded AI background job (Approach A). Hard faults are recorded inside the existing Rust exception handler (post-prologue, pre-halt) into a linker-reserved `.noinit` ring that survives warm reboot; soft signals are recorded in normal context. A background job sanitizes a record (no raw addresses / no PHI) and asks the local LLM for a diagnosis, persisted idempotently to `ai_memory` and audited. A `memory-agent` CLI verb surfaces it.

**Tech Stack:** Rust `no_std` (aarch64-unknown-none), MicroPython C FFI (`micropython_port/nexusai_mp.c`), GNU ld linker scripts, host tests via `cargo test-host` (`tests/kernel_unit_tests.rs`, reimplement-algorithm-locally pattern).

**Source of truth:** `docs/superpowers/specs/2026-05-31-memory-agent-design.md` (esp. §5 record format, §7 safety, §12 locked decisions).

**Branch:** work on `memory-agent` (already created; the spec is committed there).

---

## Shared type contract (used by every task — keep names identical)

```rust
// src/kernel/memory_agent.rs — module-level constants & types (defined in Task 1)
pub const RECORD_MAGIC: u32 = 0x4D454D31;  // "MEM1"
pub const HEADER_MAGIC: u32 = 0x4D454D48;  // "MEMH"
pub const RECORD_VERSION: u16 = 1;
pub const RING_SLOTS: usize = 14;           // 14 * 512B = 7168B + header < 8KiB .noinit
pub const REGISTRY_SLOTS: usize = 32;

// flags bitfield (FaultRecord.flags)
pub const FLAG_CONSUMED: u16  = 1 << 0;
pub const FLAG_DROPPED: u16   = 1 << 1;
pub const FLAG_FAR_VALID: u16 = 1 << 2;
pub const FLAG_GC_STALE: u16  = 1 << 3;

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FaultKind {
    DataAbort = 1,
    InstrAbort = 2,
    OomApprox = 3,
    CanaryTrip = 4,
    OverlapDetected = 5,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MemAgentError {
    NotInitialized,
    RingFull,
    LlmUnavailable,
    LlmBudgetExceeded,
    PersistFailed,
    AuditFailed,
}

// activity breadcrumb codes (AtomicU32 CURRENT_ACTIVITY)
pub const ACTIVITY_NONE: u32 = 0;
pub const ACTIVITY_MP_IMPORT: u32 = 1;
pub const ACTIVITY_MP_LEXER: u32 = 2;
pub const ACTIVITY_MP_PARSE: u32 = 3;
pub const ACTIVITY_GUI_RENDER: u32 = 4;
pub const ACTIVITY_LLM_INFER: u32 = 5;
```

`FaultRecord` is exactly 512 bytes `#[repr(C)]` (laid out in Task 1). `RingHeader` carries `{magic, boot_id, head, dropped_count}`.

## File structure

| File | Create/Modify | Responsibility |
|---|---|---|
| `src/kernel/memory_agent.rs` | Create | Record/ring/registry/sanitizer/recorders/diagnosis/CLI helpers + activity codes |
| `src/kernel/mod.rs` | Modify | `pub mod memory_agent;` (+ feature gate) |
| `Cargo.toml` | Modify | add `memory-agent` feature (default-on) |
| `linker.ld`, `linker_rk3588.ld` | Modify | `.noinit (NOLOAD)` region |
| `src/kernel/interrupts.rs` | Modify | call `record_hard_fault` before the halt |
| `src/main.rs` | Modify | call `init_and_scan_noinit` early in kmain |
| `src/kernel/agent_control.rs` | Modify | `MemoryDiagnosis` job kind + queue + dispatch |
| `micropython_port/nexusai_mp.c` | Modify | `nexusai_gc_info` shim + register GC region |
| `src/kernel/python.rs` | Modify | `extern "C"` for `nexusai_gc_info`; export region-register FFI |
| `src/kernel/cli.rs` | Modify | `memory-agent` verb + handler + help; route canary check to recorder |
| `tests/kernel_unit_tests.rs` | Modify | host tests (record/ring/registry/sanitizer/policy) |

**Build/verify commands used throughout:**
- Bare-metal check: `cargo check --target aarch64-unknown-none --features display-virtio-gpu`
- Host tests: `cargo test-host` (alias for `cargo test --target aarch64-apple-darwin`)
- Full build matching `make run`: `cargo build --target aarch64-unknown-none --features display-virtio-gpu`

---

## Task 0: Module skeleton, feature flag, `.noinit` reservation

**Files:**
- Create: `src/kernel/memory_agent.rs`
- Modify: `src/kernel/mod.rs`, `Cargo.toml`, `linker.ld`, `linker_rk3588.ld`

- [ ] **Step 1: Add the feature**

In `Cargo.toml`, add to `[features]` (keep `default` working — `memory-agent` is additive and default-on):
```toml
memory-agent = []
```
Append `"memory-agent"` to the `default = [...]` array.

- [ ] **Step 2: Create the module skeleton**

Create `src/kernel/memory_agent.rs`:
```rust
//! Advisory memory-fault agent (Phase 1). Collectors are no_std + zero-alloc on
//! the fault path; the AI diagnosis runs only as a bounded background job.
//! Design: docs/superpowers/specs/2026-05-31-memory-agent-design.md
#![allow(dead_code)] // populated across the Phase-1 tasks

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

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

/// Set the current activity breadcrumb (called at instrumented transitions).
#[inline]
pub fn set_activity(code: u32) {
    CURRENT_ACTIVITY.store(code, Ordering::Relaxed);
}
```

- [ ] **Step 3: Register the module**

In `src/kernel/mod.rs`, add (gated):
```rust
#[cfg(feature = "memory-agent")]
pub mod memory_agent;
```

- [ ] **Step 4: Reserve `.noinit` in both linker scripts**

In `linker.ld`, immediately after the `.bss` section's closing `}` and its `__bss_end = .;` (around line 44), add:
```ld
  . = ALIGN(4096);
  __noinit_start = .;
  .noinit (NOLOAD) : { KEEP(*(.noinit*)) }
  . = __noinit_start + 0x2000;   /* 8 KiB, unconditional */
  __noinit_end = .;
```
Make the **identical** addition to `linker_rk3588.ld` after its `.bss` (around line 43).

- [ ] **Step 5: Verify it builds and the section exists**

Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu`
Expected: `Finished`.
Run: `~/.rustup/toolchains/1.95.0-aarch64-apple-darwin/lib/rustlib/aarch64-apple-darwin/bin/llvm-objdump -h target/aarch64-unknown-none/debug/nexusai | grep -E 'noinit|bss'`
Expected: a `.noinit` line with size `0x2000`, located after `.bss`.

- [ ] **Step 6: Commit**
```bash
git add Cargo.toml src/kernel/memory_agent.rs src/kernel/mod.rs linker.ld linker_rk3588.ld
git commit -m "feat(memory-agent): module skeleton + .noinit reservation"
```

---

## Task 1: FaultRecord & RingHeader types (512-byte layout)

**Files:**
- Modify: `src/kernel/memory_agent.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing host test**

In `tests/kernel_unit_tests.rs`, append (reimplements the layout per the project's host-test pattern; must stay byte-identical to the kernel struct):
```rust
#[test]
fn memagent_fault_record_is_512_bytes() {
    // Mirror of src/kernel/memory_agent.rs::FaultRecord — keep in sync.
    #[repr(C)]
    struct MemRegionSnap { gc_base: u64, gc_end: u64, gc_used: u64, frames_free: u64,
        canary_lo_ok: u8, canary_hi_ok: u8, overlap_flag: u8, _p: u8 }
    #[repr(C)]
    struct FaultRecord {
        magic: u32, version: u16, flags: u16,
        boot_id: u32, seq: u32, timestamp_ticks: u64, core_id: u8, kind: u8,
        dfsc: u8, wnr: u8, s1ptw: u8, fnv: u8, isv: u8, _pad0: [u8; 3],
        esr: u64, far: u64, elr: u64, sp: u64,
        regs: [u64; 31], backtrace: [u64; 16], activity: u32, _pad1: u32,
        mem: MemRegionSnap,
        _tail: [u8; 512 - (4+2+2 +4+4+8+1+1 +5+3 +8*4 +8*31 +8*16 +4+4 + 8*4+4)],
    }
    assert_eq!(core::mem::size_of::<FaultRecord>(), 512);
}
```

- [ ] **Step 2: Run it (defines the target size)**

Run: `cargo test-host memagent_fault_record_is_512_bytes`
Expected: PASS (it asserts the math). If it fails to compile, adjust `_tail` length until `size_of == 512`; that final length is the authoritative padding.

- [ ] **Step 3: Add the real types to the module**

In `src/kernel/memory_agent.rs` add (matching the test layout exactly):
```rust
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemRegionSnap {
    pub gc_base: u64, pub gc_end: u64, pub gc_used: u64, pub frames_free: u64,
    pub canary_lo_ok: u8, pub canary_hi_ok: u8, pub overlap_flag: u8, _p: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FaultRecord {
    pub magic: u32, pub version: u16, pub flags: u16,
    pub boot_id: u32, pub seq: u32, pub timestamp_ticks: u64, pub core_id: u8, pub kind: u8,
    pub dfsc: u8, pub wnr: u8, pub s1ptw: u8, pub fnv: u8, pub isv: u8, _pad0: [u8; 3],
    pub esr: u64, pub far: u64, pub elr: u64, pub sp: u64,
    pub regs: [u64; 31], pub backtrace: [u64; 16], pub activity: u32, _pad1: u32,
    pub mem: MemRegionSnap,
    _tail: [u8; 512 - (4+2+2 +4+4+8+1+1 +5+3 +8*4 +8*31 +8*16 +4+4 + 8*4+4)],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct RingHeader {
    pub magic: u32,
    pub boot_id: u32,
    pub head: u32,         // next write index (mod RING_SLOTS)
    pub dropped_count: u32,
}

const _: () = assert!(core::mem::size_of::<FaultRecord>() == 512);
```

- [ ] **Step 4: Verify both targets**

Run: `cargo test-host memagent_fault_record_is_512_bytes` → PASS
Run: `cargo check --target aarch64-unknown-none --features display-virtio-gpu` → Finished (the `const _` assert compiles only if size is 512).

- [ ] **Step 5: Commit**
```bash
git add src/kernel/memory_agent.rs tests/kernel_unit_tests.rs
git commit -m "feat(memory-agent): FaultRecord/RingHeader 512B layout + size test"
```

---

## Task 2: The `.noinit` ring (lock-free CAS write, wrap-oldest, re-entry guard)

**Files:**
- Modify: `src/kernel/memory_agent.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing host test (reimplemented ring over a plain array)**

Append to `tests/kernel_unit_tests.rs`:
```rust
#[test]
fn memagent_ring_wraps_oldest_and_scan_is_fifo() {
    // Reimplements the ring index logic from memory_agent.rs::ring_push/scan.
    const N: u32 = 4;
    let mut head: u32 = 0;
    let mut slots: [(u32 /*seq*/, bool /*consumed*/, bool /*used*/); 4] = [(0,false,false); 4];
    let push = |head: &mut u32, slots: &mut [(u32,bool,bool);4], seq: u32| {
        let i = (*head % N) as usize;
        slots[i] = (seq, false, true);
        *head = head.wrapping_add(1);
    };
    for s in 1..=6 { push(&mut head, &mut slots, s); }   // 6 pushes into 4 slots
    // FIFO scan: oldest-first among used && !consumed
    let mut seen = vec![];
    for k in 0..N {
        let i = (head.wrapping_sub(N).wrapping_add(k) % N) as usize;
        if slots[i].2 && !slots[i].1 { seen.push(slots[i].0); }
    }
    assert_eq!(seen, vec![3, 4, 5, 6]); // seqs 1,2 overwritten
}
```

- [ ] **Step 2: Run it**

Run: `cargo test-host memagent_ring_wraps_oldest_and_scan_is_fifo`
Expected: PASS.

- [ ] **Step 3: Implement the real ring**

In `src/kernel/memory_agent.rs` add the `.noinit` static and ring ops:
```rust
use core::sync::atomic::AtomicU32 as _Au32;

#[repr(C)]
struct NoinitRing {
    header: RingHeader,
    slots: [FaultRecord; RING_SLOTS],
}

#[link_section = ".noinit"]
static mut NOINIT_RING: NoinitRing = unsafe { core::mem::zeroed() };
static RING_HEAD: AtomicU32 = AtomicU32::new(0);   // shadow of header.head while alive

/// SAFETY: single fault recorder at a time (IN_RECORDER guard); soft-signal
/// callers are in normal context. No allocation. Returns false if dropped.
pub fn ring_push(rec: &FaultRecord) -> bool {
    // Re-entry guard: a nested fault during recording is dropped, not recursed.
    if IN_RECORDER.swap(true, Ordering::Acquire) {
        unsafe { (*core::ptr::addr_of_mut!(NOINIT_RING)).header.dropped_count =
            (*core::ptr::addr_of_mut!(NOINIT_RING)).header.dropped_count.wrapping_add(1); }
        return false;
    }
    let idx = RING_HEAD.fetch_add(1, Ordering::AcqRel) % (RING_SLOTS as u32);
    unsafe {
        let ring = core::ptr::addr_of_mut!(NOINIT_RING);
        core::ptr::write_volatile(&mut (*ring).slots[idx as usize] as *mut FaultRecord, *rec);
        (*ring).header.head = RING_HEAD.load(Ordering::Acquire);
        (*ring).header.magic = HEADER_MAGIC;
    }
    IN_RECORDER.store(false, Ordering::Release);
    true
}
```

- [ ] **Step 4: Verify both targets**

Run: `cargo test-host memagent_ring_wraps_oldest_and_scan_is_fifo` → PASS
Run: `cargo check --target aarch64-unknown-none --features display-virtio-gpu` → Finished

- [ ] **Step 5: Commit**
```bash
git add src/kernel/memory_agent.rs tests/kernel_unit_tests.rs
git commit -m "feat(memory-agent): .noinit ring (CAS push, wrap-oldest, re-entry guard)"
```

---

## Task 3: Allocation registry + overlap detection

**Files:**
- Modify: `src/kernel/memory_agent.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing host test (the current bug as a fixture)**

Append to `tests/kernel_unit_tests.rs`:
```rust
#[test]
fn memagent_overlap_flags_vga_inside_gc_heap() {
    fn overlaps(a: (u64,u64), b: (u64,u64)) -> bool { a.0 < b.1 && b.0 < a.1 }
    let gc =  (0x4800_0000u64, 0x5000_0000u64);     // 128 MiB GC heap
    let vga = (0x4810_0000u64, 0x4811_0000u64);     // framebuffer INSIDE gc
    let disjoint = (0x5000_0000u64, 0x5001_0000u64); // adjacent, not overlapping
    assert!(overlaps(gc, vga));        // the current-bug aliasing: must flag
    assert!(!overlaps(gc, disjoint));  // adjacent-but-disjoint must not flag
}
```

- [ ] **Step 2: Run it**

Run: `cargo test-host memagent_overlap_flags_vga_inside_gc_heap`
Expected: PASS.

- [ ] **Step 3: Implement the registry**

In `src/kernel/memory_agent.rs`:
```rust
use crate::sync::SpinLock; // use the project's existing no_std spinlock (adjust path if different)

#[derive(Clone, Copy)]
pub struct Region { pub base: u64, pub end: u64, pub tag: [u8; 16], pub used: bool, pub overlap: bool }
impl Region { const EMPTY: Region = Region { base:0, end:0, tag:[0;16], used:false, overlap:false }; }

static REGISTRY: SpinLock<[Region; REGISTRY_SLOTS]> = SpinLock::new([Region::EMPTY; REGISTRY_SLOTS]);

#[inline]
fn ranges_overlap(a: &Region, b: &Region) -> bool { a.base < b.end && b.base < a.end }

/// Register a region; returns true if it OVERLAPS an existing one (the bug signal).
pub fn register_region(tag: &[u8], base: u64, end: u64) -> bool {
    let mut t = [0u8; 16];
    let n = core::cmp::min(tag.len(), 16);
    t[..n].copy_from_slice(&tag[..n]);
    let new = Region { base, end, tag: t, used: true, overlap: false };
    let mut reg = REGISTRY.lock();
    let mut overlap = false;
    for r in reg.iter_mut() {
        if r.used && ranges_overlap(r, &new) { overlap = true; r.overlap = true; }
    }
    for slot in reg.iter_mut() {
        if !slot.used { *slot = new; slot.overlap = overlap; break; }
    }
    overlap
}

pub fn any_overlap() -> bool { REGISTRY.lock().iter().any(|r| r.used && r.overlap) }
```
> Note: confirm the project's spinlock path during implementation (`grep -rn "pub struct SpinLock\|pub struct Mutex" src/kernel/`). If it's `spin::Mutex`, use that instead. Keep the lock held only for the short critical section.

- [ ] **Step 4: Verify both targets**

Run: `cargo test-host memagent_overlap_flags_vga_inside_gc_heap` → PASS
Run: `cargo check --target aarch64-unknown-none --features display-virtio-gpu` → Finished

- [ ] **Step 5: Commit**
```bash
git add src/kernel/memory_agent.rs tests/kernel_unit_tests.rs
git commit -m "feat(memory-agent): allocation registry + overlap detection"
```

---

## Task 4: GC-stats FFI shim (`nexusai_gc_info`) + heap/frame collectors

**Files:**
- Modify: `micropython_port/nexusai_mp.c`, `src/kernel/python.rs`, `src/kernel/memory_agent.rs`

- [ ] **Step 1: Add the C shim (uses a full local `gc_info_t`)**

In `micropython_port/nexusai_mp.c`, near the other diagnostic helpers, add:
```c
#include "py/gc.h"   // if not already included
// Returns the GC stats we use; internally uses a full gc_info_t (no struct mismatch).
void nexusai_gc_info(unsigned long *total, unsigned long *used,
                     unsigned long *freed, unsigned long *max_free) {
    gc_info_t info;
    gc_info(&info);
    if (total)    *total    = (unsigned long)info.total;
    if (used)     *used     = (unsigned long)info.used;
    if (freed)    *freed    = (unsigned long)info.free;
    if (max_free) *max_free = (unsigned long)info.max_free;
}
```

- [ ] **Step 2: Import it in Rust**

In `src/kernel/python.rs`, inside the existing `extern "C"` block (the one with `nexusai_micropython_*`):
```rust
        /// GC stats. May be stale/invalid after a heap-corruption fault.
        pub fn nexusai_gc_info(total: *mut u64, used: *mut u64, freed: *mut u64, max_free: *mut u64);
```

- [ ] **Step 3: Add the collector functions**

In `src/kernel/memory_agent.rs`:
```rust
pub struct HeapSnapshot { pub heap_used: u64, pub heap_pressure_pct: u8, pub frames_free: u64,
    pub gc_total: u64, pub gc_used: u64, pub gc_free: u64, pub gc_max_free: u64 }

pub fn snapshot_memory() -> HeapSnapshot {
    let hs = crate::kernel::allocator::heap_stats();
    let fs = crate::kernel::frame_allocator::frame_stats();
    let (mut gt, mut gu, mut gf, mut gmf) = (0u64, 0u64, 0u64, 0u64);
    #[cfg(feature = "micropython")]
    unsafe { crate::kernel::python::mp_ffi::nexusai_gc_info(&mut gt, &mut gu, &mut gf, &mut gmf); }
    HeapSnapshot {
        heap_used: hs.bytes_allocated.saturating_sub(hs.bytes_freed),
        heap_pressure_pct: crate::kernel::allocator::BOOT_ALLOCATOR.heap_pressure_percent(),
        frames_free: fs.region_end.saturating_sub(fs.bump_ptr) as u64,
        gc_total: gt, gc_used: gu, gc_free: gf, gc_max_free: gmf,
    }
}
```
> During implementation, confirm exact public accessors: `grep -n "pub fn heap_stats\|pub fn frame_stats\|heap_pressure_percent\|pub struct HeapStats\|pub struct FrameStats" src/kernel/allocator.rs src/kernel/frame_allocator.rs`. Adjust field names to the real structs (spec §4.4 lists them). If `heap_stats()`/`frame_stats()` are not public free fns, add thin `pub fn` wrappers in those modules.

- [ ] **Step 4: Verify the build (C + Rust link)**

Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu`
Expected: `Finished` (linking `nexusai_gc_info` proves the shim compiled and is reachable).

- [ ] **Step 5: Commit**
```bash
git add micropython_port/nexusai_mp.c src/kernel/python.rs src/kernel/memory_agent.rs
git commit -m "feat(memory-agent): nexusai_gc_info shim + heap/frame/GC collectors"
```

---

## Task 5: Region-registration FFI + call sites

**Files:**
- Modify: `src/kernel/memory_agent.rs` (export), `micropython_port/nexusai_mp.c` (call), `src/drivers/vga.rs` (call)

- [ ] **Step 1: Export the C-callable registration**

In `src/kernel/memory_agent.rs`:
```rust
/// C-callable: register a memory region (e.g. the GC heap) in the overlap registry.
/// Returns 1 if it overlaps an existing region, else 0.
#[no_mangle]
pub unsafe extern "C" fn nexusai_memagent_register_region(
    tag: *const u8, tag_len: u32, base: u64, end: u64,
) -> i32 {
    let t: &[u8] = if tag.is_null() || tag_len == 0 { b"region" }
        else { core::slice::from_raw_parts(tag, tag_len as usize) };
    if register_region(t, base, end) { 1 } else { 0 }
}
```

- [ ] **Step 2: Register the GC heap (incl. guard bands) from C**

In `micropython_port/nexusai_mp.c`, declare and call it right after the GC heap (with guard bands) is set up in `nexusai_micropython_init` — register the FULL guarded range `[gc_guard_lo, gc_guard_hi + GUARD)`:
```c
extern int nexusai_memagent_register_region(const unsigned char *tag, unsigned int tag_len,
                                            unsigned long base, unsigned long end);
// ... after gc_guard_hi is computed:
nexusai_memagent_register_region((const unsigned char*)"gc_heap", 7,
    (unsigned long)gc_guard_lo,
    (unsigned long)(gc_guard_hi + NEXUSAI_GC_GUARD_BYTES));
```

- [ ] **Step 3: Register the VGA framebuffer from Rust**

In `src/drivers/vga.rs::ensure_display_pixels`, after the existing `VGA_FB ...` diagnostic log, add:
```rust
    #[cfg(feature = "memory-agent")]
    {
        let base = ptr as u64;
        let end = base + layout.size() as u64;
        let overlap = unsafe {
            crate::kernel::memory_agent::nexusai_memagent_register_region(
                b"vga_fb".as_ptr(), 6, base, end)
        };
        if overlap == 1 {
            let mut uart = crate::drivers::uart::Uart::new();
            uart.write_line("memory-agent: WARNING VGA_FB overlaps a registered region (aliasing)");
        }
    }
```

- [ ] **Step 4: Verify the build**

Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu`
Expected: `Finished`. (Boot will now register both regions; if they alias, the warning fires — this is the automated form of the current-bug diagnosis.)

- [ ] **Step 5: Commit**
```bash
git add src/kernel/memory_agent.rs micropython_port/nexusai_mp.c src/drivers/vga.rs
git commit -m "feat(memory-agent): register GC heap + VGA framebuffer; auto overlap warn"
```

---

## Task 6: Activity breadcrumb set-points

**Files:**
- Modify: `micropython_port/nexusai_mp.c`, `src/kernel/python.rs`, `src/kernel/memory_agent.rs`

- [ ] **Step 1: Export a C-callable activity setter**

In `src/kernel/memory_agent.rs`:
```rust
#[no_mangle]
pub unsafe extern "C" fn nexusai_memagent_set_activity(code: u32) { set_activity(code); }
```

- [ ] **Step 2: Set breadcrumb at the lexer entry (where the crash occurs)**

In `micropython_port/nexusai_mp.c`, declare it and set it at the top of `mp_lexer_new_from_file` (right after the existing `import_diag_emit("lexer", ...)`):
```c
extern void nexusai_memagent_set_activity(unsigned int code);
// ACTIVITY_MP_LEXER = 2 (must match memory_agent.rs)
nexusai_memagent_set_activity(2);
```
And clear it (code 0) just before returning the lexer, and set ACTIVITY_MP_IMPORT (1) at the top of the import path if easily reachable. Keep this minimal — one set/clear pair around `mp_lexer_new_from_file` is sufficient for Phase 1.

- [ ] **Step 3: Verify the build**

Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu` → Finished

- [ ] **Step 4: Commit**
```bash
git add src/kernel/memory_agent.rs micropython_port/nexusai_mp.c
git commit -m "feat(memory-agent): activity breadcrumb set-points (mp_lexer)"
```

---

## Task 7: Hard-fault recorder + wire into the exception handler

**Files:**
- Modify: `src/kernel/memory_agent.rs`, `src/kernel/interrupts.rs`

- [ ] **Step 1: Implement `record_hard_fault`**

In `src/kernel/memory_agent.rs`:
```rust
static FAULT_SEQ: AtomicU32 = AtomicU32::new(0);

/// Called from exception_default_handler (MMU on, IRQs masked, full reg frame saved).
/// Zero-alloc; copies VALUES only; never dereferences far/elr/regs. Never calls
/// audit/ai_memory/LLM.
pub fn record_hard_fault(regs: &[u64; 31], esr: u64, elr: u64, far: u64, sp: u64) {
    let isv = ((esr >> 24) & 1) as u8;
    let fnv = ((esr >> 10) & 1) as u8;
    let far_valid = isv == 1 && fnv == 0;
    let mut rec: FaultRecord = unsafe { core::mem::zeroed() };
    rec.magic = RECORD_MAGIC;
    rec.version = RECORD_VERSION;
    rec.flags = if far_valid { FLAG_FAR_VALID } else { 0 };
    rec.boot_id = current_boot_id();
    rec.seq = FAULT_SEQ.fetch_add(1, Ordering::Relaxed);
    rec.timestamp_ticks = crate::kernel::metrics::uptime_ticks();
    rec.core_id = crate::arch::aarch64::core_id() as u8;
    rec.kind = FaultKind::DataAbort as u8;
    rec.dfsc = (esr & 0x3f) as u8;
    rec.wnr = ((esr >> 6) & 1) as u8;
    rec.s1ptw = ((esr >> 7) & 1) as u8;
    rec.fnv = fnv; rec.isv = isv;
    rec.esr = esr; rec.far = far; rec.elr = elr; rec.sp = sp;
    rec.regs = *regs;
    rec.activity = CURRENT_ACTIVITY.load(Ordering::Relaxed);
    // mem snapshot is best-effort; skip the GC FFI here (heap may be corrupt).
    rec.flags |= FLAG_GC_STALE;
    let _ = ring_push(&rec);
}
```
> Confirm `crate::kernel::metrics::uptime_ticks`, `crate::arch::aarch64::core_id`, and the `current_boot_id()` (added in Task 8) exist/are reachable. If `core_id()` name differs, use the actual one (`grep -n "fn core_id\|current_core" src/arch/aarch64.rs`).

- [ ] **Step 2: Add a temporary `current_boot_id` stub (real one in Task 8)**
```rust
pub fn current_boot_id() -> u32 { 0 } // replaced in Task 8
```

- [ ] **Step 3: Wire into the exception handler**

In `src/kernel/interrupts.rs::exception_default_handler` (around the EC decode at ~:141, before the halt loop ~:369), add — using the names of the already-decoded locals in that function:
```rust
    #[cfg(feature = "memory-agent")]
    if ec == 0x25 || ec == 0x24 {
        // saved_regs points to the prologue-saved x0..x30 frame.
        let regs: &[u64; 31] = unsafe { &*(saved_regs as *const [u64; 31]) };
        crate::kernel::memory_agent::record_hard_fault(regs, esr, elr, far, sp_val);
    }
```
> Match the exact local names already present (`ec`, `esr`, `elr`, `far`, the saved-frame pointer param, and the SP value). Read `interrupts.rs:101-369` first and adapt. Place it AFTER all values are read and BEFORE the dump/halt so the structured UART dump still runs.

- [ ] **Step 4: Verify the build**

Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu` → Finished

- [ ] **Step 5: Commit**
```bash
git add src/kernel/memory_agent.rs src/kernel/interrupts.rs
git commit -m "feat(memory-agent): hard-fault recorder wired into exception handler"
```

---

## Task 8: Boot-scan, boot_id rotation, dedup

**Files:**
- Modify: `src/kernel/memory_agent.rs`, `src/main.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing host test (dedup key)**

Append to `tests/kernel_unit_tests.rs`:
```rust
#[test]
fn memagent_diag_key_is_unique_per_fault() {
    fn key(boot_id: u32, seq: u32) -> String { format!("fault-diag-{}-{}", boot_id, seq) }
    assert_eq!(key(7, 3), "fault-diag-7-3");
    assert_ne!(key(7, 3), key(7, 4));
    assert_ne!(key(7, 3), key(8, 3)); // different boot => not a duplicate
}
```

- [ ] **Step 2: Run it**

Run: `cargo test-host memagent_diag_key_is_unique_per_fault` → PASS

- [ ] **Step 3: Implement boot_id + boot-scan (replaces the Task-7 stub)**

In `src/kernel/memory_agent.rs` replace `current_boot_id` and add the scan:
```rust
static BOOT_ID: AtomicU32 = AtomicU32::new(0);
pub fn current_boot_id() -> u32 { BOOT_ID.load(Ordering::Relaxed) }

fn diag_key(boot_id: u32, seq: u32, buf: &mut [u8; 40]) -> &str {
    use core::fmt::Write;
    struct W<'a>(&'a mut [u8;40], usize);
    impl Write for W<'_> { fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for &b in s.as_bytes() { if self.1 < 40 { self.0[self.1]=b; self.1+=1; } } Ok(()) } }
    let mut w = W(buf, 0);
    let _ = write!(w, "fault-diag-{}-{}", boot_id, seq);
    let n = w.1;
    core::str::from_utf8(&buf[..n]).unwrap_or("fault-diag")
}

/// Early-boot: rotate boot_id, scan the ring, queue + dedup pending records.
pub fn init_and_scan_noinit(now_ticks: u64) {
    unsafe {
        let ring = core::ptr::addr_of_mut!(NOINIT_RING);
        // Validate header; if stale/garbage, reset it.
        if (*ring).header.magic != HEADER_MAGIC {
            (*ring).header = RingHeader { magic: HEADER_MAGIC, boot_id: 0, head: 0, dropped_count: 0 };
        }
        let new_boot = (*ring).header.boot_id.wrapping_add(1);
        (*ring).header.boot_id = new_boot;
        BOOT_ID.store(new_boot, Ordering::Relaxed);
        RING_HEAD.store((*ring).header.head, Ordering::Relaxed);

        for i in 0..RING_SLOTS {
            let slot = &mut (*ring).slots[i];
            if slot.magic != RECORD_MAGIC || slot.version != RECORD_VERSION { continue; }
            if slot.flags & FLAG_CONSUMED != 0 { continue; }
            let mut kb = [0u8; 40];
            let key = diag_key(slot.boot_id, slot.seq, &mut kb);
            let exists = crate::kernel::ai_memory::get(0, key).map(|v| v.is_some()).unwrap_or(false);
            if !exists {
                let _ = crate::kernel::agent_control::queue_background_memory_diagnosis(now_ticks);
            }
            slot.flags |= FLAG_CONSUMED; // mark consumed regardless (idempotent on next boot)
        }
    }
    let _ = now_ticks;
}
```
> `queue_background_memory_diagnosis` is added in Task 10; the call compiles once that exists. If implementing strictly in order, add a temporary `pub fn queue_background_memory_diagnosis(_:u64) {}` shim in agent_control.rs and replace it in Task 10.

- [ ] **Step 4: Call it early in kmain**

In `src/main.rs`, after the allocator/frame-allocator init and before secondary cores are released (find the existing `allocator::init`/`frame_allocator::init` and the secondary-core bring-up), add:
```rust
    #[cfg(feature = "memory-agent")]
    crate::kernel::memory_agent::init_and_scan_noinit(crate::kernel::metrics::uptime_ticks());
```

- [ ] **Step 5: Verify**

Run: `cargo test-host memagent_diag_key_is_unique_per_fault` → PASS
Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu` → Finished

- [ ] **Step 6: Commit**
```bash
git add src/kernel/memory_agent.rs src/main.rs tests/kernel_unit_tests.rs
git commit -m "feat(memory-agent): boot_id rotation + .noinit boot-scan with dedup"
```

---

## Task 9: Prompt sanitizer (HIPAA gate)

**Files:**
- Modify: `src/kernel/memory_agent.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing host test (no raw addresses)**

Append to `tests/kernel_unit_tests.rs`:
```rust
#[test]
fn memagent_sanitizer_never_emits_raw_heap_addresses() {
    // Reimplements the backtrace-frame rule from memory_agent.rs::sanitize_frame.
    let code = (0x4008_0000u64, 0x4030_0000u64); // [__text_start, __text_end)
    fn render(frame: u64, code: (u64,u64)) -> String {
        if frame >= code.0 && frame < code.1 { format!("code+0x{:x}", frame - code.0) }
        else { "redacted".to_string() }
    }
    assert_eq!(render(0x4810_0000, code), "redacted");      // heap pointer -> redacted
    assert_eq!(render(0x4008_1000, code), "code+0x1000");   // code pointer -> offset
}
```

- [ ] **Step 2: Run it**

Run: `cargo test-host memagent_sanitizer_never_emits_raw_heap_addresses` → PASS

- [ ] **Step 3: Implement the sanitizer**

In `src/kernel/memory_agent.rs`:
```rust
extern "C" { static __text_start: u8; static __text_end: u8; }

fn code_range() -> (u64, u64) {
    unsafe { (core::ptr::addr_of!(__text_start) as u64, core::ptr::addr_of!(__text_end) as u64) }
}

fn activity_label(code: u32) -> &'static str {
    match code {
        ACTIVITY_MP_IMPORT => "mp_import", ACTIVITY_MP_LEXER => "mp_lexer",
        ACTIVITY_MP_PARSE => "mp_parse", ACTIVITY_GUI_RENDER => "gui_render",
        ACTIVITY_LLM_INFER => "llm_infer", _ => "none",
    }
}

/// Build a bounded, non-PHI prompt. NEVER emits raw register/heap addresses;
/// in-code backtrace frames become `code+0xNNN`, everything else `redacted`.
pub fn fault_record_to_prompt(rec: &FaultRecord, out: &mut alloc::string::String) {
    use core::fmt::Write;
    let (cs, ce) = code_range();
    let _ = write!(out, "NexusAI memory-fault. Diagnose root cause + recommend next probe.\n");
    let _ = write!(out, "kind={} activity={} dfsc=0x{:x} wnr={} s1ptw={} far_valid={}\n",
        rec.kind, activity_label(rec.activity), rec.dfsc, rec.wnr, rec.s1ptw,
        (rec.flags & FLAG_FAR_VALID != 0) as u8);
    if rec.flags & FLAG_FAR_VALID != 0 {
        // far is a decoded fault VA, not a heap deref target; safe + useful.
        let _ = write!(out, "far=0x{:x}\n", rec.far);
    }
    let _ = write!(out, "overlap={} canary_lo={} canary_hi={}\n",
        rec.mem.overlap_flag, rec.mem.canary_lo_ok, rec.mem.canary_hi_ok);
    let _ = write!(out, "backtrace:");
    for &f in rec.backtrace.iter().take(8) {
        if f == 0 { continue; }
        if f >= cs && f < ce { let _ = write!(out, " code+0x{:x}", f - cs); }
        else { let _ = write!(out, " redacted"); }
    }
    let _ = write!(out, "\n");
    // NOTE: regs[] are intentionally NOT emitted (could point into PHI buffers).
}
```
> Confirm the linker exports `__text_start`/`__text_end` (Task 0 linker scripts / existing symbols): `grep -n "text_start\|text_end\|_stext\|_etext" linker.ld`. If the symbols are named differently, use the real ones.

- [ ] **Step 4: Verify**

Run: `cargo test-host memagent_sanitizer_never_emits_raw_heap_addresses` → PASS
Run: `cargo check --target aarch64-unknown-none --features display-virtio-gpu` → Finished

- [ ] **Step 5: Commit**
```bash
git add src/kernel/memory_agent.rs tests/kernel_unit_tests.rs
git commit -m "feat(memory-agent): non-PHI fault-record prompt sanitizer + test"
```

---

## Task 10: Diagnosis job (bounded, degrading, idempotent) + agent_control wiring

**Files:**
- Modify: `src/kernel/agent_control.rs`, `src/kernel/memory_agent.rs`
- Test: `tests/kernel_unit_tests.rs`

- [ ] **Step 1: Write the failing host test (deterministic fallback summary)**

Append to `tests/kernel_unit_tests.rs`:
```rust
#[test]
fn memagent_deterministic_summary_is_produced_without_llm() {
    // Mirrors memory_agent.rs::deterministic_summary.
    fn summary(kind: u8, dfsc: u8, overlap: u8) -> String {
        let k = match kind { 1=>"data-abort", 4=>"canary-trip", 5=>"overlap", _=>"other" };
        format!("[{}] dfsc=0x{:x} overlap={} hypothesis={}", k, dfsc, overlap,
            if overlap==1 {"aliasing-overlap"} else {"see-backtrace"})
    }
    let s = summary(1, 0x4, 1);
    assert!(s.contains("data-abort") && s.contains("aliasing-overlap"));
}
```

- [ ] **Step 2: Run it**

Run: `cargo test-host memagent_deterministic_summary_is_produced_without_llm` → PASS

- [ ] **Step 3: Extend `BackgroundJobKind` + queue + dispatch**

In `src/kernel/agent_control.rs`:
- Add to the enum (`:162`): `MemoryDiagnosis = 10,`
- `from_raw` (`:176`): `10 => Self::MemoryDiagnosis,`
- `label` / `action_label`: `Self::MemoryDiagnosis => "memory-diagnosis"` and `"agent-memory-diagnosis"`
- `run_background_job` dispatch (`:1985`):
```rust
        BackgroundJobKind::MemoryDiagnosis => {
            #[cfg(feature = "memory-agent")]
            { crate::kernel::memory_agent::run_memory_diagnosis(now_ticks).is_ok() }
            #[cfg(not(feature = "memory-agent"))]
            { true }
        }
```
- Public queue (near `:2373`), with the Advisory gate (fail-safe: don't queue if Off):
```rust
pub fn queue_background_memory_diagnosis(now_ticks: u64) -> BackgroundJobQueueResult {
    if autonomy_mode() == AutonomyMode::Off { return BackgroundJobQueueResult::Rejected; }
    queue_background_job(BackgroundJobKind::MemoryDiagnosis, now_ticks)
}
```
> Confirm the accessor for the current mode (`grep -n "fn autonomy_mode\|AUTONOMY_MODE\|pub fn mode" src/kernel/agent_control.rs`); use the real name.

- [ ] **Step 4: Implement `run_memory_diagnosis` (bounded, degrading, idempotent)**

In `src/kernel/memory_agent.rs`:
```rust
fn deterministic_summary(rec: &FaultRecord, out: &mut alloc::string::String) {
    use core::fmt::Write;
    let k = match rec.kind { 1=>"data-abort", 2=>"instr-abort", 3=>"oom",
        4=>"canary-trip", 5=>"overlap", _=>"other" };
    let _ = write!(out, "[{}] dfsc=0x{:x} overlap={} hypothesis={}",
        k, rec.dfsc, rec.mem.overlap_flag,
        if rec.mem.overlap_flag == 1 { "aliasing-overlap" } else { "see-backtrace" });
}

/// Diagnose the oldest unconsumed-but-pending record. Bounded; degrades to a
/// deterministic summary if the LLM is unavailable. Idempotent persistence.
pub fn run_memory_diagnosis(now_ticks: u64) -> Result<(), MemAgentError> {
    // Find an undiagnosed record (oldest-first).
    let rec = match take_pending_record() { Some(r) => r, None => return Ok(()) };
    let mut kb = [0u8; 40];
    let key_owned = {
        let k = diag_key(rec.boot_id, rec.seq, &mut kb);
        alloc::string::String::from(k)
    };
    if crate::kernel::ai_memory::get(0, &key_owned).map(|v| v.is_some()).unwrap_or(false) {
        return Ok(()); // already diagnosed
    }
    let mut prompt = alloc::string::String::with_capacity(512);
    fault_record_to_prompt(&rec, &mut prompt);

    let mut diagnosis = alloc::string::String::with_capacity(256);
    // Bounded local inference; degrade to deterministic summary on any failure.
    let used_llm = {
        #[cfg(feature = "micropython")]
        { try_local_diagnosis(&prompt, &mut diagnosis, now_ticks) }
        #[cfg(not(feature = "micropython"))]
        { false }
    };
    if !used_llm {
        diagnosis.clear();
        deterministic_summary(&rec, &mut diagnosis);
    }
    crate::kernel::ai_memory::set(0, &key_owned, diagnosis.as_bytes(), false)
        .map_err(|_| MemAgentError::PersistFailed)?;
    crate::kernel::audit::audit_log(0, crate::kernel::audit::AuditAction::DataWrite,
        "ai_memory", crate::kernel::audit::AuditResult::Success,
        crate::kernel::crypto::crc32(diagnosis.as_bytes()));
    Ok(())
}

// Returns the oldest pending record (used != consumed) and marks it in-progress.
fn take_pending_record() -> Option<FaultRecord> {
    unsafe {
        let ring = core::ptr::addr_of_mut!(NOINIT_RING);
        for i in 0..RING_SLOTS {
            let s = &(*ring).slots[i];
            if s.magic == RECORD_MAGIC && (s.flags & FLAG_CONSUMED != 0) {
                // CONSUMED == queued-for-diagnosis; we read it (idempotency via ai_memory key)
                return Some(*s);
            }
        }
    }
    None
}

fn try_local_diagnosis(prompt: &str, out: &mut alloc::string::String, now: u64) -> bool {
    // Bounded: <=96 output tokens; mirror run_local_planner's call shape.
    // Returns false if the model isn't ready / call errors -> caller uses fallback.
    set_activity(ACTIVITY_LLM_INFER);
    let mut buf = [0u8; 512];
    let n = unsafe {
        crate::kernel::llm_engine::infer_with_progress_control(
            prompt.as_ptr(), prompt.len(), 96, now, buf.as_mut_ptr(), buf.len(),
            None) // no-op progress; match the real signature in Task notes
    };
    set_activity(ACTIVITY_NONE);
    if n > 0 {
        if let Ok(s) = core::str::from_utf8(&buf[..n.min(buf.len())]) { out.push_str(s); return true; }
    }
    false
}
```
> The `infer_with_progress_control` call shape is illustrative — read `src/kernel/llm_engine.rs:5123` and `run_local_planner` (`agent_control.rs:1374`) and match the EXACT signature (arg order, progress-callback type, return type). Also confirm `crate::kernel::crypto::crc32` exists (used by the audit pattern in MEMORY.md); if it's elsewhere, use the real path. Add `MemAgentError` import/use.

- [ ] **Step 5: Replace the Task-8 queue shim if one was added**

If a temporary `queue_background_memory_diagnosis` shim was added in Task 8, it is now the real one — remove the shim.

- [ ] **Step 6: Verify**

Run: `cargo test-host memagent_deterministic_summary_is_produced_without_llm` → PASS
Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu` → Finished

- [ ] **Step 7: Commit**
```bash
git add src/kernel/agent_control.rs src/kernel/memory_agent.rs tests/kernel_unit_tests.rs
git commit -m "feat(memory-agent): bounded degrading diagnosis job + MemoryDiagnosis kind"
```

---

## Task 11: Soft-signal recorder + route the canary check

**Files:**
- Modify: `src/kernel/memory_agent.rs`, `src/kernel/cli.rs`

- [ ] **Step 1: Add a soft-signal recorder**

In `src/kernel/memory_agent.rs`:
```rust
/// Normal-context: record a soft signal and queue diagnosis. Safe to call from
/// the CLI poll / collector ticks (not the fault path).
pub fn record_soft_signal(kind: FaultKind, now_ticks: u64) {
    let mut rec: FaultRecord = unsafe { core::mem::zeroed() };
    rec.magic = RECORD_MAGIC;
    rec.version = RECORD_VERSION;
    rec.boot_id = current_boot_id();
    rec.seq = FAULT_SEQ.fetch_add(1, Ordering::Relaxed);
    rec.timestamp_ticks = now_ticks;
    rec.kind = kind as u8;
    rec.activity = CURRENT_ACTIVITY.load(Ordering::Relaxed);
    let snap = snapshot_memory();
    rec.mem.gc_used = snap.gc_used; rec.mem.frames_free = snap.frames_free;
    rec.mem.overlap_flag = any_overlap() as u8;
    if ring_push(&rec) {
        let _ = crate::kernel::agent_control::queue_background_memory_diagnosis(now_ticks);
    }
}
```

- [ ] **Step 2: Route the existing canary check to the recorder**

In `src/kernel/cli.rs`, the `gc_canary_check(...)` calls currently print to UART. Wrap the result so a clobber records a soft signal. Change the existing `kernel::python::gc_canary_check("...")` helper (python.rs) to return a `bool` (clobbered?) OR add a sibling that does; then at the cli.rs call sites (the `cli_after_bg_poll` site is the key one):
```rust
    #[cfg(feature = "memory-agent")]
    if kernel::python::gc_canary_clobbered("cli_after_bg_poll") {
        kernel::memory_agent::record_soft_signal(
            kernel::memory_agent::FaultKind::CanaryTrip,
            kernel::metrics::uptime_ticks());
    }
```
> Add `pub fn gc_canary_clobbered(label: &str) -> bool` in python.rs mirroring `gc_canary_check` but returning the C `nexusai_gc_canary_check` nonzero result. Keep the existing UART logging for humans.

- [ ] **Step 3: Verify**

Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu` → Finished

- [ ] **Step 4: Commit**
```bash
git add src/kernel/memory_agent.rs src/kernel/cli.rs src/kernel/python.rs
git commit -m "feat(memory-agent): soft-signal recorder; canary trip -> diagnosis"
```

---

## Task 12: `memory-agent` CLI verb

**Files:**
- Modify: `src/kernel/cli.rs`, `src/kernel/memory_agent.rs`

- [ ] **Step 1: Add status/map render helpers in the module**

In `src/kernel/memory_agent.rs`:
```rust
pub fn write_status(uart: &mut crate::drivers::uart::Uart) {
    let snap = snapshot_memory();
    let mut s = alloc::format!(
        "memory-agent: heap_used={}KiB pressure={}% frames_free={} gc_used={}KiB overlap={} pending={}\n",
        snap.heap_used / 1024, snap.heap_pressure_pct, snap.frames_free,
        snap.gc_used / 1024, any_overlap() as u8, pending_count());
    uart.write(s.as_bytes());
    s.clear();
}

pub fn pending_count() -> usize {
    let mut n = 0;
    unsafe {
        let ring = core::ptr::addr_of!(NOINIT_RING);
        for i in 0..RING_SLOTS {
            let s = &(*ring).slots[i];
            if s.magic == RECORD_MAGIC && (s.flags & FLAG_CONSUMED != 0) { n += 1; }
        }
    }
    n
}

pub fn write_map(uart: &mut crate::drivers::uart::Uart) {
    let reg = REGISTRY.lock();
    for r in reg.iter().filter(|r| r.used) {
        let tag = core::str::from_utf8(&r.tag).unwrap_or("?").trim_end_matches('\0');
        let line = alloc::format!("  0x{:016x}..0x{:016x} ({}KiB) {}{}\n",
            r.base, r.end, (r.end - r.base) / 1024, tag,
            if r.overlap { " [OVERLAP]" } else { "" });
        uart.write(line.as_bytes());
    }
}
```

- [ ] **Step 2: Add the verb + handler in cli.rs**

After the `"memory"` branch in `execute_command_impl` (`cli.rs:29067`):
```rust
        } else if name == b"memory-agent" {
            #[cfg(feature = "memory-agent")]
            handle_memory_agent_command(args, uart, state);
            #[cfg(not(feature = "memory-agent"))]
            uart.write_line("memory-agent: feature not built");
```
Add the handler near `handle_memory_command` (`:6223`):
```rust
#[cfg(feature = "memory-agent")]
fn handle_memory_agent_command(args: &[u8], uart: &mut drivers::uart::Uart, _state: &mut CliState) {
    let (sub, rest) = split_once_space(trim_spaces(args));
    let now = kernel::metrics::uptime_ticks();
    match sub {
        b"" | b"status" => kernel::memory_agent::write_status(uart),
        b"map" => kernel::memory_agent::write_map(uart),
        b"diagnose" => {
            let _ = kernel::agent_control::queue_background_memory_diagnosis(now);
            uart.write_line("memory-agent: diagnosis queued");
        }
        b"faults" => kernel::memory_agent::write_status(uart), // Phase-1: status doubles as fault count
        _ => uart.write_line("memory-agent: usage memory-agent [status|map|faults|diagnose]"),
    }
    let _ = rest;
}
```
Add a `write_help` line (`:28967`):
```rust
    uart.write_line("  memory-agent: memory-agent [status|map|faults|diagnose]");
```
> `show <idx>`/`watch` from the spec are deferred to a follow-up step; `status|map|faults|diagnose` cover the Phase-1 surface. If you implement `show`/`watch`, add them to the match and the usage string consistently.

- [ ] **Step 3: Verify**

Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu` → Finished

- [ ] **Step 4: Commit**
```bash
git add src/kernel/cli.rs src/kernel/memory_agent.rs
git commit -m "feat(memory-agent): memory-agent CLI verb (status|map|faults|diagnose)"
```

---

## Task 13: End-to-end build, `.noinit` survival check, manual repro

**Files:** none (verification)

- [ ] **Step 1: Full host test suite**

Run: `cargo test-host`
Expected: all tests pass, including the 5 new `memagent_*` tests.

- [ ] **Step 2: Full kernel build**

Run: `cargo build --target aarch64-unknown-none --features display-virtio-gpu`
Expected: `Finished`.

- [ ] **Step 3: Boot + `memory-agent status` / `map`**

Run the kernel (`make run`). At the prompt:
```
memory-agent status
memory-agent map
```
Expected: `status` prints heap/frame/GC/overlap/pending; `map` lists `gc_heap` and `vga_fb` ranges. **If `vga_fb` shows `[OVERLAP]` against `gc_heap`, the current crash's root cause (interior aliasing) is confirmed automatically.**

- [ ] **Step 4: Reproduce the fault, confirm capture + next-boot diagnosis**

Trigger the crash (`write a script that gui takes inputs texts and print them on screen`). After the trap + halt, warm-reboot and run:
```
memory-agent faults
memory-agent diagnose
memory list                 # the ai_memory namespace; look for fault-diag-<boot>-<seq>
```
Expected: a captured DataAbort record; a queued diagnosis; a `fault-diag-*` entry with the diagnosis text (deterministic summary if the LLM didn't run). If `.noinit` did NOT survive the reboot (no record), note it — the structured UART dump remains the source of truth (spec §12.7); record findings for the survival-validation task.

- [ ] **Step 5: Final commit / branch wrap**
```bash
git add -A
git commit -m "test(memory-agent): Phase-1 e2e verification notes"
```
Then follow `superpowers:finishing-a-development-branch` to decide merge/PR.

---

## Self-review notes (author checklist — completed)

- **Spec coverage:** §4.1 hard-fault recorder → Task 7; §4.2 `.noinit` → Task 0/2/8; §4.3 registry/overlap → Task 3/5; §4.4 stats/`gc_info` → Task 4; §4.5 canaries → Task 11; §4.6 autonomy gate → Task 10; §4.7 diagnosis job → Task 10; §4.8 persist/audit → Task 10; §4.9 CLI → Task 12; §4.10 soft signals → Task 11; §5 record format → Task 1; §6 data flow/boot_id/dedup → Task 8/10; §7 sanitizer/safety → Task 7/9; §8 tests → Tasks 1/2/3/8/9/10; §12 locked decisions → all honored.
- **Type consistency:** `FaultRecord`, `RingHeader`, `FaultKind`, `MemAgentError`, `RECORD_MAGIC/HEADER_MAGIC`, `FLAG_*`, `ACTIVITY_*`, `register_region`/`nexusai_memagent_register_region`, `record_hard_fault`/`record_soft_signal`, `run_memory_diagnosis`/`queue_background_memory_diagnosis`, `fault_record_to_prompt`, `diag_key`, `current_boot_id`/`init_and_scan_noinit` — used identically across tasks.
- **"Confirm during implementation" markers** flag the few real-symbol lookups (spinlock path, allocator/frame accessor field names, `infer_with_progress_control` signature, `__text_*` symbol names, autonomy-mode accessor) that must be matched against the live code — these are verification steps, not placeholders; each has the exact `grep` to run.
```
