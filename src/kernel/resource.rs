//! Unified RAM availability + admission gate.
//!
//! Aggregates the existing frame pool (`frame_allocator`) and heap
//! (`allocator`) accounting into one [`MemReport`] (no new accounting) and adds
//! a race-safe committed-reservation counter so concurrent allocators across
//! cores cannot over-commit. Read-only [`report`] / [`would_admit`]; reserving
//! [`try_admit`] returns an RAII [`AdmitToken`] or a structured [`Denied`].
//!
//! Spec: docs/superpowers/specs/2026-06-09-ram-resource-manager-design.md

use core::sync::atomic::{AtomicU64, Ordering};

use crate::kernel::allocator;
use crate::kernel::frame_allocator::PAGE_FRAMES;
use crate::kernel::memory;
use crate::kernel::metrics;

/// Safety margin always kept free for IRQ paths / the trap dumper / the fault
/// recorder so the kernel can always allocate even at "0 available".
const MIN_HEADROOM: u64 = 16 * 1024 * 1024;

/// Bytes reserved by in-flight [`try_admit`] callers but not yet reflected in
/// the frame/heap accounting. `available = free - committed - headroom`.
static COMMITTED: AtomicU64 = AtomicU64::new(0);
/// Current headroom (see [`MIN_HEADROOM`]); overridable for tests.
static HEADROOM: AtomicU64 = AtomicU64::new(MIN_HEADROOM);

/// Read-only RAM snapshot. All fields are bytes except `pressure_pct`.
#[derive(Clone, Copy)]
pub struct MemReport {
    /// Managed RAM = frame-region bytes + heap-span bytes.
    pub total: u64,
    /// `total - free`.
    pub used: u64,
    /// Frame-free + heap-free bytes (raw, before committed/headroom).
    pub free: u64,
    /// Outstanding [`try_admit`] reservations not yet released.
    pub committed: u64,
    /// `free.saturating_sub(committed + headroom)` — what a new op may take.
    pub available: u64,
    /// Biggest single allocation possible (the contiguous frame bump tail).
    pub largest_contig: u64,
    /// `max(heap_pressure_percent, frame_pressure_percent)`, 0..=100.
    pub pressure_pct: u8,
    /// The reserved safety margin baked into `available`.
    pub headroom: u64,
}

/// Why an op wants memory; recorded for telemetry/denials. No PHI ever.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    LlmModel,
    LlmWorkerBuf,
    Generic,
}

/// Structured admission failure the agent/operator can adapt to.
#[derive(Clone, Copy)]
pub struct Denied {
    pub needed: u64,
    pub available: u64,
    pub headroom: u64,
    /// `true` when there is enough total free but no single contiguous span
    /// (only meaningful for [`Purpose::LlmModel`]).
    pub fragmented: bool,
}

/// Pure formula — kept byte-identical to `rc_compute` in the host tests.
fn compute(
    frame_region: u64,
    frame_free: u64,
    frame_contig: u64,
    heap_total: u64,
    heap_in_use: u64,
    committed: u64,
    headroom: u64,
    pressure_pct: u8,
) -> MemReport {
    let heap_free = heap_total.saturating_sub(heap_in_use);
    let total = frame_region + heap_total;
    let free = frame_free + heap_free;
    let used = total.saturating_sub(free);
    let available = free.saturating_sub(committed + headroom);
    MemReport {
        total,
        used,
        free,
        committed,
        available,
        largest_contig: frame_contig,
        pressure_pct,
        headroom,
    }
}

/// Live frame-pool numbers: (`region_bytes`, `free_bytes`, `contig_bytes`, `pressure_pct`).
fn frame_snapshot() -> (u64, u64, u64, u8) {
    let s = PAGE_FRAMES.stats();
    let page = memory::PAGE_SIZE_4K as u64;
    let region = s.region_end.saturating_sub(s.region_start) as u64;
    // The bump tail is the only guaranteed-contiguous span; recycled free-list
    // fragments are not, so they count toward `free` but not `largest_contig`.
    let contig = s.region_end.saturating_sub(s.bump_ptr) as u64;
    let free = contig + (s.free_list_len as u64) * page;
    let (total_frames, free_frames) = if page == 0 {
        (0, 0)
    } else {
        (region / page, free / page)
    };
    let in_use = total_frames.saturating_sub(free_frames);
    let pressure = if total_frames == 0 {
        0
    } else {
        ((in_use.saturating_mul(100) / total_frames) as u8).min(100)
    };
    (region, free, contig, pressure)
}

/// A full live RAM report.
pub fn report() -> MemReport {
    let (region, frame_free, contig, frame_pressure) = frame_snapshot();
    let hs = allocator::heap_stats();
    let heap_total = hs.heap_end.saturating_sub(hs.heap_start) as u64;
    let heap_in_use = hs.bytes_allocated.saturating_sub(hs.bytes_freed);
    let pressure = core::cmp::max(allocator::heap_pressure_percent(), frame_pressure);
    compute(
        region,
        frame_free,
        contig,
        heap_total,
        heap_in_use,
        COMMITTED.load(Ordering::Acquire),
        HEADROOM.load(Ordering::Relaxed),
        pressure,
    )
}

/// (`raw_free`, headroom, `largest_contig`) — the inputs an admission needs without
/// building a whole `MemReport`.
fn admit_inputs() -> (u64, u64, u64) {
    let (_region, frame_free, contig, _p) = frame_snapshot();
    let hs = allocator::heap_stats();
    let heap_total = hs.heap_end.saturating_sub(hs.heap_start) as u64;
    let heap_free = heap_total.saturating_sub(hs.bytes_allocated.saturating_sub(hs.bytes_freed));
    let free = frame_free + heap_free;
    let headroom = HEADROOM.load(Ordering::Relaxed);
    (free, headroom, contig)
}

/// RAII reservation. `Drop` releases the committed bytes. [`AdmitToken::leak`]
/// is for an allocation that succeeded and now shows up in frame/heap `used` —
/// the reservation is removed (so it is not double-counted) but the bytes
/// remain accounted as real usage.
pub struct AdmitToken {
    bytes: u64,
    active: bool,
}

impl AdmitToken {
    /// Convert the reservation into real, allocated usage (drop without a
    /// second `fetch_sub` surprise): the bytes leave `committed` but are now
    /// reflected by the frame/heap allocators themselves.
    pub fn leak(mut self) {
        if self.active {
            self.active = false;
            COMMITTED.fetch_sub(self.bytes, Ordering::AcqRel);
        }
    }
}

impl Drop for AdmitToken {
    fn drop(&mut self) {
        if self.active {
            COMMITTED.fetch_sub(self.bytes, Ordering::AcqRel);
        }
    }
}

/// Race-safe reservation. Across cores the CAS makes over-commit impossible:
/// two cores admitting at once cannot both pass when only one fits.
pub fn try_admit(bytes: u64, purpose: Purpose) -> Result<AdmitToken, Denied> {
    loop {
        let (free, headroom, contig) = admit_inputs();
        // LlmModel packs at/above the DualHeap router threshold allocate from
        // the high-DRAM MODEL_HEAP when it is online — so measure THAT pool.
        // The frame allocator covers only low DRAM (board 2026-11-10: a
        // 2158 MiB MoE pack was refused — frame contig 601 MiB — while the
        // model heap held 3.6 GiB free; `mem` shows both pools).
        let (free, contig) = if purpose == Purpose::LlmModel
            && crate::kernel::allocator::MODEL_HEAP.is_initialized()
            && bytes as usize >= crate::kernel::allocator::MODEL_REGION_MIN_BYTES
        {
            let ms = crate::kernel::allocator::model_heap_stats();
            let mfree = (ms.heap_end.saturating_sub(ms.heap_start)) as u64;
            let mused = ms.bytes_allocated.saturating_sub(ms.bytes_freed);
            (
                mfree.saturating_sub(mused),
                crate::kernel::allocator::MODEL_HEAP.largest_allocatable() as u64,
            )
        } else {
            (free, contig)
        };
        let c = COMMITTED.load(Ordering::Acquire);
        let available = free.saturating_sub(c + headroom);
        if bytes > available {
            return Err(Denied {
                needed: bytes,
                available,
                headroom,
                fragmented: false,
            });
        }
        if purpose == Purpose::LlmModel && bytes > contig {
            return Err(Denied {
                needed: bytes,
                available,
                headroom,
                fragmented: true,
            });
        }
        if COMMITTED
            .compare_exchange(c, c + bytes, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return Ok(AdmitToken {
                bytes,
                active: true,
            });
        }
        // Lost the race against another core's admit/release — recompute & retry.
    }
}

/// Non-reserving probe for agent pre-flight ("can a model of N bytes fit?").
pub fn would_admit(bytes: u64) -> bool {
    let (free, headroom, _contig) = admit_inputs();
    let c = COMMITTED.load(Ordering::Acquire);
    bytes <= free.saturating_sub(c + headroom)
}

#[cfg(test)]
pub fn set_headroom_bytes(bytes: u64) {
    HEADROOM.store(bytes, Ordering::Relaxed);
}

// ── CPU predictive admission ──────────────────────────────────────────────
//
// Forecasts cpu_busy% from the existing `metrics` ring (a 64-sample time
// series) and refuses automated/heavy launches whose predicted load would
// cross a threshold. Stateless (no reservation) per the chosen model:
// forecast + per-launch cost. All integer/fixed-point; never panics.

/// Number of recent ring samples the forecaster regresses over.
pub const CPU_FORECAST_WINDOW: usize = 16;
/// Refuse an automated launch once forecast + its cost reaches this.
const CPU_EXHAUSTION_THRESHOLD_PCT: u32 = 90;
/// Expected steady CPU% a launch of each kind adds. Heuristic — tune on HW.
/// Index order MUST match `LaunchKind as usize`.
const CPU_COST_PCT: [u32; 5] = [20, 15, 35, 20, 10];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LaunchKind {
    AgentJob = 0,
    GuiApp = 1,
    ModelLoad = 2,
    Pip = 3,
    Worker = 4,
}

fn cpu_cost(kind: LaunchKind) -> u32 {
    CPU_COST_PCT[kind as usize]
}

#[derive(Clone, Copy)]
pub struct CpuForecast {
    pub now_pct: u32,
    pub forecast_pct: u32,
    pub slope_micro: i64,
    pub n_samples: usize,
}

#[derive(Clone, Copy)]
pub struct CpuDenied {
    pub now_pct: u32,
    pub forecast_pct: u32,
    pub projected_pct: u32,
    pub slope_micro: i64,
    pub threshold_pct: u32,
    pub kind: LaunchKind,
}

/// Integer least-squares forecast over `(uptime_tick, cpu_busy_pct)` samples
/// given OLDEST FIRST. Forecasts one window-span ahead (frequency-independent).
/// Kept byte-identical to `cpu_forecast_from` in the host tests.
fn forecast_from(samples: &[(u64, u32)]) -> CpuForecast {
    let n = samples.len();
    if n < 2 {
        let now = samples.last().map_or(0, |s| s.1);
        return CpuForecast {
            now_pct: now,
            forecast_pct: now,
            slope_micro: 0,
            n_samples: n,
        };
    }
    let (mut st, mut sv, mut stv, mut stt) = (0i128, 0i128, 0i128, 0i128);
    for &(t, v) in samples {
        let (t, v) = (i128::from(t), i128::from(v));
        st += t;
        sv += v;
        stv += t * v;
        stt += t * t;
    }
    let n128 = n as i128;
    let den = n128 * stt - st * st;
    let now = samples[n - 1].1;
    if den == 0 {
        return CpuForecast {
            now_pct: now,
            forecast_pct: now,
            slope_micro: 0,
            n_samples: n,
        };
    }
    let num = n128 * stv - st * sv; // slope = num/den (% per tick)
    let slope_micro = ((num * 1_000_000) / den) as i64;
    let span = i128::from(samples[n - 1].0) - i128::from(samples[0].0);
    let projected = i128::from(now) + (num * span) / den;
    CpuForecast {
        now_pct: now,
        forecast_pct: projected.clamp(0, 100) as u32,
        slope_micro,
        n_samples: n,
    }
}

/// Live CPU utilization forecast from the metrics ring.
pub fn cpu_forecast() -> CpuForecast {
    let mut buf = [metrics::TimestampedSnapshot::zero(); CPU_FORECAST_WINDOW];
    let got = metrics::recent_snapshots(&mut buf);
    // recent_snapshots returns NEWEST FIRST; forecast_from wants OLDEST FIRST.
    // Each sample is the busy % of the interval between two consecutive ring
    // snapshots, NOT the ring's since-boot average: that average stayed at
    // 84 % on an idle Orange Pi 5B long after the boot model load, so every
    // manual `agent workflow run` was refused (board 2026-12-01).
    let mut samples = [(0u64, 0u32); CPU_FORECAST_WINDOW];
    let mut n = 0;
    for i in (1..got).rev() {
        let (old, new) = (buf[i], buf[i - 1]);
        let busy = new.cpu_busy_cycles.saturating_sub(old.cpu_busy_cycles);
        let idle = new.cpu_idle_cycles.saturating_sub(old.cpu_idle_cycles);
        let total = busy.saturating_add(idle);
        if total == 0 {
            continue;
        }
        let pct = ((u128::from(busy) * 100) / u128::from(total)) as u32;
        samples[n] = (new.uptime_ticks, pct);
        n += 1;
    }
    forecast_from(&samples[..n])
}

/// Predictive CPU admission for an automated launch. Refuses iff the forecast
/// plus the kind's expected cost reaches the exhaustion threshold. Stateless,
/// alloc-free, lock-free, never panics.
pub fn try_admit_cpu(kind: LaunchKind) -> Result<(), CpuDenied> {
    let f = cpu_forecast();
    let projected = f.forecast_pct.saturating_add(cpu_cost(kind));
    if projected >= CPU_EXHAUSTION_THRESHOLD_PCT {
        return Err(CpuDenied {
            now_pct: f.now_pct,
            forecast_pct: f.forecast_pct,
            projected_pct: projected,
            slope_micro: f.slope_micro,
            threshold_pct: CPU_EXHAUSTION_THRESHOLD_PCT,
            kind,
        });
    }
    Ok(())
}

/// Non-reserving predicate for agent pre-flight ("can I launch X right now?").
pub fn would_admit_cpu(kind: LaunchKind) -> bool {
    try_admit_cpu(kind).is_ok()
}

/// Print a structured CPU-exhaustion refusal to the console. Used at gate sites
/// that don't already hold a `Uart`.
pub fn log_cpu_denied(label: &str, d: &CpuDenied) {
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write("nexusai: ".as_bytes());
    uart.write(label.as_bytes());
    uart.write(" deferred — CPU exhaustion predicted (now ".as_bytes());
    uart.write_dec(d.now_pct);
    uart.write("% forecast ".as_bytes());
    uart.write_dec(d.forecast_pct);
    uart.write("% +cost ".as_bytes());
    uart.write_dec(d.projected_pct);
    uart.write("% >= ".as_bytes());
    uart.write_dec(d.threshold_pct);
    uart.write_line("%)");
}
