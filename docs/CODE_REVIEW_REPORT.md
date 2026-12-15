# NexusAI OS — Deep Code Review Report

**Scope:** `src/` (kernel, arch, drivers) and `tests/`
**Target:** AArch64 bare-metal (QEMU virt, RK3588, Raspberry Pi)
**Language:** Rust (no_std, no_main)
**Date:** 2025

## Finalization Status — 2026-05-06

This report is a historical deep review. Treat each finding below as a backlog
item that must be re-validated against the current tree before implementation.
Several high-priority findings have already been addressed in code, including:

- allocator zero-alignment and corrupted free-list bounds checks
- frame allocator ABA hardening and page-aligned frame range start
- shared-memory allocation cleanup on full SHM table
- exception register dump slot correction for x0-x3
- constant-time signature comparison length handling
- ECDSA-P256 verification across both compressed Y-parity encodings
- pipe read/write endpoint direction validation
- RBAC dummy salt/password-length hardening and registry locking
- trusted-key stack-copy avoidance and release fencing
- OTA persistence sequence CAS fix
- LLM worker active-job publication hardening
- metrics boot-tick CAS initialization and NPU drop serialization
- AArch64 interrupt enable ordering and GIC SPI enablement

The 2026-05-06 finalization pass additionally removed process-table reference
escapes from `get_process`, `get_process_by_slot`, and `schedule_next`; process
lookups now return owned snapshots and dispatch returns only TTBR0. Verification
performed in this pass:

- `cargo test --test kernel_unit_tests --target aarch64-apple-darwin` — passed
  (110 tests at the time of this report; the suite has grown since — rerun for the current count)
- `cargo check --target aarch64-unknown-none --no-default-features` — passed
- `cargo clippy --target aarch64-unknown-none --no-default-features -- -D warnings`
  — still blocked by repository-wide pre-existing Clippy findings outside this
  pass, after fixing the build-script `&PathBuf` parameter warnings
- `cargo fmt --check` — still blocked by repository-wide pre-existing formatting
  drift; do not run a global formatter pass unless broad churn is intended

---

## Severity Legend

| Tag | Meaning |
|-----|---------|
| 🔴 CRITICAL | Exploitable vulnerability, UB likely in normal use, data corruption |
| 🟠 HIGH | Likely crash, security flaw, or significant correctness bug |
| 🟡 MEDIUM | Race condition, logic error, or misuse hazard |
| 🔵 LOW | Code smell, performance issue, or defensive hardening gap |

---

## Table of Contents

1. [Architecture-Wide Patterns](#1-architecture-wide-patterns)
2. [src/kernel/allocator.rs](#2-srckernelallocatorsrs)
3. [src/kernel/frame_allocator.rs](#3-srckernelframe_allocatorsrs)
4. [src/kernel/memory.rs](#4-srckernel_memorysrs)
5. [src/kernel/interrupts.rs](#5-srckernelinterruptssrs)
6. [src/kernel/process.rs](#6-srckernelprocesssrs)
7. [src/kernel/scheduler.rs](#7-srckernelschedulersrs)
8. [src/kernel/crypto.rs](#8-srckernelcryptosrs)
9. [src/kernel/crypto_backend.rs](#9-srckernelcrypto_backendsrs)
10. [src/kernel/ssh.rs](#10-srckernelsshsrs)
11. [src/kernel/session.rs](#11-srckernelsessionsrs)
12. [src/kernel/ipc.rs](#12-srckernelipcsrs)
13. [src/kernel/rbac.rs](#13-srckernelrbacsrs)
14. [src/kernel/security.rs](#14-srckernelsecuritysrs)
15. [src/kernel/ota.rs](#15-srckernelotasrs)
16. [src/kernel/supervisor.rs](#16-srckernelsupervisorsrs)
17. [src/kernel/llm_workers.rs](#17-srckernelllm_workerssrs)
18. [src/kernel/rag.rs](#18-srckernelragsrs)
19. [src/kernel/logging.rs](#19-srckernelloggingsrs)
20. [src/kernel/metrics.rs](#20-srckernelmetricssrs)
21. [src/kernel/syscall.rs](#21-srckernelsyscallsrs)
22. [src/arch/aarch64.rs](#22-srcarchaarch64srs)
23. [src/drivers/gic.rs](#23-srcdriversgicsrs)
24. [src/drivers/uart.rs](#24-srcdriversusartsrs)
25. [tests/kernel_unit_tests.rs](#25-testskernel_unit_testssrs)

---

## 1. Architecture-Wide Patterns

### 1-A 🔴 CRITICAL — `static mut` without type-system-enforced synchronization

**Files:** nearly all kernel modules
**Category:** Data Race / Undefined Behavior

Over 25 `static mut` globals across the kernel (e.g., `PROCESS_TABLE`, `PIPES`, `USER_REGISTRY`, `SHM_REGIONS`, `SIGNAL_QUEUES`, `TRUSTED_KEYS`, `CERT_SCOPE_POLICIES`) are guarded only by informal "called with IRQs disabled" comments. Rust does not enforce this invariant. A single missed `disable_interrupts()` call, or the arrival of a secondary core, produces a data race — which is UB in Rust regardless of whether memory corruption actually occurs.

**Fix:** Wrap every shared global in a `SpinLock<T>` or `Mutex<T>` that disables interrupts on acquisition (an IRQ-safe spinlock). Example pattern:

```rust
pub struct IrqSpinlock<T> {
    lock: AtomicBool,
    data: UnsafeCell<T>,
}
impl<T> IrqSpinlock<T> {
    pub fn lock(&self) -> IrqGuard<'_, T> {
        crate::arch::aarch64::disable_interrupts();
        while self.lock.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {}
        IrqGuard { inner: self }
    }
}
impl<T> Drop for IrqGuard<'_, T> {
    fn drop(&mut self) {
        self.inner.lock.store(false, Ordering::Release);
        crate::arch::aarch64::enable_interrupts();
    }
}
```

---

### 1-B 🟠 HIGH — Spinlock acquired without disabling IRQs

**Files:** `allocator.rs`, `ssh.rs`, `logging.rs`, `session.rs`
**Category:** Deadlock

Several modules acquire a spinlock (or an `UnsafeCell`-based "lock") without first disabling IRQs. If an IRQ fires on the same CPU while the lock is held, and the IRQ handler attempts the same acquisition, the CPU deadlocks.

Notably `allocator.rs`: the OOM path calls `uart::write_line` **inside** the spinlock, and the UART driver itself may try to allocate. If an IRQ fires between the spinlock acquire and the UART call, any allocation attempt in the IRQ handler deadlocks.

**Fix:** Always pair `disable_interrupts()` / `enable_interrupts()` around spinlock critical sections, or use the `IrqSpinlock` from 1-A.

---

### 1-C 🟡 MEDIUM — `UnsafeCell` "single-threaded" contracts not documented at module level

**Files:** `ssh.rs`, `logging.rs`, `metrics.rs`, `session.rs`
**Category:** Undocumented Invariant

Multiple modules use `UnsafeCell<T>` wrapped in a `GlobalFoo` struct with `unsafe impl Sync`. The safety argument is "single-core cooperative scheduler". As secondary cores come online this invariant breaks silently; there is no compile-time or runtime enforcement. At minimum each such module must document which core is the owner and `debug_assert!` that assertion at entry.

---

## 2. src/kernel/allocator.rs

### 2-1 🟠 HIGH — `align_up` does not validate zero-align; internal uses skip the public check

**Lines:** 8–9, `GlobalAlloc::alloc` path
**Category:** Logic Error

`align_up(value, align)` uses `saturating_sub(1)` so if `align == 0` the mask is 0 and the function silently returns `value` unchanged. The public `alloc()` method validates `align != 0`, but internal free-list path calls `align_up` after `cur % align == 0` — if `align` is ever 0 here (corrupted header), division by zero occurs before the check.

**Fix:**
```rust
fn align_up(value: usize, align: usize) -> usize {
    assert!(align.is_power_of_two(), "align must be nonzero power of two");
    (value + align - 1) & !(align - 1)
}
```

---

### 2-2 🟠 HIGH — Free-list node pointer not bounds-checked before dereference

**Line:** 107 (`let blk_size = *p`)
**Category:** Undefined Behavior

`p` is cast from `cur` (a `usize` stored in the free list). A double-free or write-after-free corrupting the free list will cause a wild pointer dereference here with no safety net.

**Fix:** Validate that `cur` falls within the heap range before casting:
```rust
let heap = crate::kernel::memory::heap_range();
assert!(cur >= heap.start && cur + HDR <= heap.end, "allocator: free list corrupted");
```

---

### 2-3 🟡 MEDIUM — Alignment check uses payload address but block alignment may differ

**Lines:** 103–121
**Category:** Logic Error

The free-list search checks `cur % align == 0` where `cur` is the stored payload address. A block whose payload is naturally 8-byte aligned can be returned to satisfy a 64-byte alignment request if the user coincidentally requested 64-byte alignment when freeing it — except no alignment is stored in the header, so `cur % align == 0` can accidentally pass for wrong alignment values on large aligned chunks of memory. The block could be returned when it was originally allocated at a different alignment.

**Fix:** Store the required alignment (or round up the block start to required alignment and account for wasted prefix bytes) in the free-list header.

---

### 2-4 🔵 LOW — OOM path calls UART inside spinlock

**Lines:** `alloc` OOM branch
**Category:** Lock Hierarchy Violation

On allocation failure the kernel prints a message via UART. UART output is not lock-free; on multi-core or interrupt-driven systems this calls into driver code while holding the allocator spinlock, violating lock ordering. Even on single-core, an NMI-style FIQ can trigger here.

**Fix:** Set a flag, release the lock, then print.

---

## 3. src/kernel/frame_allocator.rs

### 3-1 🟠 HIGH — ABA problem in Treiber-stack `free_frame`

**Lines:** 98–116
**Category:** Memory Safety (ABA Race)

The CAS loop in `free_frame` loads `old_head`, builds a new node at `frame` with `next = old_head`, then CAS-swaps `FREE_HEAD`. Between the load and the CAS, another core can pop `old_head`, use the frame (writing arbitrary data), and push a different frame at the same address. The CAS succeeds with a stale `old_head` now pointing to live data. On AArch64 with LL/SC this is partially mitigated but not fully safe without hazard pointers.

**Fix:** Use a generation counter in the pointer (tagged pointer or stamped reference) or switch to a ticket-based allocator for the free list.

---

### 3-2 🟡 MEDIUM — `alloc_frames(count)` does not guarantee page-aligned start

**Line:** `alloc_frames` return of `current`
**Category:** Alignment

`range.start` is derived from `heap_range().end` rounded up, but `heap_range()` itself depends on `HEAP_SIZE` constants. If `HEAP_SIZE` is not a multiple of `PAGE_SIZE_4K`, `range.start` is not page-aligned, and every frame returned is misaligned. Callers (e.g., `shm_create`, page-table setup) assume page alignment.

**Fix:** Enforce `range.start = align_up(heap_range().end, PAGE_SIZE_4K)` explicitly in `FrameAllocator::init`.

---

### 3-3 🟡 MEDIUM — `shm_create` leaks frames when SHM table is full

**ipc.rs, Lines:** 268–280
**Category:** Resource Leak

`alloc_frames(pages)` succeeds, but if all `SHM_REGIONS` slots are in use the function returns `None` without freeing the allocated frames. Those physical pages are permanently leaked.

**Fix:**
```rust
let addr = crate::kernel::frame_allocator::PAGE_FRAMES.alloc_frames(pages)?;
// find a free slot — if none, free the frames before returning
let slot = unsafe { SHM_REGIONS.iter_mut().enumerate().find(|(_, r)| !r.in_use) };
let Some((i, region)) = slot else {
    for p in 0..pages {
        unsafe { crate::kernel::frame_allocator::PAGE_FRAMES.free_frame(addr + p * page_size); }
    }
    return None;
};
```

---

## 4. src/kernel/memory.rs

### 4-1 🟡 MEDIUM — `align_up` const fn can overflow for large values

**Line:** 249
**Category:** Integer Overflow

`value + (align - 1)` in the `const fn align_up` has no overflow check. For `value = usize::MAX - 1` and `align = 2` this overflows.

**Fix:**
```rust
const fn align_up(value: usize, align: usize) -> usize {
    value.wrapping_add(align - 1) & !(align - 1)
}
```

---

### 4-2 🔵 LOW — `ram_size * 3 / 4` unchecked multiplication

**Line:** 228
**Category:** Latent Overflow

On a future system with >8 TB RAM this overflows `usize` on a 64-bit target (extremely unlikely but present as a latent bug).

**Fix:** Use `ram_size.saturating_mul(3) / 4`.

---

## 5. src/kernel/interrupts.rs

### 5-1 🔴 CRITICAL — Wrong register slot indices in exception dump

**Lines:** 112–131
**Category:** Correctness Bug / Misleading Debug Output

The exception default handler prints registers from the saved register array using indices like `reg(30)`, `reg(31)`, `reg(28)`, `reg(29)` for what it labels as "x0, x1, x2, x3". If `boot.S` stores the trap frame with `x0` at slot 0, `x1` at slot 1, etc. (the standard AArch64 convention), then these indices print `x30`, `x31`, `x28`, `x29` instead of `x0`–`x3`. Every exception diagnostic silently displays the wrong registers. This makes crash debugging impossible.

**Fix:** Verify the exact trap frame layout in `boot.S`. If the standard sequential layout is used, use `reg(0)` through `reg(3)`:
```rust
crate::kprint!("  x0={:#018x} x1={:#018x}\n", reg(0), reg(1));
crate::kprint!("  x2={:#018x} x3={:#018x}\n", reg(2), reg(3));
```

---

### 5-2 🟠 HIGH — No bounds check on `saved_regs` pointer

**Line:** 105
**Category:** Out-of-bounds Read

`saved_regs` is a `*const u64` received from assembly. The handler reads up to `reg(31)` (index 31 × 8 = offset 248). There is no validation that the pointed-to buffer is at least 256 bytes. A bug in boot.S could supply a smaller buffer, causing OOB reads = UB.

**Fix:** Pass the frame size from assembly and assert `size >= 32 * size_of::<u64>()`.

---

## 6. src/kernel/process.rs

### 6-1 🔴 CRITICAL — `static mut PROCESS_TABLE` accessed without enforced synchronization

**Line:** 108
**Category:** Data Race / UB

All access to `PROCESS_TABLE` is marked with "IRQs disabled" comments but this is not enforced by the type system. One missed call site creates a data race = UB. See Architecture-Wide issue 1-A.

---

### 6-2 🟠 HIGH — PID counter wraps to `PID_INVALID` without guard

**Line:** 142
**Category:** Logic Error

`NEXT_PID.fetch_add(1, Ordering::AcqRel)` is a `u16`. After 65534 spawns it wraps to 0, and shortly after reaches `0xFFFF` (`PID_INVALID`). A process assigned `PID_INVALID` becomes invisible to `get_process()` and any function that compares against `PID_INVALID`.

**Fix:**
```rust
let pid = NEXT_PID.fetch_add(1, Ordering::AcqRel);
// Skip PID_INVALID
if pid == PID_INVALID { NEXT_PID.fetch_add(1, Ordering::AcqRel) } else { pid }
```
Also recycle freed PIDs to avoid exhaustion.

---

### 6-3 🟠 HIGH — `schedule_next` returns `&'static SavedRegisters` from `static mut`

**Lines:** 241–270
**Category:** Lifetime / Aliasing UB

Returning `&'static mut SavedRegisters` from `static mut PROCESS_TABLE` means the caller holds an alias to the table entry. Any subsequent call that modifies the table (e.g., `spawn_process`) is a second mutable borrow = UB under Rust's alias rules.

**Fix:** Return an owned copy of `SavedRegisters` or use `NonNull<SavedRegisters>` with explicit lifetime annotation scoped to a critical section guard.

---

### 6-4 🟡 MEDIUM — `tlbi vmalle1` flushes all EL1 TLB entries including kernel

**Lines:** 274–290 (`switch_address_space`)
**Category:** Performance / Correctness

`tlbi vmalle1` invalidates every EL1 TLB entry. For a multi-process OS this is too aggressive: kernel mappings also get flushed, adding overhead on every context switch and potentially causing issues if kernel TLB fills are not immediately refilled.

**Fix:** If ASIDs are provisioned, use `tlbi aside1, <asid>` to flush only the outgoing process's entries. If not, use `tlbi vaae1` per-range or assign ASID 0 to kernel and ASID 1+ to user processes.

---

## 7. src/kernel/scheduler.rs

### 7-1 🟡 MEDIUM — `cli::poll()` called inside dispatch loop without re-entrancy guard

**Lines:** 137–141
**Category:** Re-entrancy Hazard

`crate::kernel::cli::poll()` and `crate::drivers::virtio_input::poll()` are called inside `dispatch_due_on_cpu`. If either function attempts to schedule new tasks or calls back into the scheduler, it could trigger unbounded recursion or task state corruption.

**Fix:** Factor out input polling to a separate dedicated task scheduled at lower priority, not embedded in the dispatch loop.

---

### 7-2 🟡 MEDIUM — Elapsed timer cast to `i64` can cause spurious task firing

**Line:** 116
**Category:** Integer Arithmetic

`let elapsed = now_ticks.wrapping_sub(task.next_deadline) as i64` — a large wrapping difference (e.g., after a timer reset) appears as a large positive `i64`, causing all tasks to be dispatched simultaneously. The snap-forward guard at line 123 mitigates this but not for all values.

**Fix:** Use `now_ticks.checked_sub(task.next_deadline).unwrap_or(0)` and handle timer resets explicitly by re-seeding `next_deadline = now_ticks`.

---

### 7-3 🔵 LOW — `preempt_requested` is a plain bool, unsafe from IRQ context

**Lines:** 36, 158–170
**Category:** TOCTOU

`preempt_requested` is a plain field (not `AtomicBool`). If an IRQ handler sets it while the main thread reads it, the read is a data race.

**Fix:** Change to `AtomicBool` with `Relaxed` ordering for the flag itself (since the scheduler loop acts as the sequencing point).

---

## 8. src/kernel/crypto.rs

### 8-1 🟠 HIGH — `const_time_cmp` is not fully constant-time

**Lines:** 281–288
**Category:** Timing Side-Channel

The function loops for `min(a.len(), b.len())` iterations. An attacker who controls the input length can vary the loop count and measure timing to infer string content. A truly constant-time comparison must always iterate `max(a.len(), b.len())` or a fixed maximum.

**Fix:**
```rust
fn const_time_cmp(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = if a.len() != b.len() { 1u8 } else { 0u8 };
    for i in 0..max_len {
        let a_byte = if i < a.len() { a[i] } else { 0 };
        let b_byte = if i < b.len() { b[i] } else { 0 };
        diff |= a_byte ^ b_byte;
    }
    diff == 0
}
```

---

### 8-2 🟡 MEDIUM — `derive_key` returns wrong error for invalid iteration count

**Line:** 153
**Category:** API Misuse

`derive_key` returns `CryptoError::InvalidKeySize` when the iteration count is invalid. The error variant name is misleading and will confuse callers diagnosing PBKDF2 failures.

**Fix:** Add `CryptoError::WeakParameters` or `CryptoError::InvalidIterationCount` and use it here.

---

### 8-3 🔵 LOW — `random_bytes(0)` returns empty Vec without diagnostic

**Lines:** 267–270
**Category:** Silent Misuse

Returning an empty `Vec` for size 0 is benign but can mask callers that pass 0 by mistake (e.g., an uninitialized length variable).

**Fix:** `debug_assert!(size > 0, "random_bytes called with size=0")`.

---

## 9. src/kernel/crypto_backend.rs

### 9-1 🔴 CRITICAL — ECDSA-P256 verification always assumes even Y-parity

**Lines:** 62–65
**Category:** Security — Signature Verification Bypass

The function unconditionally prepends `0x02` (even Y parity) to construct the compressed public key point. EC public keys with odd Y-coordinate (`0x03` prefix) will fail verification and return `false`. This silently rejects approximately 50% of all valid ECDSA-P256 public keys, which can be used for:

1. **DoS on OTA updates** — any OTA artifact signed with an odd-Y key is permanently rejected.
2. **Key confusion** — an attacker who can choose which key is provisioned could substitute an even-Y variant, bypassing revocation of an odd-Y key.

**Fix:** Pass the full uncompressed public key (65 bytes: `0x04 || X || Y`) or the correct compressed form (which requires knowing Y's parity from the public key material):
```rust
// Determine parity from the last byte of key.material or from a separate parity flag
let prefix = if key_y_is_odd { 0x03u8 } else { 0x02u8 };
```
Or store and supply 64-byte uncompressed X||Y directly.

---

## 10. src/kernel/ssh.rs

### 10-1 🟠 HIGH — `GlobalSsh` uses `UnsafeCell` without synchronization

**Lines:** 128, `with_mut` / `with_ref`
**Category:** Data Race

`GlobalSsh::with_mut` and `with_ref` directly dereference `UnsafeCell` with no lock or IRQ guard. If called from two threads/cores or from main context and an IRQ handler simultaneously, this is a data race = UB.

**Fix:** Wrap `GlobalSsh::inner` in an `IrqSpinlock<SshState>` (see 1-A).

---

### 10-2 🟡 MEDIUM — `remove_authorized_ed25519` leaves stale key bytes temporarily in memory

**Lines:** 334–339
**Category:** Key Material Exposure

The swap-and-shrink removal copies the last entry over the removed slot, then zeroes the original last slot. Between the copy and the zero, the raw key bytes of the removed entry still exist at their original slot address. While this is immediately zeroed, no memory fence ensures the compiler does not reorder or optimize out the zero.

**Fix:** Use `core::ptr::write_volatile` for the zeroing:
```rust
unsafe { core::ptr::write_volatile(&mut self.authorized_ed25519[last], [0u8; 32]); }
```

---

### 10-3 🔵 LOW — `count as u8` truncates silently if `SSH_AUTH_KEY_CAP` ever exceeds 255

**Line:** 360
**Category:** Fragile Encoding

Currently safe (`SSH_AUTH_KEY_CAP = 8`), but a future capacity increase past 255 would silently truncate. Add a compile-time assertion:
```rust
const _: () = assert!(SSH_AUTH_KEY_CAP <= 255, "auth key count does not fit in u8");
```

---

## 11. src/kernel/session.rs

### 11-1 🟠 HIGH — `set_cert_scope_policy` / `remove_cert_scope_policy` race on static mut table

**Lines:** 130–178
**Category:** Data Race

`CERT_SCOPE_POLICY_COUNT` is read atomically but writes to `static mut CERT_SCOPE_POLICIES` are unsynchronized. Two concurrent callers can both read the same count, both write to the same slot, or one reads a partially-written entry.

**Fix:** Protect both the count load and the array write with an IRQ-safe spinlock (see 1-A).

---

### 11-2 🟡 MEDIUM — Session ID uses `Relaxed` ordering

**Line:** 104
**Category:** Memory Ordering

`NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed)` on AArch64 does not guarantee that the session ID is visible in order relative to other stores (e.g., the session table entry write). Another core or IRQ handler might observe a freshly-assigned session ID before its table entry is written.

**Fix:** Use `Ordering::AcqRel` for the fetch_add and `Ordering::Release` for any subsequent store to the session table.

---

## 12. src/kernel/ipc.rs

### 12-1 🟠 HIGH — `pipe_write` / `pipe_read` do not validate fd direction

**Lines:** 98–126
**Category:** Logic Error / Data Integrity

`pipe_write` and `pipe_read` document that `fd` must be write-end (odd) or read-end (even) respectively, but neither function checks this. A process can call `pipe_read` with the write-end fd (or vice versa). Both ends map to the same ring buffer index (`fd / 2`), so the data still flows, but the `read_open` / `write_open` flags are bypassed — a process can read from a closed read-end or write to a closed write-end.

**Fix:**
```rust
// In pipe_write:
if fd & 1 == 0 { return Err(()); } // must be odd (write end)
// In pipe_read:
if fd & 1 != 0 { return Err(()); } // must be even (read end)
```

---

### 12-2 🟠 HIGH — `PIPES` and `SIGNAL_QUEUES` accessed without synchronization

**Lines:** 72, 196–198
**Category:** Data Race (see 1-A)

`static mut PIPES` and `static mut SIGNAL_QUEUES` are mutated from `pipe_create`, `pipe_write`, `pipe_read`, `signal_send`, and `signal_poll` with no locking. In a multi-process system where syscalls can be issued concurrently, this is a data race.

---

### 12-3 🔵 LOW — `signal_send` targets by slot index derived from slow linear scan

**Lines:** 203–209, `find_process_slot`
**Category:** Performance / API Design

`find_process_slot` performs an O(MAX_PROCESSES) linear scan on every `signal_send`. With a 64-entry process table this is fine, but the comment says "index = PID" in the array, which is misleading since the slot index ≠ PID.

**Fix:** Document clearly, or use a PID→slot hash map.

---

## 13. src/kernel/rbac.rs

### 13-1 🟡 MEDIUM — Timing equalization dummy PBKDF2 uses fixed all-zero salt

**Lines:** 313–316
**Category:** Timing Side-Channel (Partial)

When a user is not found, a dummy PBKDF2 derivation is run with a fixed `dummy_salt = [0u8; 16]`. An attacker can precompute the PBKDF2 output for likely passwords with this known salt and compare observed latency for "not found with known-salt" vs. "found with random-salt" to distinguish the two cases based on cache timing.

**Fix:** Use a per-boot randomly-generated dummy salt stored at startup:
```rust
static DUMMY_SALT: [u8; 16] = ...; // filled with CSPRNG bytes in init()
```

---

### 13-2 🟡 MEDIUM — No maximum password length — PBKDF2 DoS

**Line:** 237 (`password.len() < 8`)
**Category:** Denial of Service

Only a minimum length is checked. A process can pass a multi-megabyte "password" to `authenticate` or `register`, causing PBKDF2 with 600,000 iterations over a huge input to monopolize the CPU.

**Fix:**
```rust
const MAX_PASSWORD_LEN: usize = 1024;
if password.len() < 8 || password.len() > MAX_PASSWORD_LEN {
    return AuthResult::PasswordTooWeak;
}
```

---

### 13-3 🟠 HIGH — `static mut USER_REGISTRY` accessed without synchronization

**Lines:** 348–358
**Category:** Data Race (see 1-A)

`user_registry_mut()` returns `&'static mut UserRegistry` from `static mut`. Simultaneous calls to `authenticate` or `register` from different processes/cores race on the registry.

---

### 13-4 🔵 LOW — `Patient` role can read any patient's data

**Lines:** 105–108
**Category:** HIPAA Logic Gap

`Role::Patient` is granted `Permission::ReadPatientData` unconditionally, with no scope restriction to their own records. The RBAC matrix has no concept of per-resource ownership. A patient with any valid credential can read all other patients' data via the RBAC check alone.

**Fix:** Add a `ReadOwnPatientData` permission (or enforce row-level security at the data layer) and replace `ReadPatientData` in the Patient grant.

---

## 14. src/kernel/security.rs

### 14-1 🟠 HIGH — `key_index` copies entire `TRUSTED_KEYS` array to stack

**Line:** 54 (`unsafe { TRUSTED_KEYS }.iter().position(...)`)
**Category:** Key Material Exposure / Stack Copy

`unsafe { TRUSTED_KEYS }` creates a by-value copy of the entire array (5 entries × ~33 bytes = ~165 bytes) onto the stack. Key material now lives at two stack addresses simultaneously and may be visible in memory dumps or stack traces.

**Fix:** Use `unsafe { &TRUSTED_KEYS }.iter().position(...)` to borrow instead of copy.

---

### 14-2 🟠 HIGH — `provision_trusted_key` has no memory fence after write

**Lines:** 35–47
**Category:** Memory Ordering / Data Race

Writing to `TRUSTED_KEYS[i].material` through a raw `copy_from_slice` on `static mut` has no accompanying `fence(Ordering::Release)`. Another core calling `find_trusted_key` concurrently might see partial key bytes.

**Fix:** Add a `core::sync::atomic::fence(Ordering::Release)` after the key write, and wrap all accesses with an IRQ spinlock.

---

### 14-3 🔵 LOW — `key_material_provisioned` check is not constant-time

**Line:** 84
**Category:** Timing Side-Channel

`material.iter().any(|&byte| byte != 0)` short-circuits on the first non-zero byte. Timing of `find_trusted_key` leaks partial information about which bytes of the key are zero. While practically hard to exploit in a kernel context, it is contrary to the secure design intent.

**Fix:** Use a full-scan check: `material.iter().fold(0u8, |acc, &b| acc | b) != 0`.

---

## 15. src/kernel/ota.rs

### 15-1 🟠 HIGH — `next_persistence_sequence` has a TOCTOU on the counter store

**Lines:** 108–119
**Category:** Race Condition — Sequence Number Reuse

```rust
let mut next = PERSISTENCE_SEQUENCE_COUNTER.fetch_add(1, ...);
if next <= floor {
    next = floor.saturating_add(1);
    PERSISTENCE_SEQUENCE_COUNTER.store(capped, Ordering::Release); // ← non-atomic fixup
}
```

Two concurrent callers can both see `next <= floor` and both call `store(capped)`. One of their computed sequence numbers is overwritten. The next caller then gets `capped` again via `fetch_add`, causing **duplicate sequence numbers**. Duplicate sequence numbers defeat the replay-detection mechanism.

**Fix:** Use a CAS loop for the fixup:
```rust
loop {
    let cur = PERSISTENCE_SEQUENCE_COUNTER.load(Ordering::Acquire);
    if cur > floor { break; }
    let new_val = floor.saturating_add(1);
    if PERSISTENCE_SEQUENCE_COUNTER.compare_exchange(cur, new_val, Ordering::AcqRel, Ordering::Acquire).is_ok() { break; }
}
```

---

### 15-2 🟡 MEDIUM — OTA persistence uses SHA-256 XOR as an unauthenticated stream cipher

**Lines:** 196–215
**Category:** Cryptographic Weakness

`crypt_payload_section` uses `SHA256(key||nonce||counter) XOR plaintext` as encryption. SHA-256 is not a PRF or stream cipher; this construction has no formal security proof. While the HMAC tag provides authenticity, the confidentiality layer is non-standard and suboptimal (SHA-256 throughput is much lower than ChaCha20).

**Fix:** Replace with a standard AEAD such as `ChaCha20-Poly1305` or `AES-256-GCM`. If only confidentiality (not authentication) is needed here (authentication is handled by HMAC separately), use `ChaCha20` from a vetted crate or a simple CTR-mode with AES if hardware acceleration is available.

---

### 15-3 🔵 LOW — Monotonic counter may not be monotonic across power cycles

**Line:** 291 (`arch::monotonic::load_counter()`)
**Category:** Replay Attack Vector

The hardware monotonic counter (a software-incremented register) resets to 0 on power cycle in some implementations. If it resets, the sequence counter seeds from 0, allowing replay of old OTA state blobs with sequence numbers from a previous boot session.

**Fix:** Use a persistent NVRAM/flash counter (e.g., a dedicated sector of the OTA flash partition) as the floor, not a volatile RAM counter.

---

## 16. src/kernel/supervisor.rs

### 16-1 🟠 HIGH — `start_boot_services` transitions directly to `Running` without invoking service code

**Lines:** 109–116
**Category:** Logic Error — No Actual Service Restart

```rust
SERVICE_STATE[index].store(ServiceState::Starting as u8, ...);
SERVICE_STATE[index].store(ServiceState::Running as u8, ...); // immediately
```

No service initialization function is called. The supervisor changes the state machine flag but does not restart any actual service code. The heartbeat watchdog will then fire after `HEARTBEAT_STALL_SECS` seconds when the "running" service never sends a heartbeat, creating a restart loop.

The same pattern repeats in the `Faulted → restart` branch (lines 204–215).

**Fix:** Add function-pointer callbacks per service:
```rust
const SERVICE_INIT: [fn(); SERVICE_COUNT] = [
    scheduler::restart, telemetry::restart, ota::restart, ...
];
// call SERVICE_INIT[index]() before setting Running
```

---

### 16-2 🔵 LOW — `faulted` counter double-counts in stall watchdog path

**Lines:** 183–184
**Category:** Counter Logic Error

When the stall watchdog demotes a service to `Faulted`, the code increments both `summary.stalls_detected` and `summary.faulted`, then `continue`s. The `Faulted` arm (line 191) also increments `summary.faulted` for the same service on the next tick — so a freshly-stalled service is counted twice in `faulted` across two consecutive ticks.

---

## 17. src/kernel/llm_workers.rs

### 17-1 🔴 CRITICAL — TOCTOU race in `parallel_for` re-entrancy guard

**Lines:** 228–242
**Category:** Data Race / Memory Corruption

```rust
if ACTIVE_JOB.load(Ordering::Acquire) != null_ptr { panic!(...) }
// ← another core can enter here and also see null
ACTIVE_JOB.store(job_ptr, Ordering::Release);
```

The load and the store are not atomic. Two concurrent callers both observe `null`, both proceed, and both write to `JOB_STORAGE` — causing one to overwrite the other's job in progress.

**Fix:** Use a CAS to atomically claim the slot:
```rust
if ACTIVE_JOB.compare_exchange(null_ptr, job_ptr, Ordering::AcqRel, Ordering::Acquire).is_err() {
    panic!("parallel_for: re-entered");
}
```

---

### 17-2 🟠 HIGH — `in_flight` counter can become non-zero before `parallel_for` starts

**Lines:** 200–208, 306
**Category:** Race Condition

Workers from the previous call can increment `in_flight` (line 200: `in_flight.fetch_add(1)`) concurrently with the primary's check that `in_flight == 0` before the next `parallel_for`. A worker that sees the new `ACTIVE_JOB` right as the primary stores it can do so before the primary has verified the drained state.

**Fix:** Introduce a two-phase protocol: the primary waits for `in_flight == 0` and then CAS-claims the `ACTIVE_JOB` slot atomically, preventing any worker from incrementing `in_flight` before the claim.

---

## 18. src/kernel/rag.rs

### 18-1 🟡 MEDIUM — Spinlock held for entire chunking loop in `index_bytes`

**Lines:** 200–241
**Category:** Lock Contention

`STORE.acquire()` is called once before the chunking loop and released after. For large inputs this could block all other RAG queries for tens of milliseconds.

**Fix:** Hold the lock only while appending each chunk to the store; release it between chunk iterations to allow concurrent reads.

---

### 18-2 🔵 LOW — `n_out` shadowed variable is dead code

**Line:** 300–303
**Category:** Code Quality

`let mut n_out = 0usize` is declared and then immediately shadowed by `let n_out = unsafe { ... }`. The outer `mut` binding is never used. This will cause a compiler warning and indicates a copy-paste artifact.

**Fix:** Remove the outer `let mut n_out = 0;` binding.

---

## 19. src/kernel/logging.rs

### 19-1 🟠 HIGH — Audit log MAC uses a hardcoded key baked into the binary

**Line:** 24 (`const LOG_MAC_KEY: u64 = 0x7A0C_B4D1_58E2_912F`)
**Category:** Security — MAC Forgery

The FNV1a MAC over audit log entries uses a compile-time constant key. Any party with a copy of the binary can compute valid MACs for forged log entries. The chaining provides tamper-evidence between entries but not authentication.

**Fix:** Derive the MAC key from a device-unique secret (e.g., the HMAC key provisioned in `security.rs`) at runtime. At minimum use an HMAC-SHA256 with the provisioned key rather than FNV1a with a static key.

---

### 19-2 🟡 MEDIUM — `IN_LOG` AtomicBool acts as mutex but is not IRQ-safe

**Lines:** 267–315
**Category:** Event Loss on Multi-Core

`IN_LOG.swap(true, Ordering::Acquire)` acts as a try-lock. On multi-core, if two cores call `log_event` concurrently, one silently drops its event. This is acceptable for re-entrancy protection but undocumented and does not protect against IRQ-context callers.

**Fix:** Document explicitly. For IRQ safety, check whether `log_event` can be called from IRQ context and if so use an IRQ-safe path (e.g., a lock-free ring buffer the IRQ pushes to without blocking).

---

### 19-3 🟡 MEDIUM — `static mut AUDIT_LOG_BYTES` unsynchronized approximate counter

**Line:** 364–384
**Category:** Data Race

`AUDIT_LOG_BYTES` is a plain `static mut usize` read and written from `rotate_if_needed` and `append_line` without any synchronization. Use `AtomicUsize` instead.

**Fix:**
```rust
static AUDIT_LOG_BYTES: AtomicUsize = AtomicUsize::new(0);
// in append_line:
AUDIT_LOG_BYTES.fetch_add(line.len() + 1, Ordering::Relaxed);
// in rotate_if_needed:
if AUDIT_LOG_BYTES.load(Ordering::Relaxed) < AUDIT_LOG_ROTATE_BYTES { return; }
```

---

## 20. src/kernel/metrics.rs

### 20-1 🟡 MEDIUM — `ensure_boot_tick` has TOCTOU race — not atomic CAS

**Lines:** 53–58
**Category:** Race Condition

```rust
if !BOOT_TICK_SET.load(Ordering::Acquire) {
    BOOT_TICK.store(counter_value(), Ordering::Release);  // ← two cores can both write
    BOOT_TICK_SET.store(true, Ordering::Release);
}
```

Two cores can both observe `BOOT_TICK_SET = false` and both write different counter values to `BOOT_TICK`. The second write overwrites the first, producing a later "boot tick" and underreporting uptime.

**Fix:**
```rust
if BOOT_TICK_SET.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
    BOOT_TICK.store(aarch64::counter_value(), Ordering::Release);
}
```

---

### 20-2 🟡 MEDIUM — `npu_jobs_dropped` silently omitted from wire serialization

**Lines:** 323–332 (`snapshot_to_bytes`)
**Category:** Data Loss — Wire Format Incompleteness

`TimestampedSnapshot` has `npu_jobs_dropped` but `snapshot_to_bytes` does not serialize it. Consumers of the binary wire format will never see drop counts, making NPU saturation invisible in telemetry.

**Fix:** Extend the wire format by 8 bytes (or replace the u32 `npu_jobs_total` saturation with two u64 fields) and update all consumers.

---

### 20-3 🔵 LOW — `ring_push` single-producer contract not enforced

**Lines:** 136–151
**Category:** Undocumented Invariant

"Safety: single-producer" is stated in a comment but not enforced. If `record_snapshot()` is ever called from two tasks simultaneously (e.g., the scheduler tick and an explicit flush task), both can observe the same `head` and corrupt the ring.

**Fix:** Use `AtomicUsize::compare_exchange` for the head advance, or add a `debug_assert!` that only core 0 calls this function.

---

## 21. src/kernel/syscall.rs

### 21-1 🔴 CRITICAL — User-supplied pointers not validated against process address space

**Lines:** 252–260 (`sys_write`), 267–288 (`sys_read`), 397–410 (`sys_fb_blit_rgb`), 448–463 (`sys_fb_draw_text`), 468–481 (`sys_gui_create_window`), and many others
**Category:** Privilege Escalation / Kernel Memory Read/Write

Every syscall that accepts a user-supplied pointer + length uses:
```rust
let slice = unsafe { core::slice::from_raw_parts(buf_ptr as *const u8, len) };
```
with only a `buf_ptr == 0` null check. A malicious (or buggy) user process can pass:
- A pointer into kernel `.data`/`.bss` to read kernel secrets.
- A pointer into a MMIO range to trigger side effects.
- `len = usize::MAX` to read arbitrarily far beyond the intended buffer.

The comment "TODO: validate against user mappings" in `sys_write` confirms this is a known gap.

**Fix:** Implement `validate_user_ptr(ptr, len)` that walks the calling process's page table to verify the range `[ptr, ptr+len)` is mapped with user-mode read (or write) permission before creating the slice:
```rust
fn validate_user_ptr(ptr: usize, len: usize, write: bool) -> bool {
    // walk PROCESS_TABLE[current_pid].page_table for each page in [ptr, ptr+len)
    // return false if any page is not mapped or lacks user permission
}
```
This is the single highest-impact fix in the codebase.

---

### 21-2 🟡 MEDIUM — `sys_free` validates frame range but does not check ownership

**Lines:** 325–358
**Category:** Unauthorized Memory Free

`sys_free` validates that addresses fall within the frame allocator region (good) but does not verify that the calling process actually allocated those frames. Process A can free frames belonging to Process B, corrupting B's memory immediately.

**Fix:** Track which frames belong to which PID in the frame allocator (e.g., a `pid: u16` field in `FreeNode` or a separate ownership table), and reject frees of frames not owned by the calling process.

---

### 21-3 🟡 MEDIUM — `sys_alloc` memory quota check does not hold a lock between check and allocation

**Lines:** 304–322
**Category:** TOCTOU / Quota Bypass

The quota check reads `proc.memory_used + bytes <= proc.memory_quota` (line 307), but a concurrent `sys_alloc` call from another thread of the same process (or a re-entrant IRQ path) could also pass the check before either increments `memory_used`. Both allocations succeed, together exceeding the quota.

**Fix:** Hold the process entry lock for the entire check-and-alloc sequence.

---

## 22. src/arch/aarch64.rs

### 22-1 🔵 LOW — `enable_interrupts` clears only IRQ mask; FIQ remains masked

**Lines:** 56–62
**Category:** Missing FIQ Enablement

`msr daifclr, #0b0010` clears only bit 1 (IRQ mask). Bit 0 (FIQ mask) remains set. If any peripheral uses FIQ, it will never be serviced after `enable_interrupts`. This is likely intentional but is not documented.

**Fix:** Add a comment explaining why FIQ is deliberately kept masked, or add `msr daifclr, #0b0011` if FIQ is needed.

---

### 22-2 🟡 MEDIUM — Missing `dsb ish` before `msr daifclr`

**Lines:** 56–62
**Category:** Memory Ordering

On AArch64, `msr daifclr` (enabling interrupts) should be preceded by a `dsb ish` to ensure all pending memory stores complete before the first interrupt is taken. Without it, a pending store might not be visible in the IRQ handler.

**Fix:**
```rust
core::arch::asm!("dsb ish", options(nomem, nostack));
core::arch::asm!("msr daifclr, #0b0010", options(nomem, nostack, preserves_flags));
core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
```

---

## 23. src/drivers/gic.rs

### 23-1 🔵 LOW — `enable_irq` silently ignores SPIs (IRQ IDs ≥ 32)

**Lines:** 37–38
**Category:** Functional Limitation

`if irq_id >= 32 { return; }` silently drops any SPI enablement request. Real systems have timer SPIs, UART SPIs, etc., all with IDs > 31. This means any caller expecting to enable an SPI gets a silent no-op.

**Fix:** Support the full SPI range. For GICv2, `GICD_ISENABLER[n]` and `GICD_IPRIORITYR[n]` are indexed by `irq_id / 32` and `irq_id % 32`:
```rust
let reg_idx = irq_id / 32;
let bit     = 1u32 << (irq_id % 32);
reg32(GICD_BASE, GICD_ISENABLER0 + reg_idx as usize * 4).write_volatile(bit);
```

---

## 24. src/drivers/uart.rs

### 24-1 🟡 MEDIUM — `intercept_end` can return stale data if intercept races with write

**Lines:** 51–58
**Category:** Data Race

`intercept_end` stores `INTERCEPT_ACTIVE = false` then loads `INTERCEPT_LEN`. Between the store and the load, another core (or IRQ) could call `write_byte`, observe `INTERCEPT_ACTIVE = false`, and write to hardware — but also observe the old `INTERCEPT_LEN` value. Conversely, a write in-flight when `intercept_end` is called may partially update `INTERCEPT_LEN` after the load.

**Fix:** Use a single `fence(Ordering::SeqCst)` between the `INTERCEPT_ACTIVE.store` and the `INTERCEPT_LEN.load`, or disable IRQs for the duration of `intercept_end`.

---

### 24-2 🔵 LOW — `UART_TX_LOCK_SPIN_MAX` spin limit can silently drop output under heavy contention

**Line:** 4
**Category:** Silent Data Loss

When the spin limit is reached, the UART write is silently abandoned. Under heavy concurrent UART use (multiple SSH sessions + kernel logs), output may be silently dropped with no counter tracking the drops.

**Fix:** Add a `UART_TX_DROP_COUNT: AtomicU64` counter and increment it on spin exhaustion for diagnostics.

---

## 25. tests/kernel_unit_tests.rs

### 25-1 🔵 LOW — `decode_varint` does not protect against shift overflow at exactly 63 bits

**Lines:** 41–43
**Category:** Edge Case

`if shift > 63 { return None; }` rejects a 10th byte (shift would be 63 after processing the 9th byte). However for a 64-bit value the 10th byte's high bits (bits 63+) are valid only if they are 0. The current guard returns `None` for any 10-byte sequence, including valid encodings of values close to `u64::MAX`. The standard protobuf spec allows 10 bytes for `u64` with the 10th byte being exactly `0x01`.

**Fix:**
```rust
if shift >= 64 {
    return None; // more than 10 bytes is always invalid for u64
}
// For exactly the 10th byte, only bit 0 is valid (value can be 0 or 1)
if shift == 63 && (byte & 0x7F) > 1 {
    return None; // overflow
}
```

---

## Summary Table

| # | File | Severity | Category |
|---|------|----------|----------|
| 1-A | Architecture-wide | 🔴 CRITICAL | Data Race: `static mut` without enforced sync |
| 1-B | Architecture-wide | 🟠 HIGH | Deadlock: spinlock without IRQ disable |
| 2-1 | allocator.rs | 🟠 HIGH | Logic: zero-align in `align_up` |
| 2-2 | allocator.rs | 🟠 HIGH | UB: free-list pointer not bounds-checked |
| 2-3 | allocator.rs | 🟡 MEDIUM | Logic: alignment check on payload address |
| 3-1 | frame_allocator.rs | 🟠 HIGH | ABA race in Treiber-stack free |
| 3-2 | frame_allocator.rs | 🟡 MEDIUM | Alignment: bump start not page-aligned |
| 3-3 | ipc.rs:shm_create | 🟡 MEDIUM | Resource leak on full SHM table |
| 4-1 | memory.rs | 🟡 MEDIUM | Overflow in `const fn align_up` |
| 5-1 | interrupts.rs | 🔴 CRITICAL | Wrong register indices in exception dump |
| 5-2 | interrupts.rs | 🟠 HIGH | OOB read from unvalidated `saved_regs` |
| 6-1 | process.rs | 🔴 CRITICAL | Data race on `PROCESS_TABLE` |
| 6-2 | process.rs | 🟠 HIGH | PID wraps to `PID_INVALID` |
| 6-3 | process.rs | 🟠 HIGH | `&'static mut` aliasing UB from `schedule_next` |
| 6-4 | process.rs | 🟡 MEDIUM | `tlbi vmalle1` too aggressive |
| 7-1 | scheduler.rs | 🟡 MEDIUM | Re-entrancy hazard from `cli::poll()` |
| 7-2 | scheduler.rs | 🟡 MEDIUM | Elapsed timer cast to `i64` |
| 8-1 | crypto.rs | 🟠 HIGH | `const_time_cmp` variable-length loop |
| 8-2 | crypto.rs | 🟡 MEDIUM | Wrong error variant for invalid iteration count |
| 9-1 | crypto_backend.rs | 🔴 CRITICAL | ECDSA always assumes even Y-parity |
| 10-1 | ssh.rs | 🟠 HIGH | `UnsafeCell` without sync |
| 10-2 | ssh.rs | 🟡 MEDIUM | Stale key bytes before zeroize |
| 11-1 | session.rs | 🟠 HIGH | Race on cert scope policy table write |
| 11-2 | session.rs | 🟡 MEDIUM | Session ID `Relaxed` ordering |
| 12-1 | ipc.rs | 🟠 HIGH | `pipe_write`/`pipe_read` no fd direction check |
| 12-2 | ipc.rs | 🟠 HIGH | `PIPES`/`SIGNAL_QUEUES` unsynced |
| 13-1 | rbac.rs | 🟡 MEDIUM | Dummy PBKDF2 uses fixed zero salt |
| 13-2 | rbac.rs | 🟡 MEDIUM | No max password length → PBKDF2 DoS |
| 13-3 | rbac.rs | 🟠 HIGH | `USER_REGISTRY` data race |
| 13-4 | rbac.rs | 🔵 LOW | Patient role reads all patients' data |
| 14-1 | security.rs | 🟠 HIGH | `TRUSTED_KEYS` copied to stack |
| 14-2 | security.rs | 🟠 HIGH | No memory fence after key write |
| 14-3 | security.rs | 🔵 LOW | `key_material_provisioned` not constant-time |
| 15-1 | ota.rs | 🟠 HIGH | TOCTOU on sequence counter store |
| 15-2 | ota.rs | 🟡 MEDIUM | SHA-256 XOR stream cipher (non-standard) |
| 15-3 | ota.rs | 🔵 LOW | Monotonic counter resets across power cycles |
| 16-1 | supervisor.rs | 🟠 HIGH | `start_boot_services` doesn't run service code |
| 16-2 | supervisor.rs | 🔵 LOW | `faulted` counter double-counts stalls |
| 17-1 | llm_workers.rs | 🔴 CRITICAL | TOCTOU in `parallel_for` re-entrancy guard |
| 17-2 | llm_workers.rs | 🟠 HIGH | `in_flight` counter pre-increment race |
| 18-1 | rag.rs | 🟡 MEDIUM | Spinlock held for entire chunk loop |
| 18-2 | rag.rs | 🔵 LOW | Shadowed `n_out` dead binding |
| 19-1 | logging.rs | 🟠 HIGH | MAC uses hardcoded key in binary |
| 19-2 | logging.rs | 🟡 MEDIUM | `IN_LOG` AtomicBool not IRQ-safe |
| 19-3 | logging.rs | 🟡 MEDIUM | `AUDIT_LOG_BYTES` is `static mut` (data race) |
| 20-1 | metrics.rs | 🟡 MEDIUM | `ensure_boot_tick` TOCTOU |
| 20-2 | metrics.rs | 🟡 MEDIUM | `npu_jobs_dropped` missing from wire format |
| 21-1 | syscall.rs | 🔴 CRITICAL | No user-pointer validation in 15+ syscalls |
| 21-2 | syscall.rs | 🟡 MEDIUM | `sys_free` doesn't check frame ownership |
| 21-3 | syscall.rs | 🟡 MEDIUM | `sys_alloc` quota check TOCTOU |
| 22-1 | aarch64.rs | 🔵 LOW | FIQ kept masked without documentation |
| 22-2 | aarch64.rs | 🟡 MEDIUM | Missing `dsb ish` before `msr daifclr` |
| 23-1 | gic.rs | 🔵 LOW | SPIs silently dropped |
| 24-1 | uart.rs | 🟡 MEDIUM | `intercept_end` race on `INTERCEPT_LEN` |
| 25-1 | kernel_unit_tests.rs | 🔵 LOW | varint decode misses 10-byte `u64` edge case |

---

## Recommended Priority Order

1. **21-1** — User pointer validation (privilege escalation, affects every syscall)
2. **9-1** — ECDSA Y-parity (breaks OTA verification for ~50% of keys)
3. **5-1** — Exception register dump wrong indices (makes all crash debugging misleading)
4. **17-1** — LLM `parallel_for` TOCTOU (memory corruption under concurrent inference)
5. **1-A / 1-B** — IRQ-safe spinlock pattern (foundational fix for all data races)
6. **6-1 / 6-2 / 6-3** — Process table data races and PID wrap
7. **19-1** — Audit log MAC key is static (HIPAA/SOC2 compliance risk)
8. **13-1 / 13-2 / 13-3** — RBAC authentication hardening
9. **15-1** — OTA sequence counter replay
10. **16-1** — Supervisor doesn't actually restart services
