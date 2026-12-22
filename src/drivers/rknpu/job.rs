//! RKNPU2 job submit + wait.
//!
//! Port of `rknpu_job_subcore_commit_pc` from
//! `rockchip-linux/kernel develop-6.6 drivers/rknpu/rknpu_job.c`
//! (GPL-2.0).  Programs the outer PC registers with the regcmd
//! buffer's PA + geometry, kicks `PC_OP_EN`, and waits for the
//! completion IRQ.
//!
//! The exact register-write sequence is identical to the GPL source
//! (rk3588 config: `pc_data_amount_scale=2`, `pc_task_number_bits=12`,
//! `num_irqs=3` → per-core 0xe `S_POINTER` preamble):
//!
//! ```text
//!   0x1004 / 0x3004  ← 0xe   (per-core S_POINTER preamble, core 0)
//!   PC_DATA_ADDR     ← regcmd PA
//!   PC_DATA_AMOUNT   ← (regcfg_amount + 4 + 2 − 1) / 2 − 1
//!   INT_MASK         ← 0x300 (DPU-done pair — the task's int_mask)
//!   INT_CLEAR        ← 0x1ffff
//!   PC_TASK_CONTROL  ← (0x7 << 12) | task_number  (0x6 | pp_en=1, mtx512 PINGPONG)
//!   PC_DMA_BASE_ADDR ← 0     (mtx512 task_base_addr=0; regcmd bakes absolute PAs)
//!   PC_OP_EN         ← 1
//!   PC_OP_EN         ← 0     (strobe — kicks execution)
//! ```
//!
//! There is deliberately NO alternate/"legacy" sequence and NO
//! raw-status retry heuristic.  An earlier revision resubmitted with a
//! scale=1 `PC_DATA_AMOUNT` (the rk356x formula — malformed on rk3588)
//! whenever `INT_RAW_STATUS` carried bits it misread as faults; those
//! bits are per-unit done pairs (see `regs.rs`), so every healthy job
//! triggered a malformed resubmit whose late completion leaked stale
//! done bits into the next command's wait window — the exact
//! "completed=1 but out0=0, done pending in a later regdump" symptom.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use super::{irq, regs};
use crate::kernel::memory;

const MAX_RKNPU_CORES: usize = 3;

/// Cached per-core NPU power-island mask (bit per core; see
/// `cru_rk3588::power_on_pd_npu_mask`).  `0xFF` is the "not yet queried"
/// sentinel — a real mask only ever sets bits 0..=2.
static NPU_CORE_POWER_MASK: AtomicU8 = AtomicU8::new(0xFF);

/// Power up the NPU tree once and cache which cores' islands actually came up.
///
/// Cores 1 and 2 live in the separate `PD_NPU1` / `PD_NPU2` power islands.  An MMIO
/// access to an *unpowered* island does not bus-error: it stalls the AXI fabric
/// and wedges the CPU forever, beneath every deadline poll in this file.  So the
/// grouped-submit path MUST confirm a core's island is up *before* touching its
/// registers.  The result is cached because the PMU bring-up sequence is slow
/// (~ms per domain) and idempotent.
fn npu_core_power_mask() -> u8 {
    let cached = NPU_CORE_POWER_MASK.load(Ordering::Acquire);
    if cached != 0xFF {
        return cached;
    }
    let mask = power_on_npu_and_report();
    NPU_CORE_POWER_MASK.store(mask, Ordering::Release);
    mask
}

/// Bring up the NPU power tree and report the per-core availability mask.
///
/// Only real-silicon (`soc-rk3588`) builds have power islands; on every
/// other target (QEMU / stub, no default features) there are no islands to
/// stall on, so all cores are reported available and dispatch keeps its
/// original ungated behavior.  2026-10-28: gated on soc-rk3588 alone — the
/// display-native-rk3588* features no longer imply real silicon
/// (test-vga-cli-rk3588 boots display-native-rk3588 on QEMU virt, where the
/// PMU write at 0xFD8D8204 is a fatal synchronous external abort).
#[cfg(feature = "soc-rk3588")]
fn power_on_npu_and_report() -> u8 {
    crate::drivers::cru_rk3588::power_on_pd_npu_mask()
}

#[cfg(not(feature = "soc-rk3588"))]
fn power_on_npu_and_report() -> u8 {
    0b111
}

/// Bring the NPU power tree up at BOOT and report the per-core mask.
///
/// `npu_core_power_mask` is lazy: without this, the PMU bring-up (~ms per
/// island) is paid inside the first grouped submit, which is the LLM's first
/// matvec of the boot.  Priming here moves that off the inference path and,
/// more usefully, makes the per-core result observable at boot instead of
/// only after something has already gone wrong -- cores 1 and 2 live in the
/// separate `PD_NPU1` / `PD_NPU2` islands and an unpowered island does not
/// bus-error, it returns zeros or stalls the AXI fabric.
///
/// Idempotent: the mask is cached, so the first grouped submit reuses this
/// result rather than repeating the sequence.
pub fn prime_core_power() -> u8 {
    npu_core_power_mask()
}

/// The cached power mask WITHOUT triggering the PMU bring-up: 0 while it has
/// never been queried.  The IOMMU prepare path uses this so it never adds a
/// power-on side effect to a submit, and treats "unknown" as "unpowered"
/// (no bank MMIO) — see `isolation::prepare_core`.
fn cached_core_power_mask() -> u8 {
    let m = NPU_CORE_POWER_MASK.load(Ordering::Acquire);
    if m == 0xFF {
        0
    } else {
        m
    }
}

/// Per-core dispatch telemetry so `npu status` can prove which physical cores
/// actually ran jobs (grouped 3-core dispatch vs. everything landing on core 0).
static CORE_SUBMITS: [AtomicU32; MAX_RKNPU_CORES] =
    [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];
static CORE_COMPLETES: [AtomicU32; MAX_RKNPU_CORES] =
    [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];
static CORE_BUSY_TICKS: [AtomicU64; MAX_RKNPU_CORES] =
    [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

/// Sum of strobe-to-done WALL time over every completed submit since boot
/// (2026-11-17, decode-speed plan phase 0, experiment E7).  Unlike
/// `CORE_BUSY_TICKS` a grouped 3-core submit adds its wall time ONCE (the
/// slowest core), so `dispatch wall - this` is the fixed per-dispatch cost:
/// activation quantisation, DMA sync, regcmd copy, IOMMU prepare, output
/// copy.  Read-only telemetry; `npu::record_npu_shape_dispatch` attributes
/// the delta to the shape that just finished.
static DEVICE_WAIT_TICKS: AtomicU64 = AtomicU64::new(0);

fn record_device_wait(ticks: u64) {
    DEVICE_WAIT_TICKS.fetch_add(ticks, Ordering::Relaxed);
}

/// Raw counter ticks; see [`DEVICE_WAIT_TICKS`].
pub fn device_wait_ticks_total() -> u64 {
    DEVICE_WAIT_TICKS.load(Ordering::Relaxed)
}

/// Where a three-core group submit spends its time outside the device
/// (2026-12-19, decode at 18.5 tok/s with ~13 us of fixed cost per NPU call
/// and ~113 calls per token; board `npu status` named the total but not its
/// parts).  Raw counter ticks per phase: 0 = claim + IOMMU prepare, 1 =
/// register programming + strobe, 2 = wait for completion, 3 = IOMMU check
/// after the job.  Read-only telemetry, four counter reads per submit.
static GROUP_PHASE_TICKS: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
static GROUP_PHASE_CALLS: AtomicU64 = AtomicU64::new(0);

/// `(ticks per phase, group submits)`; see [`GROUP_PHASE_TICKS`].
pub fn group_phase_totals() -> ([u64; 4], u64) {
    (
        [
            GROUP_PHASE_TICKS[0].load(Ordering::Relaxed),
            GROUP_PHASE_TICKS[1].load(Ordering::Relaxed),
            GROUP_PHASE_TICKS[2].load(Ordering::Relaxed),
            GROUP_PHASE_TICKS[3].load(Ordering::Relaxed),
        ],
        GROUP_PHASE_CALLS.load(Ordering::Relaxed),
    )
}

/// Last program handed to each core (2026-12-17, Orange Pi 5 Plus fault
/// triage): regcmd IOVA in the high half, byte length in the low half.  Read
/// only by the IOMMU fault report (`isolation::service_faults` via
/// `fault_ctx`), so a quarantine names what pointed at the faulting page
/// instead of only its address.  One relaxed store per program.
static LAST_PROGRAM: [AtomicU64; MAX_RKNPU_CORES] =
    [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

fn record_program(core: usize, regcmd_pa: u32, len: usize) {
    if core < MAX_RKNPU_CORES {
        let len = u32::try_from(len).unwrap_or(u32::MAX);
        LAST_PROGRAM[core].store(
            (u64::from(regcmd_pa) << 32) | u64::from(len),
            Ordering::Relaxed,
        );
    }
}

/// `(regcmd IOVA, byte length)` of the last program `core` was given, if any.
#[must_use]
pub fn last_program(core: usize) -> Option<(u32, u32)> {
    let v = LAST_PROGRAM.get(core)?.load(Ordering::Relaxed);
    if v == 0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    Some(((v >> 32) as u32, v as u32))
}

fn record_core_submit(core: usize) {
    if core < MAX_RKNPU_CORES {
        CORE_SUBMITS[core].fetch_add(1, Ordering::Relaxed);
    }
}

fn record_core_complete(core: usize, ticks: u64) {
    if core < MAX_RKNPU_CORES {
        CORE_COMPLETES[core].fetch_add(1, Ordering::Relaxed);
        CORE_BUSY_TICKS[core].fetch_add(ticks, Ordering::Relaxed);
    }
}

/// (submits, completes, `busy_us`) per physical core since boot.  `busy_us` is the
/// strobe→DPU-done wall time; on grouped submits it overlaps across cores, so
/// roughly equal values on cores 0/1/2 mean the 3-core fan-out is live.
pub fn core_dispatch_stats() -> [(u32, u32, u64); MAX_RKNPU_CORES] {
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let mut out = [(0u32, 0u32, 0u64); MAX_RKNPU_CORES];
    for (core, slot) in out.iter_mut().enumerate() {
        let ticks = CORE_BUSY_TICKS[core].load(Ordering::Relaxed);
        *slot = (
            CORE_SUBMITS[core].load(Ordering::Relaxed),
            CORE_COMPLETES[core].load(Ordering::Relaxed),
            ticks.saturating_mul(1_000_000) / freq,
        );
    }
    out
}

/// Per-core "this core is mid-submission" lock. Cooperative — callers that
/// lose the race return Err and the LLM matvec path falls back to CPU SDOT for
/// that one matvec.
static MAILBOX_BUSY: [AtomicBool; MAX_RKNPU_CORES] = [
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
];

/// Bitmask of NPU IOMMU banks whose paging was found enabled + bypassed on
/// the most recent submit (0 = healthy cold bypass all along).
pub static LAST_MMU_PAGING_MASK: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);

/// Per-core bitmask of IOMMU banks whose bypass (`DISABLE_STALL` +
/// `DISABLE_PAGING`) has already been forced THIS BOOT (2026-08-21).  The
/// force sequence was historically repeated on EVERY submit (2 banks × 2
/// MMIO writes × up to 3 cores per matvec) because a board that reports
/// paging-off can still carry a sticky stall state that silently blocks
/// NPU DMA.  That insurance only needs to run once per bank per boot: the
/// `PD_NPU` islands are powered up exactly once (`npu_core_power_mask` caches
/// the mask; nothing in the tree re-gates them per dispatch), and the
/// per-matvec soft reset (`cru_rk3588::pulse_npu_reset*`) pulses only the
/// six rknpu core resets (`srst_a/h` 0-2) — the IOMMU banks at
/// `0xFDAB_9000`/… are ASSUMED to be a separate block with their own DT reset
/// line, so the bypass state survives.  That assumption is UNVERIFIED on
/// silicon (2026-11-01 IOMMU review): it is a board-checklist item (read
/// `STATUS/DTE_ADDR` on every bank after a per-matvec reset); under isolation
/// `rknpu::isolation`'s all-bank state-loss guard re-arms and reports it if it
/// is wrong.  The status register is still READ every submit:
/// if paging is ever observed re-enabled (unexpected state loss), the full
/// force re-runs for that bank, so the stale-state protection degrades to
/// the old unconditional behavior exactly when it is needed.
static MMU_BYPASS_FORCED: [AtomicU32; MAX_RKNPU_CORES] =
    [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];

/// Historical telemetry: 1 when the most recent submit used the (removed)
/// legacy retry path.  The legacy sequence is gone, so this is now always
/// 0 — kept so the CLI's `legacy_retry=` field keeps printing (a non-zero
/// value in a report means the build predates the retry removal).
pub static LAST_SUBMIT_USED_LEGACY: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);

pub struct CoreSubmitJob<'a> {
    pub core: usize,
    pub base: usize,
    pub regcmd: &'a [u8],
    pub regcmd_pa: u32,
    pub input_pa: u32,
}

struct ClaimedCores {
    claimed: [bool; MAX_RKNPU_CORES],
}

impl Drop for ClaimedCores {
    fn drop(&mut self) {
        for (core, item) in MAILBOX_BUSY.iter().enumerate().take(MAX_RKNPU_CORES) {
            if self.claimed[core] {
                (*item).store(false, Ordering::Release);
            }
        }
    }
}

pub(crate) fn core_index_for_base(base: usize) -> Option<usize> {
    memory::RK3588_NPU_CORE_BASES
        .iter()
        .position(|&core_base| core_base == base)
}

fn force_mmu_bypass_for_core(core: usize) {
    let mut mask = 0u32;
    if core >= memory::RK3588_NPU_CORE_MMU_BANKS.len() {
        LAST_MMU_PAGING_MASK.store(0, Ordering::Relaxed);
        return;
    }
    let mut forced = MMU_BYPASS_FORCED[core].load(Ordering::Relaxed);
    for (i, &bank) in memory::RK3588_NPU_CORE_MMU_BANKS[core].iter().enumerate() {
        if bank == 0 {
            continue;
        }
        // SAFETY: identity-mapped MMIO of the NPU IOMMU control bank.
        unsafe {
            let status = ((bank + 0x04) as *const u32).read_volatile();
            if status & 0x1 != 0 {
                mask |= 1 << i;
            }
            // Some boards report paging-off but still carry a sticky stall
            // state, so the bypass force must run at least once per bank per
            // boot or stale MMU state can block DMA silently.  Beyond that
            // first force the writes are skipped while the bank keeps
            // reading paging-off (2026-08-21): no power re-gating or IOMMU
            // reset exists on the dispatch path to undo them (see
            // `MMU_BYPASS_FORCED`), and skipping saves 2 banks × 2 MMIO
            // writes × up to 3 cores on every matvec submit.  A bank that
            // EVER reads paging-on again re-takes the full force below, so
            // genuine state loss is still corrected on the very next submit.
            if status & 0x1 != 0 || forced & (1 << i) == 0 {
                ((bank + 0x08) as *mut u32).write_volatile(3); // DISABLE_STALL
                ((bank + 0x08) as *mut u32).write_volatile(1); // DISABLE_PAGING
                forced |= 1 << i;
            }
        }
    }
    MMU_BYPASS_FORCED[core].store(forced, Ordering::Relaxed);
    LAST_MMU_PAGING_MASK.store(mask, Ordering::Relaxed);
}

/// Put `core`'s IOMMU in the state the isolation policy wants before a job
/// is programmed (2026-11-01, replaces the unconditional
/// `force_mmu_bypass_for_core` at every submit; UCF SBX-002).  On RK3588 with
/// the `iommu` feature this enables paging through the shared NPU domain
/// (`rknpu::isolation`) — probe, then enable, only on a core whose power
/// island is confirmed up; on probe/enable failure, on QEMU / non-RK3588,
/// with `NEXUSAI_IOMMU=0` or after `iommu off` it runs the old bypass force
/// unchanged.  `Err` = the NPU is quarantined after an IOMMU fault: the
/// caller must not program the core (CPU fallback).  Must be called with the
/// core claimed: switching translation under a running job is never done.
pub fn iommu_prepare_core(core: usize) -> Result<(), ()> {
    match super::isolation::prepare_core(core, cached_core_power_mask()) {
        super::isolation::Prepared::Isolated => Ok(()),
        super::isolation::Prepared::Bypass => {
            force_mmu_bypass_for_core(core);
            Ok(())
        }
        super::isolation::Prepared::Quarantined => Err(()),
    }
}

fn claim_cores(jobs: &[CoreSubmitJob<'_>]) -> Result<ClaimedCores, ()> {
    let mut claims = ClaimedCores {
        claimed: [false; MAX_RKNPU_CORES],
    };
    for job in jobs {
        if job.core >= MAX_RKNPU_CORES || job.regcmd.is_empty() {
            return Err(());
        }
        if claims.claimed[job.core] {
            return Err(());
        }
        if MAILBOX_BUSY[job.core]
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(());
        }
        claims.claimed[job.core] = true;
    }
    Ok(claims)
}

pub fn pc_data_amount(regcmd: &[u8]) -> u32 {
    let pc_data_amount_scale: u32 = 2;
    let regcfg_amount: u32 = ((regcmd.len() / 8) as u32).saturating_sub(8);
    (regcfg_amount + regs::PC_DATA_EXTRA_AMOUNT).div_ceil(pc_data_amount_scale) - 1
}

pub fn pc_core_enable_value(core: usize) -> Option<u32> {
    if core >= MAX_RKNPU_CORES {
        return None;
    }
    Some(regs::PC_CORE_ENABLE_VAL | ((core as u32) << 28))
}

unsafe fn program_core(core: usize, base: usize, regcmd: &[u8], regcmd_pa: u32) {
    record_program(core, regcmd_pa, regcmd.len());
    let task_number: u32 = 1;
    let task_pp_en: u32 = 1;
    let pc_task_control = ((0x6 | task_pp_en) << regs::PC_TASK_NUMBER_BITS) | task_number;
    let core_enable = pc_core_enable_value(core).unwrap_or(regs::PC_CORE_ENABLE_VAL);
    // Safety: base is the claimed NPU core's MMIO window (claim_cores above); write32/read offsets are RKNPU TRM PC/INT registers.
    unsafe {
        write32(base + regs::PC_CORE_ENABLE0, core_enable);
        write32(base + regs::PC_CORE_ENABLE1, core_enable);
        write32(base + regs::PC_DATA_ADDR, regcmd_pa);
        write32(base + regs::PC_DATA_AMOUNT, pc_data_amount(regcmd));
        write32(base + regs::INT_MASK, regs::DPU_DONE_MASK);
        write32(base + regs::INT_CLEAR, regs::INT_CLEAR_ALL);
        write32(base + regs::PC_TASK_CONTROL, pc_task_control);
        write32(base + regs::PC_DMA_BASE_ADDR, 0);
    }
}

/// Like `program_core` but for a MULTI-TASK program: sets `PC_TASK_CONTROL`'s
/// task count to `task_number` so the PC unit iterates that many independent
/// tasks from the concatenated regcmd in ONE strobe. `PC_DATA_AMOUNT` is the
/// same whole-buffer `pc_data_amount(regcmd)` as the single-task path — board-
/// proven (`npu int4-native-nstrobe-probe`, 2026-07-20: `task_number=2`,
/// `amount=pc_data_amount(whole)` runs both tiles correctly; `task_number=1`
/// runs only the first). Used to batch independent int4 N-tiles.
unsafe fn program_core_multitask(
    core: usize,
    base: usize,
    regcmd: &[u8],
    regcmd_pa: u32,
    task_number: u32,
) {
    record_program(core, regcmd_pa, regcmd.len());
    let task_pp_en: u32 = 1;
    let pc_task_control = ((0x6 | task_pp_en) << regs::PC_TASK_NUMBER_BITS) | task_number;
    let core_enable = pc_core_enable_value(core).unwrap_or(regs::PC_CORE_ENABLE_VAL);
    // Safety: base is the claimed NPU core's MMIO window (claim_cores above); write32/read offsets are RKNPU TRM PC/INT registers.
    unsafe {
        write32(base + regs::PC_CORE_ENABLE0, core_enable);
        write32(base + regs::PC_CORE_ENABLE1, core_enable);
        write32(base + regs::PC_DATA_ADDR, regcmd_pa);
        write32(base + regs::PC_DATA_AMOUNT, pc_data_amount(regcmd));
        write32(base + regs::INT_MASK, regs::DPU_DONE_MASK);
        write32(base + regs::INT_CLEAR, regs::INT_CLEAR_ALL);
        write32(base + regs::PC_TASK_CONTROL, pc_task_control);
        write32(base + regs::PC_DMA_BASE_ADDR, 0);
    }
}

/// Adaptive IRQ-vs-poll bookkeeping for `wait_done_irq_first` (2026-08-21).
/// Counts which side observed each single-core completion: the ISR latch
/// (IRQ line live) or the CPU-side masked-status poll (IRQ line silent).
/// A board whose NPU IRQ line never actually fires (the GIC route for
/// `npu::NPU_IRQ_ID` has never been proven against real interrupt traffic)
/// would otherwise pay up to one timer tick (5 ms at core-0's 200 Hz) of
/// completion-detection latency per matvec on EVERY matvec — so after
/// `IRQ_DEAD_LINE_POLL_WINS` poll-wins with ZERO latch-wins the wait path
/// reverts permanently (per boot) to the original busy `irq::poll_completion`,
/// restoring microsecond detection on dead-line boards.  A single latch-win
/// arms the IRQ path for good.
static IRQ_LATCH_WINS: AtomicU32 = AtomicU32::new(0);
static IRQ_POLL_WINS: AtomicU32 = AtomicU32::new(0);

/// Runtime opt-in for the IRQ-hybrid wait, DEFAULT OFF (board regression
/// 2026-08-21): on the Orange Pi 5B the completion wake does not reach the
/// WFE-parked core promptly — every submit's detection gained a uniform
/// ~1.1 ms (6144x2048 matvec 861 µs → 1958 µs vs the 2026-07-11 baseline,
/// decode 108 → 228 ms/tok, `npu status` shape table), the signature of WFE
/// waking on a ~kHz system event (timer/console task) instead of the ISR's
/// SEV.  The `npu::NPU_IRQ_ID` GIC route has never been proven against real
/// interrupt traffic, so the proven busy-poll stays the default and the
/// hybrid is enabled only for board experiments via `npu irq on`.  Note the
/// adaptive dead-line gate below can never disengage the hybrid on the
/// GROUPED path anyway: `poll_group_completion` never increments
/// `IRQ_POLL_WINS` (only the single-core path does), so on a dead-line board
/// running mostly grouped dispatches the hybrid would persist with
/// tick-quantized detection — the second reason the default is off.
static IRQ_WAIT_OPT_IN: AtomicBool = AtomicBool::new(false);

/// Poll-wins tolerated before declaring the NPU IRQ line dead for this boot.
/// On a live-IRQ board the first real matvec completion arrives via the
/// latch, so 8 is unreachable there; on a dead-line board it caps the cost of
/// discovery at 8 slightly-late completions per boot.
const IRQ_DEAD_LINE_POLL_WINS: u32 = 8;

/// Enable/disable the IRQ-hybrid completion wait (`npu irq on|off`).  Takes
/// effect on the next submit; the adaptive dead-line gate above still
/// applies while enabled.
pub fn set_irq_wait_opt_in(enabled: bool) {
    IRQ_WAIT_OPT_IN.store(enabled, Ordering::Relaxed);
}

/// Raw opt-in state, independent of the adaptive gate — for `npu status`.
pub fn irq_wait_opt_in() -> bool {
    IRQ_WAIT_OPT_IN.load(Ordering::Relaxed)
}

/// (`latch_wins`, `poll_wins`) for `npu status`: distinguishes a live IRQ line
/// (latch wins) from a dead one (poll wins) during `npu irq on` experiments.
pub fn irq_wait_counters() -> (u32, u32) {
    (
        IRQ_LATCH_WINS.load(Ordering::Relaxed),
        IRQ_POLL_WINS.load(Ordering::Relaxed),
    )
}

#[inline]
fn irq_wait_enabled() -> bool {
    IRQ_WAIT_OPT_IN.load(Ordering::Relaxed)
        && (IRQ_LATCH_WINS.load(Ordering::Relaxed) > 0
            || IRQ_POLL_WINS.load(Ordering::Relaxed) < IRQ_DEAD_LINE_POLL_WINS)
}

/// IRQ-first completion wait for single-core submits (2026-08-21), replacing
/// the pure busy-spin on `INT_STATUS`.  Real matvecs run 5–180 ms at 594 MHz;
/// spinning the dispatching core on an MMIO read for that whole window burns
/// CPU (and AXI bandwidth) that the scheduler's other work — camera, FHIR,
/// GUI, agent runtime — could use.  Each round consumes the ISR latch via
/// `irq::wait_completion(1)` (one latch check, then one WFE park on miss),
/// then re-checks the MASKED status directly.  The WFE parks the core until
/// the NPU IRQ's SEV (`isr_handle`), any other event, or the next timer
/// tick; a dead NPU line therefore degrades to poll-once-per-tick, not to a
/// hang — this assumes the dispatch context runs with IRQs unmasked, which
/// every LLM/CLI dispatch route does (the 2026-07-10 reset-settle incident
/// is why this assumption is written down rather than left implicit).
///
/// The completion contract is UNCHANGED from `irq::poll_completion`
/// (irq.rs's masked-status comment): only the 0x300 DPU-done group counts —
/// never raw per-unit pairs (the past all-zero-output bug class).  The latch
/// branch tests `raw & DPU_DONE_MASK` on the ISR's snapshot: `program_core*`
/// writes `INT_MASK = DPU_DONE_MASK` before the strobe, so the masked
/// `INT_STATUS` at ISR time IS `raw & DPU_DONE_MASK` — the same acceptance
/// predicate, read from the snapshot because the ISR's `INT_CLEAR` ACK also
/// deasserts `INT_STATUS`.  The two ACK styles cannot lose a completion: the
/// ISR's raw write-back and this path's `INT_CLEAR_ALL` are both idempotent
/// level clears of the same register, the latch is re-armed per submit by
/// `arm_completion_wait` before the strobe, and WFE's event register makes
/// the ISR's SEV unmissable even when it lands between the latch check and
/// the WFE.  Falls back to the unchanged `irq::poll_completion` when the
/// adaptive gate above has proven the IRQ line dead, and for any base that
/// is not core 0 (the ISR only ever reads `RK3588_NPU_MMIO_BASE`).
///
/// The 3 s wall-clock deadline and timeout telemetry mirror
/// `irq::poll_completion` exactly; on timeout interrupt state is left
/// untouched for `npu regdump` — the next submit's `INT_CLEAR_ALL` + reset
/// pulse starts clean.
fn wait_done_irq_first(base: usize) -> Result<u32, ()> {
    const POLL_BUDGET: usize = 2_000_000;
    // The WFE path below parks the core until an event, an SEV, or an
    // interrupt. With IRQs MASKED none of those can arrive: the park is
    // permanent and the 3 s deadline further down is never evaluated,
    // because the core never leaves the WFE to check it. The doc comment
    // above records this as an assumption ("assumes the dispatch context
    // runs with IRQs unmasked, which every LLM/CLI dispatch route does") —
    // true when it was written, but the boot model auto-load added a new
    // dispatch route that is not one of those, and froze permanently at
    // "staging npu weight caches" (2026-09-22 board). Check the precondition
    // instead of assuming it; polling costs CPU, a hang costs the boot.
    if !irq_wait_enabled()
        || core_index_for_base(base) != Some(0)
        || !crate::arch::aarch64::irqs_unmasked()
    {
        return irq::poll_completion(base, POLL_BUDGET);
    }
    let deadline_ticks = crate::arch::aarch64::counter_frequency_hz().saturating_mul(3);
    let start = crate::arch::aarch64::counter_value();
    loop {
        if let Ok(raw) = irq::wait_completion(1) {
            if raw & regs::DPU_DONE_MASK != 0 {
                IRQ_LATCH_WINS.fetch_add(1, Ordering::Relaxed);
                return Ok(raw);
            }
            // IRQ latched without the DPU-done pair (stale/spurious) —
            // NOT a completion; keep waiting within the same deadline.
        } else {
            // No latch this wake: check the masked status directly —
            // covers IRQ-silent environments and the race where the CPU
            // observes DPU-done before the GIC delivers the IRQ.
            // SAFETY: NPU MMIO BAR; volatile read.
            let status =
                unsafe { core::ptr::read_volatile((base + regs::INT_STATUS) as *const u32) };
            if status & regs::DPU_DONE_MASK != 0 {
                // Capture raw cause bits BEFORE the ACK for telemetry.
                // SAFETY: NPU MMIO BAR; volatile read.
                let raw = unsafe {
                    core::ptr::read_volatile((base + regs::INT_RAW_STATUS) as *const u32)
                };
                irq::record_raw_status(raw);
                // SAFETY: NPU MMIO BAR; volatile write.  INT_CLEAR_ALL is
                // safe to race with the ISR's per-bit write-back: both
                // are idempotent level clears of the same register.
                unsafe {
                    write32(base + regs::INT_CLEAR, regs::INT_CLEAR_ALL);
                }
                IRQ_POLL_WINS.fetch_add(1, Ordering::Relaxed);
                return Ok(status);
            }
        }
        if crate::arch::aarch64::counter_value().wrapping_sub(start) > deadline_ticks {
            break;
        }
    }
    // Timeout: same telemetry policy as `poll_completion` — latch the raw
    // snapshot for `npu regdump`, deliberately leave interrupt state
    // untouched.
    // SAFETY: NPU MMIO BAR; volatile read.
    let raw = unsafe { core::ptr::read_volatile((base + regs::INT_RAW_STATUS) as *const u32) };
    irq::record_raw_status(raw);
    Err(())
}

/// Submit a MULTI-TASK concatenated regcmd (`task_number` independent tasks) to
/// one core and wait on the production IRQ/poll path — the fast sibling of
/// `submit_and_wait` for batched independent tasks (e.g. int4 N-tiles). Each
/// task must write its own output; there is no cross-task accumulation.
pub fn submit_multitask_and_wait(
    base: usize,
    regcmd: &[u8],
    regcmd_pa: u32,
    task_number: u32,
    max_wait_iters: usize,
) -> Result<u32, ()> {
    if regcmd.is_empty() || task_number == 0 {
        return Err(());
    }
    let core = core_index_for_base(base).unwrap_or(0);
    let _claim = claim_cores(&[CoreSubmitJob {
        core,
        base,
        regcmd,
        regcmd_pa,
        input_pa: 0,
    }])?;
    let _ = max_wait_iters;
    LAST_SUBMIT_USED_LEGACY.store(0, Ordering::Relaxed);
    iommu_prepare_core(core)?;
    record_core_submit(core);
    irq::arm_completion_wait();
    let start = crate::arch::aarch64::counter_value();
    // Safety: program_core_multitask/strobe_core program the claimed core's registers (claim + MMIO contract above).
    unsafe {
        program_core_multitask(core, base, regcmd, regcmd_pa, task_number);
        strobe_core(base);
    }
    let result = wait_done_irq_first(base);
    if result.is_ok() {
        let waited = crate::arch::aarch64::counter_value().wrapping_sub(start);
        record_core_complete(core, waited);
        record_device_wait(waited);
    }
    iommu_check_after_job(result)
}

/// IOMMU fault poll after every job wait (2026-11-01 review ruling: the
/// fault SPI is shared with the core's job-done line, so faults are polled,
/// not taken as interrupts — see `rknpu::isolation`).  A faulting master
/// stalls its job, so the 3 s timeout always reaches this check.  If the NPU
/// is quarantined the job's output is untrusted: an `Ok` becomes `Err`
/// (every caller already treats `Err` as CPU fallback).
fn iommu_check_after_job<T>(result: Result<T, ()>) -> Result<T, ()> {
    if super::isolation::after_job() {
        return Err(());
    }
    result
}

unsafe fn strobe_core(base: usize) {
    // Safety: base is the claimed NPU core's MMIO window; PC_OP_EN is the
    // TRM task-start register (write 1 then 0 to kick).
    unsafe {
        write32(base + regs::PC_OP_EN, 0x1);
        write32(base + regs::PC_OP_EN, 0x0);
    }
}

fn poll_group_completion(jobs: &[CoreSubmitJob<'_>], max_iters: usize) -> Result<(), ()> {
    let mut done = [false; MAX_RKNPU_CORES];
    // Match the single-core wait contract: use a wall-clock deadline, not a
    // raw spin budget.  A secondary core that never asserts DPU-done must
    // return to the caller so the INT8 dispatcher can rearm reset and fall
    // back to the proven sequential path.
    let deadline_ticks = crate::arch::aarch64::counter_frequency_hz().saturating_mul(3);
    let start = crate::arch::aarch64::counter_value();
    let _ = max_iters; // kept for API symmetry with `irq::poll_completion`

    // IRQ-hybrid wait (2026-08-21): between masked-status rounds, park in WFE
    // instead of `spin_loop` so a 3-core fan-out doesn't busy-spin the
    // dispatching core for the whole 5–180 ms matvec window.  The ISR only
    // ever reads CORE 0's base (`npu::handle_mmio_irq`), so a latched
    // completion whose snapshot carries the 0x300 DPU-done pair marks ONLY
    // core 0 done — cores 1/2 are still detected by the per-core poll below
    // (their IRQ lines are not wired).  The masked-status acceptance contract
    // is unchanged; the ISR's INT_CLEAR ACK and this loop's INT_CLEAR_ALL are
    // both idempotent level clears and cannot lose a completion (see
    // `wait_done_irq_first` for the full race analysis — this also FIXES the
    // latent race where the pre-hybrid loop could miss core 0's done bits
    // entirely when the ISR ACKed them first, spinning to the deadline and
    // needlessly disabling 3-core for the boot).  A proven-dead IRQ line
    // (`irq_wait_enabled`) reverts to the original pure spin.
    // Same WFE precondition as the single-core wait: with IRQs masked a WFE
    // park has no wake source and this deadline loop never gets to run
    // again. Fall back to the pure spin rather than hanging.
    let irq_hybrid = irq_wait_enabled() && crate::arch::aarch64::irqs_unmasked();
    loop {
        if crate::arch::aarch64::counter_value().wrapping_sub(start) > deadline_ticks {
            break;
        }
        if irq_hybrid {
            // One latch check + one WFE park per round (on miss), replacing
            // the old `spin_loop` pause.
            if let Ok(raw) = irq::wait_completion(1) {
                if raw & regs::DPU_DONE_MASK != 0 {
                    if let Some(job) = jobs.iter().find(|j| j.core == 0) {
                        if !done[job.core] {
                            done[job.core] = true;
                            record_core_complete(
                                job.core,
                                crate::arch::aarch64::counter_value().wrapping_sub(start),
                            );
                            IRQ_LATCH_WINS.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                // Latch without the DPU-done pair: stale/spurious — ignored;
                // the poll below still owns completion detection.
            }
        }
        let mut all_done = true;
        for job in jobs {
            if done[job.core] {
                continue;
            }
            // Safety: job.base is the claimed core's MMIO window; INT_STATUS is the TRM interrupt-status register.
            let status = unsafe { ((job.base + regs::INT_STATUS) as *const u32).read_volatile() };
            if status & regs::DPU_DONE_MASK != 0 {
                done[job.core] = true;
                record_core_complete(
                    job.core,
                    crate::arch::aarch64::counter_value().wrapping_sub(start),
                );
                // Safety: base is the claimed NPU core's MMIO window (claim_cores above); write32/read offsets are RKNPU TRM PC/INT registers.
                unsafe {
                    write32(job.base + regs::INT_CLEAR, regs::INT_CLEAR_ALL);
                }
            } else {
                all_done = false;
            }
        }
        if all_done {
            record_device_wait(crate::arch::aarch64::counter_value().wrapping_sub(start));
            return Ok(());
        }
        if !irq_hybrid {
            core::hint::spin_loop();
        }
    }
    for job in jobs {
        if !done[job.core] {
            // Safety: job.base is the claimed core's MMIO window; INT_RAW_STATUS is the TRM raw-IRQ register.
            let raw = unsafe { ((job.base + regs::INT_RAW_STATUS) as *const u32).read_volatile() };
            irq::record_raw_status(raw);
            break;
        }
    }
    Err(())
}

/// Submit a non-empty group of unique per-core jobs and wait until every job
/// reaches the masked DPU-done condition.
///
/// Each job names the target core explicitly via `CoreSubmitJob::core`; grouped
/// submission rejects duplicate/invalid cores and waits on the IRQ-hybrid
/// per-core completion loop (`poll_group_completion` — masked `INT_STATUS`
/// per core, ISR latch for core 0, WFE-parked between rounds).
pub fn submit_group_and_wait(jobs: &[CoreSubmitJob<'_>]) -> Result<(), ()> {
    const POLL_BUDGET: usize = 2_000_000;

    if jobs.is_empty() || jobs.len() > MAX_RKNPU_CORES {
        return Err(());
    }
    // Refuse to MMIO-touch any core whose power island is not confirmed up.
    // Touching an unpowered PD_NPU1/PD_NPU2 island stalls the AXI bus and wedges
    // the CPU forever (below the poll deadlines), so this MUST run before
    // `claim_cores`/`program_core` do any register access.  Returning Err lets
    // the caller fall back to the proven single-core sequential path.
    let t0 = crate::arch::aarch64::counter_value();
    let power_mask = npu_core_power_mask();
    for job in jobs {
        if power_mask & (1u8 << job.core) == 0 {
            return Err(());
        }
    }
    let _claims = claim_cores(jobs)?;
    LAST_SUBMIT_USED_LEGACY.store(0, Ordering::Relaxed);
    // IOMMU state for EVERY core before ANY core is programmed: a refusal
    // (quarantine) must not leave a partially programmed group behind.
    for job in jobs {
        iommu_prepare_core(job.core)?;
    }
    let t1 = crate::arch::aarch64::counter_value();
    for job in jobs {
        let _ = job.input_pa;
        record_core_submit(job.core);
        irq::arm_completion_wait();
        // Safety: program_core programs the claimed core's registers (claim_cores + TRM PC register contract).
        unsafe {
            program_core(job.core, job.base, job.regcmd, job.regcmd_pa);
        }
    }
    // Safety: strobe_core writes PC_OP_EN on the claimed cores' MMIO windows.
    unsafe {
        for job in jobs {
            strobe_core(job.base);
        }
    }
    let t2 = crate::arch::aarch64::counter_value();
    let waited = poll_group_completion(jobs, POLL_BUDGET);
    let t3 = crate::arch::aarch64::counter_value();
    let result = iommu_check_after_job(waited);
    let t4 = crate::arch::aarch64::counter_value();
    GROUP_PHASE_TICKS[0].fetch_add(t1.wrapping_sub(t0), Ordering::Relaxed);
    GROUP_PHASE_TICKS[1].fetch_add(t2.wrapping_sub(t1), Ordering::Relaxed);
    GROUP_PHASE_TICKS[2].fetch_add(t3.wrapping_sub(t2), Ordering::Relaxed);
    GROUP_PHASE_TICKS[3].fetch_add(t4.wrapping_sub(t3), Ordering::Relaxed);
    GROUP_PHASE_CALLS.fetch_add(1, Ordering::Relaxed);
    result
}

/// Submit a single pre-compiled regcmd to one RKNPU2 core and wait for
/// completion IRQ-first (`wait_done_irq_first` — WFE-parked, masked-status
/// contract, busy `poll_completion` as the proven fallback).
///
/// Known RK3588 core MMIO bases map to per-core mailbox/MMU state via
/// `core_index_for_base`; unrecognized bases keep the legacy core-0 bookkeeping
/// so existing arbitrary-base callers do not silently change behavior.
pub fn submit_and_wait(
    base: usize,
    regcmd: &[u8],
    regcmd_pa: u32,
    input_pa: u32,
    max_wait_iters: usize,
) -> Result<u32, ()> {
    let _ = input_pa;
    if regcmd.is_empty() {
        return Err(());
    }
    let core = core_index_for_base(base).unwrap_or(0);
    let _claim = claim_cores(&[CoreSubmitJob {
        core,
        base,
        regcmd,
        regcmd_pa,
        input_pa,
    }])?;

    let _ = max_wait_iters;
    LAST_SUBMIT_USED_LEGACY.store(0, Ordering::Relaxed);
    iommu_prepare_core(core)?;
    record_core_submit(core);
    irq::arm_completion_wait();
    let start = crate::arch::aarch64::counter_value();
    // Safety: program_core/strobe_core on the claimed core's MMIO window (TRM PC registers).
    unsafe {
        program_core(core, base, regcmd, regcmd_pa);
        strobe_core(base);
    }

    let result = wait_done_irq_first(base);
    if result.is_ok() {
        let waited = crate::arch::aarch64::counter_value().wrapping_sub(start);
        record_core_complete(core, waited);
        record_device_wait(waited);
    }
    iommu_check_after_job(result)
}

/// Diagnostic-only: submit an ALREADY-PATCHED regcmd with an EXPLICIT
/// `PC_DATA_AMOUNT` value (bypassing `pc_data_amount()`'s formula) and poll
/// for a short, fixed window. For reverse-engineering the correct
/// amount/length encoding against a REAL (librknnrt-compiled) captured
/// regcmd, which `pc_data_amount()` has never been validated against — that
/// formula was only ever confirmed correct for mtx512's own
/// open-source-generated single-task blobs (the working INT8 path). Not
/// part of any production dispatch path; used only by
/// `npu int4-native-amount-sweep`.
///
/// Returns `Ok(status)` on a DPU-done completion within the short window,
/// `Err(raw_status_at_timeout)` otherwise (so the caller can see whether ANY
/// pipeline unit latched, even if the DPU pair specifically never did).
pub fn debug_submit_with_amount(
    base: usize,
    regcmd: &[u8],
    regcmd_pa: u32,
    task_number: u32,
    amount_override: u32,
    poll_ticks_budget: u64,
) -> Result<u32, u32> {
    if regcmd.is_empty() || task_number == 0 {
        return Err(0);
    }
    let core = core_index_for_base(base).unwrap_or(0);
    let Ok(_claim) = claim_cores(&[CoreSubmitJob {
        core,
        base,
        regcmd,
        regcmd_pa,
        input_pa: 0,
    }]) else {
        return Err(0);
    };
    if iommu_prepare_core(core).is_err() {
        return Err(0);
    }
    record_program(core, regcmd_pa, regcmd.len());
    irq::arm_completion_wait();
    let task_pp_en: u32 = 1;
    let pc_task_control = ((0x6 | task_pp_en) << regs::PC_TASK_NUMBER_BITS) | task_number;
    let core_enable = pc_core_enable_value(core).unwrap_or(regs::PC_CORE_ENABLE_VAL);
    // Safety: base is the claimed NPU core's MMIO window (claim_cores above); write32/read offsets are RKNPU TRM PC/INT registers.
    unsafe {
        write32(base + regs::PC_CORE_ENABLE0, core_enable);
        write32(base + regs::PC_CORE_ENABLE1, core_enable);
        write32(base + regs::PC_DATA_ADDR, regcmd_pa);
        write32(base + regs::PC_DATA_AMOUNT, amount_override);
        write32(base + regs::INT_MASK, regs::DPU_DONE_MASK);
        write32(base + regs::INT_CLEAR, regs::INT_CLEAR_ALL);
        write32(base + regs::PC_TASK_CONTROL, pc_task_control);
        write32(base + regs::PC_DMA_BASE_ADDR, 0);
        strobe_core(base);
    }
    let start = crate::arch::aarch64::counter_value();
    loop {
        if crate::arch::aarch64::counter_value().wrapping_sub(start) > poll_ticks_budget {
            break;
        }
        // Safety: base is the claimed core's MMIO window; INT_STATUS is the TRM interrupt-status register.
        let status = unsafe { core::ptr::read_volatile((base + regs::INT_STATUS) as *const u32) };
        if status & regs::DPU_DONE_MASK != 0 {
            // Safety: base is the claimed NPU core's MMIO window (claim_cores above); write32/read offsets are RKNPU TRM PC/INT registers.
            unsafe {
                write32(base + regs::INT_CLEAR, regs::INT_CLEAR_ALL);
            }
            if super::isolation::after_job() {
                return Err(status);
            }
            return Ok(status);
        }
        core::hint::spin_loop();
    }
    // Safety: base is the claimed NPU core's MMIO window (claim_cores above); write32/read offsets are RKNPU TRM PC/INT registers.
    let raw = unsafe { core::ptr::read_volatile((base + regs::INT_RAW_STATUS) as *const u32) };
    let _ = super::isolation::after_job();
    Err(raw)
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: MMIO register accessor; call overhead must vanish.
#[allow(clippy::inline_always)]
#[inline(always)]
unsafe fn write32(addr: usize, value: u32) {
    // Safety: base is the claimed NPU core's MMIO window (claim_cores above); write32/read offsets are RKNPU TRM PC/INT registers.
    unsafe {
        core::ptr::write_volatile(addr as *mut u32, value);
    }
}
