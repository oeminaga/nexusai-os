//! Kernel-side, IRQ-safe owner of the fixed-capacity RTOS object tables.
//!
//! EL1 service code remains cooperative. The lock only protects short table
//! transactions; no filesystem, allocator, console, or user-memory operation
//! is performed while it is held.

use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};

use super::rtos::{Error, ObjectId, Rtos, TaskId, TaskState, Ticks};

const TASKS: usize = super::process::MAX_PROCESSES;
const QUEUES: usize = 8;
const MUTEXES: usize = 8;
const SEMAPHORES: usize = 8;
const QUEUE_DEPTH: usize = 16;
const DEFAULT_TIME_SLICE: Ticks = 1;

type KernelRtos = Rtos<TASKS, QUEUES, MUTEXES, SEMAPHORES, QUEUE_DEPTH>;

static RTOS_LOCK: AtomicBool = AtomicBool::new(false);
static mut RTOS: KernelRtos = KernelRtos::new(DEFAULT_TIME_SLICE);
static SELECTIONS: AtomicU64 = AtomicU64::new(0);
static CONTEXT_SWITCHES: AtomicU64 = AtomicU64::new(0);
static PREEMPTIONS: AtomicU64 = AtomicU64::new(0);
static MAX_SELECT_TICKS: AtomicU64 = AtomicU64::new(0);
static LAST_SELECTED: AtomicU16 = AtomicU16::new(super::rtos::NO_TASK);

pub struct SchedulingStats {
    pub selections: u64,
    pub context_switches: u64,
    pub preemptions: u64,
    pub max_select_ticks: u64,
}

fn with_rtos<R>(f: impl FnOnce(&mut KernelRtos) -> R) -> R {
    let saved = crate::arch::aarch64::save_and_disable_interrupts();
    while RTOS_LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
    // Safety: the IRQ-safe lock excludes every accessor, and the reference
    // does not escape the closure.
    let result = f(unsafe { &mut *core::ptr::addr_of_mut!(RTOS) });
    RTOS_LOCK.store(false, Ordering::Release);
    crate::arch::aarch64::restore_daif(saved);
    result
}

pub fn register_task(id: TaskId, priority: u8) -> Result<(), Error> {
    with_rtos(|rtos| rtos.add_task(id, priority))
}

pub fn task_exited(id: TaskId, status: i64) {
    with_rtos(|rtos| rtos.exit_task(id, status));
}

pub fn take_exit_status(id: TaskId) -> Option<i64> {
    with_rtos(|rtos| rtos.take_exit_status(id))
}

pub fn wait_task(
    id: TaskId,
    target: TaskId,
    now: Ticks,
    timeout: Ticks,
) -> Result<Option<i64>, Error> {
    with_rtos(|rtos| rtos.wait_task(id, target, now, timeout))
}

pub fn set_priority(id: TaskId, priority: u8) -> Result<(), Error> {
    with_rtos(|rtos| rtos.set_priority(id, priority))
}

pub fn state(id: TaskId) -> Option<TaskState> {
    with_rtos(|rtos| rtos.state(id))
}

pub fn save_running() {
    with_rtos(Rtos::save_running);
}

pub fn yield_current() {
    with_rtos(Rtos::yield_current);
}

pub fn select() -> Option<TaskId> {
    let started = crate::arch::aarch64::counter_value();
    let selected = with_rtos(Rtos::select);
    let elapsed = crate::arch::aarch64::counter_value().wrapping_sub(started);
    SELECTIONS.fetch_add(1, Ordering::Relaxed);
    MAX_SELECT_TICKS.fetch_max(elapsed, Ordering::Relaxed);
    if let Some(id) = selected {
        let previous = LAST_SELECTED.swap(id, Ordering::AcqRel);
        if previous != id {
            CONTEXT_SWITCHES.fetch_add(1, Ordering::Relaxed);
        }
    }
    selected
}

pub fn note_preemption() {
    PREEMPTIONS.fetch_add(1, Ordering::Relaxed);
}

pub fn scheduling_stats() -> SchedulingStats {
    SchedulingStats {
        selections: SELECTIONS.load(Ordering::Relaxed),
        context_switches: CONTEXT_SWITCHES.load(Ordering::Relaxed),
        preemptions: PREEMPTIONS.load(Ordering::Relaxed),
        max_select_ticks: MAX_SELECT_TICKS.load(Ordering::Relaxed),
    }
}

pub fn on_tick(now: Ticks) {
    with_rtos(|rtos| rtos.on_tick(now));
}

pub fn take_completion(id: TaskId) -> Option<i64> {
    with_rtos(|rtos| rtos.take_completion(id))
}

pub fn cancel_wait(id: TaskId) {
    with_rtos(|rtos| rtos.cancel_wait(id));
}

pub fn queue_create(capacity: usize) -> Result<ObjectId, Error> {
    with_rtos(|rtos| rtos.queue_create(capacity))
}

pub fn queue_send(
    id: TaskId,
    queue: ObjectId,
    value: u32,
    now: Ticks,
    timeout: Ticks,
) -> Result<Option<()>, Error> {
    with_rtos(|rtos| rtos.queue_send(id, queue, value, now, timeout))
}

pub fn queue_receive(
    id: TaskId,
    queue: ObjectId,
    now: Ticks,
    timeout: Ticks,
) -> Result<Option<u32>, Error> {
    with_rtos(|rtos| rtos.queue_receive(id, queue, now, timeout))
}

pub fn notify(destination: TaskId, bits: u32, value: u32) -> Result<(), Error> {
    with_rtos(|rtos| rtos.notify(destination, bits, value))
}

pub fn notify_wait(
    id: TaskId,
    clear_bits: u32,
    now: Ticks,
    timeout: Ticks,
) -> Result<Option<u32>, Error> {
    with_rtos(|rtos| rtos.notify_wait(id, clear_bits, now, timeout))
}

pub fn mutex_create() -> Result<ObjectId, Error> {
    with_rtos(Rtos::mutex_create)
}

pub fn mutex_lock(
    id: TaskId,
    mutex: ObjectId,
    now: Ticks,
    timeout: Ticks,
) -> Result<Option<()>, Error> {
    with_rtos(|rtos| rtos.mutex_lock(id, mutex, now, timeout))
}

pub fn mutex_unlock(id: TaskId, mutex: ObjectId) -> Result<(), Error> {
    with_rtos(|rtos| rtos.mutex_unlock(id, mutex))
}

pub fn semaphore_create(initial: u32, maximum: u32) -> Result<ObjectId, Error> {
    with_rtos(|rtos| rtos.semaphore_create(initial, maximum))
}

pub fn semaphore_take(
    id: TaskId,
    semaphore: ObjectId,
    now: Ticks,
    timeout: Ticks,
) -> Result<Option<()>, Error> {
    with_rtos(|rtos| rtos.semaphore_take(id, semaphore, now, timeout))
}

pub fn semaphore_give(semaphore: ObjectId) -> Result<(), Error> {
    with_rtos(|rtos| rtos.semaphore_give(semaphore))
}

pub fn timer_create(destination: TaskId, bits: u32, value: u32) -> Result<ObjectId, Error> {
    with_rtos(|rtos| rtos.timer_create(destination, bits, value))
}

pub fn timer_start(timer: ObjectId, now: Ticks, delay: Ticks, period: Ticks) -> Result<(), Error> {
    with_rtos(|rtos| rtos.timer_start(timer, now, delay, period))
}

pub fn timer_stop(timer: ObjectId) -> Result<(), Error> {
    with_rtos(|rtos| rtos.timer_stop(timer))
}

pub fn sleep(id: TaskId, now: Ticks, timeout: Ticks) -> Result<Option<()>, Error> {
    with_rtos(|rtos| rtos.sleep(id, now, timeout))
}

pub fn selftest() -> bool {
    let mut rtos = Rtos::<4, 2, 2, 2, 2>::new(1);
    if rtos.add_task(1, 1).is_err() || rtos.add_task(2, 3).is_err() {
        return false;
    }
    let Ok(queue) = rtos.queue_create(1) else {
        return false;
    };
    if rtos.queue_receive(1, queue, 0, 4) != Ok(None)
        || rtos.queue_send(2, queue, 0x5254, 0, 0) != Ok(Some(()))
        || rtos.take_completion(1) != Some(0x5254)
    {
        return false;
    }
    let Ok(mutex) = rtos.mutex_create() else {
        return false;
    };
    if rtos.mutex_lock(1, mutex, 0, 0).is_err()
        || rtos.mutex_lock(2, mutex, 0, 4) != Ok(None)
        || rtos.priority(1) != Some((1, 3))
    {
        return false;
    }
    rtos.on_tick(4);
    if rtos.take_completion(2) != Some(Error::Timeout.errno()) || rtos.priority(1) != Some((1, 1)) {
        return false;
    }
    let Ok(timer) = rtos.timer_create(1, 1, 7) else {
        return false;
    };
    rtos.timer_start(timer, 4, 2, 0).is_ok() && {
        rtos.on_tick(6);
        rtos.notify_wait(1, 1, 6, 0) == Ok(Some(7))
    }
}
