//! Inter-Process Communication — pipes, signals, shared memory.
//!
//! All data structures live in static kernel memory.  No heap allocation
//! required for pipe buffers (fixed-size ring buffers).
//!
//! Known TODOs deferred to a separate refactor session:
//!
//!   * `pipe_write` / `pipe_read` are *internal* APIs that take kernel-side
//!     `&[u8]` slices.  The syscall surface (`sys_pipe_write` /
//!     `sys_pipe_read`) is responsible for staging EL0 buffers through the
//!     `kernel::uaccess::copy_from_user` / `copy_to_user` primitives — those
//!     validate the (ptr, len) tuple and walk the active TTBR0 to confirm
//!     every page is EL0-accessible before this module ever sees the bytes.
//!     New syscall callers MUST follow the same pattern; never pass an
//!     EL0-derived pointer directly into `pipe_write` / `pipe_read`.

#![allow(dead_code)]

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

// ---------------------------------------------------------------------------
// Spinlock helpers
// ---------------------------------------------------------------------------

#[inline]
fn acquire(lock: &AtomicBool) {
    while lock
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

#[inline]
fn release(lock: &AtomicBool) {
    lock.store(false, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Pipes — bounded ring-buffer channels
// ---------------------------------------------------------------------------

/// Maximum number of pipe pairs.
const MAX_PIPES: usize = 16;
/// Per-pipe ring buffer capacity.
const PIPE_BUF_SIZE: usize = 4096;

struct PipeRing {
    buf: [u8; PIPE_BUF_SIZE],
    head: usize,
    tail: usize,
    read_open: bool,
    write_open: bool,
    in_use: bool,
}

impl PipeRing {
    const fn empty() -> Self {
        Self {
            buf: [0; PIPE_BUF_SIZE],
            head: 0,
            tail: 0,
            read_open: false,
            write_open: false,
            in_use: false,
        }
    }

    fn len(&self) -> usize {
        // `usize::wrapping_sub` is 64-bit, so when `tail > head` (legal after
        // a wrap) it produces a near-`u64::MAX` value whose modulo against
        // `PIPE_BUF_SIZE` is garbage.  Adding one full buffer first keeps the
        // intermediate non-negative regardless of indices.
        (self.head + PIPE_BUF_SIZE - self.tail) % PIPE_BUF_SIZE
    }

    fn write(&mut self, data: &[u8]) -> usize {
        let mut written = 0usize;
        for &b in data {
            let next = (self.head + 1) % PIPE_BUF_SIZE;
            if next == self.tail {
                break; // full
            }
            self.buf[self.head] = b;
            self.head = next;
            written += 1;
        }
        written
    }

    fn read(&mut self, out: &mut [u8]) -> usize {
        let mut n = 0usize;
        for byte in out.iter_mut() {
            if self.tail == self.head {
                break; // empty
            }
            *byte = self.buf[self.tail];
            self.tail = (self.tail + 1) % PIPE_BUF_SIZE;
            n += 1;
        }
        n
    }
}

static mut PIPES: [PipeRing; MAX_PIPES] = [const { PipeRing::empty() }; MAX_PIPES];
static PIPES_LOCK: AtomicBool = AtomicBool::new(false);
static NEXT_PIPE_FD: AtomicU32 = AtomicU32::new(0);

/// Create a new pipe.  Returns `(read_fd, write_fd)` where both use the same
/// underlying index but are distinguished by the caller's convention.
///
/// fd encoding: index in `PIPES` table directly.  The read end and write end
/// share a single ring buffer; the caller distinguishes direction.
pub fn pipe_create() -> Option<(u32, u32)> {
    acquire(&PIPES_LOCK);
    // Safety: PIPES_LOCK held (acquire above); the pipe table is only mutated under it.
    let result = unsafe {
        let mut found = None;
        for (i, pipe) in PIPES.iter_mut().enumerate() {
            if !pipe.in_use {
                *pipe = PipeRing::empty();
                pipe.in_use = true;
                pipe.read_open = true;
                pipe.write_open = true;
                let read_fd = (i as u32) * 2;
                let write_fd = read_fd + 1;
                found = Some((read_fd, write_fd));
                break;
            }
        }
        found
    };
    release(&PIPES_LOCK);
    result
}

/// Write data to a pipe.  `fd` must be a write-end fd (`fd` is odd).
pub fn pipe_write(fd: u32, data: &[u8]) -> Result<usize, ()> {
    // Write-end fds are odd (write_fd = slot*2 + 1).
    if fd & 1 == 0 {
        return Err(());
    }
    let idx = (fd / 2) as usize;
    if idx >= MAX_PIPES {
        return Err(());
    }
    acquire(&PIPES_LOCK);
    // Safety: PIPES_LOCK held (acquire above); the pipe table is only mutated under it.
    let result = unsafe {
        let pipe = &mut PIPES[idx];
        if !pipe.in_use || !pipe.write_open {
            release(&PIPES_LOCK);
            return Err(());
        }
        Ok(pipe.write(data))
    };
    release(&PIPES_LOCK);
    result
}

/// Read data from a pipe.  `fd` must be a read-end fd (`fd` is even).
pub fn pipe_read(fd: u32, out: &mut [u8]) -> Result<usize, ()> {
    // Read-end fds are even (read_fd = slot*2).
    if fd & 1 != 0 {
        return Err(());
    }
    let idx = (fd / 2) as usize;
    if idx >= MAX_PIPES {
        return Err(());
    }
    acquire(&PIPES_LOCK);
    // Safety: PIPES_LOCK held (acquire above); the pipe table is only mutated under it.
    let result = unsafe {
        let pipe = &mut PIPES[idx];
        if !pipe.in_use {
            release(&PIPES_LOCK);
            return Err(());
        }
        Ok(pipe.read(out))
    };
    release(&PIPES_LOCK);
    result
}

/// Close a pipe end.  The slot is freed only when both ends are closed.
pub fn pipe_close(fd: u32) {
    let idx = (fd / 2) as usize;
    if idx >= MAX_PIPES {
        return;
    }
    let is_write = fd & 1 != 0;
    acquire(&PIPES_LOCK);
    // Safety: PIPES_LOCK held (acquire above); the pipe table is only mutated under it.
    unsafe {
        let pipe = &mut PIPES[idx];
        if pipe.in_use {
            if is_write {
                pipe.write_open = false;
            } else {
                pipe.read_open = false;
            }
            if !pipe.read_open && !pipe.write_open {
                pipe.in_use = false;
            }
        }
    }
    release(&PIPES_LOCK);
}

// ---------------------------------------------------------------------------
// Signals — lightweight per-process notification queue
// ---------------------------------------------------------------------------

/// Maximum pending signals per process.
const MAX_PENDING_SIGNALS: usize = 8;

struct SignalQueue {
    signals: [u32; MAX_PENDING_SIGNALS],
    count: usize,
}

impl SignalQueue {
    const fn empty() -> Self {
        Self {
            signals: [0; MAX_PENDING_SIGNALS],
            count: 0,
        }
    }

    fn push(&mut self, signal: u32) -> bool {
        if self.count >= MAX_PENDING_SIGNALS {
            return false;
        }
        self.signals[self.count] = signal;
        self.count += 1;
        true
    }

    fn pop(&mut self) -> u32 {
        if self.count == 0 {
            return 0;
        }
        let sig = self.signals[0];
        // Shift remaining
        for i in 1..self.count {
            self.signals[i - 1] = self.signals[i];
        }
        self.count -= 1;
        sig
    }
}

/// Per-PID signal queues.  Index = PID.
static mut SIGNAL_QUEUES: [SignalQueue; crate::kernel::process::MAX_PROCESSES] =
    [const { SignalQueue::empty() }; crate::kernel::process::MAX_PROCESSES];
static SIGNALS_LOCK: AtomicBool = AtomicBool::new(false);

/// Send a signal to a target process.
///
/// Signals are keyed by process table slot index (`0..MAX_PROCESSES`), not by
/// PID — since PIDs are monotonically increasing and can exceed the table size.
///
/// When the target's queue is already full, the new signal is dropped and
/// an audit-log entry is emitted (resource = "`signal_queue_full`") so that
/// a flooding-DoS attempt is observable to operators rather than silently
/// swallowed.
pub fn signal_send(target_pid: u16, signal: u32) -> bool {
    let Some(slot) = find_process_slot(target_pid) else {
        return false;
    };
    acquire(&SIGNALS_LOCK);
    // Safety: SIGNALS_LOCK held; slot came from find_process_slot.
    let result = unsafe { SIGNAL_QUEUES[slot].push(signal) };
    release(&SIGNALS_LOCK);
    if !result {
        // Queue overflow — surface the drop so signal-flooding DoS is visible.
        // `data_hash` carries the dropped signal number for forensic context;
        // the resource string is whitelisted at the audit layer.
        crate::kernel::audit::audit_log(
            u32::from(target_pid),
            crate::kernel::audit::AuditAction::ConfigChange,
            "signal_queue_full",
            crate::kernel::audit::AuditResult::Failure,
            signal,
        );
    }
    result
}

/// Poll for the next pending signal for the calling process.
/// Returns the signal number, or 0 if none pending.
pub fn signal_poll(pid: u16) -> u32 {
    let Some(slot) = find_process_slot(pid) else {
        return 0;
    };
    acquire(&SIGNALS_LOCK);
    // Safety: SIGNALS_LOCK held; slot came from find_process_slot.
    let result = unsafe { SIGNAL_QUEUES[slot].pop() };
    release(&SIGNALS_LOCK);
    result
}

/// Find the process table slot index for a given PID by linear scan.
fn find_process_slot(pid: u16) -> Option<usize> {
    use crate::kernel::process;
    for i in 0..process::MAX_PROCESSES {
        if let Some(slot_pid) = process::pid_at_slot(i) {
            if slot_pid == pid {
                return Some(i);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Shared memory regions — capability-gated
// ---------------------------------------------------------------------------
//
// History: prior to 2026-05-09 `shm_map(id: u32)` returned the physical base
// of any region a caller knew the id of, with NO owner/ACL check.  Since the
// id space is tiny (0..=7) any EL0 process could enumerate by guessing and
// read another process's PA window — full physical-page disclosure to user
// mode (vm/ipc-review-2026-04 finding, deferred from commit 7348d18).
//
// The new model:
//
//   1. `shm_create` records the calling PID as `owner_pid` and stamps a fresh
//      64-bit `handle_token` from `kernel::rng::getrandom`.  The token is
//      *unique to this allocation* — when the slot is freed and reused, the
//      token rolls and any old `ShmHandle { id, token: stale }` fails the
//      token equality check with `IpcError::StaleHandle`.
//
//   2. `shm_map(handle)` requires `handle.token == region.handle_token` AND
//      that the calling PID is either the owner or present in the region's
//      ACL.  All denial paths emit an audit-log entry (resource =
//      "shm_map_no_acl" / "shm_grant_not_owner" / "shm_close_not_owner").
//
//   3. `shm_grant(handle, pid)` / `shm_revoke(handle, pid)` are owner-only.
//      ACL is a small fixed-cap u32 array (PID 0 = empty slot).
//
//   4. `shm_close(handle)` is owner-only, wipes the region's frames, frees
//      them back to the page allocator, and clears `handle_token` — every
//      handle (including the owner's) is invalidated immediately.
//
// Token reservation: the value 0 is reserved as "free slot / closed region".
// `shm_create` re-rolls until a non-zero u64 is drawn — overwhelmingly the
// first attempt, but bounded to a small retry budget to keep the call total.
//
// Caller PA exposure: closed by the 2026-05-09 PA→VA migration.  `shm_map`
// now installs EL0 RW NX page mappings in the calling process's
// `ProcessPageTable` and returns a user-virtual address (`shm_va_for(id)`).
// PID_KERNEL retains the PA-return fast path for kernel-internal SHM use.
// Pages are torn down across every mapping process during `shm_close`, and
// the `on_process_exit` hook ensures a process exit cannot leave SHM-shared
// frames in the page-table reaper's free path.

/// Maximum shared memory regions.
const MAX_SHM: usize = 8;

/// Base of the SHM user-virtual-address window.  64 GiB — well above
/// `vm::USER_VA_START` (4 GiB) and the typical user heap/stack range, with
/// 7 G of headroom before the VA reaches 71 GiB and exits the SHM block.
///
/// Each region `i` maps at `SHM_VA_BASE + i * SHM_VA_STRIDE` in every
/// process that calls `shm_map(handle)` for it.  The fixed-stride scheme
/// avoids the need for a per-process VA allocator; processes have distinct
/// page tables so the same VA in two processes maps to the same PA without
/// aliasing concerns.
pub const SHM_VA_BASE: usize = 0x10_0000_0000;

/// VA stride between adjacent SHM regions.  1 GiB per region (matches one
/// L1 entry's coverage) is easily large enough for any single SHM region we
/// ever expect to allocate; larger regions would need to span multiple
/// strides which is not currently supported.
pub const SHM_VA_STRIDE: usize = 0x4000_0000;

/// Compute the user-VA base for region `id`.  Pure function of `id` — see
/// the `SHM_VA_BASE` comment for the rationale behind the fixed scheme.
#[inline]
pub fn shm_va_for(id: u32) -> usize {
    SHM_VA_BASE + (id as usize) * SHM_VA_STRIDE
}

/// Per-region ACL capacity.  Each entry is a u16 PID; `PID_INVALID_SLOT == 0`
/// indicates an empty slot (no real process ever owns PID 0 — see
/// `kernel::process::PID_KERNEL`, which `allocate_pid` skips when handing
/// out user-process PIDs).
const MAX_SHM_ACL_ENTRIES: usize = 8;

/// Sentinel PID meaning "ACL slot is empty".  Matches `kernel::process::PID_KERNEL`
/// — the kernel never owns a user-space SHM region, so this overload is
/// unambiguous.
const PID_EMPTY_ACL: u16 = 0;

/// Bound on the `getrandom` retry loop in `shm_create`.  Drawing a zero u64
/// has probability 2^-64 per call; ten attempts is astronomically more than
/// enough headroom.
const TOKEN_REROLL_LIMIT: u32 = 10;

/// Errors returned by the SHM capability API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpcError {
    /// The region table was full when `shm_create` ran, OR the frame
    /// allocator could not satisfy the request.
    OutOfMemory,
    /// `size == 0`, or some other malformed input.
    InvalidArgument,
    /// `handle.id` is out of range, or the slot is no longer in use.
    InvalidHandle,
    /// `handle.id` references a live region but `handle.token` does not match
    /// — typically a use-after-close where the slot has been reused.
    StaleHandle,
    /// The caller is not the owner and not in the region's ACL.
    PermissionDenied,
    /// `shm_grant` could not append because the ACL is at `MAX_SHM_ACL_ENTRIES`.
    AclFull,
    /// Internal: RNG failed to produce a non-zero token within the retry budget.
    /// Effectively unreachable on real hardware (`FEAT_RNG` / health-checked PRNG).
    RngFailure,
}

/// Opaque shared-memory handle.  Combines the small region-table index with
/// a 64-bit per-allocation token; both halves must match for any operation
/// to succeed.
///
/// Layout note: this struct is `repr(Rust)` and intended for *kernel-internal*
/// use.  The syscall layer (`sys_shm_create` / `sys_shm_map` / …) packs the
/// id+token pair across `(x0, x1)` registers to span the full 96 bits — see
/// `kernel::syscall` for the on-the-wire encoding.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct ShmHandle {
    /// Index into `SHM_REGIONS`.  `0..MAX_SHM`.
    pub id: u32,
    /// Per-allocation token.  Re-rolled every `shm_create`; cleared (set to 0)
    /// on `shm_close`.  Token 0 is reserved as "no live region".
    pub token: u64,
}

struct ShmRegion {
    in_use: bool,
    base_addr: usize,
    size: usize,
    /// PID of the process that called `shm_create`.  Has full rights:
    /// map, grant, revoke, close.
    owner_pid: u16,
    /// Per-allocation token.  Stored value 0 == slot free / closed.  Live
    /// regions always have a non-zero token (enforced by `shm_create`).
    handle_token: u64,
    /// ACL: list of PIDs explicitly granted map rights by the owner.
    /// `PID_EMPTY_ACL` (= 0) marks an empty slot.  We never compact gaps;
    /// `shm_revoke` overwrites the matching slot with the trailing entry to
    /// keep `acl_count` accurate.
    acl: [u16; MAX_SHM_ACL_ENTRIES],
    /// Number of live PIDs in `acl[0..acl_count]`.  Slots `acl_count..` are
    /// uninitialised semantically (in practice still zero, but the contract
    /// is "do not look past `acl_count`").
    acl_count: u8,
    /// Set of PIDs that have a live `shm_map` mapping for this region.  A
    /// PID may be on the ACL without being on this list (granted but not
    /// yet mapped) and vice versa is forbidden (`shm_map` adds here).
    /// `shm_close` walks this list to tear down the user-VA mappings before
    /// frames are returned to the page allocator; `on_process_exit` walks
    /// every region and removes the exiting PID's mapping so a process can
    /// exit without leaking SHM pages into the reaper's free path.
    mapped_pids: [u16; MAX_SHM_ACL_ENTRIES],
    /// Live count for `mapped_pids[0..mapped_count]`.
    mapped_count: u8,
}

impl ShmRegion {
    const fn empty() -> Self {
        Self {
            in_use: false,
            base_addr: 0,
            size: 0,
            owner_pid: PID_EMPTY_ACL,
            handle_token: 0,
            acl: [PID_EMPTY_ACL; MAX_SHM_ACL_ENTRIES],
            acl_count: 0,
            mapped_pids: [PID_EMPTY_ACL; MAX_SHM_ACL_ENTRIES],
            mapped_count: 0,
        }
    }

    /// True if `pid` is on the ACL for this region.  Callers must hold the
    /// SHM lock (or otherwise have exclusive access to `self`).
    fn acl_contains(&self, pid: u16) -> bool {
        let n = (self.acl_count as usize).min(MAX_SHM_ACL_ENTRIES);
        self.acl[..n].contains(&pid)
    }

    /// True if `pid` currently has the region mapped.  Callers must hold the
    /// SHM lock.
    fn is_mapped_by(&self, pid: u16) -> bool {
        let n = (self.mapped_count as usize).min(MAX_SHM_ACL_ENTRIES);
        self.mapped_pids[..n].contains(&pid)
    }

    /// Add `pid` to the mapped-pids set.  Returns `true` on success, `false`
    /// when the set is full.  Idempotent: if `pid` is already mapped this
    /// is a no-op success.  Caller must hold the SHM lock.
    fn add_mapped(&mut self, pid: u16) -> bool {
        if self.is_mapped_by(pid) {
            return true;
        }
        let n = self.mapped_count as usize;
        if n >= MAX_SHM_ACL_ENTRIES {
            return false;
        }
        self.mapped_pids[n] = pid;
        self.mapped_count += 1;
        true
    }

    /// Remove `pid` from the mapped-pids set.  Idempotent: returns `true`
    /// if a removal happened, `false` if `pid` was not mapped.  Caller must
    /// hold the SHM lock.
    fn remove_mapped(&mut self, pid: u16) -> bool {
        let n = (self.mapped_count as usize).min(MAX_SHM_ACL_ENTRIES);
        let mut hit: Option<usize> = None;
        for (i, &p) in self.mapped_pids[..n].iter().enumerate() {
            if p == pid {
                hit = Some(i);
                break;
            }
        }
        if let Some(i) = hit {
            let last = n - 1;
            self.mapped_pids[i] = self.mapped_pids[last];
            self.mapped_pids[last] = PID_EMPTY_ACL;
            self.mapped_count -= 1;
            true
        } else {
            false
        }
    }

    /// Reset the ACL state.  Caller must hold the SHM lock.
    fn clear(&mut self) {
        self.in_use = false;
        self.base_addr = 0;
        self.size = 0;
        self.owner_pid = PID_EMPTY_ACL;
        self.handle_token = 0;
        self.acl = [PID_EMPTY_ACL; MAX_SHM_ACL_ENTRIES];
        self.acl_count = 0;
        self.mapped_pids = [PID_EMPTY_ACL; MAX_SHM_ACL_ENTRIES];
        self.mapped_count = 0;
    }
}

static mut SHM_REGIONS: [ShmRegion; MAX_SHM] = [const { ShmRegion::empty() }; MAX_SHM];
static SHM_LOCK: AtomicBool = AtomicBool::new(false);

/// Draw a non-zero u64 token from the kernel RNG.  Returns `Err(RngFailure)`
/// after `TOKEN_REROLL_LIMIT` consecutive zero draws — astronomically unlikely
/// on real hardware (`FEAT_RNG` / health-checked PRNG); preserved as a defensive
/// bound rather than a busy loop.
fn fresh_token() -> Result<u64, IpcError> {
    for _ in 0..TOKEN_REROLL_LIMIT {
        let mut bytes = [0u8; 8];
        crate::kernel::rng::getrandom(&mut bytes);
        let t = u64::from_le_bytes(bytes);
        if t != 0 {
            return Ok(t);
        }
    }
    Err(IpcError::RngFailure)
}

/// Audit-log a denied SHM operation.  `resource` must be a static string
/// listed in the SHM resource taxonomy (see callers below).  `data_hash`
/// carries the offending region id for forensic context — never any byte of
/// region content.
#[inline]
fn audit_deny(caller: u16, resource: &'static str, region_id: u32) {
    crate::kernel::audit::audit_log(
        u32::from(caller),
        crate::kernel::audit::AuditAction::CapabilityDeny,
        resource,
        crate::kernel::audit::AuditResult::Denied,
        region_id,
    );
}

/// Create a shared memory region by allocating contiguous physical frames.
///
/// Returns a [`ShmHandle`] capability bound to the calling PID.  Only the
/// owner (or PIDs the owner subsequently `shm_grant`s) may `shm_map`.
///
/// PHI residue note (HIPAA §164.312(a)(2)(iv)): the freshly allocated frames
/// are explicitly zeroed before being exposed via `SHM_REGIONS` so that
/// data left behind by a prior owner cannot leak into the new region.
/// `frame_allocator::alloc_frame*` already zeroes on the free-list and
/// find-consecutive paths, but bump-allocator first-touch frames are zero
/// only because BSS-init zeroed them; we re-zero here to be defensive
/// regardless of allocator internals.
pub fn shm_create(size: usize) -> Result<ShmHandle, IpcError> {
    if size == 0 {
        return Err(IpcError::InvalidArgument);
    }
    let page_size = crate::kernel::memory::PAGE_SIZE_4K;
    let pages = size.div_ceil(page_size);
    let total = pages
        .checked_mul(page_size)
        .ok_or(IpcError::InvalidArgument)?;

    // A region must fit within a single VA stride.  The fixed-stride scheme
    // (`shm_va_for(id) = SHM_VA_BASE + id*SHM_VA_STRIDE`) gives each region
    // exactly one stride of address space; without this bound a request
    // larger than the stride would, on `shm_map`, spill its tail pages onto
    // the *next* region's VA window (aliasing), and on `shm_close`/unmap
    // tear down the neighbouring region's mappings and free its frames
    // (cross-region use-after-free).  Reject before allocating any frames.
    if total > SHM_VA_STRIDE {
        return Err(IpcError::InvalidArgument);
    }

    let addr = crate::kernel::frame_allocator::PAGE_FRAMES
        .alloc_frames(pages)
        .ok_or(IpcError::OutOfMemory)?;

    // Defensive zero-fill: the kernel uses an identity-mapped page-table
    // setup for low RAM, so `addr` is also a valid VA we can write through.
    // Safety: we just exclusively obtained `pages * page_size` bytes from
    // the frame allocator; no other observer holds a reference.
    unsafe {
        core::ptr::write_bytes(addr as *mut u8, 0, total);
    }

    let owner_pid = crate::kernel::process::current_pid();
    let token = match fresh_token() {
        Ok(t) => t,
        Err(e) => {
            // Frame leak guard.  RngFailure is effectively unreachable, but if
            // it ever fires we must not strand the freshly allocated pages.
            // Safety: the frames were allocated by this call path and are exclusively ours until this free.
            unsafe {
                crate::kernel::frame_allocator::PAGE_FRAMES.free_frames(addr, pages);
            }
            return Err(e);
        }
    };

    acquire(&SHM_LOCK);
    // Safety: SHM_LOCK held (acquire above); the SHM region table is only mutated under it.
    let result = unsafe {
        let mut found: Option<u32> = None;
        for (i, region) in SHM_REGIONS.iter_mut().enumerate() {
            if !region.in_use {
                region.in_use = true;
                region.base_addr = addr;
                region.size = total;
                region.owner_pid = owner_pid;
                region.handle_token = token;
                region.acl = [PID_EMPTY_ACL; MAX_SHM_ACL_ENTRIES];
                region.acl_count = 0;
                found = Some(i as u32);
                break;
            }
        }
        found
    };
    release(&SHM_LOCK);

    if let Some(id) = result {
        Ok(ShmHandle { id, token })
    } else {
        // No free SHM slot — release the frames we just allocated to avoid a leak.
        // Safety: the frames were allocated by this call path and are exclusively ours until this free.
        unsafe {
            crate::kernel::frame_allocator::PAGE_FRAMES.free_frames(addr, pages);
        }
        Err(IpcError::OutOfMemory)
    }
}

/// Map a shared memory region into the calling process's user VA window.
///
/// Returns the user-VA base of the mapping (`shm_va_for(handle.id)`) on
/// success.  The mapping is installed with `EL0 RW, NX` permissions in the
/// caller's `ProcessPageTable`, page by page, covering the region's full
/// `size` rounded up to 4 KiB.
///
/// Caller PID conventions:
///   * `current_pid() == PID_KERNEL` (the kernel itself, identified by a
///     zero TTBR0) — returns the region's PA base directly.  Kernel
///     callers can use the identity-map window over low RAM and do not
///     need a user-mode page-table install.  This preserves backward
///     compatibility with the (rare) kernel-internal SHM use case.
///   * Any other PID — installs the user-VA mapping and returns the VA.
///     Successive calls from the same PID for the same region are
///     idempotent: `add_mapped` returns true unconditionally for an
///     already-mapped PID, so the user-VA stays at `shm_va_for(id)`.
///
/// Permission rules (unchanged):
///   * Token must match the live `handle_token` for the slot.
///   * Caller must be the owner OR on the ACL.
///
/// Failure modes (each is audit-logged):
///   * `InvalidHandle` — `handle.id` ≥ `MAX_SHM`, slot free, or invalid VA.
///   * `StaleHandle`   — slot is live but `handle.token` does not match.
///   * `PermissionDenied` — token matches but caller is not owner / on ACL.
///   * `OutOfMemory` — page-table walk failed to allocate an L2/L3 table,
///     or the mapped-pids set is full (every region has at most
///     `MAX_SHM_ACL_ENTRIES` concurrent mappers).
pub fn shm_map(handle: ShmHandle) -> Result<usize, IpcError> {
    let idx = handle.id as usize;
    if idx >= MAX_SHM {
        return Err(IpcError::InvalidHandle);
    }
    let caller = crate::kernel::process::current_pid();

    // Phase 1 — under the SHM lock: validate and snapshot what we need to
    // install the user-VA mapping.  We deliberately do NOT hold the lock
    // across the page-table walks (which take their own locks and may
    // allocate frames) to avoid lock-order coupling.
    acquire(&SHM_LOCK);
    // Safety: SHM_LOCK held (acquire above); the SHM region table is only mutated under it.
    let snapshot: Result<(usize, usize), IpcError> = unsafe {
        let region = &mut SHM_REGIONS[idx];
        if !region.in_use {
            Err(IpcError::InvalidHandle)
        } else if region.handle_token != handle.token {
            Err(IpcError::StaleHandle)
        } else if region.owner_pid != caller && !region.acl_contains(caller) {
            Err(IpcError::PermissionDenied)
        } else {
            // Reserve the mapped-pids slot before we drop the lock so a
            // concurrent shm_close cannot start tearing down between our
            // snapshot and the page-table install.  If the slot is full we
            // refuse the map without partial state.
            if region.add_mapped(caller) {
                Ok((region.base_addr, region.size))
            } else {
                Err(IpcError::OutOfMemory)
            }
        }
    };
    release(&SHM_LOCK);

    let (base_pa, size) = match snapshot {
        Ok(v) => v,
        Err(e) => {
            let resource = match e {
                IpcError::PermissionDenied => "shm_map_no_acl",
                IpcError::StaleHandle => "shm_map_stale",
                IpcError::OutOfMemory => "shm_map_full",
                _ => "shm_map_invalid",
            };
            audit_deny(caller, resource, handle.id);
            return Err(e);
        }
    };

    // Kernel-context fast path: PID_KERNEL gets the PA.  Below this we
    // require a non-zero TTBR0 to install user mappings.
    if caller == crate::kernel::process::PID_KERNEL {
        return Ok(base_pa);
    }

    // Phase 2 — install user-VA mappings page by page.
    let ttbr0 = crate::kernel::process::with_process(caller, |p| p.ttbr0).unwrap_or(0);
    if ttbr0 == 0 {
        // Caller is not associated with a process page table — roll back the
        // mapped-pids reservation and refuse.  This branch is reached when
        // the caller's `Process` slot has been freed concurrently with the
        // map call (e.g. unwind), or when `current_pid` returns a PID that
        // doesn't correspond to a live process.
        acquire(&SHM_LOCK);
        // Safety: SHM_LOCK held (acquire above); the SHM region table is only mutated under it.
        unsafe {
            SHM_REGIONS[idx].remove_mapped(caller);
        }
        release(&SHM_LOCK);
        audit_deny(caller, "shm_map_no_pt", handle.id);
        return Err(IpcError::InvalidArgument);
    }

    let va_base = shm_va_for(handle.id);
    let page_size = crate::kernel::memory::PAGE_SIZE_4K;
    let pages = size.div_ceil(page_size);
    let flags = crate::kernel::vm::UserMapFlags {
        writable: true,
        executable: false,
    };

    let mut installed = 0usize;
    let mut install_err: Option<()> = None;
    for i in 0..pages {
        let va = va_base + i * page_size;
        let pa = base_pa + i * page_size;
        // Safety: ttbr0 was sourced from a live `Process` slot inside
        // `with_process` (lock held during read).  The slot may since have
        // been freed by a concurrent exit, but the ttbr0 value still names
        // valid frame-allocator memory until the reaper runs — which is
        // gated on the SHM lock release in `on_process_exit`.
        let r = unsafe { crate::kernel::vm::map_user_page_4k_at_ttbr0(ttbr0, va, pa, flags) };
        if r.is_err() {
            install_err = Some(());
            break;
        }
        installed += 1;
    }

    if install_err.is_some() {
        // Roll back partial mappings then drop the mapped-pids reservation.
        for i in 0..installed {
            let va = va_base + i * page_size;
            // Safety: unmapping user VAs this path installed for this ttbr0; the vm table walk takes its own locks.
            let _ = unsafe { crate::kernel::vm::unmap_user_page_4k_at_ttbr0(ttbr0, va) };
        }
        acquire(&SHM_LOCK);
        // Safety: SHM_LOCK held (acquire above); the SHM region table is only mutated under it.
        unsafe {
            SHM_REGIONS[idx].remove_mapped(caller);
        }
        release(&SHM_LOCK);
        audit_deny(caller, "shm_map_pt_alloc", handle.id);
        return Err(IpcError::OutOfMemory);
    }

    Ok(va_base)
}

/// Tear down the calling process's user-VA mapping for a region without
/// affecting other mappers or the underlying frames.  No-op success when
/// the caller never mapped the region (idempotent so userspace can call
/// it during cleanup without checking).
///
/// `shm_close` (owner-only) calls this internally for every mapper before
/// frames are returned to the page allocator; `on_process_exit` calls it
/// for every region the exiting PID had mapped.
pub fn shm_unmap(handle: ShmHandle) -> Result<(), IpcError> {
    let idx = handle.id as usize;
    if idx >= MAX_SHM {
        return Err(IpcError::InvalidHandle);
    }
    let caller = crate::kernel::process::current_pid();

    acquire(&SHM_LOCK);
    // Safety: SHM_LOCK held (acquire above); the SHM region table is only mutated under it.
    let snapshot: Result<Option<usize>, IpcError> = unsafe {
        let region = &mut SHM_REGIONS[idx];
        if !region.in_use {
            Err(IpcError::InvalidHandle)
        } else if region.handle_token != handle.token {
            Err(IpcError::StaleHandle)
        } else if !region.is_mapped_by(caller) {
            Ok(None) // idempotent — nothing to do
        } else {
            region.remove_mapped(caller);
            Ok(Some(region.size))
        }
    };
    release(&SHM_LOCK);

    let size = match snapshot {
        Ok(Some(s)) => s,
        Ok(None) => return Ok(()),
        Err(e) => return Err(e),
    };

    if caller == crate::kernel::process::PID_KERNEL {
        return Ok(());
    }
    let ttbr0 = crate::kernel::process::with_process(caller, |p| p.ttbr0).unwrap_or(0);
    if ttbr0 == 0 {
        return Ok(());
    }

    let va_base = shm_va_for(handle.id);
    let page_size = crate::kernel::memory::PAGE_SIZE_4K;
    let pages = size.div_ceil(page_size);
    for i in 0..pages {
        let va = va_base + i * page_size;
        // Safety: unmapping user VAs this path installed for this ttbr0; the vm table walk takes its own locks.
        let _ = unsafe { crate::kernel::vm::unmap_user_page_4k_at_ttbr0(ttbr0, va) };
    }
    Ok(())
}

/// Process-exit hook — must be called from `process::exit_process` before
/// the address space is reclaimed.  Walks every SHM region and tears down
/// the exiting PID's mapping (if any) without touching the underlying
/// frames.  Without this, the page-table reaper would walk the exiting
/// process's L3 entries and free the SHM-shared frames out from under
/// other mappers (use-after-free across processes).
pub fn on_process_exit(pid: u16) {
    if pid == PID_EMPTY_ACL {
        return;
    }
    // Snapshot the (id, size) pairs the PID had mapped under the lock so we
    // can issue the page-table teardown without holding it.
    let mut to_unmap: [(u32, usize); MAX_SHM] = [(0, 0); MAX_SHM];
    let mut count = 0usize;
    acquire(&SHM_LOCK);
    // Safety: SHM_LOCK held (acquire above); the SHM region table is only mutated under it.
    unsafe {
        for (i, region) in SHM_REGIONS.iter_mut().enumerate() {
            if !region.in_use {
                continue;
            }
            if region.is_mapped_by(pid) {
                region.remove_mapped(pid);
                to_unmap[count] = (i as u32, region.size);
                count += 1;
            }
        }
    }
    release(&SHM_LOCK);

    let ttbr0 = crate::kernel::process::with_process(pid, |p| p.ttbr0).unwrap_or(0);
    if ttbr0 == 0 {
        return; // process slot already freed — page table will be reaped separately
    }
    let page_size = crate::kernel::memory::PAGE_SIZE_4K;
    for item in to_unmap.iter().take(count) {
        let (id, size) = *item;
        let va_base = shm_va_for(id);
        let pages = size.div_ceil(page_size);
        for i in 0..pages {
            let va = va_base + i * page_size;
            // Safety: unmapping user VAs this path installed for this ttbr0; the vm table walk takes its own locks.
            let _ = unsafe { crate::kernel::vm::unmap_user_page_4k_at_ttbr0(ttbr0, va) };
        }
    }
}

/// Grant `pid` map rights on the region identified by `handle`.  Owner-only.
///
/// Idempotent: granting an already-granted PID succeeds without growing the ACL.
pub fn shm_grant(handle: ShmHandle, pid: u16) -> Result<(), IpcError> {
    if pid == PID_EMPTY_ACL {
        return Err(IpcError::InvalidArgument);
    }
    let idx = handle.id as usize;
    if idx >= MAX_SHM {
        return Err(IpcError::InvalidHandle);
    }
    let caller = crate::kernel::process::current_pid();

    acquire(&SHM_LOCK);
    // Safety: SHM_LOCK held (acquire above); the SHM region table is only mutated under it.
    let outcome = unsafe {
        let region = &mut SHM_REGIONS[idx];
        if !region.in_use {
            Err(IpcError::InvalidHandle)
        } else if region.handle_token != handle.token {
            Err(IpcError::StaleHandle)
        } else if region.owner_pid != caller {
            Err(IpcError::PermissionDenied)
        } else if region.acl_contains(pid) {
            Ok(()) // idempotent
        } else if (region.acl_count as usize) >= MAX_SHM_ACL_ENTRIES {
            Err(IpcError::AclFull)
        } else {
            let n = region.acl_count as usize;
            region.acl[n] = pid;
            region.acl_count += 1;
            Ok(())
        }
    };
    release(&SHM_LOCK);

    if let Err(e) = outcome {
        let resource = match e {
            IpcError::PermissionDenied => "shm_grant_not_owner",
            IpcError::StaleHandle => "shm_grant_stale",
            IpcError::AclFull => "shm_grant_acl_full",
            _ => "shm_grant_invalid",
        };
        audit_deny(caller, resource, handle.id);
    }
    outcome
}

/// Revoke `pid` from the ACL of the region identified by `handle`.  Owner-only.
///
/// Idempotent: revoking a PID that is not on the ACL is a no-op success.
pub fn shm_revoke(handle: ShmHandle, pid: u16) -> Result<(), IpcError> {
    if pid == PID_EMPTY_ACL {
        return Err(IpcError::InvalidArgument);
    }
    let idx = handle.id as usize;
    if idx >= MAX_SHM {
        return Err(IpcError::InvalidHandle);
    }
    let caller = crate::kernel::process::current_pid();

    acquire(&SHM_LOCK);
    // Safety: SHM_LOCK held (acquire above); the SHM region table is only mutated under it.
    let outcome = unsafe {
        let region = &mut SHM_REGIONS[idx];
        if !region.in_use {
            Err(IpcError::InvalidHandle)
        } else if region.handle_token != handle.token {
            Err(IpcError::StaleHandle)
        } else if region.owner_pid != caller {
            Err(IpcError::PermissionDenied)
        } else {
            // Linear scan for the matching slot; swap-with-last to keep
            // `acl[0..acl_count]` dense without leaving a hole.
            let n = (region.acl_count as usize).min(MAX_SHM_ACL_ENTRIES);
            let mut hit: Option<usize> = None;
            for (i, &p) in region.acl[..n].iter().enumerate() {
                if p == pid {
                    hit = Some(i);
                    break;
                }
            }
            if let Some(i) = hit {
                let last = n - 1;
                region.acl[i] = region.acl[last];
                region.acl[last] = PID_EMPTY_ACL;
                region.acl_count -= 1;
            }
            Ok(())
        }
    };
    release(&SHM_LOCK);

    if let Err(e) = outcome {
        let resource = match e {
            IpcError::PermissionDenied => "shm_revoke_not_owner",
            IpcError::StaleHandle => "shm_revoke_stale",
            _ => "shm_revoke_invalid",
        };
        audit_deny(caller, resource, handle.id);
    }
    outcome
}

/// Close the region identified by `handle`.  Owner-only.  Wipes the backing
/// frames, returns them to the page allocator, and clears the slot — every
/// outstanding `ShmHandle` (including the owner's own) is invalidated:
/// the next `shm_map` either fails `InvalidHandle` (slot still free) or
/// `StaleHandle` (slot reused with a fresh token).
pub fn shm_close(handle: ShmHandle) -> Result<(), IpcError> {
    let idx = handle.id as usize;
    if idx >= MAX_SHM {
        return Err(IpcError::InvalidHandle);
    }
    let caller = crate::kernel::process::current_pid();

    // Two-phase: under the lock, validate ownership and snapshot
    // (base, size, mapped_pids); then drop the lock to do the page-table
    // teardown + frame scrub + free without holding it.  The slot is marked
    // free atomically so other callers see it as InvalidHandle immediately —
    // no map can race in.
    let mut mapped_snapshot: [u16; MAX_SHM_ACL_ENTRIES] = [PID_EMPTY_ACL; MAX_SHM_ACL_ENTRIES];
    let mut mapped_n: usize = 0;
    acquire(&SHM_LOCK);
    // Safety: SHM_LOCK held (acquire above); the SHM region table is only mutated under it.
    let scrub: Result<(usize, usize), IpcError> = unsafe {
        let region = &mut SHM_REGIONS[idx];
        if !region.in_use {
            Err(IpcError::InvalidHandle)
        } else if region.handle_token != handle.token {
            Err(IpcError::StaleHandle)
        } else if region.owner_pid != caller {
            Err(IpcError::PermissionDenied)
        } else {
            // Snapshot the mappers so we can tear down user-VA mappings
            // outside the lock.  After clear() the mapped_pids array is
            // wiped, so we MUST capture it here.
            let n = (region.mapped_count as usize).min(MAX_SHM_ACL_ENTRIES);
            mapped_snapshot[..n].copy_from_slice(&region.mapped_pids[..n]);
            mapped_n = n;
            let base = region.base_addr;
            let size = region.size;
            // Mark closed *before* releasing the lock so any concurrent map
            // racing for this id immediately fails InvalidHandle.
            region.clear();
            Ok((base, size))
        }
    };
    release(&SHM_LOCK);

    // Tear down user-VA mappings for every process that had this region
    // mapped.  Done before frame scrub + free so a peer process cannot
    // observe scrubbed-then-freed bytes through its still-live VA window.
    if let Ok((_, size)) = scrub {
        let va_base = shm_va_for(handle.id);
        let page_size = crate::kernel::memory::PAGE_SIZE_4K;
        let pages = size.div_ceil(page_size);
        for item in mapped_snapshot.iter().take(mapped_n) {
            let pid = *item;
            if pid == PID_EMPTY_ACL || pid == crate::kernel::process::PID_KERNEL {
                continue; // kernel-context mappers held a PA, not a VA
            }
            let ttbr0 = crate::kernel::process::with_process(pid, |p| p.ttbr0).unwrap_or(0);
            if ttbr0 == 0 {
                continue; // process slot already freed
            }
            for i in 0..pages {
                let va = va_base + i * page_size;
                // Safety: unmapping user VAs this path installed for this ttbr0; the vm table walk takes its own locks.
                let _ = unsafe { crate::kernel::vm::unmap_user_page_4k_at_ttbr0(ttbr0, va) };
            }
        }
    }

    match scrub {
        Ok((base, size)) => {
            // PHI residue scrub before returning frames to the global pool.
            // HIPAA §164.312(a)(2)(iv) — destroy media before reuse.
            if size > 0 {
                // Safety: the slot is now marked free under the lock, so no
                // other thread may observe `base` via SHM_REGIONS; we have
                // exclusive ownership of the frames until `free_frames`.
                // Safety: exclusive ownership of the frames until free_frames (comment above); base/size cover the region being scrubbed.
                unsafe {
                    core::ptr::write_bytes(base as *mut u8, 0, size);
                }
                let page_size = crate::kernel::memory::PAGE_SIZE_4K;
                let pages = size / page_size;
                // Safety: the frames were allocated by this call path and are exclusively ours until this free.
                unsafe {
                    crate::kernel::frame_allocator::PAGE_FRAMES.free_frames(base, pages);
                }
            }
            Ok(())
        }
        Err(e) => {
            let resource = match e {
                IpcError::PermissionDenied => "shm_close_not_owner",
                IpcError::StaleHandle => "shm_close_stale",
                _ => "shm_close_invalid",
            };
            audit_deny(caller, resource, handle.id);
            Err(e)
        }
    }
}
