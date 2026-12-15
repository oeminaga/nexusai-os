// src/kernel/metrics.rs — NexusAI OS system metrics recording and streaming export
//
// Design points:
//   • All counters are lock-free AtomicU64 / AtomicUsize statics — safe to
//     update from interrupt context, the scheduler tick, or driver code.
//   • A fixed-size ring buffer (METRICS_HISTORY_LEN slots) holds recent
//     TimestampedSnapshots.  The head/tail indices are AtomicUsize so a single
//     producer (the periodic snapshot task) and a single consumer (the gRPC
//     streaming handler) can operate without a mutex.
//   • snapshot_to_bytes() serialises a snapshot into a compact 60-byte binary
//     payload suitable for gRPC streaming over the wire.
//   • snapshot_to_str() formats a human-readable summary for the CLI.

use crate::arch::aarch64;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

// ── CPU utilisation counters ──────────────────────────────────────────────────

static CPU_BUSY_CYCLES: AtomicU64 = AtomicU64::new(0);
static CPU_IDLE_CYCLES: AtomicU64 = AtomicU64::new(0);

// ── Main-loop phase attribution ─────────────────────────────────────────────
//
// CPU_BUSY_CYCLES measures the WHOLE busy window of each scheduler loop
// (main.rs primary/secondary/agent-worker), but SERVICE_CPU_TICKS only
// attributes the dispatched service-task bodies — so the htop header bar read
// 32 % while the per-service rows summed to ~2 % (board console confusion,
// 2026-10-27).  These per-phase counters close the gap: every loop phase
// OUTSIDE scheduler dispatch (USB poll, CLI/UART poll, autonomous/agent
// hooks, process management, power poll) accumulates its own cycle count,
// and `htop` renders them as a CPU split line whose parts sum back to the
// bar (residual = loop overhead + interrupt latency, shown as other/irq).

/// Number of main-loop attribution phases (array size for the counters).
pub const MAIN_LOOP_PHASES: usize = 6;
/// USB host stack poll (xHCI/OHCI), feature-gated call site.
pub const PHASE_USB: usize = 0;
/// `cli::poll()` — UART RX drain, command dispatch, and any verb's output
/// rendering (htop's own snapshot lands here).
pub const PHASE_CLI: usize = 1;
/// Agent hooks: `autonomous::tick_if_due` on the primary loop and
/// `agent_control::poll_background_job` on the dedicated agent worker.
pub const PHASE_AGENT: usize = 2;
/// Scheduler dispatch itself (heartbeat + `dispatch_due*`) — the service
/// task bodies inside are ADDITIONALLY attributed per owner bucket, so this
/// phase's visible share is mostly dispatch overhead on top of them.
pub const PHASE_SCHED: usize = 3;
/// Process management: `schedule_next`, address-space switch, `reap_zombies`.
pub const PHASE_PROC: usize = 4;
/// `power::poll()` (scheduled reboot/shutdown deadlines).
pub const PHASE_POWER: usize = 5;

const PHASE_NAMES: [&str; MAIN_LOOP_PHASES] = ["usb", "cli", "agent", "sched", "proc", "power"];

#[allow(clippy::declare_interior_mutable_const)]
const PHASE_TICKS_ZERO: AtomicU64 = AtomicU64::new(0);
static MAIN_LOOP_PHASE_CYCLES: [AtomicU64; MAIN_LOOP_PHASES] = [PHASE_TICKS_ZERO; MAIN_LOOP_PHASES];

/// Display name of a phase bucket (`"usb"`, `"cli"`, …).
pub fn main_loop_phase_name(phase: usize) -> &'static str {
    PHASE_NAMES[phase.min(MAIN_LOOP_PHASES - 1)]
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: per-tick metrics recorder.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn record_main_loop_phase(phase: usize, cycles: u64) {
    // Relaxed: counters are advisory telemetry, same contract as
    // record_cpu_busy — readers diff two snapshots.
    let idx = phase.min(MAIN_LOOP_PHASES - 1);
    MAIN_LOOP_PHASE_CYCLES[idx].fetch_add(cycles, Ordering::Relaxed);
    // Worst single pass (2026-11-03, typing-lag diagnosis): the cumulative
    // counters above average a 1 s stall away; this keeps the peak.
    MAIN_LOOP_PHASE_MAX[idx].fetch_max(cycles, Ordering::Relaxed);
}

static MAIN_LOOP_PHASE_MAX: [AtomicU64; MAIN_LOOP_PHASES] = [PHASE_TICKS_ZERO; MAIN_LOOP_PHASES];

/// Longest single pass through each main-loop phase since boot / the last
/// `reset_main_loop_phase_max` (`svc status` / `svc reset`).
pub fn main_loop_phase_max() -> [u64; MAIN_LOOP_PHASES] {
    let mut out = [0u64; MAIN_LOOP_PHASES];
    for (dst, src) in out.iter_mut().zip(MAIN_LOOP_PHASE_MAX.iter()) {
        *dst = src.load(Ordering::Relaxed);
    }
    out
}

pub fn reset_main_loop_phase_max() {
    for slot in &MAIN_LOOP_PHASE_MAX {
        slot.store(0, Ordering::Relaxed);
    }
}

/// Cumulative per-phase cycle counters since boot.  Callers diff two reads
/// for a recent-interval figure, exactly like `cpu_busy_idle_cycles()`.
pub fn main_loop_phase_cycles() -> [u64; MAIN_LOOP_PHASES] {
    let mut out = [0u64; MAIN_LOOP_PHASES];
    for (dst, src) in out.iter_mut().zip(MAIN_LOOP_PHASE_CYCLES.iter()) {
        *dst = src.load(Ordering::Acquire);
    }
    out
}

// ── NPU utilisation counters ──────────────────────────────────────────────────

static NPU_BUSY_SAMPLES: AtomicU64 = AtomicU64::new(0);
static NPU_TOTAL_SAMPLES: AtomicU64 = AtomicU64::new(0);
static NPU_JOBS_COMPLETED: AtomicU64 = AtomicU64::new(0);

// ── NPU job counters ──────────────────────────────────────────────────────────
// NPU_JOBS_COMPLETED above maps to npu_jobs_total in TimestampedSnapshot.
// A separate drop counter tracks queue-full / timeout discards.

static NPU_JOBS_DROPPED: AtomicU64 = AtomicU64::new(0);

// ── Network I/O byte counters ─────────────────────────────────────────────────

static NET_RX_BYTES: AtomicU64 = AtomicU64::new(0);
static NET_TX_BYTES: AtomicU64 = AtomicU64::new(0);

// ── Filesystem operation counters ─────────────────────────────────────────────

static FS_READS: AtomicU64 = AtomicU64::new(0);
static FS_WRITES: AtomicU64 = AtomicU64::new(0);

// ── Uptime ────────────────────────────────────────────────────────────────────

/// Tick value recorded at the moment the metrics subsystem was first used.
/// Lazily initialised on the first call to `uptime_ticks()` or `record_snapshot()`.
static BOOT_TICK: AtomicU64 = AtomicU64::new(0);
/// Written exactly once (compare-and-swap pattern).
static BOOT_TICK_SET: AtomicBool = AtomicBool::new(false);

fn ensure_boot_tick() {
    // Only one writer wins; use CAS to prevent the TOCTOU race where two
    // cores both observe BOOT_TICK_SET == false and write different values.
    if BOOT_TICK_SET
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
    {
        BOOT_TICK.store(aarch64::counter_value(), Ordering::Release);
    }
}

// ── UtilizationSnapshot ───────────────────────────────────────────────────────

#[derive(Copy, Clone)]
pub struct UtilizationSnapshot {
    pub cpu_busy_percent: u32,
    pub npu_busy_percent: u32,
}

// ── TimestampedSnapshot ───────────────────────────────────────────────────────

/// A point-in-time snapshot of all key system metrics.
///
/// `tick` is the raw `cntvct_el0` hardware counter value at capture time.
/// `uptime_ticks` is the delta from the first `ensure_boot_tick()` call.
#[derive(Copy, Clone)]
pub struct TimestampedSnapshot {
    pub tick: u64,
    pub snapshot: UtilizationSnapshot,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
    pub fs_reads: u64,
    pub fs_writes: u64,
    pub npu_jobs_total: u64,
    pub npu_jobs_dropped: u64,
    pub uptime_ticks: u64,
    /// Cumulative busy / idle counter cycles at capture time.  Consumers that
    /// need a RECENT figure diff two snapshots: `snapshot.cpu_busy_percent`
    /// is a since-boot average (the agent CPU gate read 84 % on an idle 5B
    /// because the boot model load dominated it, board 2026-12-01).
    pub cpu_busy_cycles: u64,
    pub cpu_idle_cycles: u64,
}

impl TimestampedSnapshot {
    pub const fn zero() -> Self {
        Self {
            tick: 0,
            snapshot: UtilizationSnapshot {
                cpu_busy_percent: 0,
                npu_busy_percent: 0,
            },
            net_rx_bytes: 0,
            net_tx_bytes: 0,
            fs_reads: 0,
            fs_writes: 0,
            npu_jobs_total: 0,
            npu_jobs_dropped: 0,
            uptime_ticks: 0,
            cpu_busy_cycles: 0,
            cpu_idle_cycles: 0,
        }
    }
}

// ── Ring buffer ───────────────────────────────────────────────────────────────

/// Number of snapshots retained in the ring buffer.
pub const METRICS_HISTORY_LEN: usize = 64;

/// The ring buffer storage.  Wrapped in `UnsafeCell` because we write through a
/// shared static; safe because `NexusAI` OS is single-core at the snapshot-producer
/// level (the scheduler tick handler) and the consumer drains atomically.
struct RingBuffer {
    slots: UnsafeCell<[TimestampedSnapshot; METRICS_HISTORY_LEN]>,
    /// Index of the next slot to write (producer advances this).
    head: AtomicUsize,
    /// Index of the next slot to read (consumer advances this).
    tail: AtomicUsize,
}

unsafe impl Sync for RingBuffer {}

impl RingBuffer {
    const fn new() -> Self {
        Self {
            slots: UnsafeCell::new([TimestampedSnapshot::zero(); METRICS_HISTORY_LEN]),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }
}

static RING: RingBuffer = RingBuffer::new();

/// Push a snapshot into the ring buffer.  If the buffer is full the oldest
/// entry is silently overwritten (producer always advances head).
fn ring_push(snap: TimestampedSnapshot) {
    let head = RING.head.load(Ordering::Acquire);
    let idx = head % METRICS_HISTORY_LEN;
    // Safety: single-producer, index is within bounds.
    unsafe {
        (*RING.slots.get())[idx] = snap;
    }
    let next_head = head.wrapping_add(1);
    RING.head.store(next_head, Ordering::Release);

    // If the buffer was already full, advance tail so it always points at the
    // oldest valid (non-overwritten) entry.
    let tail = RING.tail.load(Ordering::Acquire);
    if next_head.wrapping_sub(tail) > METRICS_HISTORY_LEN {
        RING.tail.store(tail.wrapping_add(1), Ordering::Release);
    }
}

// ── Internal snapshot builder ─────────────────────────────────────────────────

fn build_snapshot() -> TimestampedSnapshot {
    ensure_boot_tick();
    let now = aarch64::counter_value();
    let boot = BOOT_TICK.load(Ordering::Acquire);
    let uptime = now.saturating_sub(boot);

    let cpu_busy = CPU_BUSY_CYCLES.load(Ordering::Acquire);
    let cpu_idle = CPU_IDLE_CYCLES.load(Ordering::Acquire);
    let npu_busy = NPU_BUSY_SAMPLES.load(Ordering::Acquire);
    let npu_total = NPU_TOTAL_SAMPLES.load(Ordering::Acquire);

    let cpu_sum = cpu_busy.saturating_add(cpu_idle);
    let cpu_pct = if cpu_sum == 0 {
        0
    } else {
        ((u128::from(cpu_busy) * 100) / u128::from(cpu_sum)) as u32
    };
    let npu_pct = if npu_total == 0 {
        0
    } else {
        ((u128::from(npu_busy) * 100) / u128::from(npu_total)) as u32
    };

    TimestampedSnapshot {
        tick: now,
        snapshot: UtilizationSnapshot {
            cpu_busy_percent: cpu_pct,
            npu_busy_percent: npu_pct,
        },
        net_rx_bytes: NET_RX_BYTES.load(Ordering::Acquire),
        net_tx_bytes: NET_TX_BYTES.load(Ordering::Acquire),
        fs_reads: FS_READS.load(Ordering::Acquire),
        fs_writes: FS_WRITES.load(Ordering::Acquire),
        npu_jobs_total: NPU_JOBS_COMPLETED.load(Ordering::Acquire),
        npu_jobs_dropped: NPU_JOBS_DROPPED.load(Ordering::Acquire),
        uptime_ticks: uptime,
        cpu_busy_cycles: cpu_busy,
        cpu_idle_cycles: cpu_idle,
    }
}

// ── Recording functions ───────────────────────────────────────────────────────

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: per-tick metrics recorder.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn record_cpu_busy(cycles: u64) {
    // Relaxed: single writer (core 0), and snapshot() is only called on core 0;
    // no cross-core synchronization is needed for these counters.
    CPU_BUSY_CYCLES.fetch_add(cycles, Ordering::Relaxed);
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: per-tick metrics recorder.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn record_cpu_idle(cycles: u64) {
    CPU_IDLE_CYCLES.fetch_add(cycles, Ordering::Relaxed);
}

pub fn record_npu_sample(active: bool) {
    NPU_TOTAL_SAMPLES.fetch_add(1, Ordering::AcqRel);
    if active {
        NPU_BUSY_SAMPLES.fetch_add(1, Ordering::AcqRel);
    }
}

/// Cumulative (busy, idle) counter cycles since boot.  Callers diff two reads
/// to get a recent-interval figure — the ring's `cpu_busy_percent` is a
/// since-boot AVERAGE, which read 32 % on an idle board 11 min after boot
/// because the boot burst (high-DRAM sweep, model load, ~1 GiB INT8 staging)
/// dominated the accumulators (board console confusion, 2026-10-26).  `htop`
/// diffs these per call for its header CPU bar instead.
pub fn cpu_busy_idle_cycles() -> (u64, u64) {
    (
        CPU_BUSY_CYCLES.load(Ordering::Acquire),
        CPU_IDLE_CYCLES.load(Ordering::Acquire),
    )
}

/// Cumulative (busy, total) NPU sampler counts since boot — same
/// diff-between-calls contract as [`cpu_busy_idle_cycles`]; the watch-mode
/// htop NPU bar uses it for a recent-interval figure.
pub fn npu_sample_counts() -> (u64, u64) {
    (
        NPU_BUSY_SAMPLES.load(Ordering::Acquire),
        NPU_TOTAL_SAMPLES.load(Ordering::Acquire),
    )
}

/// Increment the NPU job completed counter.
pub fn record_npu_job() {
    NPU_JOBS_COMPLETED.fetch_add(1, Ordering::AcqRel);
}

/// Increment the NPU job dropped counter (queue-full / timeout discards).
pub fn record_npu_drop() {
    NPU_JOBS_DROPPED.fetch_add(1, Ordering::AcqRel);
}

/// Record bytes received from the network (called from the virtio / NIC driver).
pub fn record_net_rx(bytes: u64) {
    NET_RX_BYTES.fetch_add(bytes, Ordering::AcqRel);
}

/// Record bytes transmitted to the network (called from the virtio / NIC driver).
pub fn record_net_tx(bytes: u64) {
    NET_TX_BYTES.fetch_add(bytes, Ordering::AcqRel);
}

/// Increment the filesystem read operation counter (called from fs.rs).
pub fn record_fs_read() {
    FS_READS.fetch_add(1, Ordering::AcqRel);
}

/// Increment the filesystem write operation counter (called from fs.rs).
pub fn record_fs_write() {
    FS_WRITES.fetch_add(1, Ordering::AcqRel);
}

// ── Snapshot API ──────────────────────────────────────────────────────────────

/// Capture the current system state and push it to the ring buffer.
///
/// Intended to be called from the scheduler periodic tick (e.g. every second
/// or every N timer interrupts).  Thread-safe: all reads are from `AtomicU64`.
pub fn record_snapshot() {
    let snap = build_snapshot();
    ring_push(snap);
}

/// Drain all unread snapshots from the ring buffer, calling `consumer` for each.
///
/// After this call the tail is advanced to the current head so subsequent calls
/// only yield entries written after this drain completes.
pub fn drain_snapshots(mut consumer: impl FnMut(&TimestampedSnapshot)) {
    loop {
        let tail = RING.tail.load(Ordering::Acquire);
        let head = RING.head.load(Ordering::Acquire);
        if tail == head {
            break;
        }
        let idx = tail % METRICS_HISTORY_LEN;
        // Safety: single-consumer pattern; index in bounds.
        let snap = unsafe { (*RING.slots.get())[idx] };
        consumer(&snap);
        RING.tail.store(tail.wrapping_add(1), Ordering::Release);
    }
}

/// Return the most recently pushed snapshot without consuming it from the ring.
///
/// If no `record_snapshot()` call has been made yet, a live snapshot is built
/// and returned (not stored in the ring buffer).
pub fn latest_snapshot() -> TimestampedSnapshot {
    let head = RING.head.load(Ordering::Acquire);
    let tail = RING.tail.load(Ordering::Acquire);
    if head == tail {
        // Ring is empty — build a live snapshot on demand.
        return build_snapshot();
    }
    // head.wrapping_sub(1) is the most recently written slot.
    let idx = head.wrapping_sub(1) % METRICS_HISTORY_LEN;
    // Safety: index in bounds; this slot will not be overwritten until
    // METRICS_HISTORY_LEN more pushes happen.
    unsafe { (*RING.slots.get())[idx] }
}

/// Copy up to `out.len()` most-recent snapshots, NEWEST FIRST, without
/// consuming them — does NOT advance the drain tail, so it coexists with
/// `drain_snapshots`. Returns the count written. Used by the CPU forecaster.
pub fn recent_snapshots(out: &mut [TimestampedSnapshot]) -> usize {
    let head = RING.head.load(Ordering::Acquire);
    let valid = core::cmp::min(head, METRICS_HISTORY_LEN);
    let n = core::cmp::min(out.len(), valid);
    for (i, item) in out.iter_mut().enumerate().take(n) {
        let slot = head.wrapping_sub(1).wrapping_sub(i) % METRICS_HISTORY_LEN;
        // Safety: single-producer; read-only POD copy, best-effort telemetry.
        (*item) = unsafe { (*RING.slots.get())[slot] };
    }
    n
}

/// Monotonically increasing uptime in raw hardware counter ticks (`cntvct_el0`).
///
/// Divide by `aarch64::counter_frequency_hz()` to obtain wall-clock seconds.
pub fn uptime_ticks() -> u64 {
    ensure_boot_tick();
    let now = aarch64::counter_value();
    let boot = BOOT_TICK.load(Ordering::Acquire);
    now.saturating_sub(boot)
}

/// Build a point-in-time `UtilizationSnapshot` (CPU / NPU percentages only).
///
/// Retained for callers that only need the lightweight utilisation view.
pub fn snapshot() -> UtilizationSnapshot {
    build_snapshot().snapshot
}

// ── Wire serialisation ────────────────────────────────────────────────────────

/// Serialise a `TimestampedSnapshot` into a compact 60-byte binary payload.
///
/// Layout (all fields little-endian):
///
///   bytes  0– 7  tick              u64  8 B
///   bytes  8–11  `cpu_busy_percent`  u32  4 B
///   bytes 12–15  `npu_busy_percent`  u32  4 B
///   bytes 16–23  `net_rx_bytes`      u64  8 B
///   bytes 24–31  `net_tx_bytes`      u64  8 B
///   bytes 32–39  `fs_reads`          u64  8 B
///   bytes 40–47  `fs_writes`         u64  8 B
///   bytes 48–51  `npu_jobs_total`    u32  4 B  (saturated from u64)
///   bytes 52–59  `uptime_ticks`      u64  8 B
///                                       ─────
///                                 total 60 B
pub fn snapshot_to_bytes(snap: &TimestampedSnapshot, out: &mut [u8; 60]) {
    write_u64_le(out, 0, snap.tick);
    write_u32_le(out, 8, snap.snapshot.cpu_busy_percent);
    write_u32_le(out, 12, snap.snapshot.npu_busy_percent);
    write_u64_le(out, 16, snap.net_rx_bytes);
    write_u64_le(out, 24, snap.net_tx_bytes);
    write_u64_le(out, 32, snap.fs_reads);
    write_u64_le(out, 40, snap.fs_writes);
    write_u32_le(out, 48, snap.npu_jobs_total.min(u64::from(u32::MAX)) as u32);
    write_u64_le(out, 52, snap.uptime_ticks);
}

/// Format a `TimestampedSnapshot` as a human-readable ASCII line into `buf`.
///
/// The output is newline-terminated and contains no NUL bytes so it can be
/// written directly to the UART or appended to a log.  Returns byte count
/// (excluding any implicit terminator).
///
/// Example:
///   `tick=1234567 cpu=42% npu=17% rx=98765 tx=12345 fsr=100 fsw=50 npu_jobs=200 npu_drop=0 up=500000\n`
pub fn snapshot_to_str(snap: &TimestampedSnapshot, buf: &mut [u8; 256]) -> usize {
    let mut pos = 0usize;

    pos = str_append(buf, pos, b"tick=");
    pos = u64_to_dec(buf, pos, snap.tick);
    pos = str_append(buf, pos, b" cpu=");
    pos = u64_to_dec(buf, pos, u64::from(snap.snapshot.cpu_busy_percent));
    pos = str_append(buf, pos, b"% npu=");
    pos = u64_to_dec(buf, pos, u64::from(snap.snapshot.npu_busy_percent));
    pos = str_append(buf, pos, b"% rx=");
    pos = u64_to_dec(buf, pos, snap.net_rx_bytes);
    pos = str_append(buf, pos, b" tx=");
    pos = u64_to_dec(buf, pos, snap.net_tx_bytes);
    pos = str_append(buf, pos, b" fsr=");
    pos = u64_to_dec(buf, pos, snap.fs_reads);
    pos = str_append(buf, pos, b" fsw=");
    pos = u64_to_dec(buf, pos, snap.fs_writes);
    pos = str_append(buf, pos, b" npu_jobs=");
    pos = u64_to_dec(buf, pos, snap.npu_jobs_total);
    pos = str_append(buf, pos, b" npu_drop=");
    pos = u64_to_dec(buf, pos, snap.npu_jobs_dropped);
    pos = str_append(buf, pos, b" up=");
    pos = u64_to_dec(buf, pos, snap.uptime_ticks);

    if pos < buf.len() {
        buf[pos] = b'\n';
        pos += 1;
    }
    pos
}

// ── Internal serialisation helpers ───────────────────────────────────────────

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: per-tick metrics recorder.
#[allow(clippy::inline_always)]
#[inline(always)]
fn write_u64_le(buf: &mut [u8], off: usize, v: u64) {
    buf[off] = (v & 0xff) as u8;
    buf[off + 1] = ((v >> 8) & 0xff) as u8;
    buf[off + 2] = ((v >> 16) & 0xff) as u8;
    buf[off + 3] = ((v >> 24) & 0xff) as u8;
    buf[off + 4] = ((v >> 32) & 0xff) as u8;
    buf[off + 5] = ((v >> 40) & 0xff) as u8;
    buf[off + 6] = ((v >> 48) & 0xff) as u8;
    buf[off + 7] = ((v >> 56) & 0xff) as u8;
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: per-tick metrics recorder.
#[allow(clippy::inline_always)]
#[inline(always)]
fn write_u32_le(buf: &mut [u8], off: usize, v: u32) {
    buf[off] = (v & 0xff) as u8;
    buf[off + 1] = ((v >> 8) & 0xff) as u8;
    buf[off + 2] = ((v >> 16) & 0xff) as u8;
    buf[off + 3] = ((v >> 24) & 0xff) as u8;
}

fn str_append(buf: &mut [u8; 256], mut pos: usize, label: &[u8]) -> usize {
    for &b in label {
        if pos < buf.len() {
            buf[pos] = b;
            pos += 1;
        }
    }
    pos
}

fn u64_to_dec(buf: &mut [u8; 256], pos: usize, v: u64) -> usize {
    if v == 0 {
        if pos < buf.len() {
            buf[pos] = b'0';
            return pos + 1;
        }
        return pos;
    }
    let mut tmp = [0u8; 20]; // enough for any u64
    let mut n = 0usize;
    let mut t = v;
    while t > 0 {
        tmp[n] = b'0' + (t % 10) as u8;
        n += 1;
        t /= 10;
    }
    let mut p = pos;
    for k in (0..n).rev() {
        if p < buf.len() {
            buf[p] = tmp[k];
            p += 1;
        }
    }
    p
}
