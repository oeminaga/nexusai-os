use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU16, Ordering};

use crate::arch::aarch64;
use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG};

/// Maximum number of concurrent user processes.
pub const MAX_PROCESSES: usize = 16;

/// Process identifier type.
pub type Pid = u16;

/// PID 0 is reserved for the kernel (no process context).
pub const PID_KERNEL: Pid = 0;
/// Sentinel value for unoccupied process table slots.
pub const PID_INVALID: Pid = 0xFFFF;

/// `SPSR_EL1` value that returns to `EL0t` (`AArch64` EL0 using `SP_EL0`, IRQs unmasked).
const SPSR_EL0T: u64 = 0b0000; // M[3:0] = 0b0000

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ProcessState {
    /// Slot is free and can be allocated.
    Free = 0,
    /// Process is ready to be scheduled.
    Ready = 1,
    /// Process is currently executing on a CPU.
    Running = 2,
    /// Process is blocked waiting for a resource.
    Blocked = 3,
    /// Process has exited and is awaiting cleanup.
    Zombie = 4,
}

/// Saved CPU register state for context switching.
///
/// Layout must match both lower-EL trap frames in boot.S: 31 GPRs,
/// `SP_EL0`, `ELR_EL1`, `SPSR_EL1`, then q0–q31 and FP control/status.
/// Total 800 bytes (50 × 16-byte slots); SIMD state is mandatory when a
/// timer IRQ can switch between vector-using EL0 processes.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct SavedRegisters {
    /// General-purpose registers x0–x30 (x30 = LR).
    pub x: [u64; 31],
    /// User-mode stack pointer.
    pub sp_el0: u64,
    /// Exception link register (return address).
    pub elr_el1: u64,
    /// Saved program status register (exception level, flags).
    pub spsr_el1: u64,
    pub q: [u128; 32],
    pub fpcr: u64,
    pub fpsr: u64,
}

impl SavedRegisters {
    pub const fn zeroed() -> Self {
        Self {
            x: [0; 31],
            sp_el0: 0,
            elr_el1: 0,
            spsr_el1: 0,
            q: [0; 32],
            fpcr: 0,
            fpsr: 0,
        }
    }
}

/// Per-process descriptor.
#[derive(Copy, Clone)]
pub struct Process {
    pub pid: Pid,
    pub state: ProcessState,
    pub regs: SavedRegisters,
    /// `TTBR0_EL1` value for this process (physical address of its L1 page table).
    /// 0 means use the kernel page table (no per-process tables allocated).
    pub ttbr0: u64,
    /// Memory quota in bytes (0 = unlimited).
    pub memory_quota: usize,
    /// Current memory usage accounting (bytes allocated via syscalls).
    pub memory_used: usize,
    /// Sandbox application identifier (NUL-padded).
    pub sandbox_app_id: [u8; 32],
    pub sandbox_app_id_len: usize,
    /// Signed script identity recorded by the kernel launcher. EL0 capability
    /// checks read this per-process field, never the EL1 script's global cell.
    pub sandbox_script_id: u32,
    /// Entry-point virtual address.
    pub entry_point: u64,
    /// Base (lowest address) of the user-mode stack allocation.
    pub user_stack_base: u64,
    /// Size of the user-mode stack in bytes.
    pub user_stack_size: usize,
}

impl Process {
    pub const fn empty() -> Self {
        Self {
            pid: PID_INVALID,
            state: ProcessState::Free,
            regs: SavedRegisters::zeroed(),
            ttbr0: 0,
            memory_quota: 0,
            memory_used: 0,
            sandbox_app_id: [0; 32],
            sandbox_app_id_len: 0,
            sandbox_script_id: 0,
            entry_point: 0,
            user_stack_base: 0,
            user_stack_size: 0,
        }
    }
}

// ---------------------------------------------------------------------------
// Global process table
// ---------------------------------------------------------------------------

/// Container around the raw process table.
///
/// `UnsafeCell` makes interior mutability explicit; all access is gated by the
/// IRQ-safe `PROCESS_TABLE_LOCK` and goes through raw pointers, never through
/// long-lived `&mut [Process; …]` slice references that could alias if a
/// closure passed to `with_process_mut` re-entered.
#[repr(transparent)]
struct ProcessTable(UnsafeCell<[Process; MAX_PROCESSES]>);

// Safety: all access is serialised by `PROCESS_TABLE_LOCK` (held with IRQs
// disabled), and we never let `&[Process; …]` / `&mut [Process; …]` references
// escape that lock.  Per-slot `&mut Process` references created inside the
// lock for the duration of a closure are scoped to that closure and never
// observed concurrently.
unsafe impl Sync for ProcessTable {}

static PROCESS_TABLE: ProcessTable =
    ProcessTable(UnsafeCell::new([const { Process::empty() }; MAX_PROCESSES]));

/// Spinlock protecting all read/write access to `PROCESS_TABLE`.
///
/// **IRQs must be disabled before acquiring this lock** to avoid the following
/// deadlock: a timer IRQ on the same core that holds the lock would re-enter
/// the table-access path (e.g. `save_current_context`) and spin forever.
/// Use [`ProcessTableGuard`] (RAII) — never call the underlying primitive
/// directly.
static PROCESS_TABLE_LOCK: AtomicBool = AtomicBool::new(false);

/// Re-entrancy guard: set while a closure passed to `with_process` /
/// `with_process_mut` is executing on this CPU, so any nested attempt to
/// acquire the lock from inside that closure can be detected at debug time.
/// Bare-metal aarch64 EL1 is single-threaded per CPU and IRQs are masked
/// while the lock is held, so a global flag is safe here.
static IN_PROCESS_TABLE_CLOSURE: AtomicBool = AtomicBool::new(false);

/// Acquire `PROCESS_TABLE_LOCK` with IRQs disabled.  Returns the prior DAIF
/// value to restore on release.
#[inline]
fn lock_process_table_irq() -> u64 {
    let saved = aarch64::save_and_disable_interrupts();
    while PROCESS_TABLE_LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    saved
}

/// Release `PROCESS_TABLE_LOCK` and restore IRQ state.
#[inline]
fn unlock_process_table_irq(saved: u64) {
    PROCESS_TABLE_LOCK.store(false, Ordering::Release);
    aarch64::restore_daif(saved);
}

/// RAII guard for the IRQ-safe process-table lock.  Acquires on construction,
/// releases on Drop — guaranteeing IRQ restoration even on early return /
/// panic.  Provides raw-pointer access to the table; callers must not let
/// `&mut [Process; N]` references escape.
struct ProcessTableGuard {
    saved_daif: u64,
}

impl ProcessTableGuard {
    #[inline]
    fn acquire() -> Self {
        let saved_daif = lock_process_table_irq();
        Self { saved_daif }
    }

    /// Raw pointer to the process-table array.  All slot mutations must go
    /// through this pointer (no `&mut [Process; N]` aliases).
    #[inline]
    // 2026-10-29 (IEC 62304 §5.5.2): accessor over the global `PROCESS_TABLE`; the method shape keeps the table-wrapper API uniform.
    #[allow(clippy::unused_self)]
    fn as_ptr(&self) -> *mut [Process; MAX_PROCESSES] {
        PROCESS_TABLE.0.get()
    }

    /// Borrow a single slot mutably for the duration of the call.
    /// The table lives in a `static`, so the reference is `'static` by
    /// address — callers must still treat it as scoped (never produce a
    /// second mutable reference to the same slot while one is live).
    #[inline]
    unsafe fn slot_mut(&self, idx: usize) -> &'static mut Process {
        debug_assert!(idx < MAX_PROCESSES);
        // Safety: the lock is held and we never produce a second mutable
        // reference to the same slot in this scope.
        unsafe { &mut (*self.as_ptr())[idx] }
    }

    /// Borrow a single slot immutably for the duration of the call.
    #[inline]
    unsafe fn slot(&self, idx: usize) -> &Process {
        debug_assert!(idx < MAX_PROCESSES);
        // Safety: same slot-table contract as slot_mut above (shared borrow).
        unsafe { &(*self.as_ptr())[idx] }
    }
}

impl Drop for ProcessTableGuard {
    #[inline]
    fn drop(&mut self) {
        unlock_process_table_irq(self.saved_daif);
    }
}

/// Monotonically increasing PID counter (starts at 1; 0 = kernel).
static NEXT_PID: AtomicU16 = AtomicU16::new(1);

/// PID of the currently running process (`PID_KERNEL` when in kernel context).
static CURRENT_PID: AtomicU16 = AtomicU16::new(PID_KERNEL);

// ---------------------------------------------------------------------------
// Process lifecycle
// ---------------------------------------------------------------------------

/// Return the PID of the process executing on the calling CPU.
#[inline]
pub fn current_pid() -> Pid {
    CURRENT_PID.load(Ordering::Acquire)
}

/// Record the execution context after a trampoline returns from EL0 to EL1.
pub fn set_current_pid(pid: Pid) {
    CURRENT_PID.store(pid, Ordering::Release);
}

/// Allocate a fresh PID, skipping `PID_KERNEL` and `PID_INVALID` and any PID
/// already occupied by a live process.  The `NEXT_PID` counter is `AtomicU16`
/// and will eventually wrap to 0; once it does, both `PID_KERNEL` (0) and
/// `PID_INVALID` (0xFFFF) must be skipped, otherwise the kernel reuses PID 0
/// for a user process and `current_pid()` can no longer distinguish kernel
/// vs. user context.
///
/// Bounded loop: we try at most `MAX_PROCESSES * 4` candidates before giving
/// up so the loop always terminates even if the table is full of long-lived
/// processes whose PIDs happen to land near the wrap boundary.
fn allocate_pid(guard: &ProcessTableGuard) -> Result<Pid, ()> {
    // Allow several MAX_PROCESSES worth of candidates so a few PID_INVALID /
    // PID_KERNEL skips do not eat into the collision-resolution budget.
    let max_attempts = MAX_PROCESSES.saturating_mul(4).max(64);
    for _ in 0..max_attempts {
        let pid = NEXT_PID.fetch_add(1, Ordering::AcqRel);
        if pid == PID_INVALID || pid == PID_KERNEL {
            continue;
        }
        // Collision check: walk the table for any live entry that already
        // holds this PID (only possible after the AtomicU16 wraps around).
        let mut collision = false;
        for i in 0..MAX_PROCESSES {
            // Safety: the caller-held guard owns the lock.
            let slot = unsafe { guard.slot(i) };
            if slot.state != ProcessState::Free && slot.pid == pid {
                collision = true;
                break;
            }
        }
        if !collision {
            return Ok(pid);
        }
    }
    Err(())
}

/// Allocate a new process slot and initialise it for first dispatch.
///
/// * `entry_point`    – virtual address of the first instruction to execute.
/// * `ttbr0`          – physical address of the process's L1 page table (or 0
///   to share the kernel's page table).
/// * `user_stack_top` – initial `SP_EL0` value (top of the user stack).
/// * `memory_quota`   – maximum memory (bytes) the process may allocate via
///   syscalls.  0 means unlimited.
///
/// Returns `Some(pid)` on success, or `None` if the process table is full or
/// no PID could be allocated within the bounded retry budget.
pub fn spawn(
    entry_point: u64,
    ttbr0: u64,
    user_stack_top: u64,
    memory_quota: usize,
) -> Option<Pid> {
    let mut spawned = None;
    {
        let guard = ProcessTableGuard::acquire();
        // Allocate a fresh PID before scanning for a free slot, so the slot we
        // eventually claim is checked against this PID for collisions.
        let pid = allocate_pid(&guard).ok()?;

        // Safety: lock is held via `guard`; we mutate one slot through a scoped
        // `&mut Process` whose lifetime is bound to this iteration only.
        for i in 0..MAX_PROCESSES {
            // Safety: lock is held; reference does not escape.
            let slot = unsafe { guard.slot_mut(i) };
            if slot.state == ProcessState::Free {
                slot.pid = pid;
                slot.state = ProcessState::Ready;
                slot.ttbr0 = ttbr0;
                slot.memory_quota = memory_quota;
                slot.memory_used = 0;
                slot.entry_point = entry_point;
                slot.user_stack_base = 0;
                slot.user_stack_size = 0;
                slot.sandbox_app_id_len = 0;
                slot.sandbox_script_id = 0;
                #[cfg(all(feature = "driver-modules", not(test)))]
                {
                    slot.sandbox_script_id = super::sandbox::capability::current_script();
                }
                slot.regs = SavedRegisters::zeroed();
                slot.regs.elr_el1 = entry_point;
                slot.regs.sp_el0 = user_stack_top;
                slot.regs.spsr_el1 = SPSR_EL0T;
                spawned = Some(pid);
                break;
            }
        }
    }
    let pid = spawned?;
    if crate::kernel::rtos_service::register_task(pid, 1).is_err() {
        let guard = ProcessTableGuard::acquire();
        for i in 0..MAX_PROCESSES {
            let slot = unsafe { guard.slot_mut(i) };
            if slot.pid == pid {
                *slot = Process::empty();
                break;
            }
        }
        return None;
    }
    Some(pid)
}

/// Mark a process as zombie (it will be reaped later) and release per-process
/// resources that are not part of the address space.
///
/// The L1 page table (`ttbr0`) is reclaimed later by [`reap_zombies`] (after
/// the scheduler has switched off this address space).  Everything else —
/// user-stack accounting, memory-usage counter, sandbox identity, signal /
/// fd state — is zeroed here so a stale entry cannot leak into the next
/// process that re-uses the slot.
///
/// Always emits an audit-log entry so process exits leave a trail.
pub fn exit_process(pid: Pid) {
    exit_process_with_status(pid, 0);
}

pub fn exit_process_with_status(pid: Pid, status: i64) {
    let mut found_state: Option<AuditResult> = None;
    {
        let guard = ProcessTableGuard::acquire();
        for i in 0..MAX_PROCESSES {
            // Safety: lock is held; reference does not escape.
            let slot = unsafe { guard.slot_mut(i) };
            if slot.pid == pid && slot.state != ProcessState::Free {
                // Release per-process resources that are not part of the
                // address space.  The page table itself is reclaimed by
                // `reap_zombies` once the scheduler has switched off it.
                slot.user_stack_base = 0;
                slot.user_stack_size = 0;
                slot.memory_used = 0;
                slot.memory_quota = 0;
                slot.sandbox_app_id_len = 0;
                slot.sandbox_script_id = 0;
                slot.sandbox_app_id = [0; 32];
                slot.regs = SavedRegisters::zeroed();
                slot.entry_point = 0;
                // Mark zombie so `reap_zombies` can later release `ttbr0`.
                slot.state = ProcessState::Zombie;
                found_state = Some(AuditResult::Success);
                break;
            }
        }
        // guard drops here, releasing the lock + restoring IRQs.
    }

    // SHM teardown: remove this PID from every region's mapped-set and tear
    // down its user-VA mappings.  MUST run before `reap_zombies` reaches
    // this slot — otherwise the page-table reaper would walk the exiting
    // process's L3 entries and free SHM-shared frames out from under
    // peer processes.  Called outside the process-table lock to avoid
    // re-entrancy with `with_process` calls inside `ipc::on_process_exit`.
    crate::kernel::rtos_service::task_exited(pid, status);
    crate::kernel::ipc::on_process_exit(pid);

    // Audit-log outside the lock so the audit subsystem (which has its own
    // lock + may grow the log) cannot deadlock against the process table.
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: u32::from(pid),
        action: AuditAction::ConfigChange,
        resource: "process_exit",
        result: found_state.unwrap_or(AuditResult::Failure),
        data_hash: u32::from(pid),
        prev_entry_hash: [0u8; 32],
    });
}

/// Look up a process by PID and return a point-in-time snapshot.
pub fn get_process(pid: Pid) -> Option<Process> {
    let guard = ProcessTableGuard::acquire();
    for i in 0..MAX_PROCESSES {
        // Safety: lock is held via `guard`; reference does not escape.
        let slot = unsafe { guard.slot(i) };
        if slot.pid == pid && slot.state != ProcessState::Free {
            return Some(*slot);
        }
    }
    None
}

/// Run `f` against a process while the process table lock is held.
///
/// Re-entrancy: the closure `f` MUST NOT call any other function in this
/// module that takes `PROCESS_TABLE_LOCK` (e.g. `get_process`,
/// `with_process_mut`).  Doing so would deadlock the IRQ-safe spinlock.
/// A `debug_assert!` enforces this in debug builds.
pub fn with_process<R>(pid: Pid, f: impl FnOnce(&Process) -> R) -> Option<R> {
    let guard = ProcessTableGuard::acquire();
    let prior = IN_PROCESS_TABLE_CLOSURE.swap(true, Ordering::AcqRel);
    debug_assert!(
        !prior,
        "with_process called recursively from inside a closure"
    );
    let mut out = None;
    for i in 0..MAX_PROCESSES {
        // Safety: lock is held via `guard`.
        let slot = unsafe { guard.slot(i) };
        if slot.pid == pid && slot.state != ProcessState::Free {
            out = Some(f(slot));
            break;
        }
    }
    IN_PROCESS_TABLE_CLOSURE.store(prior, Ordering::Release);
    out
}

/// Run `f` against a mutable process while the process table lock is held.
///
/// Re-entrancy: the closure `f` MUST NOT call any other function in this
/// module that takes `PROCESS_TABLE_LOCK`, and MUST NOT let the `&mut Process`
/// reference escape its scope.  Re-entry would deadlock the spinlock and
/// also produce two live `&mut Process` aliases (UB).  A `debug_assert!`
/// catches re-entry in debug builds.
pub fn with_process_mut<R>(pid: Pid, f: impl FnOnce(&mut Process) -> R) -> Option<R> {
    let guard = ProcessTableGuard::acquire();
    let prior = IN_PROCESS_TABLE_CLOSURE.swap(true, Ordering::AcqRel);
    debug_assert!(
        !prior,
        "with_process_mut called recursively from inside a closure"
    );
    let mut out = None;
    for i in 0..MAX_PROCESSES {
        // Safety: lock is held via `guard`; the `&mut Process` does not
        // escape this loop iteration.
        let slot = unsafe { guard.slot_mut(i) };
        if slot.pid == pid && slot.state != ProcessState::Free {
            out = Some(f(slot));
            break;
        }
    }
    IN_PROCESS_TABLE_CLOSURE.store(prior, Ordering::Release);
    out
}

/// Return whether a PID currently maps to an occupied process slot.
pub fn process_exists(pid: Pid) -> bool {
    with_process(pid, |_| ()).is_some()
}

/// Return the PID stored in a process-table slot.
pub fn pid_at_slot(slot_idx: usize) -> Option<Pid> {
    if slot_idx >= MAX_PROCESSES {
        return None;
    }
    let guard = ProcessTableGuard::acquire();
    // Safety: lock is held via `guard`.
    let slot = unsafe { guard.slot(slot_idx) };
    if slot.state == ProcessState::Free {
        None
    } else {
        Some(slot.pid)
    }
}

/// Look up a process by slot index (read-only).
///
/// Returns `Some` if the slot is occupied (not Free), `None` otherwise.
pub fn get_process_by_slot(slot_idx: usize) -> Option<Process> {
    if slot_idx >= MAX_PROCESSES {
        return None;
    }
    let guard = ProcessTableGuard::acquire();
    // Safety: lock is held via `guard`; result is copied before guard drops.
    let slot = unsafe { guard.slot(slot_idx) };
    if slot.state == ProcessState::Free {
        None
    } else {
        Some(*slot)
    }
}

/// Save the trap-frame registers into the current process's saved state.
/// A task blocked by an RTOS syscall remains Blocked; all other running tasks
/// return to Ready before the priority/round-robin selector runs.
pub fn save_current_context(frame: &SavedRegisters) {
    let pid = current_pid();
    if pid == PID_KERNEL {
        return;
    }
    crate::kernel::rtos_service::save_running();
    let state = crate::kernel::rtos_service::state(pid);
    let guard = ProcessTableGuard::acquire();
    for i in 0..MAX_PROCESSES {
        // Safety: lock is held via `guard`; reference does not escape.
        let slot = unsafe { guard.slot_mut(i) };
        if slot.pid == pid && slot.state != ProcessState::Free {
            slot.regs = *frame;
            if slot.state != ProcessState::Zombie {
                slot.state = match state {
                    Some(crate::kernel::rtos::TaskState::Blocked) => ProcessState::Blocked,
                    Some(crate::kernel::rtos::TaskState::Running) => ProcessState::Running,
                    _ => ProcessState::Ready,
                };
            }
            break;
        }
    }
}

/// Priority scheduler with round-robin rotation among equal-priority Ready
/// processes. Returns the selected process's `TTBR0_EL1` value.
pub fn schedule_next() -> Option<u64> {
    let selected = crate::kernel::rtos_service::select();
    let guard = ProcessTableGuard::acquire();
    if let Some(pid) = selected {
        for i in 0..MAX_PROCESSES {
            let slot = unsafe { guard.slot_mut(i) };
            if slot.pid == pid && slot.state != ProcessState::Free {
                slot.state = ProcessState::Running;
                CURRENT_PID.store(pid, Ordering::Release);
                return Some(slot.ttbr0);
            }
        }
    }
    CURRENT_PID.store(PID_KERNEL, Ordering::Release);
    None
}

/// Replace a live lower-EL trap frame with the selected process and its
/// deferred RTOS completion, if any.
pub fn restore_current_context(frame: &mut SavedRegisters) -> bool {
    let pid = current_pid();
    if pid == PID_KERNEL {
        return false;
    }
    let completion = crate::kernel::rtos_service::take_completion(pid);
    let Some(saved) = get_process(pid) else {
        return false;
    };
    *frame = saved.regs;
    if let Some(result) = completion {
        frame.x[0] = result.cast_unsigned();
    }
    true
}

pub fn switch_from_trap(frame: &mut SavedRegisters) -> bool {
    let previous = current_pid();
    save_current_context(frame);
    if crate::kernel::process_launch::exited(previous)
        && crate::kernel::process_launch::return_is_armed()
        && crate::kernel::process_launch::applications_active() == 0
    {
        crate::kernel::process_launch::return_to_kernel();
    }
    let Some(ttbr0) = schedule_next() else {
        if crate::kernel::process_launch::exited(previous)
            && crate::kernel::process_launch::return_is_armed()
        {
            crate::kernel::process_launch::return_to_kernel();
        }
        // A lone EL0 task has no context to block in. Fail its wait with
        // EAGAIN rather than returning to EL0 with CURRENT_PID falsely set to
        // the kernel; a timer cannot manufacture an idle EL0 stack here.
        crate::kernel::rtos_service::cancel_wait(previous);
        let _ = schedule_next();
        let _ = restore_current_context(frame);
        return false;
    };
    if !restore_current_context(frame) {
        return false;
    }
    switch_address_space(ttbr0);
    true
}

/// Atomically switch to a different address space by writing `TTBR0_EL1` and
/// flushing the TLB.  If `ttbr0 == 0` the switch is skipped (kernel tables).
pub fn switch_address_space(ttbr0: u64) {
    if ttbr0 == 0 {
        return; // Process uses the kernel page table — nothing to switch.
    }
    // Safety: writing TTBR0_EL1 and flushing TLB is safe at EL1.
    unsafe {
        core::arch::asm!(
            "msr ttbr0_el1, {val}",
            "isb",
            "tlbi vmalle1",
            "dsb sy",
            "isb",
            val = in(reg) ttbr0,
            options(nostack)
        );
    }
}

/// Return the number of non-free slots in the process table.
pub fn active_process_count() -> usize {
    let mut count = 0usize;
    let guard = ProcessTableGuard::acquire();
    for i in 0..MAX_PROCESSES {
        // Safety: lock is held via `guard`.
        let slot = unsafe { guard.slot(i) };
        if slot.state != ProcessState::Free {
            count += 1;
        }
    }
    count
}

/// Free all zombie process slots, returning the number reaped.
///
/// Each zombie's per-process page table is reclaimed via
/// [`crate::kernel::vm::reclaim_address_space`]: every user-mapped frame, every
/// L2 / L3 sub-table, and the L1 table itself are returned to the page-frame
/// allocator's free list.  Processes that share the kernel address space
/// (`ttbr0 == 0`) are reaped without touching the frame allocator.
pub fn reap_zombies() -> usize {
    let mut reaped = 0usize;
    // Snapshot the zombies' TTBR0 values so we can release the process-table
    // lock *before* invoking the page-table reaper (which itself takes the
    // page-frame allocator lock — nesting locks would otherwise risk
    // deadlocks against IRQ handlers that allocate memory).
    let mut to_reclaim: [u64; MAX_PROCESSES] = [0u64; MAX_PROCESSES];
    let mut n = 0usize;

    {
        let guard = ProcessTableGuard::acquire();
        for i in 0..MAX_PROCESSES {
            // Safety: lock is held via `guard`; reference does not escape.
            let slot = unsafe { guard.slot_mut(i) };
            if slot.state == ProcessState::Zombie {
                if slot.ttbr0 != 0 {
                    to_reclaim[n] = slot.ttbr0;
                    n += 1;
                }
                *slot = Process::empty();
                reaped += 1;
            }
        }
        // guard drops here, releasing the process-table lock + restoring IRQs
        // before we call into the page-frame allocator below.
    }

    // Reclaim each zombie's address space.  Safety: `reap_zombies` is a
    // maintenance entry point — by contract the caller must ensure no CPU
    // currently has TTBR0_EL1 pointing at a reclaimed L1.  The scheduler
    // calls `switch_address_space` to a different ttbr0 before reaping.
    for item in to_reclaim.iter().take(n) {
        unsafe {
            crate::kernel::vm::reclaim_address_space(*item);
        }
    }

    reaped
}
