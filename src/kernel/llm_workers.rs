//! Cross-core parallelism primitive for the bare-metal LLM engine.
//!
//! Provides a generic `parallel_for` that distributes work units across
//! spare CPU cores via a static lock-free mailbox.  Higher-level helpers
//! (`parallel_q4_matvec`, `parallel_for_each`, …) layer on top of this
//! primitive so every parallel operation in the kernel shares one
//! synchronisation path.
//!
//! ── Protocol per call (driven by primary core) ─────────────────────────
//!   1. Bounded-wait for the previous job's stragglers to drain
//!      (`JOB_SYNC.drained()`), then stage the work descriptor (function
//!      pointer + opaque context) into the static `JOB_STORAGE` slot.
//!   2. `JOB_SYNC.publish(...)` — reset the tile counters, bump the
//!      monotonic `generation` (Release), set the active pointer
//!      (Release).  SEV — wakes any worker in WFE.  Workers loop:
//!      a. `observe()` — capture (slot pointer, generation) Acquire,
//!      b. `enter()` — announce presence via `in_flight.fetch_add(1)`,
//!      then re-validate BOTH the pointer and the generation; a
//!      straggler that slept across one or more republishes sees a
//!      generation mismatch and bails without touching a tile
//!      (2026-10-06: closes the same-address-slot ABA by
//!      construction — see `par_slot.rs` for the audit),
//!      c. `claim()` — atomically claim a tile via `next_tile.fetch_add`,
//!      re-validating the generation before the range is executed,
//!      d. invoke `(job.func)(job.ctx, start, end)` for the tile's
//!      half-open work range,
//!      e. `complete()`, SEV on the last-tile edge, loop until drained,
//!      f. `leave()` — `in_flight.fetch_sub(1)`, SEV on the 0 edge,
//!      before returning to WFE.
//!   3. The primary participates by claiming tiles too (work-stealing
//!      maximises throughput when other cores are busy with IRQs).
//!   4. Primary spin-waits on `completed_tiles == total_tiles`, withdraws
//!      the active pointer, then waits for `in_flight == 0` before
//!      returning.  The drain prevents a straggler worker from racing the
//!      next call's slot reinitialisation; the generation check makes the
//!      worker-side validation instance-specific even if the drain is
//!      ever regressed.
//!
//! ── Aliasing safety ────────────────────────────────────────────────────
//! The caller's `ctx` MUST guarantee that work units `[start..end]` from
//! disjoint tiles touch disjoint mutable state.  All higher-level wrappers
//! in this module document and uphold this invariant (matvec output rows,
//! attention heads, …).
//!
//! ── Numerical equivalence ──────────────────────────────────────────────
//! The same per-unit kernel runs whether the call goes parallel or
//! sequential, so results are bit-identical (no cross-tile reductions).
//!
//! ── Re-entrancy ────────────────────────────────────────────────────────
//! `parallel_for` is **not** re-entrant from within a worker tile.  The
//! single static job slot would clobber the outer job.  Worker kernels
//! must therefore call only sequential code paths.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::arch;
use crate::drivers::npu::{self, LlmQ4MatVecRequest};
use crate::kernel::par_slot::ParSlotSync;

/// Maximum simultaneous worker cores.  Sized for QEMU `-smp 8`.
pub const MAX_WORKERS: usize = 8;

/// Default rows per matvec tile.  64 rows × Q4 row layout (≥1 KB pack
/// data, 2 cache lines of fp16 output) gives each worker enough work to
/// amortise the `fetch_add` claim cost while keeping tail load imbalance
/// small.
const MATVEC_TILE_ROWS: usize = 64;

/// Below this row count, matvec sequential execution wins (sync overhead).
const MATVEC_MIN_PARALLEL: usize = 256;

/// Function-pointer signature for `parallel_for` work kernels.
/// `start..end` is a half-open sub-range of the iteration space.
pub type ParFn = unsafe fn(ctx: *const (), start: usize, end: usize);

/// Descriptor payload of the active parallel job.  Written by the primary
/// after `JOB_SYNC.drained()` and before `JOB_SYNC.publish()`; workers read
/// these plain words only after `enter` validated (pointer, generation),
/// so the Release publish / Acquire validate edge orders them on `AArch64`
/// and no worker can observe a half-written descriptor through the
/// validation (the LDM/STM multi-word tearing concern is moot: the reads
/// are dominated by the Acquire that proves the writes completed).
/// The tile bookkeeping lives in `JOB_SYNC` (atomic, instance-checked).
#[repr(C, align(64))]
struct Job {
    // Read-only for the lifetime of a published job.
    func: ParFn,
    ctx: *const (),
}

// SAFETY: shared via the `JOB_SYNC` publish/validate handshake; tile
// disjointness is the caller's invariant (documented per wrapper).
unsafe impl Sync for Job {}
unsafe impl Send for Job {}

/// Stable BSS home for the active job.  The fields here are reused across
/// calls but only mutated while `JOB_SYNC` is inactive AND `in_flight == 0`
/// (drained).  Using a static backing store means a straggler worker that
/// dereferences the pointer one extra time after completion reads stable
/// (drained) memory rather than a reused stack frame.
struct JobSlot(core::cell::UnsafeCell<Job>);
unsafe impl Sync for JobSlot {}
static JOB_STORAGE: JobSlot = JobSlot(core::cell::UnsafeCell::new(Job {
    func: noop_fn,
    ctx: core::ptr::null(),
}));

unsafe fn noop_fn(_ctx: *const (), _start: usize, _end: usize) {}

/// The whole publish/claim/drain synchronisation state for `JOB_STORAGE` —
/// active pointer, monotonic generation, `in_flight`, and the tile counters.
/// Extracted as a pure module (`par_slot.rs`) so the host test crates drive
/// the REAL state machine through the convicted straggler schedules.
static JOB_SYNC: ParSlotSync = ParSlotSync::new();

/// `npu par-stress` diagnostic surface: true if any tile `claim` ever
/// observed a generation change after a successful `enter`.  The
/// drain-before-publish invariant makes this unreachable; a set flag on
/// silicon would convict the pool protocol itself (2026-10-06 audit).
pub fn claim_gen_violation_seen() -> bool {
    JOB_SYNC.claim_gen_violation_seen()
}

/// Entry-lock for `parallel_for`.  Ensures only one caller at a time
/// sets up `JOB_STORAGE`, eliminating the TOCTOU race between the
/// re-entrancy check (observe no active job) and the job publication.
/// Workers are never blocked by this lock — only the primary
/// (dispatching) core acquires it.
static PARALLEL_FOR_LOCK: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// How many worker cores have entered `run_worker` since boot.  Primary
/// uses this to gate the parallel path.
static WORKER_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Latched when a worker core faulted mid-job (FAULT 2026-09-29): the
/// parallel path stays off for the rest of this boot; every caller already
/// falls back to its sequential kernel on Err (npu.rs:1193,
/// `llm_engine.rs:3378/8301`, vga.rs).
static PARALLEL_DISABLED: AtomicBool = AtomicBool::new(false);

pub fn parallel_disabled() -> bool {
    PARALLEL_DISABLED.load(Ordering::Acquire)
}

/// Two-way operator/self-check switch (2026-11-13).  The fault/stall sites
/// store `true` directly (one-way latch); this setter exists for the
/// `npu pool on|off` console A/B and for the load-time pool-parity probe's
/// serial reference arm.  Re-enabling after a fault latch is the operator's
/// deliberate choice (`npu pool on`), same contract as `npu offload on`.
pub fn set_parallel_disabled(disabled: bool) {
    PARALLEL_DISABLED.store(disabled, Ordering::Release);
}

/// Bench/A-B switch (2026-11-17, decode-speed plan phase 0): whether the
/// dispatching primary claims tiles of its own job.  Default `true` =
/// unchanged behaviour.  On the RK3588 the primary is core 0, a Cortex-A55,
/// while the workers are the four A76s; a tile the A55 claims finishes
/// several times later than its A76 neighbours and the whole job waits on
/// it.  `npu pool primary off` makes the primary publish and wait only, so
/// that cost is MEASURED on one board+model rather than argued.  Results
/// are bit-identical either way: the same per-tile kernel runs, only the
/// core that runs it changes.  Runtime-only, never persisted.
///
/// Default since the board run of 2026-11-17 (Orange Pi 5B, Qwen2.5-1.5B,
/// after the `sclk_dsu` fix): OFF on RK3588, ON everywhere else.  CPU-only
/// decode 7.31 -> 10.52 tok/s with the A55 kept out, NPU-path decode
/// unchanged (7.66 vs 7.67), text identical in both.  Other targets keep
/// the primary in: on a homogeneous machine (QEMU) it is simply one more
/// equal core.  A job is only ever published when at least one worker is
/// online (`parallel_for` returns `Err` first otherwise), so the primary
/// sitting out can never leave tiles unclaimed on a single-core image.
static PRIMARY_CLAIMS_TILES: AtomicBool = AtomicBool::new(!cfg!(feature = "soc-rk3588"));

/// One-shot task the PRIMARY runs right after it has published a job and
/// woken the workers (`with_primary_side`): a thin pointer to the caller's
/// `&mut dyn FnMut()`, null when none is armed.  Written and consumed by
/// the primary only; an atomic so the static is `Sync` without `unsafe`.
static PRIMARY_SIDE: core::sync::atomic::AtomicPtr<()> =
    core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

/// Run `body`; the FIRST `parallel_for` it publishes calls `side` on the
/// primary while the workers run that job's tiles (2026-11-17, the
/// CPU-plus-NPU split: the workers compute Q4 rows while the primary
/// drives the NPU for the remaining rows of the same matvec).
///
/// Returns `true` when `side` ran inside a job.  `false` means no job was
/// published (pool off, too little work, busy) and `side` did NOT run: the
/// caller runs it itself.
pub fn with_primary_side(side: &mut dyn FnMut(), body: impl FnOnce()) -> bool {
    let mut slot: &mut dyn FnMut() = side;
    PRIMARY_SIDE.store(
        core::ptr::from_mut(&mut slot).cast::<()>(),
        Ordering::Release,
    );
    body();
    // Disarm: whatever happened, the pointer must not outlive `slot`.
    PRIMARY_SIDE
        .swap(core::ptr::null_mut(), Ordering::AcqRel)
        .is_null()
}

pub fn primary_claims_tiles() -> bool {
    PRIMARY_CLAIMS_TILES.load(Ordering::Acquire)
}

pub fn set_primary_claims_tiles(enabled: bool) {
    PRIMARY_CLAIMS_TILES.store(enabled, Ordering::Release);
}

/// Bench-only participation mask over worker core ids (bit n = core n may
/// claim tiles).  Default all-ones = unchanged behaviour.  `membench par`
/// narrows it to time 1, 2 and 4 big cores separately and restores it
/// before returning; nothing else writes it.  A masked-out worker still
/// wakes on the publish SEV, sees it is excluded and parks again without
/// touching `in_flight`, so the drain invariant is unaffected.
static WORKER_CORE_MASK: AtomicUsize = AtomicUsize::new(usize::MAX);

pub fn worker_core_mask() -> usize {
    WORKER_CORE_MASK.load(Ordering::Acquire)
}

pub fn set_worker_core_mask(mask: usize) {
    WORKER_CORE_MASK.store(mask, Ordering::Release);
}

/// Reserve workers (2026-11-29, "use all cores").  On an 8-core RK3588
/// image cores 2-3 (A55) had no role at all: they were set aside for the
/// service / agent schedulers, which only start under the
/// `smp-secondary-tasks` danger feature that no shipped image enables, so
/// they sat parked.  They are now enrolled here as RESERVE workers: they
/// run the same worker loop but stay out of the pool (not counted, never
/// entering a job) until the operator turns them on with `npu pool little
/// on`.  Default OFF: the A55 primary was measured SLOWER when it claimed
/// tiles (`npu pool primary off` is the RK3588 default for that reason),
/// and jobs that cut one equal tile per worker wait for the slowest core,
/// so whether two more A55s help or hurt decode must be measured on the
/// board first.  Same kernels and tile protocol either way; only which
/// cores claim tiles changes.
static RESERVE_CORE_MASK: AtomicUsize = AtomicUsize::new(0);
static RESERVE_ENABLED: AtomicBool = AtomicBool::new(false);

/// Enrol `core_id` as a reserve worker.  Call from the primary during boot
/// before releasing secondary cores.
pub fn assign_reserve(core_id: u8) {
    let bit = u32::from(core_id);
    if bit < usize::BITS {
        RESERVE_CORE_MASK.fetch_or(1usize << bit, Ordering::AcqRel);
    }
}

/// True if this `core_id` was enrolled as a reserve worker.
pub fn is_reserve(core_id: u8) -> bool {
    let bit = u32::from(core_id);
    bit < usize::BITS && RESERVE_CORE_MASK.load(Ordering::Acquire) & (1usize << bit) != 0
}

/// Reserve cores enrolled at boot, as a bit mask.
pub fn reserve_core_mask() -> usize {
    RESERVE_CORE_MASK.load(Ordering::Acquire)
}

pub fn reserve_enabled() -> bool {
    RESERVE_ENABLED.load(Ordering::Acquire)
}

/// Let the reserve workers join (or leave) the pool.  Each one acts on the
/// change the next time it is idle - never inside a job - so a job in
/// flight keeps the workers it started with.
pub fn set_reserve_enabled(enabled: bool) {
    RESERVE_ENABLED.store(enabled, Ordering::Release);
    arch::aarch64::signal_event();
}

/// Decode spin mode (2026-11-17, decode-speed plan phase 2).  Operator
/// switch `npu pool spin on|off`, default OFF = unchanged behaviour.
///
/// Why: one decoded token publishes on the order of 200 pool jobs (per
/// layer: q/k/v/o, gate/up/down, attention; then the classifier).  Between
/// two of them a worker parks in WFE and the next publish has to wake it
/// with an SEV — a round trip per worker per job.  With the mode on, a
/// worker that finds no job while a `DecodeSection` is open polls the job
/// slot instead of parking, so it claims its first tile as soon as the
/// publish lands.
///
/// What it does not change: which kernel runs, the tile ranges, or any
/// output bit — only how an idle worker waits.  The publish/enter/claim/
/// leave protocol is untouched; a polling worker reaches `observe()` by the
/// same path a woken one does.
///
/// Bounded: a worker polls for at most [`SPIN_IDLE_BUDGET_MS`] since the
/// last job it saw, then parks as before (the next publish SEV wakes it).
/// So a generate that stalls on storage, the console, or a long serial
/// stage on core 0 does not keep four A76s at full power — there is no
/// thermal driver yet, which is the reason this is not left unbounded.
static SPIN_MODE: AtomicBool = AtomicBool::new(false);

/// Open decode sections (nesting-safe counter).
static SPIN_SECTIONS: AtomicUsize = AtomicUsize::new(0);

/// How long an idle worker keeps polling inside a decode section.
const SPIN_IDLE_BUDGET_MS: u64 = 20;

pub fn spin_mode() -> bool {
    SPIN_MODE.load(Ordering::Acquire)
}

pub fn set_spin_mode(enabled: bool) {
    SPIN_MODE.store(enabled, Ordering::Release);
}

fn spin_wanted() -> bool {
    SPIN_SECTIONS.load(Ordering::Relaxed) != 0 && SPIN_MODE.load(Ordering::Relaxed)
}

/// RAII marker for "a generate is running": idle workers poll instead of
/// parking while one is alive and `npu pool spin on` is set.  Opening it
/// sends one SEV so already-parked workers notice.  Cheap and inert when
/// the mode is off or no workers exist.
pub struct DecodeSection(());

impl DecodeSection {
    pub fn open() -> Self {
        SPIN_SECTIONS.fetch_add(1, Ordering::AcqRel);
        if spin_mode() && worker_count() != 0 {
            arch::aarch64::signal_event();
        }
        Self(())
    }
}

impl Drop for DecodeSection {
    fn drop(&mut self) {
        SPIN_SECTIONS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Idle wait for a worker: poll while a decode section wants it and the
/// idle budget lasts, else park in WFE.  `idle_since` is the counter value
/// when this worker last finished (or declined) a job.
fn worker_idle_wait(idle_since: u64) {
    if spin_wanted() {
        let budget =
            SPIN_IDLE_BUDGET_MS.saturating_mul(arch::aarch64::counter_frequency_hz()) / 1000;
        if arch::aarch64::counter_value().wrapping_sub(idle_since) < budget {
            core::hint::spin_loop();
            return;
        }
    }
    arch::aarch64::wait_for_event();
}

fn worker_core_allowed(core_id: u8) -> bool {
    let bit = u32::from(core_id);
    bit >= usize::BITS || WORKER_CORE_MASK.load(Ordering::Acquire) & (1usize << bit) != 0
}

/// Core ids assigned as workers at boot, as a bit mask (cores >= the word
/// width are not representable and are left out).
pub fn assigned_core_mask() -> usize {
    let mut mask = 0usize;
    for slot in &WORKER_CORES {
        let c = u32::from(slot.load(Ordering::Acquire));
        if c != u32::from(NO_CORE) && c < usize::BITS {
            mask |= 1usize << c;
        }
    }
    mask
}

/// Cores assigned as matvec workers at boot.
pub fn assigned_count() -> usize {
    WORKER_CORES
        .iter()
        .filter(|s| s.load(Ordering::Acquire) != NO_CORE)
        .count()
}

/// Assigned workers the exception handler has marked faulted.  Reserve
/// workers count too: once joined they claim tiles like any other, and a
/// faulted one must stop the primary waiting on its tile.
fn dead_worker_count() -> usize {
    let faulted = crate::kernel::fault::faulted_core_mask();
    let assigned = WORKER_CORES
        .iter()
        .filter(|s| {
            let c = s.load(Ordering::Acquire);
            c != NO_CORE && u32::from(c) < 32 && faulted & (1u32 << c) != 0
        })
        .count();
    let reserve = (reserve_core_mask() as u64 & u64::from(faulted)).count_ones() as usize;
    assigned + reserve
}

#[cold]
fn stalled_job_escalation(msg: &'static [u8]) -> ! {
    let mut rec = crate::kernel::fault_policy::ResetRecord::empty(
        crate::kernel::fault_policy::ResetReason::SupervisorEscalation,
    );
    rec.set_msg(msg);
    crate::kernel::fault::safe_reset_with(rec)
}

/// A worker died holding a tile: its output rows will never be written.
/// Withdraw the job, wait (bounded) for the LIVE workers to leave, latch
/// the parallel path off and let the caller recompute sequentially.
fn abandon_job(dead: usize) -> Result<(), ()> {
    PARALLEL_DISABLED.store(true, Ordering::Release);
    JOB_SYNC.withdraw();
    let start = arch::aarch64::counter_value();
    let stall = crate::kernel::fault_policy::PARALLEL_STALL_SECS
        .saturating_mul(arch::aarch64::counter_frequency_hz());
    loop {
        let waited = arch::aarch64::counter_value().saturating_sub(start);
        match crate::kernel::fault_policy::drain_verdict(JOB_SYNC.in_flight(), dead, waited, stall)
        {
            crate::kernel::fault_policy::WorkerWait::Done
            | crate::kernel::fault_policy::WorkerWait::AbandonDeadWorkers => break,
            crate::kernel::fault_policy::WorkerWait::Wait => core::hint::spin_loop(),
            crate::kernel::fault_policy::WorkerWait::Stalled => {
                stalled_job_escalation(b"llm_workers: drain stalled after worker fault")
            }
        }
    }
    PARALLEL_FOR_LOCK.store(false, Ordering::Release);
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write_line("nexusai: llm_workers: worker core faulted — parallel path disabled for this boot, falling back to single-core");
    Err(())
}

/// Per-core role flags.  Primary marks a core ID as a matvec worker
/// during boot via `assign(core_id)`; the secondary boot path checks
/// `is_assigned(core_id)` before parking.
const NO_CORE: u8 = u8::MAX;
static WORKER_CORES: [core::sync::atomic::AtomicU8; MAX_WORKERS] = [
    core::sync::atomic::AtomicU8::new(NO_CORE),
    core::sync::atomic::AtomicU8::new(NO_CORE),
    core::sync::atomic::AtomicU8::new(NO_CORE),
    core::sync::atomic::AtomicU8::new(NO_CORE),
    core::sync::atomic::AtomicU8::new(NO_CORE),
    core::sync::atomic::AtomicU8::new(NO_CORE),
    core::sync::atomic::AtomicU8::new(NO_CORE),
    core::sync::atomic::AtomicU8::new(NO_CORE),
];

/// Mark `core_id` as a worker.  Call from primary during boot before
/// releasing secondary cores.
pub fn assign(core_id: u8) {
    for slot in &WORKER_CORES {
        if slot
            .compare_exchange(NO_CORE, core_id, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return;
        }
    }
}

/// True if this `core_id` was assigned a worker role.
pub fn is_assigned(core_id: u8) -> bool {
    WORKER_CORES
        .iter()
        .any(|slot| slot.load(Ordering::Acquire) == core_id)
}

/// How many cores will participate as workers (primary excluded).
pub fn worker_count() -> usize {
    WORKER_COUNT.load(Ordering::Acquire)
}

/// Claim and execute tiles of the validated job until drained.
///
/// MUST be called only between matching `JOB_SYNC.enter` / `JOB_SYNC.leave`
/// by the caller (see `run_worker` and the primary spin loop): the `in_flight`
/// claim held across this loop is what stops the primary from republishing
/// the slot mid-loop.  `claim` nevertheless re-validates the generation
/// per tile — one Acquire load per claim, the budget the 2026-10-06 audit
/// allowed; a mismatch (unreachable under the drain invariant) stops the
/// loop instead of executing against a stale descriptor.
fn run_tiles(job: &Job, gen: usize) {
    while let Some((start, end)) = JOB_SYNC.claim(gen) {
        // SAFETY: the caller of `parallel_for` guarantees that disjoint
        // [start..end] ranges touch disjoint mutable state via `ctx`.  The
        // descriptor is alive for the whole call (static storage; primary
        // waits for `in_flight == 0` before returning, so `ctx` is valid).
        unsafe { (job.func)(job.ctx, start, end) };

        // Only SEV when WE are the tile that completed the job. The primary's
        // spin loop checks `completed_tiles >= total_tiles`; intermediate
        // tile completions don't need to wake it (it's either still spinning
        // or already past the gate). At ~500 tiles per output projection on a
        // 32k-vocab model, this drops SEV count from 500 per matvec to 1 — a
        // big win under HVF where every SEV broadcasts to all parked vCPU
        // threads via the hypervisor.
        if JOB_SYNC.complete() {
            arch::aarch64::signal_event();
        }
    }
}

/// Worker entry point — call once from `kmain_secondary` for each core
/// that was `assign()`-ed.  Never returns.
pub fn run_worker(core_id: u8) -> ! {
    // A reserve worker is counted only while it is joined (see
    // `RESERVE_ENABLED`); a regular worker is counted for good.
    let reserve = is_reserve(core_id);
    let mut joined = !reserve;
    if joined {
        WORKER_COUNT.fetch_add(1, Ordering::AcqRel);
    }
    // Counter value when this worker last had work (decode spin budget).
    let mut idle_since = arch::aarch64::counter_value();
    // Generation of the job this worker last finished its tiles for.  A
    // finished job stays published until the primary withdraws it; without
    // WFE to hold us (decode spin mode) we would otherwise re-enter it in a
    // tight loop, bouncing `in_flight` and the tile counter under the cores
    // still working.  Generations are monotonic, so a match can only be the
    // job we already drained.
    let mut done_gen: Option<usize> = None;
    loop {
        if reserve {
            // Join or leave only here, at the top of the loop: outside
            // `enter`/`leave`, so `in_flight` and the tile counter of a
            // running job are never touched by the change.  The publisher
            // may have sized its tiles for one worker more or fewer; tiles
            // are claimed, not owned, so the cores still in the pool drain
            // them all.
            let want = RESERVE_ENABLED.load(Ordering::Acquire);
            if want != joined {
                if want {
                    WORKER_COUNT.fetch_add(1, Ordering::AcqRel);
                } else {
                    WORKER_COUNT.fetch_sub(1, Ordering::AcqRel);
                }
                joined = want;
            }
            if !joined {
                // Woken by every publish / completion SEV and by
                // `set_reserve_enabled`; one atomic load, then park again.
                arch::aarch64::wait_for_event();
                continue;
            }
        }
        let Some((job_ptr, gen)) = JOB_SYNC.observe() else {
            // Idle: service a pending weight-prefetch request (phase D-2 —
            // overlaps the next window's storage read with core 0's
            // compute) before parking.  A worker inside a long storage
            // read simply misses matvec tiles; the tile-claiming protocol
            // tolerates absent workers, so this cannot deadlock a job.
            //
            // Then a posted background job (`bg_job`, 2026-12-19: the
            // detector's `run=core` model runs).  Same reasoning: a worker
            // inside it claims no tiles, and no pool job waits for it.
            if crate::kernel::llm_prefetch::service_once()
                || crate::kernel::bg_job::service_once(core_id)
            {
                idle_since = arch::aarch64::counter_value();
            } else {
                worker_idle_wait(idle_since);
            }
            continue;
        };
        // SAFETY: the published pointer is `JOB_STORAGE` in BSS for the
        // duration of one parallel call.  `enter` announces our presence
        // via `in_flight` and re-validates (pointer, generation) BEFORE any
        // tile is claimed, so the primary cannot null/repurpose the slot
        // while we still hold a reference, and a straggler that slept
        // across a republish (same slot address — the ABA window convicted
        // on silicon 2026-10-06) rejects the stale generation and bails
        // instead of joining a job it never validated.
        let job = unsafe { &*(job_ptr as *const Job) };
        if done_gen == Some(gen) {
            worker_idle_wait(idle_since);
            continue;
        }
        if !worker_core_allowed(core_id) {
            // Excluded by the bench mask: park until the next SEV (the
            // job's completion or the next publish) without entering.
            arch::aarch64::wait_for_event();
            continue;
        }
        if JOB_SYNC.enter(job_ptr, gen) {
            run_tiles(job, gen);
            done_gen = Some(gen);
        }
        // `leave` returns true only for the 0 transition; the primary's
        // drain loop only cares about that edge, so intermediate decrements
        // don't need to wake anyone.
        if JOB_SYNC.leave() {
            arch::aarch64::signal_event();
        }

        // Catch a fresh job published before WFE blocks.  In decode spin
        // mode this polls instead (bounded by the idle budget, restarted
        // here because we just had work).
        idle_since = arch::aarch64::counter_value();
        worker_idle_wait(idle_since);
    }
}

/// Generic parallel-for primitive.  Splits `0..total_units` into tiles of
/// `units_per_tile`, dispatches them across worker cores and the primary,
/// and returns once every tile has executed.
///
/// Returns `Err(())` if no workers are online or the work is too small to
/// parallelise; the caller should then run the loop sequentially.
///
/// SAFETY: the caller MUST ensure that for any pair of disjoint
/// sub-ranges `[a..b)` and `[c..d)` of `0..total_units`, invoking
/// `func(ctx, a, b)` and `func(ctx, c, d)` concurrently does not produce
/// a data race (i.e. they touch disjoint mutable state via `ctx`).  `ctx`
/// must outlive the call.
pub unsafe fn parallel_for(
    total_units: usize,
    units_per_tile: usize,
    min_parallel: usize,
    ctx: *const (),
    func: ParFn,
) -> Result<(), ()> {
    // Spin-wait for any in-flight worker tiles to complete.  WFE wakes on
    // the SEV emitted when the last tile completes.
    //
    // SPIN_BEFORE_WFE budget: the previous value of 65 536 was tuned on
    // the assumption that each spin iteration is ~1 ns — but the loop
    // body is a `load_acquire` of `completed_tiles`, which under live
    // worker contention bounces the cache line and costs ~20-100 ns per
    // iteration. So 65k iters was actually 1-6 ms of busywait, often
    // longer than the matvec itself. We now spin ~8k iters ≈ 80-800 µs:
    // long enough to cover the median fast-matvec case (workers typically
    // finish in tens of µs on a 4-core SMP, well under the budget) so we
    // skip the ~5-10 µs HVF WFE trap, but short enough that a slow matvec
    // (8 µs spin + WFE trap) is materially cheaper than spinning 1 ms+
    // before WFE-ing anyway. The "common path skips WFE" win is preserved
    // without the long-tail busywait.
    const SPIN_BEFORE_WFE: usize = 8192;

    let workers = WORKER_COUNT.load(Ordering::Acquire);
    if workers == 0 || total_units < min_parallel || units_per_tile == 0 || parallel_disabled() {
        return Err(());
    }
    // Acquire exclusive entry before checking/writing JOB_STORAGE.  This
    // prevents the TOCTOU race where two concurrent callers both observe
    // no active job and then both proceed to write JOB_STORAGE.
    if PARALLEL_FOR_LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Err(());
    }
    // Re-entrancy guard: a worker calling parallel_for from inside its
    // tile would corrupt the outer job's slot.
    if JOB_SYNC.is_active() {
        PARALLEL_FOR_LOCK.store(false, Ordering::Release);
        return Err(());
    }
    let total_tiles = total_units.div_ceil(units_per_tile);
    if total_tiles <= 1 {
        // Releasing the entry lock before bailing is critical: without this,
        // the first matvec with `row_count <= MATVEC_TILE_ROWS` (single tile)
        // would permanently wedge `parallel_for` for the rest of the session.
        PARALLEL_FOR_LOCK.store(false, Ordering::Release);
        return Err(());
    }

    // SAFETY: PARALLEL_FOR_LOCK is held.  Spin-wait until all straggler
    // workers from the previous call have finished and `in_flight` has
    // reached zero.  This closes the ABA race where a straggler from the
    // prior invocation might not have incremented `in_flight` yet when the
    // primary drained it at the end of that call (both calls share the same
    // JOB_STORAGE address, so checking the active pointer is insufficient);
    // the worker-side generation re-validation (`enter`/`claim`) is the
    // second line of defence, closing the window even if a straggler's
    // increment lands inside the descriptor rewrite below (2026-10-06).
    //
    // BOUNDED (2026-10-03): this wait used to spin with no deadline and no
    // verdict — if any prior job ever leaked `in_flight` (a worker wedged
    // mid-tile), EVERY later `parallel_for` hung here forever with zero
    // console signal, e.g. the boot plan-prefix warm's first parallel
    // attention dispatch.  Give up after the stall budget and let the
    // caller take its serial fallback; the stragglers still own
    // JOB_STORAGE, which is exactly why we must not publish into it.
    {
        let drain_start = arch::aarch64::counter_value();
        let drain_budget = crate::kernel::fault_policy::PARALLEL_STALL_SECS
            .saturating_mul(arch::aarch64::counter_frequency_hz());
        while !JOB_SYNC.drained() {
            if drain_budget > 0
                && arch::aarch64::counter_value().saturating_sub(drain_start) >= drain_budget
            {
                PARALLEL_FOR_LOCK.store(false, Ordering::Release);
                return Err(());
            }
            core::hint::spin_loop();
        }
    }
    // Safety: the publisher holds the JOB_SYNC slot (claim happens-before
    // this point); JOB_STORAGE is a single-slot UnsafeCell written only by
    // the publisher between generations, so these are the only live
    // references.
    let (job_ptr, job, job_ref) = unsafe {
        let job_ptr = JOB_STORAGE.0.get();
        // Descriptor payload writes.  `publish` bumps the generation with
        // Release AFTER these plain stores, so any worker that validates the
        // new (pointer, generation) pair observes the complete descriptor.
        let job = &mut *job_ptr;
        job.func = func;
        job.ctx = ctx;
        let job_ref: &Job = &*job_ptr;
        (job_ptr, job, job_ref)
    };
    let gen = JOB_SYNC.publish(
        job_ptr.cast::<()>(),
        total_tiles,
        units_per_tile,
        total_units,
    );
    arch::aarch64::signal_event();

    // `with_primary_side`: the workers are running; do the primary's own
    // part of the same operation (an NPU submit) before joining the wait.
    let side = PRIMARY_SIDE.swap(core::ptr::null_mut(), Ordering::AcqRel);
    if !side.is_null() {
        // SAFETY: armed by `with_primary_side` on this core, whose frame
        // (holding the pointee) is live for the whole `body` we are inside;
        // swapped to null first, so it runs at most once.
        unsafe { (*side.cast::<&mut dyn FnMut()>())() };
    }

    // Primary participates as another worker — keeps the FMA pipelines
    // hot and amortises sync cost when fewer-than-N tiles remain.
    // Mirror the worker's enter/leave protocol so the invariant holds
    // uniformly (primary is itself a worker w.r.t. job memory use).
    //
    // `npu pool primary off` (2026-11-17) skips this: the primary then only
    // publishes and waits.  Skipping enter AND leave together keeps
    // `in_flight` balanced; the completion wait below is unchanged.
    if primary_claims_tiles() {
        JOB_SYNC.enter(job_ptr.cast::<()>(), gen);
        run_tiles(job_ref, gen);
        JOB_SYNC.leave();
    }

    let wait_start = arch::aarch64::counter_value();
    let stall_ticks = crate::kernel::fault_policy::PARALLEL_STALL_SECS
        .saturating_mul(arch::aarch64::counter_frequency_hz());
    loop {
        match crate::kernel::fault_policy::worker_wait_verdict(
            JOB_SYNC.completed(),
            total_tiles,
            dead_worker_count(),
            arch::aarch64::counter_value().saturating_sub(wait_start),
            stall_ticks,
        ) {
            crate::kernel::fault_policy::WorkerWait::Done => break,
            crate::kernel::fault_policy::WorkerWait::Wait => {}
            crate::kernel::fault_policy::WorkerWait::AbandonDeadWorkers => {
                return abandon_job(dead_worker_count());
            }
            crate::kernel::fault_policy::WorkerWait::Stalled => {
                // A live but silent worker (e.g. wedged on an unpowered NPU
                // island — the AXI-stall class): recomputing would race its
                // late writes into `ctx`, so this is an escalation, not a
                // fallback (review APPX core-kernel-v03).
                stalled_job_escalation(b"llm_workers: parallel_for stalled > 30 s")
            }
        }
        for _ in 0..SPIN_BEFORE_WFE {
            if JOB_SYNC.completed() >= total_tiles {
                break;
            }
            core::hint::spin_loop();
        }
        if JOB_SYNC.completed() >= total_tiles {
            break;
        }
        arch::aarch64::wait_for_event();
    }

    // Withdraw the job pointer; workers fall back to WFE.
    JOB_SYNC.withdraw();

    // Final handshake: wait for every worker that entered the tile loop
    // to release its in_flight claim.  Without this barrier a worker
    // could still be inside `run_tiles` dereferencing `job` when
    // the caller returns — even though tiles are done, the `func`/`ctx`
    // reads and atomic bumps would race with the NEXT parallel_for call
    // reinitialising the slot. Same SPIN_BEFORE_WFE budget as above.
    let drain_start = arch::aarch64::counter_value();
    loop {
        match crate::kernel::fault_policy::drain_verdict(
            JOB_SYNC.in_flight(),
            dead_worker_count(),
            arch::aarch64::counter_value().saturating_sub(drain_start),
            stall_ticks,
        ) {
            crate::kernel::fault_policy::WorkerWait::Done
            | crate::kernel::fault_policy::WorkerWait::AbandonDeadWorkers => break,
            crate::kernel::fault_policy::WorkerWait::Wait => {}
            crate::kernel::fault_policy::WorkerWait::Stalled => {
                stalled_job_escalation(b"llm_workers: in_flight drain stalled > 30 s")
            }
        }
        for _ in 0..SPIN_BEFORE_WFE {
            if JOB_SYNC.in_flight() == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        if JOB_SYNC.in_flight() == 0 {
            break;
        }
        arch::aarch64::wait_for_event();
    }
    if dead_worker_count() > 0 {
        PARALLEL_DISABLED.store(true, Ordering::Release);
    }
    // Release the entry lock so a subsequent parallel_for call may proceed.
    PARALLEL_FOR_LOCK.store(false, Ordering::Release);
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────
// Q4 matvec wrapper
// ─────────────────────────────────────────────────────────────────────────

/// Read-only descriptor of the active matvec job, viewed by every worker.
///
/// Stores raw pointers/lens because `&mut [u16]` cannot cross cores by
/// reference — the primary owns the original `LlmQ4MatVecRequest` and
/// guarantees its buffers outlive the spin-wait.  Tiles get pairwise
/// disjoint sub-slices of `output_fp16`.
struct MatvecCtx {
    pack_ptr: *const u8,
    pack_len: usize,
    tensor_offset: usize,
    row_bytes: usize,
    rows_total: usize,
    cols: usize,
    row_start_global: usize,
    input_ptr: *const u16,
    input_len: usize,
    output_ptr: *mut u16,
    failed: AtomicBool,
    /// Base PA of the FULL staged weight tensor, propagated to every tile
    /// request unchanged — the RKNPU2 dispatcher advances it per tile by
    /// `row_start * row_bytes` (mirrors the INT8 chunked dispatch's
    /// `int8_chunk_offsets`; see `LlmQ4MatVecRequest::weights_dma`).
    weights_dma: Option<(u32, usize)>,
}

unsafe fn matvec_tile_kernel(ctx: *const (), start: usize, end: usize) {
    // Safety: the pool publisher hands each worker the shared MatvecCtx
    // (outliving the spin-wait) plus a pairwise-disjoint [start..end) tile
    // of output_fp16 — see the MatvecCtx contract above.
    let (ctx, pack, input, output) = unsafe {
        let ctx = &*ctx.cast::<MatvecCtx>();
        let rows = end - start;
        let pack = core::slice::from_raw_parts(ctx.pack_ptr, ctx.pack_len);
        let input = core::slice::from_raw_parts(ctx.input_ptr, ctx.input_len);
        let output = core::slice::from_raw_parts_mut(ctx.output_ptr.add(start), rows);
        (ctx, pack, input, output)
    };
    let rows = end - start;
    if ctx.failed.load(Ordering::Acquire) {
        return;
    }

    let mut req = LlmQ4MatVecRequest {
        pack,
        tensor_offset: ctx.tensor_offset,
        row_bytes: ctx.row_bytes,
        rows: ctx.rows_total,
        cols: ctx.cols,
        row_start: ctx.row_start_global + start,
        row_count: rows,
        input_fp16: input,
        output_fp16: output,
        weights_dma: ctx.weights_dma,
    };
    if npu::run_q4_matvec_tile(&mut req).is_err() {
        ctx.failed.store(true, Ordering::Release);
    }
}

/// Run a Q4 matvec request in parallel across all assigned worker cores
/// plus the primary.  Returns `Err(())` if the call should fall back to
/// the sequential path.
pub fn parallel_q4_matvec(request: &mut LlmQ4MatVecRequest<'_>) -> Result<(), ()> {
    let ctx = MatvecCtx {
        pack_ptr: request.pack.as_ptr(),
        pack_len: request.pack.len(),
        tensor_offset: request.tensor_offset,
        row_bytes: request.row_bytes,
        rows_total: request.rows,
        cols: request.cols,
        row_start_global: request.row_start,
        input_ptr: request.input_fp16.as_ptr(),
        input_len: request.input_fp16.len(),
        output_ptr: request.output_fp16.as_mut_ptr(),
        failed: AtomicBool::new(false),
        weights_dma: request.weights_dma,
    };

    // SAFETY: each tile receives a disjoint sub-slice of output_fp16
    // (rows [start..end] within row_count); pack and input are read-only.
    let dispatch = unsafe {
        parallel_for(
            request.row_count,
            MATVEC_TILE_ROWS,
            MATVEC_MIN_PARALLEL,
            (&raw const ctx).cast::<()>(),
            matvec_tile_kernel,
        )
    };
    dispatch?;
    if ctx.failed.load(Ordering::Acquire) {
        // A tile's `run_q4_matvec_tile` rejected the request (e.g. cols
        // out-of-range, NEON scratch exceeded). Surface this so the engine
        // falls back to its scalar dot path instead of consuming partially
        // zeroed output rows.
        return Err(());
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────
// Generic typed `parallel_for_each` over a range index
// ─────────────────────────────────────────────────────────────────────────

#[doc(hidden)]
struct TypedRangeCtx<'a, T: Sync> {
    data: &'a T,
    f: fn(&T, usize),
}

unsafe fn typed_range_trampoline<T: Sync>(ctx: *const (), start: usize, end: usize) {
    // Safety: the dispatcher hands each worker the shared TypedRangeCtx
    // (T: Sync, outlives the run) and disjoint i ranges.
    let ctx = unsafe { &*ctx.cast::<TypedRangeCtx<T>>() };
    for i in start..end {
        (ctx.f)(ctx.data, i);
    }
}

/// Run `f(data, i)` for every `i` in `0..n`, in parallel where possible.
///
/// `data` is shared read-only across cores (`Sync` bound).  Any per-`i`
/// mutation must go through interior-mutability in `T` (e.g. a struct of
/// raw pointers + per-`i` disjoint slice indexing inside `f`).  This
/// matches how the kernel passes raw mutable buffers across cores while
/// keeping the borrow checker honest.
///
/// Returns `Err(())` to indicate the caller should run sequentially.
pub fn parallel_for_each<T: Sync>(
    n: usize,
    units_per_tile: usize,
    min_parallel: usize,
    data: &T,
    f: fn(&T, usize),
) -> Result<(), ()> {
    let ctx = TypedRangeCtx { data, f };
    // SAFETY: trampoline matches T; `data` outlives the call (stack
    // borrow held until parallel_for returns); per-i disjointness is the
    // caller's responsibility (documented on the closure).
    unsafe {
        parallel_for(
            n,
            units_per_tile,
            min_parallel,
            (&raw const ctx).cast::<()>(),
            typed_range_trampoline::<T>,
        )
    }
}
