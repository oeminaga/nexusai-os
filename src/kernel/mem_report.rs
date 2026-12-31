//! Rendering core for the `mem` console verb (2026-10-24): RAM occupation
//! plus what is resident/running in memory (process table, supervisor
//! services, LLM matvec workers, `MicroPython` sandbox heap).  Operators kept
//! asking "what memory status" on the board console and got the FS/SEC/NPU
//! `status` block, which says nothing about RAM — the verb was missing
//! entirely, so `mem` fell through to the planner's generic OS-agent reply.
//!
//! Split out of `cli.rs` so the line layout is host-testable without a UART:
//! `cli_mem` gathers the live counters (resource/frame/heap accounting,
//! process table, supervisor, `llm_workers`, python sandbox) and only feeds
//! them here.
//!
//! Pure leaf: no kernel deps, host-testable (`tests/kernel_unit_tests.rs`).

use alloc::string::String;
use core::fmt::Write as _;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * 1024;

fn kib(bytes: u64) -> u64 {
    bytes / KIB
}

fn mib(bytes: u64) -> u64 {
    bytes / MIB
}

/// RAM inputs, all bytes except `pressure_pct` (0..=100).  Mirrors
/// `resource::MemReport` plus the two allocator heaps (main + high-DRAM
/// model region); the struct is re-declared here so the leaf stays free of
/// kernel imports.
pub struct RamInputs {
    pub total: u64,
    pub used: u64,
    pub free: u64,
    pub available: u64,
    pub largest_contig: u64,
    pub committed: u64,
    pub headroom: u64,
    pub pressure_pct: u8,
    pub heap_in_use: u64,
    pub heap_total: u64,
    /// 0 when the board has no high-DRAM model heap (the common case).
    pub model_heap_in_use: u64,
    pub model_heap_total: u64,
    /// Free bytes and largest free block of each pool (`mem_pools::Pool`).
    pub heap_free: u64,
    pub heap_largest: u64,
    /// Frees refused because they were not live blocks: a kernel bug.
    pub bad_frees: u64,
    pub frames_free: u64,
    pub frames_total: u64,
    pub model_heap_free: u64,
    pub model_heap_largest: u64,
    /// Live NPU / GPU buffers, inside the heap and the model bar.
    pub dma_low: u64,
    pub dma_high: u64,
    /// DRAM above 4 GiB that no pool manages.
    pub idle_high: u64,
    /// Fitted DDR when derivable (RK3588: 4 GiB low window + the high-DRAM
    /// model window, which `highdram::range_for_ram` clamps to the fitted
    /// size).  `None` on QEMU / boards without the high heap — the DRAM
    /// accounting line is then omitted rather than guessed (operator
    /// confusion 2026-10-24: "mem says 3485 MiB but the board has 8 GB").
    pub dram_total: Option<u64>,
}

/// One live process-table row.  `mem_quota == 0` means unlimited (rendered
/// as `-`); `app_id` is the NUL-padded sandbox app id from the process
/// descriptor, `app_id_len` its significant prefix.
pub struct ProcRow {
    pub pid: u16,
    pub state: &'static str,
    pub mem_used: u64,
    pub mem_quota: u64,
    pub stack: u64,
    pub app_id: [u8; 32],
    pub app_id_len: usize,
}

/// One supervisor-tracked service row.  `mem_bytes` is the live heap
/// attributed to the service's task (allocator owner ledger); a service
/// without its own task (telemetry rides the core-scheduler heartbeat)
/// reads 0.  `cpu_pct_x10` is recent-interval CPU in tenths of a percent.
pub struct ServiceRow {
    pub name: &'static str,
    pub state: &'static str,
    pub restarts: u32,
    pub mem_bytes: u64,
    pub cpu_pct_x10: u16,
}

/// Saturating 0..=100 percentage for the meter bars.
fn pct(used: u64, total: u64) -> u8 {
    u8::try_from(
        used.saturating_mul(100)
            .checked_div(total)
            .map_or(0, |v| v.min(100)),
    )
    .unwrap_or(100)
}

/// First block: meter bars for RAM occupation and each heap, then the
/// fitted-DRAM accounting line when the board exposes a high-DRAM model
/// window — without it the RAM bar alone reads as if half the board's
/// silicon vanished (the low/managed pool is only ~3.4 GiB of an 8 GiB
/// RK3588; the rest is the model window + firmware/peripheral carve-outs).
pub fn render_ram(r: &RamInputs, out: &mut String) {
    let ram_pct = pct(r.used, r.total);
    let _ = write!(out, "RAM   [");
    push_bar(out, ram_pct);
    let _ = writeln!(out, "] {}/{} MiB ({}%)", mib(r.used), mib(r.total), ram_pct);
    let _ = writeln!(
        out,
        "      free={} avail={} contig={} committed={} headroom={} pressure={}%",
        mib(r.free),
        mib(r.available),
        mib(r.largest_contig),
        mib(r.committed),
        mib(r.headroom),
        r.pressure_pct
    );
    let heap_pct = pct(r.heap_in_use, r.heap_total);
    let _ = write!(out, "heap  [");
    push_bar(out, heap_pct);
    let _ = writeln!(
        out,
        "] main {}/{} MiB ({}%) free={} largest={}",
        mib(r.heap_in_use),
        mib(r.heap_total),
        heap_pct,
        mib(r.heap_free),
        mib(r.heap_largest)
    );
    if r.bad_frees > 0 {
        let _ = writeln!(
            out,
            "      {} bad frees refused (kernel bug, please report)",
            r.bad_frees
        );
    }
    let frames_used = r.frames_total.saturating_sub(r.frames_free);
    let frames_pct = pct(frames_used, r.frames_total);
    let _ = write!(out, "pages [");
    push_bar(out, frames_pct);
    let _ = writeln!(
        out,
        "] {}/{} MiB ({}%) fixed pool for Python, camera and screen buffers; the heap cannot use it",
        mib(frames_used),
        mib(r.frames_total),
        frames_pct
    );
    if r.model_heap_total > 0 {
        let model_pct = pct(r.model_heap_in_use, r.model_heap_total);
        let _ = write!(out, "model [");
        push_bar(out, model_pct);
        let _ = writeln!(
            out,
            "] {}/{} MiB ({}%) high-DRAM free={} largest={}",
            mib(r.model_heap_in_use),
            mib(r.model_heap_total),
            model_pct,
            mib(r.model_heap_free),
            mib(r.model_heap_largest)
        );
    }
    if r.dma_low + r.dma_high > 0 {
        let _ = writeln!(
            out,
            "dma   {} MiB of heap + {} MiB of model are NPU/GPU buffers",
            mib(r.dma_low),
            mib(r.dma_high)
        );
    }
    if let Some(fitted) = r.dram_total {
        // r.total counts the low pool (frame region + main heap); the model
        // window sits above 4 GiB.  The remainder never reaches the
        // allocators: kernel image/page tables, TF-A/skeleton, the scanout
        // FB carve-out, and the [0xF000_0000, 4 GiB) peripheral hole.
        // DRAM above 4 GiB outside the window is named on its own: on a
        // 32 GiB board it was 12 of the 12.6 GiB shown as "kernel/fw"
        // (operator readout 2026-12-29).
        let reserved = fitted.saturating_sub(r.total + r.model_heap_total + r.idle_high);
        let _ = writeln!(
            out,
            "DRAM  fitted {} MiB = low {} + model {} + unused {} (above 4 GiB, in no pool) + other {} (kernel/fw/periph)",
            mib(fitted),
            mib(r.total),
            mib(r.model_heap_total),
            mib(r.idle_high),
            mib(reserved)
        );
    }
}

/// Second block: every non-Free process-table slot with its memory
/// accounting.  The kernel rarely keeps EL0 processes today, so an empty
/// table is normal on QEMU — say so instead of printing a bare header.
pub fn render_procs(rows: &[ProcRow], out: &mut String) {
    if rows.is_empty() {
        let _ = writeln!(out, "proc: none (process table empty)");
        return;
    }
    let _ = writeln!(out, "proc pid state mem_kib quota_kib stack_kib app");
    for row in rows {
        let _ = write!(out, "proc {} {} {}", row.pid, row.state, kib(row.mem_used));
        if row.mem_quota == 0 {
            let _ = write!(out, " -");
        } else {
            let _ = write!(out, " {}", kib(row.mem_quota));
        }
        let _ = write!(out, " {}", kib(row.stack));
        let mut app = String::new();
        for &b in row.app_id.iter().take(row.app_id_len.min(32)) {
            if (0x20..0x7f).contains(&b) {
                app.push(b as char);
            }
        }
        if app.is_empty() {
            let _ = writeln!(out, " -");
        } else {
            let _ = writeln!(out, " {app}");
        }
    }
}

/// Third block: supervisor services (the always-resident cooperative
/// tasks), LLM matvec worker occupancy, and the `MicroPython` sandbox heap —
/// the things that actually hold RAM while idle.
pub fn render_services(
    rows: &[ServiceRow],
    workers_assigned: usize,
    workers_total: usize,
    sandbox_enabled: bool,
    sandbox_used: u64,
    sandbox_limit: u64,
    out: &mut String,
) {
    let _ = writeln!(out, "svc name state restarts");
    for s in rows {
        let _ = writeln!(out, "svc {} {} {}", s.name, s.state, s.restarts);
    }
    let _ = writeln!(
        out,
        "llm_workers assigned={workers_assigned} total={workers_total}"
    );
    if sandbox_enabled {
        let _ = write!(out, "python sandbox mem_kib={}", kib(sandbox_used));
        if sandbox_limit == u64::MAX {
            let _ = writeln!(out, " limit=unlimited");
        } else {
            let _ = writeln!(out, " limit_kib={}", kib(sandbox_limit));
        }
    } else {
        // "off", not "disabled": the flag is the boot default and flips on
        // only for a sandboxed `python run` session or `python sandbox on` —
        // the old wording read like a fault on the console (2026-10-24).
        let _ = writeln!(
            out,
            "python sandbox off (idle; 'python sandbox on' enables)"
        );
    }
}

// ---------------------------------------------------------------------------
// Unix-htop-style snapshot (2026-10-24)
// ---------------------------------------------------------------------------
//
// Operators asked for `htop` to read like the Unix tool: meter bars for CPU
// and memory with Tasks/Uptime on the right, then a columned task table.
// The greppable `htop key=value` lines stay appended after this block (they
// are the machine-readable contract; this header+table is the human one).

const BAR_WIDTH: usize = 30;

/// Header inputs for the unix-htop-style snapshot.
pub struct HtopHeader {
    /// 0..=100 (values above 100 are clamped for the bar).
    pub cpu_pct: u8,
    pub mem_used: u64,
    pub mem_total: u64,
    pub tasks: usize,
    pub tasks_running: usize,
    pub uptime_sec: u64,
}

/// Byte count rendered the way htop does (2 decimals for MiB/GiB).
pub fn human_bytes(bytes: u64) -> String {
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    const KIB: u64 = 1 << 10;
    let mut s = String::new();
    if bytes >= GIB {
        let _ = write!(s, "{}.{:02}G", bytes / GIB, (bytes % GIB) * 100 / GIB);
    } else if bytes >= MIB {
        let _ = write!(s, "{}.{:02}M", bytes / MIB, (bytes % MIB) * 100 / MIB);
    } else if bytes >= KIB {
        let _ = write!(s, "{}K", bytes / KIB);
    } else {
        let _ = write!(s, "{bytes}B");
    }
    s
}

fn push_bar(out: &mut String, pct: u8) {
    let filled = (pct.min(100) as usize * BAR_WIDTH) / 100;
    for i in 0..BAR_WIDTH {
        out.push(if i < filled { '|' } else { ' ' });
    }
}

fn push_uptime(out: &mut String, secs: u64) {
    let days = secs / 86400;
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    if days > 0 {
        let _ = write!(out, "{days}d ");
    }
    let _ = write!(out, "{h:02}:{m:02}:{s:02}");
}

/// `CPU[|||   ]  9%   Tasks: 8, 6 running` / `Mem[||| ] 2.00G/4.00G   Uptime: …`
pub fn render_htop_header(h: &HtopHeader, out: &mut String) {
    let _ = write!(out, "CPU[");
    push_bar(out, h.cpu_pct);
    let _ = writeln!(
        out,
        "] {:>3}%   Tasks: {}, {} running",
        h.cpu_pct.min(100),
        h.tasks,
        h.tasks_running
    );
    let mem_pct = u8::try_from(
        h.mem_used
            .saturating_mul(100)
            .checked_div(h.mem_total)
            .map_or(0, |v| v.min(100)),
    )
    .unwrap_or(100);
    let _ = write!(out, "Mem[");
    push_bar(out, mem_pct);
    let _ = write!(
        out,
        "] {}/{}   Uptime: ",
        human_bytes(h.mem_used),
        human_bytes(h.mem_total)
    );
    push_uptime(out, h.uptime_sec);
    out.push('\n');
}

/// Inputs for the htop memory-scope note lines (all bytes).  The Mem bar
/// counts only the low, DMA-visible pool (frame region + main heap), which
/// read as "2.00G/3.40G — what is using it?" on an idle board (2026-10-26):
/// the model heap and fitted DRAM sit OUTSIDE the denominator, and the big
/// static consumers (NPU weight staging, resident LLM weights) are not
/// attributed to any service row.  These two lines answer both questions
/// without leaving `htop`.  `llm_resident`/`npu_staging` are 0 when no model
/// is loaded.
pub struct MemScopeInputs {
    pub heap_in_use: u64,
    pub heap_total: u64,
    /// 0/0 when the board has no high-DRAM model heap.
    pub model_in_use: u64,
    pub model_total: u64,
    /// Fitted DDR when derivable (same rule as [`RamInputs::dram_total`]).
    pub dram_total: Option<u64>,
    pub llm_resident: u64,
    pub npu_staging: u64,
    pub python_used: u64,
}

/// Note lines printed between the htop header bars and the task table.
/// The scope line (omitted on QEMU / boards without a model heap, mirroring
/// the `render_ram` DRAM-line rule) says what the bar does NOT count; the
/// holds line attributes the large static consumers the per-service MEM
/// column cannot see.  Holds entries read "<name> <MiB>" and zero entries
/// are dropped; when nothing is attributed the line still prints so its
/// absence never reads as a rendering failure.
pub fn render_htop_mem_scope(m: &MemScopeInputs, out: &mut String) {
    if let Some(fitted) = m.dram_total {
        let _ = writeln!(
            out,
            "Mem scope: low pool (heap {}/{} MiB + frames); model {}/{} MiB high-DRAM; DRAM fitted {} MiB",
            mib(m.heap_in_use),
            mib(m.heap_total),
            mib(m.model_in_use),
            mib(m.model_total),
            mib(fitted)
        );
    }
    let mut holds = String::new();
    let mut push_hold = |name: &str, bytes: u64| {
        if bytes > 0 {
            if !holds.is_empty() {
                holds.push_str(", ");
            }
            let _ = write!(holds, "{name} {} MiB", mib(bytes));
        }
    };
    push_hold("npu-staging", m.npu_staging);
    push_hold("llm-weights", m.llm_resident);
    push_hold("python", m.python_used);
    if holds.is_empty() {
        let _ = writeln!(out, "Mem holds: (no large consumers attributed)");
    } else {
        let _ = writeln!(out, "Mem holds: {holds}");
    }
}

/// Recent-interval percent from cumulative-counter deltas:
/// `busy_delta * 100 / total_delta`, clamped at 100, 0 when nothing was
/// recorded in the interval.  Used for the htop header CPU bar
/// (busy/(busy+idle) cycle deltas) and the watch-mode NPU bar
/// (busy-samples/total-samples deltas) — both counters are cumulative since
/// boot, so the CALLER diffs them; a since-boot ratio read 32 % on an idle
/// board 11 min after boot because the boot burst dominated the accumulators
/// (board console, 2026-10-26).
pub fn interval_pct(busy_delta: u64, total_delta: u64) -> u8 {
    let Some(pct) = busy_delta.saturating_mul(100).checked_div(total_delta) else {
        return 0;
    };
    u8::try_from(pct.min(100)).unwrap_or(100)
}

/// Cumulative (busy, idle) cycles with the CLI phase moved from busy to idle,
/// for the htop CPU bars (operator request 2026-11-02).  A foreground verb
/// runs entirely inside `cli::poll()`, so a long `agent plan bench` read as
/// "cli 100.0%" and pinned the bar, hiding what the system itself was doing.
/// The sum is preserved: dropping the cycles from the denominator as well
/// would leave a near-zero total, and any stray tick would read as a full bar.
pub fn busy_idle_excluding_cli(busy: u64, idle: u64, cli: u64) -> (u64, u64) {
    let moved = cli.min(busy);
    (busy - moved, idle.saturating_add(moved))
}

/// Recent-interval CPU in tenths of a percent: the share of
/// `elapsed_ticks` (wall-clock arch counter ticks between two snapshots)
/// spent inside one bucket's task dispatches.  Clamped at 1000 (100.0%):
/// several tasks can share a bucket across cores (core-scheduler's
/// heartbeat runs on core 0 AND the service-worker core), so the summed
/// delta can legitimately exceed one core's wall time.
pub fn cpu_pct_x10(delta_ticks: u64, elapsed_ticks: u64) -> u16 {
    if elapsed_ticks == 0 {
        return 0;
    }
    u16::try_from((delta_ticks.saturating_mul(1000) / elapsed_ticks).min(1000)).unwrap_or(1000)
}

/// The task table: supervisor services first (the always-resident
/// cooperative tasks), then live EL0 processes with their memory
/// accounting.  Column layout mirrors htop's `PID S CPU% RES MEM% TIME+
/// COMMAND` as closely as the kernel's accounting allows — per-service
/// CPU% comes from the scheduler dispatch ledger, per-service MEM from the
/// allocator owner ledger (both 2026-10-24); EL0 processes have no CPU
/// accounting (they rarely exist) and keep `-`, RESTARTS takes the TIME+
/// slot for services and stays `-` for processes.
pub fn render_task_table(
    services: &[ServiceRow],
    procs: &[ProcRow],
    mem_total: u64,
    out: &mut String,
) {
    let _ = writeln!(out, "   ID STATE    CPU%   MEM      MEM% RESTARTS COMMAND");
    for (i, s) in services.iter().enumerate() {
        let mem_pct = u8::try_from(
            s.mem_bytes
                .saturating_mul(100)
                .checked_div(mem_total)
                .map_or(0, |v| v.min(100)),
        )
        .unwrap_or(100);
        let _ = writeln!(
            out,
            "{:>4} {:<8} {:>4}.{}% {:>8} {:>4}% {:>8} {}",
            i,
            s.state,
            s.cpu_pct_x10 / 10,
            s.cpu_pct_x10 % 10,
            human_bytes(s.mem_bytes),
            mem_pct,
            s.restarts,
            s.name
        );
    }
    for p in procs {
        let mem_pct = u8::try_from(
            p.mem_used
                .saturating_mul(100)
                .checked_div(mem_total)
                .map_or(0, |v| v.min(100)),
        )
        .unwrap_or(100);
        let mut cmd = String::new();
        for &b in p.app_id.iter().take(p.app_id_len.min(32)) {
            if (0x20..0x7f).contains(&b) {
                cmd.push(b as char);
            }
        }
        if cmd.is_empty() {
            let _ = write!(cmd, "pid-{}", p.pid);
        }
        let _ = writeln!(
            out,
            "{:>4} {:<8} {:>6} {:>8} {:>4}% {:>8} {}",
            p.pid,
            p.state,
            "-",
            human_bytes(p.mem_used),
            mem_pct,
            "-",
            cmd
        );
    }
}

/// One slice of the htop CPU-split line: a label and its recent-interval
/// share in tenths of a percent (same `cpu_pct_x10` convention as the
/// per-service CPU% column).
pub struct CpuSplitPart<'a> {
    pub name: &'a str,
    pub pct_x10: u16,
}

/// `CPU split: services 1.7% + usb 0.4% + … + other/irq 5.3% ≈ bar 8% (excl. cli 24.5%)`
///
/// Closes the "bar says 32 % but the rows sum to 2 %" gap (board console,
/// 2026-10-27): the header bar is the whole busy window of every scheduler
/// loop while the task table only attributes dispatched service-task bodies,
/// so this line itemises the remaining busy phases (cli/usb/agent/sched
/// overhead/proc/power from the metrics phase ledger; cli moved out of the
/// bar 2026-11-02, see `excluded` below).  `other/irq` is the
/// residual — bar minus every named part, clamped at 0 — i.e. loop overhead
/// and interrupt latency nobody claimed.  All parts use the same interval
/// denominator as the rows, so the sum tracks the bar up to denominator
/// drift (rows divide by wall-clock elapsed, the bar by busy+idle cycles).
///
/// `excluded` lists phases the bar does not count (the CLI phase, see
/// [`busy_idle_excluding_cli`]).  They print after the bar and stay out of the
/// sum, so foreground work is still visible without eating the residual.
pub fn render_cpu_split(
    bar_pct: u8,
    parts: &[CpuSplitPart],
    excluded: &[CpuSplitPart],
    out: &mut String,
) {
    let bar_x10 = u32::from(bar_pct.min(100)) * 10;
    let mut sum_x10 = 0u32;
    let mut line = String::new();
    line.push_str("CPU split:");
    for part in parts {
        sum_x10 = sum_x10.saturating_add(u32::from(part.pct_x10));
        let _ = write!(
            line,
            " {} {}.{}% +",
            part.name,
            part.pct_x10 / 10,
            part.pct_x10 % 10
        );
    }
    let other_x10 = bar_x10.saturating_sub(sum_x10);
    // Trim the trailing " +" of the last part.
    if !parts.is_empty() {
        line.truncate(line.len() - 2);
    }
    let _ = write!(
        out,
        "{line} + other/irq {}.{}% ≈ bar {}%",
        other_x10 / 10,
        other_x10 % 10,
        bar_pct.min(100)
    );
    for part in excluded {
        let _ = write!(
            out,
            " (excl. {} {}.{}%)",
            part.name,
            part.pct_x10 / 10,
            part.pct_x10 % 10
        );
    }
    out.push('\n');
}
