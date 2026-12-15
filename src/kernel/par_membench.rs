//! `membench par` — per-core and multi-core DRAM bandwidth through the
//! `llm_workers` pool (2026-11-17, decode-speed plan phase 0, experiments
//! E2 / E5 / E9; `reports/RK3588 LLM decode speed plan.md`).
//!
//! Why this exists: dense decode is DRAM-bandwidth-bound (tokens/s = bytes/s
//! divided by bytes/token), and until now every bench in the tree
//! (`membench`, `npu ddr-bench`) ran on the calling core only — core 0, a
//! Cortex-A55 on the RK3588.  No measurement of what one, two or four A76
//! worker cores can stream existed, so the CPU roofline the plan is ordered
//! around was taken from third-party Linux numbers.  This module measures
//! it on our own kernel, clocks and page tables.
//!
//! SP1 discipline: the tile kernels below are the ONLY code that runs on a
//! secondary core here.  They are zero-heap, touch only their own disjoint
//! slice of one caller-owned buffer plus per-core atomics, and never call
//! back into the pool — the same contract every other `ParFn` upholds.
//!
//! Read-only with respect to system state: the pool's participation mask
//! and primary switch are narrowed for the duration of one run and restored
//! by a drop guard on every exit path.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::arch::aarch64::{counter_frequency_hz, counter_value, get_core_id};
use crate::kernel::llm_workers;

/// Per-core slots.  Matches `llm_workers::MAX_WORKERS`; core ids are masked
/// into range, which is exact on every supported board (ids 0..=7).
pub const CORES: usize = llm_workers::MAX_WORKERS;

/// Bytes each tile streams.  4 MiB is above the A76 private L2 (512 KiB)
/// and the 3 MiB shared L3, so a tile measures DRAM, not cache, and is
/// short enough (~0.2-0.5 ms) that tail imbalance between cores is small.
pub const TILE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// Sequential u64 loads, summed.
    Read,
    /// `write_bytes` over the tile.
    Set,
    /// First half of the tile copied onto its second half; counted as the
    /// whole tile (bytes moved = read half + written half), the same
    /// convention as the single-core `membench`.
    Copy,
    /// `Read` plus an explicit `prfm pldl1keep` 1 KiB ahead every 64 bytes.
    /// Faster than `Read` = the hardware prefetcher is off or weak.
    ReadPf,
    /// Re-read the first `n` bytes of the tile until a whole tile's worth
    /// of bytes has been loaded.  A window inside L1/L2/L3 gives the
    /// core's cache-resident rate, i.e. the compute ceiling of the read
    /// kernel with DRAM taken out.
    ReadWindow(usize),
    /// `dc zva` over the tile: zeroing with no read-for-ownership.  Faster
    /// than `Set` = plain stores pay a DRAM read per line written.
    SetZva,
    /// Non-temporal pair stores (`stnp`) over the tile.
    SetNt,
    /// Dependent random 8-byte loads across the WHOLE buffer (read-only,
    /// so sharing it between cores is fine).  Counted in loads, not bytes.
    Chase,
}

/// Dependent loads per tile for `Op::Chase`.
pub const CHASE_LOADS_PER_TILE: usize = 4096;

struct CoreSlot {
    bytes: AtomicU64,
    ticks: AtomicU64,
    /// Counter value at this core's first tile of the run (0 = none yet).
    first_start: AtomicU64,
    /// Scratch for the roll call: measured MHz.
    mhz: AtomicU32,
}

impl CoreSlot {
    const fn new() -> Self {
        Self {
            bytes: AtomicU64::new(0),
            ticks: AtomicU64::new(0),
            first_start: AtomicU64::new(0),
            mhz: AtomicU32::new(0),
        }
    }
}

struct Ctx {
    base: *mut u8,
    tile_bytes: usize,
    op: Op,
    /// Whole-buffer length in bytes (`Op::Chase` only).
    span: usize,
    slots: [CoreSlot; CORES],
    /// XOR sink so the read kernel's result is observable.
    sink: AtomicU64,
    /// Tiles in the buffer when the job makes several passes over it
    /// (unit `u` reads tile `u % wrap`); 0 = one pass, no wrap.  Read-only
    /// ops only: two cores may then load the same tile at once.
    wrap: usize,
    /// `run_read_with_side`: a `*mut &mut dyn FnMut()` the PRIMARY calls
    /// once per unit it claims, instead of touching memory.  Null = none.
    side: *const (),
    side_core: usize,
}

impl Ctx {
    fn new(base: *mut u8, tile_bytes: usize, op: Op) -> Self {
        Self {
            base,
            tile_bytes,
            op,
            span: 0,
            slots: [const { CoreSlot::new() }; CORES],
            sink: AtomicU64::new(0),
            wrap: 0,
            side: core::ptr::null(),
            side_core: 0,
        }
    }
}

fn this_core() -> usize {
    (get_core_id() as usize) % CORES
}

/// Memory tile kernel.  Units are tile indices; unit `u` owns bytes
/// `[u * tile_bytes, (u + 1) * tile_bytes)` of the buffer.
///
/// SAFETY (caller): `ctx` points at a live `Ctx` whose buffer holds at least
/// `end * tile_bytes` bytes; disjoint unit ranges touch disjoint bytes.
unsafe fn mem_tile(ctx: *const (), start: usize, end: usize) {
    // SAFETY: per the function contract.
    let c = unsafe { &*ctx.cast::<Ctx>() };
    if !c.side.is_null() && this_core() == c.side_core {
        // SAFETY: `side` points at the caller's live `&mut dyn FnMut()` and
        // only this one core (the primary, which owns it) ever calls it.
        let f = unsafe { &mut *c.side.cast_mut().cast::<&mut dyn FnMut()>() };
        for _ in start..end {
            f();
        }
        return;
    }
    let slot = &c.slots[this_core()];
    let t0 = counter_value();
    let _ = slot
        .first_start
        .compare_exchange(0, t0.max(1), Ordering::Relaxed, Ordering::Relaxed);
    let mut acc = 0u64;
    let mut done = 0u64;
    for unit in start..end {
        // SAFETY: in-bounds per the function contract; this unit's bytes are
        // exclusively ours for the duration of the job.
        unsafe {
            let tile = if c.wrap > 0 { unit % c.wrap } else { unit };
            let p = c.base.add(tile * c.tile_bytes);
            match c.op {
                Op::Read => {
                    let w = p.cast::<u64>();
                    let n = c.tile_bytes / 8;
                    let mut i = 0usize;
                    let (mut a0, mut a1, mut a2, mut a3) = (0u64, 0u64, 0u64, 0u64);
                    while i + 4 <= n {
                        a0 = a0.wrapping_add(w.add(i).read());
                        a1 = a1.wrapping_add(w.add(i + 1).read());
                        a2 = a2.wrapping_add(w.add(i + 2).read());
                        a3 = a3.wrapping_add(w.add(i + 3).read());
                        i += 4;
                    }
                    acc = acc.wrapping_add(a0 ^ a1 ^ a2 ^ a3);
                }
                Op::Set => core::ptr::write_bytes(p, 0xA5, c.tile_bytes),
                Op::Copy => {
                    let half = c.tile_bytes / 2;
                    core::ptr::copy_nonoverlapping(p, p.add(half), half);
                }
                Op::ReadPf => {
                    let w = p.cast::<u64>();
                    let n = c.tile_bytes / 8;
                    let mut i = 0usize;
                    let (mut a0, mut a1) = (0u64, 0u64);
                    while i + 8 <= n {
                        // `prfm` never faults, so running 1 KiB past the
                        // end of the buffer is harmless.
                        core::arch::asm!(
                            "prfm pldl1keep, [{0}, #1024]",
                            in(reg) w.add(i),
                            options(nostack, preserves_flags, readonly)
                        );
                        let mut j = 0usize;
                        while j < 8 {
                            a0 = a0.wrapping_add(w.add(i + j).read());
                            a1 = a1.wrapping_add(w.add(i + j + 1).read());
                            j += 2;
                        }
                        i += 8;
                    }
                    acc = acc.wrapping_add(a0 ^ a1);
                }
                Op::ReadWindow(window) => {
                    let w = p.cast::<u64>();
                    let n = (window.min(c.tile_bytes) / 8).max(4);
                    let reps = (c.tile_bytes / 8 / n).max(1);
                    let (mut a0, mut a1, mut a2, mut a3) = (0u64, 0u64, 0u64, 0u64);
                    for _ in 0..reps {
                        let mut i = 0usize;
                        while i + 4 <= n {
                            a0 = a0.wrapping_add(w.add(i).read_volatile());
                            a1 = a1.wrapping_add(w.add(i + 1).read_volatile());
                            a2 = a2.wrapping_add(w.add(i + 2).read_volatile());
                            a3 = a3.wrapping_add(w.add(i + 3).read_volatile());
                            i += 4;
                        }
                    }
                    acc = acc.wrapping_add(a0 ^ a1 ^ a2 ^ a3);
                }
                Op::SetZva => {
                    let dczid: u64;
                    core::arch::asm!("mrs {0}, dczid_el0", out(reg) dczid, options(nomem, nostack));
                    let block = 4usize << (dczid & 0xF);
                    if dczid & 0x10 != 0 || block > 4096 {
                        // DC ZVA prohibited: fall back so the row still runs
                        // (it then simply equals `Set`).
                        core::ptr::write_bytes(p, 0, c.tile_bytes);
                    } else {
                        let end_p = p.add(c.tile_bytes);
                        let head = p.align_offset(block).min(c.tile_bytes);
                        core::ptr::write_bytes(p, 0, head);
                        let mut q = p.add(head);
                        while q as usize + block <= end_p as usize {
                            core::arch::asm!("dc zva, {0}", in(reg) q, options(nostack, preserves_flags));
                            q = q.add(block);
                        }
                        core::ptr::write_bytes(q, 0, end_p as usize - q as usize);
                    }
                }
                Op::SetNt => {
                    let v = 0xA5A5_A5A5_A5A5_A5A5u64;
                    let mut q = p;
                    let end_p = p.add(c.tile_bytes & !63);
                    while (q as usize) < end_p as usize {
                        core::arch::asm!(
                            "stnp {v}, {v}, [{q}]",
                            "stnp {v}, {v}, [{q}, #16]",
                            "stnp {v}, {v}, [{q}, #32]",
                            "stnp {v}, {v}, [{q}, #48]",
                            v = in(reg) v,
                            q = in(reg) q,
                            options(nostack, preserves_flags)
                        );
                        q = q.add(64);
                    }
                }
                Op::Chase => {
                    // Largest power-of-two word count inside the buffer, so
                    // the index wraps with a mask, not a divide.
                    let words = c.span / 8;
                    if words >= 2 {
                        let mask = (1usize << (usize::BITS - 1 - words.leading_zeros())) - 1;
                        let w = c.base.cast::<u64>();
                        let mut idx = (unit as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                        for _ in 0..CHASE_LOADS_PER_TILE {
                            let v = w.add((idx >> 11) as usize & mask).read_volatile();
                            idx = idx
                                .wrapping_add(v)
                                .wrapping_mul(6_364_136_223_846_793_005)
                                .wrapping_add(1_442_695_040_888_963_407);
                        }
                        acc = acc.wrapping_add(idx);
                    }
                }
            }
        }
        done += if c.op == Op::Chase {
            CHASE_LOADS_PER_TILE as u64
        } else {
            c.tile_bytes as u64
        };
    }
    let dt = counter_value().wrapping_sub(t0);
    c.sink.fetch_xor(acc, Ordering::Relaxed);
    slot.bytes.fetch_add(done, Ordering::Relaxed);
    slot.ticks.fetch_add(dt, Ordering::Relaxed);
}

/// Roll-call tile: record that this core ran a tile and its PMU-measured
/// clock.  The ~20 ms measurement window doubles as the hold time that
/// stops one fast core from draining every tile before the others wake.
unsafe fn roll_tile(ctx: *const (), _start: usize, _end: usize) {
    // SAFETY: `ctx` is the live `Ctx` of `roll_call`.
    let c = unsafe { &*ctx.cast::<Ctx>() };
    let slot = &c.slots[this_core()];
    let mhz = crate::kernel::cli::measure_cpu_mhz();
    slot.mhz
        .store(u32::try_from(mhz).unwrap_or(u32::MAX), Ordering::Relaxed);
    slot.bytes.fetch_add(1, Ordering::Relaxed);
}

/// Restores the pool's participation state on drop.
struct PoolGuard {
    mask: usize,
    primary: bool,
}

impl PoolGuard {
    fn narrow(worker_mask: usize, primary: bool) -> Self {
        let g = Self {
            mask: llm_workers::worker_core_mask(),
            primary: llm_workers::primary_claims_tiles(),
        };
        llm_workers::set_worker_core_mask(worker_mask);
        llm_workers::set_primary_claims_tiles(primary);
        g
    }
}

impl Drop for PoolGuard {
    fn drop(&mut self) {
        llm_workers::set_worker_core_mask(self.mask);
        llm_workers::set_primary_claims_tiles(self.primary);
    }
}

/// Which cores answered, and at what clock.
#[derive(Clone, Copy, Default)]
pub struct RollCall {
    /// Bit n set = core n ran at least one tile.  Includes the primary.
    pub live_mask: usize,
    pub mhz: [u32; CORES],
}

/// Find the cores that actually claim tiles.  `membench par` only ever
/// masks IN cores proven live here: a job restricted to a core that never
/// entered `run_worker` would sit until the 30 s stall escalation resets
/// the board.  Returns `None` when the pool refuses the job (no workers,
/// pool latched off, or busy).
pub fn roll_call() -> Option<RollCall> {
    const TILES: usize = 24;
    let ctx = Ctx::new(core::ptr::null_mut(), 0, Op::Read);
    let _guard = PoolGuard::narrow(usize::MAX, true);
    // SAFETY: `roll_tile` touches only per-core atomics in `ctx`, which
    // outlives the call; no buffer is dereferenced.
    unsafe {
        llm_workers::parallel_for(
            TILES,
            1,
            0,
            core::ptr::from_ref(&ctx).cast::<()>(),
            roll_tile,
        )
        .ok()?;
    }
    let mut out = RollCall::default();
    for (i, slot) in ctx.slots.iter().enumerate() {
        if slot.bytes.load(Ordering::Relaxed) != 0 {
            out.live_mask |= 1usize << i;
            out.mhz[i] = slot.mhz.load(Ordering::Relaxed);
        }
    }
    Some(out)
}

#[derive(Clone, Copy, Default)]
pub struct Run {
    pub wall_ticks: u64,
    pub bytes: u64,
    /// (bytes, busy ticks) per core.
    pub per_core: [(u64, u64); CORES],
}

/// MB/s from a byte count and a tick count at counter frequency `hz`.
pub fn mb_per_s(bytes: u64, ticks: u64, hz: u64) -> u64 {
    if ticks == 0 {
        return 0;
    }
    (u128::from(bytes) * u128::from(hz) / u128::from(ticks) / 1_000_000) as u64
}

/// The lowest `n` set bits of `mask` (all of them if it has fewer).
pub fn lowest_bits(mask: usize, n: usize) -> usize {
    let mut out = 0usize;
    let mut left = mask;
    let mut taken = 0usize;
    while left != 0 && taken < n {
        let bit = left & left.wrapping_neg();
        out |= bit;
        left &= !bit;
        taken += 1;
    }
    out
}

/// Stream `buf` once with `op` on the worker cores in `worker_mask`
/// (bench mask semantics: bit n = core n), with or without the primary.
///
/// `worker_mask == 0` with `primary` runs serially on the calling core
/// without the pool.  The caller must only pass worker bits that
/// `roll_call` reported live.
pub fn run(buf: &mut [u8], op: Op, worker_mask: usize, primary: bool) -> Option<Run> {
    let tiles = buf.len() / TILE_BYTES;
    if tiles < 2 || (worker_mask == 0 && !primary) {
        return None;
    }
    let mut ctx = Ctx::new(buf.as_mut_ptr(), TILE_BYTES, op);
    ctx.span = buf.len();
    let ctx_ptr = core::ptr::from_ref(&ctx).cast::<()>();
    let t0 = counter_value();
    if worker_mask == 0 {
        // SAFETY: serial call over the whole in-bounds range.
        unsafe { mem_tile(ctx_ptr, 0, tiles) };
    } else {
        let _guard = PoolGuard::narrow(worker_mask, primary);
        // SAFETY: tiles are disjoint `TILE_BYTES` slices of `buf`, which is
        // exclusively borrowed for the call; `ctx` outlives it.
        unsafe { llm_workers::parallel_for(tiles, 1, 0, ctx_ptr, mem_tile).ok()? };
    }
    let wall_ticks = counter_value().wrapping_sub(t0);
    core::hint::black_box(ctx.sink.load(Ordering::Relaxed));
    let mut out = Run {
        wall_ticks,
        bytes: 0,
        per_core: [(0, 0); CORES],
    };
    for (dst, slot) in out.per_core.iter_mut().zip(ctx.slots.iter()) {
        *dst = (
            slot.bytes.load(Ordering::Relaxed),
            slot.ticks.load(Ordering::Relaxed),
        );
        // Units done (bytes, or loads for `Op::Chase`) summed over cores.
        out.bytes += dst.0;
    }
    Some(out)
}

/// `passes` sequential-read passes over `buf` on the worker cores in
/// `worker_mask` while the PRIMARY, instead of reading, calls `side` once
/// per tile it claims (`None` = the primary only waits).  This is the
/// CPU-plus-NPU contention bench: `side` submits one NPU matvec, so the
/// workers and the NPU pull from DRAM at the same time and the caller
/// compares each rate with its solo rate.  `Run::bytes` counts worker
/// bytes only; the caller counts what `side` moved.
pub fn run_read_with_side(
    buf: &mut [u8],
    passes: usize,
    worker_mask: usize,
    side: Option<&mut dyn FnMut()>,
) -> Option<Run> {
    let tiles = buf.len() / TILE_BYTES;
    if tiles < 2 || worker_mask == 0 || passes == 0 {
        return None;
    }
    let mut ctx = Ctx::new(buf.as_mut_ptr(), TILE_BYTES, Op::Read);
    ctx.span = buf.len();
    ctx.wrap = tiles;
    let has_side = side.is_some();
    let mut side_ref = side;
    if let Some(f) = side_ref.as_mut() {
        ctx.side = core::ptr::from_mut::<&mut dyn FnMut()>(f).cast::<()>();
        ctx.side_core = this_core();
    }
    let ctx_ptr = core::ptr::from_ref(&ctx).cast::<()>();
    let t0 = counter_value();
    {
        let _guard = PoolGuard::narrow(worker_mask, has_side);
        // SAFETY: read-only tiles of `buf`, exclusively borrowed for the
        // call; `ctx` and the `side` closure outlive it; `side` is called
        // by the primary alone.
        unsafe { llm_workers::parallel_for(tiles * passes, 1, 0, ctx_ptr, mem_tile).ok()? };
    }
    let wall_ticks = counter_value().wrapping_sub(t0);
    core::hint::black_box(ctx.sink.load(Ordering::Relaxed));
    let mut out = Run {
        wall_ticks,
        bytes: 0,
        per_core: [(0, 0); CORES],
    };
    for (dst, slot) in out.per_core.iter_mut().zip(ctx.slots.iter()) {
        *dst = (
            slot.bytes.load(Ordering::Relaxed),
            slot.ticks.load(Ordering::Relaxed),
        );
        out.bytes += dst.0;
    }
    Some(out)
}

/// Publish-to-first-tile latency over `reps` jobs, in nanoseconds:
/// `(mean, max)` of the FIRST worker to start a tile, measured from just
/// before `parallel_for` is called (so it includes the publish itself).
///
/// `idle_us` of primary spin before each job lets the workers park in WFE
/// first: `idle_us = 0` is the back-to-back case (a decode step's matvecs),
/// a few milliseconds is the cold case.  The primary claims no tiles, so
/// the number is purely the workers' wake path.
pub fn wake_latency_ns(
    buf: &mut [u8],
    worker_mask: usize,
    idle_us: u64,
    reps: usize,
) -> Option<(u64, u64)> {
    // Small job: 16 tiles of 64 KiB.  Enough that every worker gets work,
    // short enough that the job itself does not dominate the bench.
    const SMALL_TILE: usize = 64 * 1024;
    const TILES: usize = 16;
    let hz = counter_frequency_hz();
    if worker_mask == 0 || reps == 0 || hz == 0 || buf.len() < SMALL_TILE * TILES {
        return None;
    }
    let mut sum_ticks = 0u64;
    let mut max_ticks = 0u64;
    for _ in 0..reps {
        let idle_ticks = idle_us.saturating_mul(hz) / 1_000_000;
        let idle_start = counter_value();
        while counter_value().wrapping_sub(idle_start) < idle_ticks {
            core::hint::spin_loop();
        }
        let ctx = Ctx::new(buf.as_mut_ptr(), SMALL_TILE, Op::Read);
        let _guard = PoolGuard::narrow(worker_mask, false);
        let t_pub = counter_value();
        // SAFETY: 16 disjoint 64 KiB slices inside `buf` (length checked
        // above), exclusively borrowed; `ctx` outlives the call.
        unsafe {
            llm_workers::parallel_for(
                TILES,
                1,
                0,
                core::ptr::from_ref(&ctx).cast::<()>(),
                mem_tile,
            )
            .ok()?;
        }
        let first = ctx
            .slots
            .iter()
            .map(|s| s.first_start.load(Ordering::Relaxed))
            .filter(|&t| t != 0)
            .min()?;
        let lat = first.saturating_sub(t_pub);
        sum_ticks = sum_ticks.saturating_add(lat);
        max_ticks = max_ticks.max(lat);
    }
    let to_ns = |ticks: u64| (u128::from(ticks) * 1_000_000_000 / u128::from(hz)) as u64;
    Some((to_ns(sum_ticks / reps as u64), to_ns(max_ticks)))
}

// ── Per-core system-register snapshot (`membench diag`) ──────────────────

/// What one core reports about its own cache and translation setup.  Every
/// register here is an architected EL1 read that cannot trap.
#[derive(Clone, Copy, Default)]
pub struct SysInfo {
    pub midr: u64,
    /// Exception level the kernel runs at on this core (1 or 2).
    pub el: u64,
    /// `SCTLR_ELx` of that level: bit 0 = MMU, bit 2 = data cache,
    /// bit 12 = instruction cache.
    pub sctlr: u64,
    pub clidr: u64,
    pub dczid: u64,
    /// Data/unified cache size in KiB for levels 1..=3 (0 = not present).
    pub cache_kib: [u64; 3],
}

const SYS_WORDS: usize = 8;

struct SysCtx {
    seen: [AtomicU32; CORES],
    words: [[AtomicU64; SYS_WORDS]; CORES],
}

fn read_sys_info() -> SysInfo {
    let mut info = SysInfo::default();
    let current_el: u64;
    // SAFETY: architected system-register reads, legal at EL1 and EL2;
    // CSSELR_EL1 is a per-core selector with no other reader in the kernel.
    unsafe {
        core::arch::asm!("mrs {0}, midr_el1", out(reg) info.midr, options(nomem, nostack));
        core::arch::asm!("mrs {0}, CurrentEL", out(reg) current_el, options(nomem, nostack));
        info.el = (current_el >> 2) & 0x3;
        if info.el == 2 {
            core::arch::asm!("mrs {0}, sctlr_el2", out(reg) info.sctlr, options(nomem, nostack));
        } else {
            core::arch::asm!("mrs {0}, sctlr_el1", out(reg) info.sctlr, options(nomem, nostack));
        }
        core::arch::asm!("mrs {0}, clidr_el1", out(reg) info.clidr, options(nomem, nostack));
        core::arch::asm!("mrs {0}, dczid_el0", out(reg) info.dczid, options(nomem, nostack));
        for level in 0..3usize {
            // Ctype for this level: 0 = none, 1 = instruction only.
            let ctype = (info.clidr >> (level * 3)) & 0x7;
            if ctype < 2 {
                continue;
            }
            let ccsidr: u64;
            core::arch::asm!("msr csselr_el1, {0}", in(reg) (level as u64) << 1, options(nomem, nostack));
            core::arch::asm!("isb", options(nomem, nostack));
            core::arch::asm!("mrs {0}, ccsidr_el1", out(reg) ccsidr, options(nomem, nostack));
            // 32-bit CCSIDR layout (A55/A76/A72): line = 2^(L+4) bytes,
            // ways = A+1, sets = S+1.
            let line = 1u64 << ((ccsidr & 0x7) + 4);
            let ways = ((ccsidr >> 3) & 0x3FF) + 1;
            let sets = ((ccsidr >> 13) & 0x7FFF) + 1;
            info.cache_kib[level] = line * ways * sets / 1024;
        }
    }
    info
}

unsafe fn sys_tile(ctx: *const (), _start: usize, _end: usize) {
    // SAFETY: `ctx` is the live `SysCtx` of `sys_report`.
    let c = unsafe { &*ctx.cast::<SysCtx>() };
    let core = this_core();
    if c.seen[core].swap(1, Ordering::Relaxed) == 0 {
        let i = read_sys_info();
        let vals = [
            i.midr,
            i.el,
            i.sctlr,
            i.clidr,
            i.dczid,
            i.cache_kib[0],
            i.cache_kib[1],
            i.cache_kib[2],
        ];
        for (dst, v) in c.words[core].iter().zip(vals) {
            dst.store(v, Ordering::Relaxed);
        }
    }
    // Hold the tile ~2 ms so one fast core cannot drain the job before
    // the others wake.
    let hold = counter_frequency_hz() / 500;
    let t0 = counter_value();
    while counter_value().wrapping_sub(t0) < hold {
        core::hint::spin_loop();
    }
}

/// Snapshot of every core that claims a tile (the primary always answers,
/// with or without the pool).
pub fn sys_report() -> [Option<SysInfo>; CORES] {
    let ctx = SysCtx {
        seen: [const { AtomicU32::new(0) }; CORES],
        words: [const { [const { AtomicU64::new(0) }; SYS_WORDS] }; CORES],
    };
    let ctx_ptr = core::ptr::from_ref(&ctx).cast::<()>();
    {
        let _guard = PoolGuard::narrow(usize::MAX, true);
        // SAFETY: `sys_tile` touches only per-core atomics in `ctx`, which
        // outlives the call.
        let pooled = unsafe { llm_workers::parallel_for(48, 1, 0, ctx_ptr, sys_tile).is_ok() };
        if !pooled {
            // SAFETY: same contract, serial on the calling core.
            unsafe { sys_tile(ctx_ptr, 0, 1) };
        }
    }
    let mut out = [None; CORES];
    for core in 0..CORES {
        if ctx.seen[core].load(Ordering::Relaxed) != 0 {
            let w = |i: usize| ctx.words[core][i].load(Ordering::Relaxed);
            out[core] = Some(SysInfo {
                midr: w(0),
                el: w(1),
                sctlr: w(2),
                clidr: w(3),
                dczid: w(4),
                cache_kib: [w(5), w(6), w(7)],
            });
        }
    }
    out
}
