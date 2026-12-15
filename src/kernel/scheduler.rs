use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Per-dispatch CPU budget on core 0 (2026-09-29, SVC / core-kernel-01, -17).
/// The cooperative table has no preemption; these counters make overruns
/// VISIBLE (svc status) and feed the bounded-latency ADR.  `task_console_io`
/// runs blocking CLI commands, so it is expected to dominate `worst_fn` — the
/// service pump runs nested inside those commands (svc.rs), which is why
/// listener latency no longer tracks this number.
pub const TASK_BUDGET_MS: u64 = 50;
static TASK_OVERRUNS: AtomicU32 = AtomicU32::new(0);
static WORST_TASK_TICKS: AtomicU64 = AtomicU64::new(0);
static WORST_TASK_FN: AtomicUsize = AtomicUsize::new(0);

fn note_task_duration(func: TaskFn, ticks: u64) {
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    if ticks.saturating_mul(1000) / freq > TASK_BUDGET_MS {
        TASK_OVERRUNS.fetch_add(1, Ordering::Relaxed);
    }
    if ticks > WORST_TASK_TICKS.load(Ordering::Relaxed) {
        WORST_TASK_TICKS.store(ticks, Ordering::Relaxed);
        WORST_TASK_FN.store(func as usize, Ordering::Relaxed);
    }
}

/// (overruns, worst dispatch ticks, worst task fn address — map with
/// `rust-nm target/aarch64-unknown-none/<profile>/nexusai | grep -i <addr>`).
pub fn overrun_stats() -> (u32, u64, usize) {
    (
        TASK_OVERRUNS.load(Ordering::Relaxed),
        WORST_TASK_TICKS.load(Ordering::Relaxed),
        WORST_TASK_FN.load(Ordering::Relaxed),
    )
}

// ---------------------------------------------------------------------------
// Per-service CPU ledger (2026-10-24, htop per-service CPU% column)
// ---------------------------------------------------------------------------
//
// Every dispatched task carries an `owner` tag — the supervisor
// `ServiceId` index it does work for (or `allocator::OWNER_UNATTRIBUTED`,
// e.g. task_supervisor, the watchdog itself, which is not a service row).
// The dispatch path already measures each run's duration in arch counter
// ticks; the delta is now ALSO accumulated here per owner bucket, on every
// CPU (the old `note_task_duration` stays core-0-only for the overrun
// budget).  The `htop` verb diffs two snapshots against wall-clock ticks
// to render a recent-interval CPU% per service.
//
// Bucket count matches the allocator's owner buckets so one tag space
// drives both ledgers.
#[allow(clippy::declare_interior_mutable_const)]
const ATOMIC_TICKS_ZERO: AtomicU64 = AtomicU64::new(0);
static SERVICE_CPU_TICKS: [AtomicU64; crate::kernel::allocator::OWNER_BUCKETS] =
    [ATOMIC_TICKS_ZERO; crate::kernel::allocator::OWNER_BUCKETS];

/// Cumulative dispatch ticks per owner bucket since boot (monotonic
/// counter ticks at `counter_frequency_hz()`).
pub fn service_cpu_ticks() -> [u64; crate::kernel::allocator::OWNER_BUCKETS] {
    let mut out = [0u64; crate::kernel::allocator::OWNER_BUCKETS];
    for (dst, src) in out.iter_mut().zip(SERVICE_CPU_TICKS.iter()) {
        *dst = src.load(Ordering::Relaxed);
    }
    out
}

pub fn reset_overrun_stats() {
    TASK_OVERRUNS.store(0, Ordering::Relaxed);
    WORST_TASK_TICKS.store(0, Ordering::Relaxed);
    WORST_TASK_FN.store(0, Ordering::Relaxed);
}

/// Per-CPU re-entrancy guard for [`Scheduler::dispatch_due_on_cpu`].
///
/// The scheduler instance is `&mut self` while a periodic task is running, and
/// the cooperative-yield path (UART/cli/virtio-input poll) may itself call
/// kernel code.  If any of that code recursively re-enters `dispatch_due*`,
/// we'd have two live `&mut Scheduler` aliases (UB in safe Rust terms).
///
/// We can't prevent the re-entry in this pass without a larger refactor —
/// instead we panic via `debug_assert!` so re-entry is caught at debug-build
/// boot time, not silently miscompiled.
///
/// Sized for up to 8 logical CPUs (matches `CpuMask`).
const MAX_CPUS: usize = 8;
#[allow(clippy::declare_interior_mutable_const)]
const ATOMIC_FALSE: AtomicBool = AtomicBool::new(false);
static IN_DISPATCH: [AtomicBool; MAX_CPUS] = [ATOMIC_FALSE; MAX_CPUS];

/// A bitmask indicating which CPUs a task is permitted to run on.
/// Bit 0 = CPU0, bit 1 = CPU1, …, bit 7 = CPU7.
pub type CpuMask = u8;

/// Allow the task to run on any available CPU.
pub const CPU_ANY: CpuMask = 0xFF;
/// Pin the task to CPU 0 only.
pub const CPU0: CpuMask = 0x01;
/// Pin the task to CPU 1 only.
pub const CPU1: CpuMask = 0x02;
/// Pin the task to CPU 2 only.
pub const CPU2: CpuMask = 0x04;
/// Pin the task to CPU 3 only.
pub const CPU3: CpuMask = 0x08;

pub struct TaskContext {
    pub now_ticks: u64,
    pub run_count: u64,
}

pub type TaskFn = fn(&mut TaskContext);

#[derive(Copy, Clone)]
struct TaskSlot {
    func: TaskFn,
    period_ticks: u64,
    next_deadline: u64,
    run_count: u64,
    cpu_affinity: CpuMask,
    /// Owner bucket (supervisor `ServiceId` index, or
    /// `allocator::OWNER_UNATTRIBUTED`): tags the task's dispatch time in
    /// the CPU ledger and every allocation it makes in the heap ledger.
    owner: u8,
}

pub struct Scheduler<const N: usize> {
    tasks: [Option<TaskSlot>; N],
    len: usize,
    preempt_requested: bool,
}

impl<const N: usize> Scheduler<N> {
    pub const fn new() -> Self {
        Self {
            tasks: [None; N],
            len: 0,
            preempt_requested: false,
        }
    }

    /// Add a periodic task that may run on any CPU.  `owner` is the
    /// supervisor `ServiceId` index the task works for (CPU/MEM accounting
    /// bucket); pass `allocator::OWNER_UNATTRIBUTED` for kernel-internal
    /// tasks that are not a service row.
    pub fn add_periodic(
        &mut self,
        func: TaskFn,
        now_ticks: u64,
        start_delay_ticks: u64,
        period_ticks: u64,
        owner: u8,
    ) -> Result<(), ()> {
        self.add_periodic_on_cpu(
            func,
            now_ticks,
            start_delay_ticks,
            period_ticks,
            CPU_ANY,
            owner,
        )
    }

    /// Add a periodic task that is restricted to CPUs matching `cpu_affinity`.
    pub fn add_periodic_on_cpu(
        &mut self,
        func: TaskFn,
        now_ticks: u64,
        start_delay_ticks: u64,
        period_ticks: u64,
        cpu_affinity: CpuMask,
        owner: u8,
    ) -> Result<(), ()> {
        if self.len >= N || period_ticks == 0 {
            return Err(());
        }

        self.tasks[self.len] = Some(TaskSlot {
            func,
            period_ticks,
            next_deadline: now_ticks.wrapping_add(start_delay_ticks),
            run_count: 0,
            cpu_affinity,
            owner,
        });
        self.len += 1;
        Ok(())
    }

    /// Read the current CPU number from the ARM64 `MPIDR_EL1` register.
    /// Returns the Aff0 field (bits[7:0]), which identifies the CPU within a
    /// cluster for most ARM64 `SoCs` and is used as the logical CPU index here.
    #[inline]
    pub fn current_cpu_id() -> u8 {
        let mpidr: u64;
        // Safety: `mrs mpidr_el1` is a read-only system register accessible at EL1;
        // the kernel always runs at EL1 on this platform.
        unsafe {
            core::arch::asm!(
                "mrs {}, mpidr_el1",
                out(reg) mpidr,
                options(nomem, nostack)
            );
        }
        (mpidr & 0xFF) as u8
    }

    /// Dispatch all tasks whose deadline has elapsed AND whose affinity mask
    /// includes `cpu_id`.
    ///
    /// If a task's deadline has fallen more than 2 periods behind `now`, the
    /// deadline is snapped forward so the task fires at most once per
    /// `dispatch_due` call.  This prevents a "catch-up storm" where thousands
    /// of accumulated ticks (e.g. after a 12-second LLM inference blocked the
    /// main loop) cause the scheduler to repeatedly fire tasks with no useful
    /// work, starving UART input processing.
    pub fn dispatch_due_on_cpu(&mut self, now_ticks: u64, cpu_id: u8) {
        // Re-entrancy detection: if the cooperative cli/virtio_input poll
        // below ever calls back into `dispatch_due*` on the same CPU we'd
        // have two live `&mut Scheduler` aliases.  Trip the per-CPU flag
        // and panic in debug if we observe re-entry.  (Release builds skip
        // this; the existing call sites are all flat / non-recursive.)
        // TODO: fold cli::poll / virtio_input::poll into proper scheduler
        // tasks so the cooperative-yield re-entry hazard goes away entirely.
        let cpu_idx = (cpu_id as usize) & (MAX_CPUS - 1);
        let prior = IN_DISPATCH[cpu_idx].swap(true, Ordering::AcqRel);
        debug_assert!(
            !prior,
            "Scheduler::dispatch_due_on_cpu re-entered on the same CPU"
        );

        let cpu_bit = 1u8 << (cpu_id & 0x07);
        for index in 0..self.len {
            if let Some(mut task) = self.tasks[index] {
                if task.cpu_affinity & cpu_bit == 0 {
                    continue;
                }
                // Use unsigned wrapping subtraction to avoid the signed-cast
                // hazard: casting a u64 wrapping_sub result to i64 produces
                // a negative value whenever the MSB is set, which causes tasks
                // that are slightly behind the clock-wrap boundary to never
                // fire.  Instead check the `elapsed` value using the unsigned
                // two's-complement trick: a result < 2^63 means `now >= deadline`.
                let elapsed_u = now_ticks.wrapping_sub(task.next_deadline);
                let is_due = elapsed_u < (1u64 << 63);
                if is_due {
                    let elapsed = elapsed_u;
                    // Snap forward: if more than 2 periods behind, set the
                    // deadline to (now - period) so only one fire occurs per
                    // dispatch_due call instead of catching up every missed tick.
                    if task.period_ticks > 0 && elapsed > task.period_ticks.saturating_mul(2) {
                        task.next_deadline = now_ticks.wrapping_sub(task.period_ticks);
                    }

                    let mut context = TaskContext {
                        now_ticks,
                        run_count: task.run_count,
                    };
                    // Owner tagging wraps the whole dispatch: the allocator
                    // attributes every allocation the task makes (including
                    // IRQs taken mid-task — a deliberate approximation) to
                    // its bucket, and the delta lands in the CPU ledger.
                    crate::kernel::allocator::set_current_owner(task.owner);
                    let t0 = crate::arch::aarch64::counter_value();
                    (task.func)(&mut context);
                    let task_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);
                    crate::kernel::allocator::set_current_owner(
                        crate::kernel::allocator::OWNER_UNATTRIBUTED,
                    );
                    SERVICE_CPU_TICKS
                        [crate::kernel::allocator::owner_bucket_of(task.owner as usize)]
                    .fetch_add(task_ticks, Ordering::Relaxed);
                    if cpu_id == 0 {
                        note_task_duration(task.func, task_ticks);
                    }

                    // Cooperative yield point on the primary core: when
                    // multiple tasks are due in one sweep, service console and
                    // input between task executions so UART does not starve
                    // behind long-running service/agent handlers.
                    // 2026-11-03: any console input (UART *or* the USB/
                    // virtio key ring), not just the UART FIFO — USB
                    // keystrokes used to wait for the whole sweep.
                    if cpu_id == 0
                        && crate::kernel::cli::console_input_pending()
                        && !crate::kernel::python::interpreter_busy()
                        && !crate::kernel::python::foreground_gui_session_active()
                    {
                        crate::kernel::cli::poll();
                        crate::drivers::virtio_input::poll();
                        crate::kernel::cli::poll();
                    }

                    task.run_count = task.run_count.wrapping_add(1);
                    task.next_deadline = task.next_deadline.wrapping_add(task.period_ticks);
                    self.tasks[index] = Some(task);
                }
            }
        }

        // Clear the per-CPU re-entrancy flag.
        IN_DISPATCH[cpu_idx].store(false, Ordering::Release);
    }

    /// Dispatch all eligible tasks on the calling CPU (reads `MPIDR_EL1`).
    /// This is the same as `dispatch_due` but respects per-task CPU affinity.
    pub fn dispatch_due(&mut self, now_ticks: u64) {
        self.dispatch_due_on_cpu(now_ticks, Self::current_cpu_id());
    }

    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: scheduler preempt-flag helpers (per-dispatch).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub fn request_preempt(&mut self) {
        self.preempt_requested = true;
    }

    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: scheduler preempt-flag helpers (per-dispatch).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub fn clear_preempt(&mut self) {
        self.preempt_requested = false;
    }

    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: scheduler preempt-flag helpers (per-dispatch).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub fn preempt_requested(&self) -> bool {
        self.preempt_requested
    }

    pub fn task_count(&self) -> usize {
        self.len
    }
}
