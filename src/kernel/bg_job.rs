//! One long job on an idle worker core, not waited for (2026-12-19).
//!
//! Why: `llm_workers::parallel_for` is a fan-out the primary WAITS for, so a
//! model run that takes hundreds of milliseconds holds core 0 - and with it
//! the live picture - for that long.  This is the other shape: core 0 posts
//! one function and goes on; a worker that has no pool job runs it; core 0
//! asks later whether it ended.  First user: the real-time detector's
//! `run=core` (`det_svc`), so a large model never delays a frame.
//!
//! How it sits with SP1 (secondaries run only the worker mailbox): the job
//! is taken in the worker loop's IDLE branch, the place
//! `llm_prefetch::service_once` already runs storage reads from, never
//! inside a pool job.  A worker that is inside this job simply claims no
//! tiles of pool jobs published meanwhile (tiles are claimed, not owned),
//! so decode gets slower by one worker and no job waits for it.
//!
//! Rules for the posted function (the caller's contract, see `post`):
//!  * it touches only memory the poster leaves alone until `poll_done`;
//!  * it may use the heap (the allocator is one spin lock, IRQs masked, on
//!    every core) but no driver, no file system, no console, no NPU, and
//!    never `llm_workers::parallel_for` (one job slot, primary only);
//!  * it returns - there is no cancel.
//!
//! One slot, one poster (core 0).  No queue: a second `post` before
//! `poll_done` took the first is refused.  QEMU single-core builds have no
//! worker (`available()` is false); TCG `-smp` runs it.  Board-unverified.

use core::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};

use crate::arch;

/// The posted function; `ctx` is the poster's.
pub type BgFn = unsafe fn(ctx: *mut ());

const IDLE: u8 = 0;
const POSTED: u8 = 1;
const RUNNING: u8 = 2;
const DONE: u8 = 3;

/// Independent job slots: each has one poster, and two can run at the same
/// time on two worker cores (2026-12-19: the overlay painter must not wait
/// behind a model run).
pub const SLOTS: usize = 2;
/// The detector's frame jobs (`det_svc`, `run=core`).
pub const SLOT_DETECT: usize = 0;
/// The painter of a live picture's overlay plane (`ui_engine`).
pub const SLOT_OVERLAY: usize = 1;

static STATE: [AtomicU8; SLOTS] = [AtomicU8::new(IDLE), AtomicU8::new(IDLE)];
static FUNC: [AtomicUsize; SLOTS] = [AtomicUsize::new(0), AtomicUsize::new(0)];
static CTX: [AtomicUsize; SLOTS] = [AtomicUsize::new(0), AtomicUsize::new(0)];
/// Jobs run since boot and the core of the last one (status lines).
static RUNS: AtomicU64 = AtomicU64::new(0);
static LAST_CORE: AtomicU8 = AtomicU8::new(u8::MAX);

/// Cores 4-7 are the A76 cluster on RK3588: a long model run belongs
/// there, an A55 would take several times as long.  Elsewhere any worker.
#[cfg(feature = "soc-rk3588")]
const BIG_CORE_MASK: usize = 0xF0;
#[cfg(not(feature = "soc-rk3588"))]
const BIG_CORE_MASK: usize = usize::MAX;

/// Workers that may take the job: the big ones when any was assigned.
fn eligible_mask() -> usize {
    let all = super::llm_workers::assigned_core_mask();
    let reserve = super::llm_workers::reserve_core_mask();
    let pool = all & !reserve;
    if pool & BIG_CORE_MASK != 0 {
        pool & BIG_CORE_MASK
    } else {
        pool
    }
}

/// A worker core exists that can take a job.
pub fn available() -> bool {
    super::llm_workers::worker_count() > 0 && eligible_mask() != 0
}

/// A job is posted or running in `slot` (its memory is the worker's).
pub fn in_flight_on(slot: usize) -> bool {
    matches!(STATE[slot].load(Ordering::Acquire), POSTED | RUNNING)
}

/// [`in_flight_on`] for the detector's slot.
pub fn in_flight() -> bool {
    in_flight_on(SLOT_DETECT)
}

/// Post `func(ctx)` for a worker in `slot`.  False when a job is still
/// there (posted, running, or ended and not yet taken with `poll_done_on`)
/// or no worker exists.  Core 0 only.
///
/// # Safety
/// `ctx` and everything `func` reaches through it must stay valid, and
/// untouched by anyone else, until `poll_done_on` returned true; `func`
/// must keep the module rules (no driver, FS, console, NPU,
/// `parallel_for`).
pub unsafe fn post_on(slot: usize, func: BgFn, ctx: *mut ()) -> bool {
    if !available() || STATE[slot].load(Ordering::Acquire) != IDLE {
        return false;
    }
    FUNC[slot].store(func as usize, Ordering::Relaxed);
    CTX[slot].store(ctx as usize, Ordering::Relaxed);
    // Release: a worker that sees POSTED sees the two words above.
    STATE[slot].store(POSTED, Ordering::Release);
    arch::aarch64::signal_event();
    true
}

/// [`post_on`] for the detector's slot.
///
/// # Safety
/// As [`post_on`].
pub unsafe fn post(func: BgFn, ctx: *mut ()) -> bool {
    // SAFETY: the caller's contract is `post_on`'s.
    unsafe { post_on(SLOT_DETECT, func, ctx) }
}

/// True once, when the job posted in `slot` ended; the slot is free again.
pub fn poll_done_on(slot: usize) -> bool {
    STATE[slot]
        .compare_exchange(DONE, IDLE, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

/// [`poll_done_on`] for the detector's slot.
pub fn poll_done() -> bool {
    poll_done_on(SLOT_DETECT)
}

/// Worker idle branch: run a posted job if there is one and this core may
/// take it.  True when a job ran.  The overlay's (short) job first.
pub fn service_once(core_id: u8) -> bool {
    for slot in [SLOT_OVERLAY, SLOT_DETECT] {
        if STATE[slot].load(Ordering::Acquire) != POSTED {
            continue;
        }
        let bit = u32::from(core_id);
        if bit >= usize::BITS || eligible_mask() & (1usize << bit) == 0 {
            return false;
        }
        if STATE[slot]
            .compare_exchange(POSTED, RUNNING, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            continue;
        }
        let func = FUNC[slot].load(Ordering::Relaxed);
        let ctx = CTX[slot].load(Ordering::Relaxed) as *mut ();
        // SAFETY: `func` is the `BgFn` `post_on` stored (ordered before
        // POSTED by the Release store, read after our Acquire CAS); its
        // contract with `ctx` is the poster's (`post_on` is unsafe for
        // that reason).
        unsafe {
            let f: BgFn = core::mem::transmute::<usize, BgFn>(func);
            f(ctx);
        }
        if slot == SLOT_DETECT {
            LAST_CORE.store(core_id, Ordering::Relaxed);
            RUNS.fetch_add(1, Ordering::Relaxed);
        }
        STATE[slot].store(DONE, Ordering::Release);
        return true;
    }
    false
}

/// (jobs run since boot, core of the last one or None).
pub fn stats() -> (u64, Option<u8>) {
    let c = LAST_CORE.load(Ordering::Relaxed);
    (RUNS.load(Ordering::Relaxed), (c != u8::MAX).then_some(c))
}
