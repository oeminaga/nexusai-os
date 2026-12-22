//! Synchronisation core for the `llm_workers` cross-core job slot.
//!
//! Pure (`core`-only, no kernel-internal imports) so the host test crates
//! can `#[path]`-mount the REAL state machine and drive it through
//! scripted + threaded interleavings (2026-10-06 worker-pool ABA audit).
//! `llm_workers` owns the descriptor payload (function pointer + opaque
//! context, written by the primary between `drained()` and `publish()`)
//! and the WFE/SEV/stall-policy glue; every piece of shared state whose
//! interleaving decides correctness lives here exactly once.
//!
//! ── The instance-confusion (ABA) problem ───────────────────────────────
//! The job lives in ONE static slot, so the published pointer has the same
//! address for every job.  Before 2026-10-06 a worker validated its
//! observation by comparing that pointer for equality — an instance-blind
//! test: a worker that observed job N, was descheduled (IRQ) across the
//! job's whole lifetime, and wakes after job N+1 was published into the
//! same slot saw `active == same pointer` and joined a job it never
//! validated.  The drain-before-publish invariant makes that join benign
//! on paper (the re-check Acquire pairs with the republish Release, so the
//! fresh descriptor is whole), but the two board convictions with the
//! "audits clean, corrupts on silicon at ~36 µs job cadence" signature
//! (2026-08-26 QKV group — later shown to be the NPU's own grouped submit;
//! 2026-10-06 parallel dequant fan-out, `DEQUANT_PAR_DISABLED`) motivate
//! closing the window BY CONSTRUCTION rather than by invariant chain:
//! every publish bumps a monotonically increasing `generation`, workers
//! capture `(ptr, generation)` at observe time and must re-validate BOTH
//! before entering the tile loop (`enter`) and again before executing each
//! claimed tile (`claim`).  A straggler waking after any number of
//! intervening publishes now rejects outright instead of joining blind.
//!
//! ── Ordering contract (`AArch64`) ────────────────────────────────────────
//! * `publish` bumps `generation` with Release AFTER the caller's plain
//!   descriptor writes and the counter resets, then sets `active` with
//!   Release.  Any worker whose Acquire loads observe the new generation
//!   therefore see the complete descriptor (no LDM/STM torn-read window:
//!   the descriptor scalars here are atomics, and the func/ctx words in
//!   `llm_workers::Job` are ordered by the same Release→Acquire edge).
//! * `enter`/`claim` Acquire loads cannot be satisfied by a stale
//!   generation: the nulling `withdraw` (Release) and the re-publish both
//!   completed before the worker's loads in any accepting interleaving.
//! * The tile loop adds ONE Acquire load per claim (the generation
//!   re-check) — no new fences, no extra SEVs; the ms-scale attention
//!   path's claim rate is unchanged in cost order.

use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

/// Shared synchronisation state for one static job slot.  All descriptor
/// scalars are atomic (Relaxed) so no multi-word plain read can tear on
/// `AArch64`; cross-instance visibility is carried by the generation
/// Release/Acquire edge, not by the atomics' own orderings.
pub struct ParSlotSync {
    /// Non-null (== the slot address) while a job is published.  Workers
    /// use it as the idle fast-path and to obtain the slot pointer; the
    /// instance check is `generation`, never this pointer alone.
    active: AtomicPtr<()>,
    /// Monotonic publish counter.  Bumped on every `publish` AFTER the
    /// descriptor/counters are written (Release), so observing generation
    /// G with Acquire implies the descriptor of job G is fully visible.
    generation: AtomicUsize,
    /// Cores currently inside the enter→leave span.  The primary must not
    /// rewrite the slot until this drains to 0 (bounded by the caller).
    in_flight: AtomicUsize,
    next_tile: AtomicUsize,
    completed_tiles: AtomicUsize,
    total_tiles: AtomicUsize,
    units_per_tile: AtomicUsize,
    total_units: AtomicUsize,
    /// Test/diagnostic latch: set when `claim` ever observes a generation
    /// change between `enter` and the claim — impossible while the
    /// drain-before-publish invariant holds, so a set flag means the
    /// invariant was violated upstream.  `npu par-stress` surfaces it.
    claim_gen_violation: AtomicBool,
}

impl Default for ParSlotSync {
    fn default() -> Self {
        Self::new()
    }
}

impl ParSlotSync {
    pub const fn new() -> Self {
        Self {
            active: AtomicPtr::new(core::ptr::null_mut()),
            generation: AtomicUsize::new(0),
            in_flight: AtomicUsize::new(0),
            next_tile: AtomicUsize::new(0),
            completed_tiles: AtomicUsize::new(0),
            total_tiles: AtomicUsize::new(0),
            units_per_tile: AtomicUsize::new(0),
            total_units: AtomicUsize::new(0),
            claim_gen_violation: AtomicBool::new(false),
        }
    }

    // ── worker side ─────────────────────────────────────────────────────

    /// W1: observe the currently published instance.  `None` ⇒ idle
    /// (the caller WFEs / services prefetch).  `Some((ptr, gen))` pairs the
    /// slot pointer with the generation the worker will have to re-validate.
    /// The Acquire load of `active` pairs with the publishing Release, so a
    /// subsequent descriptor read cannot see a partially written job.
    pub fn observe(&self) -> Option<(*mut (), usize)> {
        let p = self.active.load(Ordering::Acquire);
        if p.is_null() {
            return None;
        }
        Some((p, self.generation.load(Ordering::Acquire)))
    }

    /// W2+W3: announce presence, then re-validate BOTH the pointer and the
    /// generation captured at `observe`.  Generation mismatch ⇒ the slot was
    /// re-published since observation (straggler waking across one or more
    /// job boundaries) ⇒ refuse to touch tiles.  On `false` the caller MUST
    /// immediately `leave()` to balance the `in_flight` increment.
    pub fn enter(&self, ptr: *mut (), gen: usize) -> bool {
        // SeqCst, with `withdraw` and `in_flight` (2026-12-21): the primary
        // clears `active` then reads `in_flight`, a worker raises `in_flight`
        // then reads `active`.  Acquire/Release lets BOTH read the old value
        // (store buffering; LDAPR on RCpc cores), and the late worker then
        // eats a tile of the next job: the join never completes.
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        self.active.load(Ordering::SeqCst) == ptr && self.generation.load(Ordering::Acquire) == gen
    }

    /// Claim one tile of the job validated by `enter`.  Returns the
    /// half-open unit range, or `None` when tiles are drained OR the
    /// generation changed between `enter` and this claim (belt-and-braces:
    /// unreachable while the primary honours drain-before-publish, since a
    /// republish requires `in_flight == 0` and we hold one claim; latched
    /// into `claim_gen_violation` if it ever fires).  One extra Acquire
    /// load per claim — the budget the 2026-10-06 audit allowed.
    pub fn claim(&self, gen: usize) -> Option<(usize, usize)> {
        let tile = self.next_tile.fetch_add(1, Ordering::AcqRel);
        let total = self.total_tiles.load(Ordering::Relaxed);
        if tile >= total {
            return None;
        }
        if self.generation.load(Ordering::Acquire) != gen {
            self.claim_gen_violation.store(true, Ordering::Release);
            return None;
        }
        let upt = self.units_per_tile.load(Ordering::Relaxed);
        let start = tile * upt;
        let end = core::cmp::min(start + upt, self.total_units.load(Ordering::Relaxed));
        Some((start, end))
    }

    /// Record one executed tile.  Returns true exactly for the tile that
    /// completes the job (caller SEVs the primary only on that edge).
    pub fn complete(&self) -> bool {
        let prior = self.completed_tiles.fetch_add(1, Ordering::Release);
        prior + 1 == self.total_tiles.load(Ordering::Relaxed)
    }

    /// W5: release the `in_flight` claim.  Returns true for the LAST core to
    /// leave (0 transition — the caller SEVs the primary's drain wait).
    pub fn leave(&self) -> bool {
        self.in_flight.fetch_sub(1, Ordering::AcqRel) == 1
    }

    // ── primary side ────────────────────────────────────────────────────

    /// Idle fast-path check (re-entrancy guard in `parallel_for`).
    pub fn is_active(&self) -> bool {
        !self.active.load(Ordering::Acquire).is_null()
    }

    /// `in_flight` snapshot for the bounded drain loops.
    pub fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }

    /// True once every straggler of the previous job has left.
    pub fn drained(&self) -> bool {
        self.in_flight() == 0
    }

    pub fn completed(&self) -> usize {
        self.completed_tiles.load(Ordering::Acquire)
    }

    pub fn total_tiles(&self) -> usize {
        self.total_tiles.load(Ordering::Acquire)
    }

    /// Publish the slot.  The caller MUST have: (a) observed `drained()`,
    /// (b) written the descriptor payload (func/ctx in `llm_workers::Job`)
    /// and computed the tile geometry.  The generation bump is Release, so
    /// every write above happens-before any worker that validates the new
    /// generation; the `active` store (Release) is the wake token.
    /// Returns the new generation for the primary's own claim loop.
    pub fn publish(
        &self,
        slot: *mut (),
        total_tiles: usize,
        units_per_tile: usize,
        total_units: usize,
    ) -> usize {
        self.total_tiles.store(total_tiles, Ordering::Relaxed);
        self.units_per_tile.store(units_per_tile, Ordering::Relaxed);
        self.total_units.store(total_units, Ordering::Relaxed);
        self.next_tile.store(0, Ordering::Relaxed);
        self.completed_tiles.store(0, Ordering::Relaxed);
        // Wrapping is unreachable in practice (2^64 publishes), and a wrap
        // would only reopen the ABA after ~10^13 years at the dequant
        // cadence — documented, not handled.
        let gen = self
            .generation
            .fetch_add(1, Ordering::Release)
            .wrapping_add(1);
        self.active.store(slot, Ordering::Release);
        gen
    }

    /// Withdraw the job pointer (end-of-job / abandon path).  Workers fall
    /// back to WFE; late `observe`s return `None`; in-flight workers are
    /// awaited via `drained()` by the caller.
    pub fn withdraw(&self) {
        self.active.store(core::ptr::null_mut(), Ordering::SeqCst);
    }

    /// Whether a `claim` ever observed a generation change post-`enter`
    /// (invariant-violation latch; read-only diagnostic).
    pub fn claim_gen_violation_seen(&self) -> bool {
        self.claim_gen_violation.load(Ordering::Acquire)
    }
}
