//! NPU DMA isolation: kernel wiring of the IOMMU core (Task 4 of the
//! IOMMU-isolation plan, spec
//! `docs/superpowers/specs/2026-11-01-iommu-isolation-design.md`; UCF SBX-002,
//! SOC 2 CC6.1, HIPAA §164.312(a)(1), IEC 62304 §5.5.2).
//!
//! Until 2026-11-01 every RKNPU core ran with its IOMMU forced to bypass
//! (`job::force_mmu_bypass_for_core`), so a malformed regcmd, a bad patched
//! address or a firmware bug could DMA anywhere in DRAM — keys, audit chain,
//! PHI.  On RK3588 this module puts all three NPU cores behind ONE shared
//! IOMMU domain that contains exactly the buffers handed out by
//! `rknpu::mem::alloc_coherent`; everything else faults, is audited
//! (`AuditAction::IommuFault`) and quarantines the NPU until reboot.
//!
//! Design decisions (each with the reason it beat the alternative):
//!
//! * **One domain shared by the three cores**, not one per core.
//!   `alloc_coherent` has no core argument and buffers are not core-affine:
//!   grouped dispatch (`job::submit_group_and_wait`) feeds the same input
//!   activation buffer to cores 0/1/2 and the int8 staging caches are split
//!   across cores per matvec.  Per-core domains would need every buffer
//!   mapped three times (3x table memory) for the same reachable set.  The
//!   isolation property — "the NPU can reach only NPU buffers" — is the same.
//! * **Identity IOVAs (IOVA == PA)** inside the window [`IOVA_WINDOW`]
//!   rather than a bump allocator.  Every NPU DMA buffer is already in the
//!   32-bit window (`kernel::memory::dma_pa_ok`), live PAs never overlap, and
//!   freed ranges are unmapped on `Drop`, so identity needs no IOVA
//!   bookkeeping and cannot exhaust: a bump window that never reuses ranges
//!   would run out after a model unload/reload cycle (the 1.5B int8 staging
//!   alone is ~1.7 GB).  It also means a regcmd site that still bakes a PA
//!   (npu.rs has ~100 patch sites) keeps working instead of faulting; the
//!   contract is nevertheless `DmaBuffer::iova()` everywhere, so a later
//!   switch to a remapping allocator is local to `map_buffer`.
//! * **Mapping is maintained whenever the hardware + build allow isolation**,
//!   independent of the runtime mode, from the very first allocation of the
//!   boot.  That is what makes enabling isolation later (first submit, or
//!   `iommu on` after `iommu off`) safe: no live buffer can be missing from
//!   the domain.  If the domain cannot be built or a map fails while no core
//!   is translating, isolation is disabled for the boot (fail-open with an
//!   alert); if a map fails while a core IS translating, the allocation
//!   fails cleanly instead (callers already fall back to CPU on `None`).
//! * **Fail open with an alert** on probe / enable failure (spec decision):
//!   one console line via `console_log::status_note` + a `ConfigChange`
//!   audit row, then today's bypass.  A probe quirk must not brick inference,
//!   and it must not look like a healthy isolated system either.
//! * **Faults are POLLED, not interrupt-driven** (review ruling 2026-11-01).
//!   Mainline DT lists the SAME GIC SPI (110/111/112) on `rknn_core_N` and
//!   `rknn_mmu_N`: the IOMMU fault line is shared with the core's own
//!   level-high job-done interrupt.  Enabling INTID 142-144 with an ISR that
//!   only services the IOMMU bank would leave the core's done level asserted
//!   until the poll path clears it — an IRQ re-entry storm on every job.  So
//!   the lines stay disabled and [`after_job`] reads the live banks'
//!   `INT_STATUS` in task context after EVERY job (success, error, timeout):
//!   a faulting master stalls its job, so the existing 3 s timeout always
//!   reaches the check.  Cost: 1-2 MMIO reads per live core per submit.
//!   Confirm the shared-line assumption against the TRM / DT on the board
//!   before ever wiring an ISR (it would have to service both blocks).
//! * **Containment on a fault**: one `IOMMU_FAULT` audit row per core, the
//!   domain blocked, every live bank re-pointed at an empty directory with
//!   `INT_MASK` 0, then an NPU core reset pulse so the stalled master is
//!   actually stopped, not just abandoned.  The quarantine is sticky: every
//!   later job-prepare refuses (CPU fallback) until reboot.
//!
//! On every target without the hardware (QEMU virt, Raspberry Pi, `AM62x`) or
//! without the `iommu` feature, every entry point is a constant no-op: no
//! MMIO, `iova() == pa()`, and [`iommu_mode`] reports `Bypass`.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

use crate::kernel::iommu_caps::{self, Mode};

/// Identity-IOVA window `[start, end)`.  Page 0 is excluded so a zeroed
/// address register can never alias a mapping; `end` is the last page the
/// pure core can express (`Domain` windows are end-exclusive).  NOT implied
/// by `dma_pa_ok`: that checks only the buffer START (above the BL31
/// carve-out, below 4 GiB), so a buffer ending in the last page below 4 GiB
/// would pass it but fall outside this window.  Unreachable on RK3588 (DRAM
/// the allocators hand out ends below `0xF000_0000`), and still safe if it
/// ever happened: `Domain::map` rejects any range outside the window
/// (`OutOfWindow`), which takes the map-failure path (allocation refused
/// while translating, isolation off for the boot otherwise).
pub const IOVA_WINDOW: (u32, u32) = (0x0000_1000, 0xFFFF_F000);

const NPU_CORES: usize = 3;

/// Build kill switch: `NEXUSAI_IOMMU=0` at build time (build.rs maps it to
/// `NEXUSAI_IOMMU_BUILD_OFF`).  `soc-rk3588` implies the `iommu` feature
/// (Cargo.toml), so on RK3588 the env var is the ONLY way to compile it off;
/// the feature test below only matters on `SoCs` without the hardware.
/// Bring-up only — production images keep isolation on.
const BUILD_ENABLED: bool =
    cfg!(feature = "iommu") && option_env!("NEXUSAI_IOMMU_BUILD_OFF").is_none();

/// The capability table says the NPU has IOMMU banks on this build's `SoC`.
#[inline]
fn has_hw() -> bool {
    iommu_caps::npu_caps(
        cfg!(feature = "soc-rk3588"),
        crate::kernel::memory::RK3588_NPU_CORE_MMU_BANKS,
    )
    .is_some()
}

/// Operator opt-out (`iommu off`), applied at the next job-prepare.
static OPERATOR_OFF: AtomicBool = AtomicBool::new(false);
/// Sticky for the boot: probe/enable failed, or the domain could not cover
/// every live buffer.  Reported as `Bypass(ProbeFailed)`.
static PROBE_FAILED: AtomicBool = AtomicBool::new(false);
/// Cores whose banks are translating through the shared domain.
static LIVE_MASK: AtomicU8 = AtomicU8::new(0);
/// Set by the fault poll after the first IOMMU fault; the NPU refuses
/// submissions until reboot (sticky).
static QUARANTINED: AtomicBool = AtomicBool::new(false);
/// Cores with a latched fault the task side has not yet audited.
static FAULT_PENDING: AtomicU8 = AtomicU8::new(0);
static FAULT_IOVA: [AtomicU32; NPU_CORES] =
    [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];
/// Bit0 page fault, bit1 write access, bit2 bus error.
static FAULT_KIND: [AtomicU8; NPU_CORES] = [AtomicU8::new(0), AtomicU8::new(0), AtomicU8::new(0)];
/// IOMMU faults observed this boot (all cores).
static FAULT_COUNT: AtomicU32 = AtomicU32::new(0);
/// Per core: times the state-loss guard found a bank off our directory (or
/// out of paging) and re-armed it.  Shown by `iommu status`.
static REARM_COUNT: [AtomicU32; NPU_CORES] =
    [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)];
/// Bit per core: the first state loss was alerted + audited (once per core
/// per boot — a per-matvec reset that drops the banks would otherwise
/// flood the audit chain).
static STATE_LOST_REPORTED: AtomicU8 = AtomicU8::new(0);

const KIND_PAGE_FAULT: u8 = 1;
const KIND_WRITE: u8 = 2;
const KIND_BUS_ERROR: u8 = 4;

/// Current activation decision (`iommu_caps::decide`).  `probe_ok` is
/// optimistic until a core has been probed: the mode says what the next
/// job-prepare will do, `IommuStatus::live_mask` says what is on now.
#[must_use]
pub fn iommu_mode() -> Mode {
    iommu_caps::decide(
        has_hw(),
        BUILD_ENABLED,
        OPERATOR_OFF.load(Ordering::Acquire),
        !PROBE_FAILED.load(Ordering::Acquire),
    )
}

/// Operator kill switch (`iommu off|on`), audited as a `ConfigChange`.  It
/// takes effect at the next job-prepare of each core: isolation is never
/// torn down under a job that is already running (the core is claimed by
/// its submitter), so a live job finishes with the mappings it started on.
pub fn iommu_set_operator_off(off: bool) {
    OPERATOR_OFF.store(off, Ordering::Release);
    audit_config(
        crate::kernel::audit::AuditResult::Success,
        if off {
            CODE_OPERATOR_OFF
        } else {
            CODE_OPERATOR_ON
        },
    );
}

/// Snapshot for `iommu status` (Task 5).
#[derive(Clone, Copy, Debug)]
pub struct IommuStatus {
    pub mode: Mode,
    /// Bit per core: paging on through the shared domain right now.
    pub live_mask: u8,
    pub quarantined: bool,
    pub mapped_bytes: usize,
    pub fault_count: u32,
    /// Last latched fault per core: (iova, kind bits; 0 = none).
    pub last_fault: [(u32, u8); NPU_CORES],
    /// State-loss re-arms per core (see `REARM_COUNT`).
    pub rearms: [u32; NPU_CORES],
}

#[must_use]
pub fn iommu_status() -> IommuStatus {
    let mut last_fault = [(0u32, 0u8); NPU_CORES];
    for (c, slot) in last_fault.iter_mut().enumerate() {
        *slot = (
            FAULT_IOVA[c].load(Ordering::Acquire),
            FAULT_KIND[c].load(Ordering::Acquire),
        );
    }
    let mut rearms = [0u32; NPU_CORES];
    for (c, slot) in rearms.iter_mut().enumerate() {
        *slot = REARM_COUNT[c].load(Ordering::Relaxed);
    }
    IommuStatus {
        rearms,
        mode: iommu_mode(),
        live_mask: LIVE_MASK.load(Ordering::Acquire),
        quarantined: QUARANTINED.load(Ordering::Acquire),
        mapped_bytes: mapped_bytes(),
        fault_count: FAULT_COUNT.load(Ordering::Relaxed),
        last_fault,
    }
}

/// True when the NPU translates, or will at its next job-prepare: DMA to
/// memory that is not a mapped `DmaBuffer` (stack scratch, caller slices)
/// would fault and quarantine the NPU, so such legacy paths must refuse and
/// fall back to the CPU.
#[inline]
#[must_use]
pub fn dma_isolated() -> bool {
    LIVE_MASK.load(Ordering::Acquire) != 0
        || QUARANTINED.load(Ordering::Acquire)
        || iommu_mode() == Mode::Isolated
}

#[inline]
fn fault_pending() -> bool {
    FAULT_PENDING.load(Ordering::Acquire) != 0
}

/// Outcome of mapping a new DMA buffer.
pub enum MapOutcome {
    /// Mapped; the NPU must be given this IOVA.
    Mapped(u32),
    /// Not mapped and nothing translates (no hardware, build off, or
    /// isolation disabled for the boot): the NPU addresses the PA.
    Unmapped,
    /// A core is translating and the buffer could not be mapped: the caller
    /// must free it and fail the allocation.
    Refused,
}

/// What `job::iommu_prepare_core` must do for the claimed core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prepared {
    /// Paging on through the shared domain; do not touch the banks.
    Isolated,
    /// Run today's bypass force.
    Bypass,
    /// The NPU is quarantined after a fault: refuse the submission.
    Quarantined,
}

// ConfigChange `data_hash` codes (resource `npu_iommu`): stable values, so a
// SIEM rule can match them across boots.
const CODE_ISOLATION_ON: u32 = 0x01; // | core << 8
const CODE_OPERATOR_OFF: u32 = 0x02;
const CODE_OPERATOR_ON: u32 = 0x03;
const CODE_BUILD_OFF: u32 = 0x04;
const CODE_BYPASS_APPLIED: u32 = 0x05; // | core << 8
const CODE_POWER_UNCONFIRMED: u32 = 0x06; // | core << 8
const CODE_STATE_LOST: u32 = 0x07; // | core << 8, once per core per boot
const CODE_PROBE_FAILED: u32 = 0x10; // | core
const CODE_ENABLE_FAILED: u32 = 0x20; // | error << 2 | core
const CODE_DOMAIN_FAILED: u32 = 0x40;
const CODE_MAP_FAILED: u32 = 0x41;
const CODE_QUARANTINE: u32 = 0x80;

const RESOURCE: &str = "npu_iommu";
const FAULT_RESOURCE: [&str; NPU_CORES] = ["npu_iommu_core0", "npu_iommu_core1", "npu_iommu_core2"];

fn audit_config(result: crate::kernel::audit::AuditResult, code: u32) {
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::ConfigChange,
        RESOURCE,
        result,
        code,
    );
}

/// One console line + one audit row (task context only).  The explicit
/// alerts in this module are emitted after the domain lock is dropped, but
/// that is not an absolute rule: `alloc_frame` called under STATE (table
/// pages) can itself emit frame-allocator OOM / pressure audit rows.  No
/// deadlock: neither the audit chain nor the console tee takes STATE.
///
/// 2026-12-17: only the success notes stay behind `console notices`.  A
/// failure (isolation off, a refused map) changes what the NPU may reach or
/// whether it runs at all, and as a status note it was log-only by default:
/// on the Orange Pi 5 Plus the operator saw the NPU fall to the CPU with no
/// line saying why, and the rotated console log had dropped it before
/// anyone looked.  Each failure alert fires at most once per boot.
fn alert(msg: &str, result: crate::kernel::audit::AuditResult, code: u32) {
    if matches!(result, crate::kernel::audit::AuditResult::Success) {
        crate::kernel::console_log::status_note(msg);
    } else {
        crate::drivers::uart::Uart::new().write_line(msg);
    }
    audit_config(result, code);
}

/// `true` once an IOMMU fault quarantined the NPU (sticky until reboot).
#[inline]
#[must_use]
pub fn quarantined() -> bool {
    QUARANTINED.load(Ordering::Acquire)
}

/// Map a freshly allocated, page-aligned DMA buffer into the NPU domain.
#[must_use]
pub fn map_buffer(pa: u32, len: usize) -> MapOutcome {
    if !(BUILD_ENABLED && has_hw()) {
        return MapOutcome::Unmapped;
    }
    live::map_buffer(pa, len)
}

/// Remove a buffer from the NPU domain before its memory is freed.
pub fn unmap_buffer(iova: u32, len: usize) {
    if BUILD_ENABLED && has_hw() {
        live::unmap_buffer(iova, len);
    }
}

/// Map a `MODEL_HEAP` range (identity-mapped, PA ≥ 4 GiB) into the NPU domain
/// at an aperture IOVA, for zero-copy `MoE` expert-slice dispatch
/// (2026-11-09).  Returns `(aligned_iova, data_page_offset, mapped_len)`;
/// None when no bank translates (bypass: the NPU reads PAs directly and a
/// >4 GiB PA is unreachable), the range is outside the MODEL_HEAP window,
/// or the aperture is full — the caller falls back to the bounce buffer.
#[must_use]
pub fn map_high_buffer(pa: u64, len: usize) -> Option<(u32, u32, usize)> {
    if !(BUILD_ENABLED && has_hw()) {
        return None;
    }
    live::map_high_buffer(pa, len)
}

/// True when a bank translates now AND the operator has not switched
/// isolation off (which takes effect at each core's next job-prepare):
/// the condition under which a high-DRAM buffer is reachable by the NPU.
#[must_use]
pub fn iommu_translating() -> bool {
    BUILD_ENABLED
        && has_hw()
        && LIVE_MASK.load(Ordering::Acquire) != 0
        && !QUARANTINED.load(Ordering::Acquire)
        && iommu_mode() == Mode::Isolated
}

/// Undo [`map_high_buffer`] (aperture slot + PTEs).
pub fn unmap_high_buffer(iova: u32, map_len: usize) {
    if BUILD_ENABLED && has_hw() {
        live::unmap_high_buffer(iova, map_len);
    }
}

/// Decide and apply the IOMMU state of `core` before a job is programmed.
/// `power_mask` is the CACHED per-core power-island mask (0 bits = unknown
/// or unpowered): the banks of a core are only probed / enabled when its
/// island is confirmed up — an unpowered NPU island's MMIO stalls AXI and
/// hangs the board below every deadline.
#[must_use]
pub fn prepare_core(core: usize, power_mask: u8) -> Prepared {
    if !has_hw() {
        return Prepared::Bypass;
    }
    if !BUILD_ENABLED {
        report_build_off_once();
        return Prepared::Bypass;
    }
    live::prepare_core(core, power_mask)
}

/// Task-context half of fault handling: audit every latched fault once,
/// quarantine the domain and the hardware.  Idempotent and cheap when
/// nothing is pending (one atomic load).
pub fn service_faults() {
    if fault_pending() {
        live::service_faults(false);
    }
}

/// Called by the job layer after EVERY job wait (success, error, timeout),
/// with the cores still claimed: polls every live core's IOMMU banks and,
/// on a fault, audits + contains + resets (see the module doc for why this is
/// polled rather than interrupt-driven).  Returns `true` when the NPU is
/// quarantined: the job's output must not be trusted (the caller turns an
/// `Ok` into `Err`, i.e. CPU fallback).  Constant `false` without hardware.
pub fn after_job() -> bool {
    if !(BUILD_ENABLED && has_hw()) {
        return false;
    }
    if LIVE_MASK.load(Ordering::Acquire) != 0 {
        live::service_faults(true);
    }
    QUARANTINED.load(Ordering::Acquire)
}

/// Record a fault decoded from `core`'s bank; `service_faults` audits it.
fn latch_fault(core: usize, iova: u32, write: bool, bus_error: bool, page_fault: bool) {
    if core >= NPU_CORES {
        return;
    }
    FAULT_COUNT.fetch_add(1, Ordering::Relaxed);
    let mut kind = 0u8;
    if page_fault {
        kind |= KIND_PAGE_FAULT;
        if write {
            kind |= KIND_WRITE;
        }
    }
    if bus_error {
        kind |= KIND_BUS_ERROR;
    }
    // Keep the FIRST fault per core: later ones are retries of the same
    // stalled master and would overwrite the evidence.
    if FAULT_KIND[core].load(Ordering::Acquire) == 0 {
        FAULT_IOVA[core].store(iova, Ordering::Release);
        FAULT_KIND[core].store(kind, Ordering::Release);
    }
    QUARANTINED.store(true, Ordering::Release);
    FAULT_PENDING.fetch_or(1 << core, Ordering::AcqRel);
}

#[inline]
pub(crate) fn core_is_live(core: usize) -> bool {
    core < NPU_CORES && LIVE_MASK.load(Ordering::Acquire) & (1 << core) != 0
}

/// Boot-time report (called once from `main.rs` after the NPU power tree is
/// primed): if this RK3588 image was built with isolation compiled off, say so
/// at boot — not only at the first NPU job, which may never come.  Same
/// one-shot alert + audit row as the job-prepare path (whichever runs first).
pub fn report_boot_state() {
    if has_hw() && !BUILD_ENABLED {
        report_build_off_once();
    }
}

fn report_build_off_once() {
    static REPORTED: AtomicBool = AtomicBool::new(false);
    if !REPORTED.swap(true, Ordering::AcqRel) {
        alert(
            "npu iommu: DMA isolation DISABLED by build (NEXUSAI_IOMMU=0) - NPU can reach all RAM",
            crate::kernel::audit::AuditResult::Failure,
            CODE_BUILD_OFF,
        );
    }
}

fn mapped_bytes() -> usize {
    if BUILD_ENABLED && has_hw() {
        live::mapped_bytes()
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// Live implementation: RK3588 with the `iommu` feature.
// ---------------------------------------------------------------------------
#[cfg(all(feature = "iommu", feature = "soc-rk3588"))]
mod live {
    use core::sync::atomic::{AtomicBool, Ordering};

    use super::{
        alert, audit_config, MapOutcome, Prepared, CODE_BYPASS_APPLIED, CODE_DOMAIN_FAILED,
        CODE_ENABLE_FAILED, CODE_ISOLATION_ON, CODE_MAP_FAILED, CODE_POWER_UNCONFIRMED,
        CODE_PROBE_FAILED, CODE_QUARANTINE, CODE_STATE_LOST, FAULT_IOVA, FAULT_KIND, FAULT_PENDING,
        FAULT_RESOURCE, IOVA_WINDOW, KIND_BUS_ERROR, KIND_PAGE_FAULT, KIND_WRITE, LIVE_MASK,
        NPU_CORES, PROBE_FAILED, QUARANTINED, REARM_COUNT, STATE_LOST_REPORTED,
    };
    use crate::drivers::rknpu::iommu::{self as drv, Bank, EnableError, MmioBank};
    use crate::kernel::audit::{AuditAction, AuditResult};
    use crate::kernel::iommu::{Domain, Format, PageAlloc, PROT_READ, PROT_WRITE};
    use crate::kernel::iommu_caps::Mode;
    use crate::kernel::memory::{PAGE_SIZE_4K, RK3588_NPU_CORE_MMU_BANKS};

    /// Table pages from the frame allocator.  The kernel maps that region
    /// identity (the frame allocator itself dereferences frame addresses), so
    /// PA == VA for every table access below.  All pages — not just the
    /// directory — are kept below 4 GiB: `DTE_ADDR` is a 32-bit register and
    /// the low-memory constraint keeps V1/V2 encodings equal on this pass.
    struct FramePages;

    impl PageAlloc for FramePages {
        fn alloc_page(&mut self) -> Option<u64> {
            let frames = &crate::kernel::frame_allocator::PAGE_FRAMES;
            let pa = frames.alloc_frame()?;
            if (pa as u64) >> 32 != 0 {
                // SAFETY: `pa` was just returned by alloc_frame.
                unsafe { frames.free_frame(pa) };
                return None;
            }
            // The bump path of `alloc_frame` does not scrub, and the trait
            // requires a zeroed page (a stale valid bit = a stray mapping).
            // SAFETY: `pa` is a fresh, exclusively owned, identity-mapped
            // 4 KiB frame.
            unsafe { core::ptr::write_bytes(pa as *mut u8, 0, PAGE_SIZE_4K) };
            // The IOMMU walker is not cache-coherent with the CPU (mainline
            // flushes every table write, `rk_table_flush`): push the zeros
            // to the Point of Coherency.
            crate::arch::aarch64::clean_data_cache_range(pa, pa + PAGE_SIZE_4K);
            Some(pa as u64)
        }

        fn free_page(&mut self, pa: u64) {
            // SAFETY: only pages from `alloc_page` reach here (iommu.rs
            // contract), unlinked from every table before the call.
            unsafe { crate::kernel::frame_allocator::PAGE_FRAMES.free_frame(pa_usize(pa)) };
        }

        fn write_u32(&mut self, pa: u64, idx: usize, v: u32) {
            let p = pa_usize(pa) + idx * 4;
            // SAFETY: `pa` is a table page owned by the domain, idx < 1024.
            unsafe { (p as *mut u32).write_volatile(v) };
            crate::arch::aarch64::clean_data_cache_range(p, p + 4);
        }

        fn read_u32(&self, pa: u64, idx: usize) -> u32 {
            // SAFETY: as in write_u32.
            unsafe { ((pa_usize(pa) + idx * 4) as *const u32).read_volatile() }
        }
    }

    /// Core index for audit codes (always < 3).
    #[allow(clippy::cast_possible_truncation)]
    fn core_u32(core: usize) -> u32 {
        core as u32
    }

    /// Table-page address as a pointer-width integer (pages are < 4 GiB by
    /// construction, see `alloc_page`).
    #[allow(clippy::cast_possible_truncation)]
    fn pa_usize(pa: u64) -> usize {
        pa as usize
    }

    struct State {
        domain: Option<Domain>,
        /// Empty directory used to quarantine live banks after a fault.
        blocked_dt: u64,
        setup_tried: bool,
    }

    static MAP_REFUSAL_REPORTED: AtomicBool = AtomicBool::new(false);
    /// Bit per core: "power not confirmed" already reported.
    static POWER_REPORTED: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
    /// Quarantine applied to the hardware (once per boot).
    static CONTAINED: AtomicBool = AtomicBool::new(false);

    static STATE: spin::Mutex<State> = spin::Mutex::new(State {
        domain: None,
        blocked_dt: 0,
        setup_tried: false,
    });

    /// Build the shared domain + quarantine directory on first use.  Fails
    /// stickily: a domain created after some buffers already exist would not
    /// cover them.
    fn ensure_domain(st: &mut State) -> bool {
        if st.domain.is_some() {
            return true;
        }
        if st.setup_tried {
            return false;
        }
        st.setup_tried = true;
        let mut a = FramePages;
        let Ok(d) = Domain::new(Format::V2, IOVA_WINDOW, &mut a) else {
            return false;
        };
        let Some(blocked) = a.alloc_page() else {
            d.destroy(&mut a);
            return false;
        };
        st.domain = Some(d);
        st.blocked_dt = blocked;
        true
    }

    fn banks_of(core: usize) -> ([MmioBank; 2], usize) {
        let mut out = [MmioBank(0), MmioBank(0)];
        let mut n = 0;
        // Zero entries mean "no bank" (cores 1/2 have one) — never touched.
        for &b in &RK3588_NPU_CORE_MMU_BANKS[core] {
            if b != 0 {
                out[n] = MmioBank(b);
                n += 1;
            }
        }
        (out, n)
    }

    /// Run `f` on the banks of every core currently translating (those are
    /// powered by construction: a core only becomes live after its power was
    /// confirmed).
    fn for_live_banks(mut f: impl FnMut(&mut MmioBank)) {
        let live = LIVE_MASK.load(Ordering::Acquire);
        for core in 0..NPU_CORES {
            if live & (1 << core) == 0 {
                continue;
            }
            let (mut banks, n) = banks_of(core);
            for b in &mut banks[..n] {
                f(b);
            }
        }
    }

    pub(super) fn mapped_bytes() -> usize {
        STATE.lock().domain.as_ref().map_or(0, Domain::mapped_bytes)
    }

    pub(super) fn map_buffer(pa: u32, len: usize) -> MapOutcome {
        let mut st = STATE.lock();
        let translating =
            LIVE_MASK.load(Ordering::Acquire) != 0 || QUARANTINED.load(Ordering::Acquire);
        if !ensure_domain(&mut st) {
            drop(st);
            if !PROBE_FAILED.swap(true, Ordering::AcqRel) {
                alert(
                    "npu iommu: cannot build the NPU IOMMU domain (no table memory) - isolation OFF this boot, NPU can reach all RAM",
                    AuditResult::Failure,
                    CODE_DOMAIN_FAILED,
                );
            }
            return if translating {
                MapOutcome::Refused
            } else {
                MapOutcome::Unmapped
            };
        }
        let d = st.domain.as_mut().expect("ensure_domain");
        // Identity IOVA: see the module doc.  The caller already range-checked
        // `pa` with `dma_pa_ok`, which therefore also bounds the IOVA; that
        // holds only while IOVA == PA (mem.rs coupling note).
        let iova = pa;
        if d.map(
            &mut FramePages,
            iova,
            u64::from(pa),
            len,
            PROT_READ | PROT_WRITE,
        )
        .is_ok()
        {
            // Mainline `rk_iommu_zap_iova_first_last`: a cached invalid
            // entry at either end of the new range must not fault it.  `map`
            // accepted the range, so `len` fits the 32-bit IOVA space.
            let last = iova.wrapping_add(u32::try_from(len - PAGE_SIZE_4K).unwrap_or(0));
            for_live_banks(|b| {
                drv::zap_lines(b, iova, PAGE_SIZE_4K);
                drv::zap_lines(b, last, PAGE_SIZE_4K);
            });
            return MapOutcome::Mapped(iova);
        }
        drop(st);
        if translating {
            // Never hand out a buffer the NPU cannot reach while a core
            // translates: fail the allocation (callers fall back to CPU).
            // Quiet after the first report — a pool retry loop must not
            // flood the console.
            if !MAP_REFUSAL_REPORTED.swap(true, Ordering::AcqRel) {
                alert(
                    "npu iommu: DMA buffer could not be mapped while isolation is live - allocation refused (CPU fallback)",
                    AuditResult::Failure,
                    CODE_MAP_FAILED,
                );
            }
            MapOutcome::Refused
        } else {
            // Nothing translates yet: keep the buffer, but the domain no
            // longer covers every live buffer, so isolation can never be
            // switched on safely this boot.
            if !PROBE_FAILED.swap(true, Ordering::AcqRel) {
                alert(
                    "npu iommu: DMA buffer could not be mapped - isolation OFF this boot, NPU can reach all RAM",
                    AuditResult::Failure,
                    CODE_MAP_FAILED,
                );
            }
            MapOutcome::Unmapped
        }
    }

    pub(super) fn unmap_buffer(iova: u32, len: usize) {
        let mut st = STATE.lock();
        let Some(d) = st.domain.as_mut() else {
            return;
        };
        // A blocked (quarantined) domain refuses: its PTEs stay, but every
        // live bank already points at the empty directory, so the stale
        // entries are unreachable by the hardware.
        if d.unmap(&mut FramePages, iova, len).is_ok() {
            // Mainline `rk_iommu_zap_iova`: drop every cached PTE of the
            // range before the memory is reused by the kernel.
            for_live_banks(|b| drv::zap_lines(b, iova, len));
        }
    }

    // ── High-DRAM (MODEL_HEAP) zero-copy maps (2026-11-09) ───────────────
    // MoE expert int8 staging lives in the identity-mapped high-DRAM
    // MODEL_HEAP (PA >= 4 GiB) since the low-heap staging thrashed; the
    // per-token bounce copy of the ~790 MiB expert working set measured
    // 394 ms/tok on the board — more than the dispatch saved.  The V2 PTE
    // encodes 40-bit PAs (kernel::iommu::encode_pte), so the NPU domain CAN
    // reach the high window; only the 32-bit IOVA needs a collision-free
    // aperture.
    //
    // Aperture [HIGH_IOVA_BASE, 4 GiB): every identity-mapped NPU buffer
    // comes from `mem::alloc_coherent`, which pins to the low bump heap —
    // capped at memory::RK3588_HEAP_CEILING — so no identity IOVA can ever
    // land here.  2 MiB granules, 384 slots, bitmap allocator.
    //
    // Security (UCF SBX-002): this extends the NPU domain to exactly the
    // staged weight pages (rounded out to page edges — <= 8 KiB of
    // neighbouring MODEL_HEAP per slice edge, weights-class data only).
    // Everything else stays deny-by-default.
    const HIGH_IOVA_BASE: u32 = 0xD000_0000;
    const _: () = assert!(HIGH_IOVA_BASE as usize == crate::kernel::memory::RK3588_HEAP_CEILING);
    const HIGH_IOVA_GRANULE: u32 = 2 * 1024 * 1024;
    /// [0xD000_0000, 4 GiB) = 768 MiB = 384 granules = 6 bitmap words; the
    /// bitmap logic lives in the host-tested pure `IovaPool`.
    static HIGH_IOVA_POOL: spin::Mutex<crate::kernel::iommu::IovaPool<6>> = spin::Mutex::new(
        crate::kernel::iommu::IovaPool::new(HIGH_IOVA_BASE, HIGH_IOVA_GRANULE),
    );

    fn high_iova_alloc(len: usize) -> Option<u32> {
        HIGH_IOVA_POOL.lock().alloc(len)
    }

    fn high_iova_free(iova: u32, len: usize) {
        HIGH_IOVA_POOL.lock().free(iova, len);
    }

    /// See the top-level wrapper.  Maps the page-aligned cover of
    /// `[pa, pa+len)` (must sit inside the MODEL_HEAP window) at a fresh
    /// aperture IOVA.
    pub(super) fn map_high_buffer(pa: u64, len: usize) -> Option<(u32, u32, usize)> {
        if pa == 0 || len == 0 {
            return None;
        }
        // Only useful while a bank translates: in bypass the NPU reads PAs
        // directly and a >4 GiB PA is unreachable (the pre-IOMMU meaning of
        // memory.rs's "NOT DMA-visible").  Cheap atomic read — the serve
        // path retries this on every dispatch of an unmapped slice.
        if LIVE_MASK.load(Ordering::Acquire) == 0 {
            return None;
        }
        let page = PAGE_SIZE_4K as u64;
        let off = (pa & (page - 1)) as u32;
        let base = pa & !(page - 1);
        let map_len = ((off as u64 + len as u64) as usize).div_ceil(PAGE_SIZE_4K) * PAGE_SIZE_4K;
        let hs = crate::kernel::allocator::model_heap_stats();
        if base < hs.heap_start as u64 || base + map_len as u64 > hs.heap_end as u64 {
            return None; // outside the MODEL_HEAP window — refuse (defensive)
        }
        let iova = high_iova_alloc(map_len)?;
        let mut st = STATE.lock();
        let d = st.domain.as_mut()?;
        if d.map(&mut FramePages, iova, base, map_len, PROT_READ | PROT_WRITE)
            .is_err()
        {
            drop(st);
            high_iova_free(iova, map_len);
            return None;
        }
        // Same first/last zap as map_buffer (mainline
        // `rk_iommu_zap_iova_first_last`).
        let last = iova.wrapping_add(u32::try_from(map_len - PAGE_SIZE_4K).unwrap_or(0));
        for_live_banks(|b| {
            drv::zap_lines(b, iova, PAGE_SIZE_4K);
            drv::zap_lines(b, last, PAGE_SIZE_4K);
        });
        drop(st);
        Some((iova, off, map_len))
    }

    pub(super) fn unmap_high_buffer(iova: u32, map_len: usize) {
        {
            let mut st = STATE.lock();
            if let Some(d) = st.domain.as_mut() {
                if d.unmap(&mut FramePages, iova, map_len).is_ok() {
                    for_live_banks(|b| drv::zap_lines(b, iova, map_len));
                }
            }
        }
        high_iova_free(iova, map_len);
    }

    /// State-loss guard over EVERY bank of the core (core 0 has two): each
    /// must still be paging on our directory.  Review 2026-11-01: checking
    /// bank 0 alone let a bank-1 reset hand the NPU all of RAM unnoticed.
    fn core_banks_intact(core: usize) -> bool {
        let dte = STATE.lock().domain.as_ref().map_or(0, Domain::dte_base);
        let (banks, n) = banks_of(core);
        drv::banks_intact(&banks[..n], dte)
    }

    fn enable_err_code(e: EnableError) -> u32 {
        match e {
            EnableError::Timeout => 0,
            EnableError::AddrTooHigh => 1,
            EnableError::NoBanks => 2,
            EnableError::StuckPaging => 3,
            EnableError::Unaligned => 4,
        }
    }

    /// Island not confirmed up: no probe/enable MMIO on its banks; the core
    /// keeps the pre-isolation behaviour — loudly, once per core, so an
    /// unisolated core never looks isolated.
    fn report_power_unconfirmed(core: usize) {
        let bit = 1u8 << core;
        if POWER_REPORTED.fetch_or(bit, Ordering::AcqRel) & bit == 0 {
            alert(
                &alloc::format!(
                    "npu iommu: core{core} power not confirmed - not isolated (bypass) until power is confirmed"
                ),
                AuditResult::Failure,
                CODE_POWER_UNCONFIRMED | (core_u32(core) << 8),
            );
        }
    }

    /// Count a state-loss re-arm; alert + audit only the first per core.
    fn record_state_loss(core: usize) {
        let bit = 1u8 << core;
        REARM_COUNT[core].fetch_add(1, Ordering::Relaxed);
        if STATE_LOST_REPORTED.fetch_or(bit, Ordering::AcqRel) & bit == 0 {
            alert(
                &alloc::format!(
                    "npu iommu: core{core} IOMMU state LOST (bank off our directory or not paging) - re-arming; further re-arms counted in `iommu status`"
                ),
                AuditResult::Failure,
                CODE_STATE_LOST | (core_u32(core) << 8),
            );
        }
    }

    fn mark_probe_failed() {
        PROBE_FAILED.store(true, Ordering::Release);
    }

    pub(super) fn prepare_core(core: usize, power_mask: u8) -> Prepared {
        if core >= NPU_CORES {
            return Prepared::Bypass;
        }
        super::service_faults();
        if QUARANTINED.load(Ordering::Acquire) {
            return Prepared::Quarantined;
        }
        let bit = 1u8 << core;
        let live = LIVE_MASK.load(Ordering::Acquire) & bit != 0;
        if super::iommu_mode() != Mode::Isolated {
            if live {
                // Operator `iommu off` (or a sibling core's probe failure)
                // reached this core: drop translation now that we own it.
                // Outside the STATE lock on purpose and benign: the caller
                // holds this core's claim and NPU dispatch is serialized, so
                // no job and no other prepare touches these banks meanwhile;
                // a concurrent map only zaps lines on banks still in
                // LIVE_MASK, which is harmless on a bank being disabled.
                let (mut banks, n) = banks_of(core);
                drv::disable(&mut banks[..n]);
                LIVE_MASK.fetch_and(!bit, Ordering::AcqRel);
                audit_config(
                    AuditResult::Success,
                    CODE_BYPASS_APPLIED | (core_u32(core) << 8),
                );
            }
            return Prepared::Bypass;
        }
        // Re-arm after state loss: silent on success (counted in
        // REARM_COUNT, reported once per core as CODE_STATE_LOST below) so a
        // reset that drops the banks on every matvec cannot flood the audit
        // chain with "isolated" rows.
        let mut rearm = false;
        if live {
            // State-loss guard (replaces the old per-submit STATUS read of
            // the bypass path): a bank that dropped out of paging, or lost
            // its DTE, behind our back would silently hand the NPU all of
            // RAM — fall through to probe + enable, which re-arms every bank.
            // Whether the per-matvec NPU reset (`pulse_npu_reset*`) touches
            // the IOMMU banks is UNVERIFIED (job.rs `MMU_BYPASS_FORCED` note
            // assumes a separate reset line); board checklist item.
            if core_banks_intact(core) {
                return Prepared::Isolated;
            }
            LIVE_MASK.fetch_and(!bit, Ordering::AcqRel);
            rearm = true;
            record_state_loss(core);
        }
        if power_mask & bit == 0 {
            report_power_unconfirmed(core);
            return Prepared::Bypass;
        }
        // Probe + enable under the domain lock so no map/unmap interleaves
        // with the switch.  Alerts are emitted after the lock is dropped.
        let mut st = STATE.lock();
        // Re-check under the lock (review M2): a sibling core's probe
        // failure or a map failure may have set PROBE_FAILED (or the
        // operator flipped `iommu off`) between the mode read above and here.
        if super::iommu_mode() != Mode::Isolated {
            return Prepared::Bypass;
        }
        if !ensure_domain(&mut st) {
            drop(st);
            if !PROBE_FAILED.swap(true, Ordering::AcqRel) {
                alert(
                    "npu iommu: cannot build the NPU IOMMU domain - isolation OFF this boot, NPU can reach all RAM",
                    AuditResult::Failure,
                    CODE_DOMAIN_FAILED,
                );
            }
            return Prepared::Bypass;
        }
        let dte = st.domain.as_ref().map_or(0, Domain::dte_base);
        let (mut banks, n) = banks_of(core);
        if n == 0 || !banks[..n].iter_mut().all(drv::probe) {
            drop(st);
            mark_probe_failed();
            alert(
                &alloc::format!(
                    "npu iommu: core{core} IOMMU probe FAILED (DTE read-back) - isolation OFF, NPU can reach all RAM"
                ),
                AuditResult::Failure,
                CODE_PROBE_FAILED | core_u32(core),
            );
            return Prepared::Bypass;
        }
        match drv::enable(&mut banks[..n], dte) {
            Ok(()) => {
                LIVE_MASK.fetch_or(bit, Ordering::AcqRel);
                let mapped = st.domain.as_ref().map_or(0, Domain::mapped_bytes);
                drop(st);
                // No GIC enable for the fault SPI: it is shared with the
                // core's job-done line (module doc); faults are polled.
                if rearm {
                    return Prepared::Isolated;
                }
                alert(
                    &alloc::format!(
                        "npu iommu: core{core} DMA isolated ({} KiB mapped)",
                        mapped / 1024
                    ),
                    AuditResult::Success,
                    CODE_ISOLATION_ON | (core_u32(core) << 8),
                );
                Prepared::Isolated
            }
            Err(e) => {
                drop(st);
                mark_probe_failed();
                let stuck = e == EnableError::StuckPaging;
                alert(
                    &alloc::format!(
                        "npu iommu: core{core} IOMMU enable FAILED ({e:?}){} - isolation OFF, NPU can reach all RAM",
                        if stuck { ", bank STILL PAGING" } else { "" }
                    ),
                    AuditResult::Failure,
                    CODE_ENABLE_FAILED | (enable_err_code(e) << 2) | core_u32(core),
                );
                Prepared::Bypass
            }
        }
    }

    /// Most program words read back for the fault report (8 KiB): every
    /// synthesized program is far smaller (`int8_ork::REGCMD_BYTES`).
    const FAULT_PROGRAM_WORDS: usize = 1024;

    /// "npu iommu:   core<N> last program ..." - what in `core`'s last
    /// program (`job::last_program`) pointed at the faulting page.  Called
    /// from the post-job poll, while the submitting caller still holds the
    /// program buffer; diagnostic only (never used for a decision).
    fn fault_context_line(core: usize, iova: u32) -> alloc::string::String {
        use core::fmt::Write as _;
        let mut line = alloc::format!("npu iommu:   core{core} last program ");
        let Some((pa, len)) = crate::drivers::rknpu::job::last_program(core) else {
            line.push_str("unknown");
            return line;
        };
        let _ = write!(line, "0x{pa:08x}+{len}");
        // Identity IOVA == PA for every low-heap DmaBuffer (module doc), and
        // the low DRAM is identity-mapped for the CPU.
        let words = (len as usize / 8).min(FAULT_PROGRAM_WORDS);
        let mut entries = alloc::vec::Vec::new();
        if pa >= IOVA_WINDOW.0 && entries.try_reserve_exact(words).is_ok() {
            for i in 0..words {
                // SAFETY: `pa..pa+len` is the program buffer the job layer
                // just handed this core; it is identity-mapped DRAM and
                // still owned by the submitting caller (see above).
                entries.push(unsafe { ((pa as usize + i * 8) as *const u64).read_volatile() });
            }
        }
        let ctx = crate::drivers::rknpu::fault_ctx::classify(pa, len, &entries, iova);
        if let Some(off) = ctx.in_program {
            let _ = write!(line, " - fault is the program fetch (+0x{off:x})");
        }
        let mut any = false;
        for r in ctx.nearest.iter().flatten() {
            let _ = write!(
                line,
                "{} reg 0x{:04x}=0x{:08x} (+0x{:x})",
                if any { "," } else { " - nearest below:" },
                r.reg,
                r.value,
                r.offset
            );
            any = true;
        }
        if ctx.in_program.is_none() && !any {
            line.push_str(" - no register points at or below the page");
        }
        // What OUR tables say about the page (`Domain::entries`, readable on
        // the blocked domain): valid = the walker did not use these tables
        // (stale cached entry / overwritten table page), invalid = never
        // mapped.  try_lock: never wait on the map path from here.
        if let Some(st) = STATE.try_lock() {
            if let Some(d) = st.domain.as_ref() {
                let (dte, pte) = d.entries(&FramePages, iova);
                let _ = write!(
                    line,
                    "; tables: dte=0x{dte:08x} pte=0x{pte:08x} ({})",
                    if pte & 1 != 0 {
                        "MAPPED - the walker saw something else"
                    } else {
                        "not mapped"
                    }
                );
            }
        }
        line
    }

    pub(super) fn service_faults(poll_banks: bool) {
        // Task context only.  `poll_banks` reads the live banks' INT_STATUS
        // directly (bounded: 1-2 banks x 3 cores); live cores are powered by
        // construction.  This poll is the ONLY fault detector (no ISR).
        if poll_banks {
            for core in 0..NPU_CORES {
                if !super::core_is_live(core) {
                    continue;
                }
                let (mut banks, n) = banks_of(core);
                for b in &mut banks[..n] {
                    if let Some(f) = drv::take_fault(b) {
                        b.write(drv::REG_INT_MASK, 0);
                        super::latch_fault(core, f.iova, f.write, f.bus_error, f.page_fault);
                    }
                }
            }
        }
        let pending = FAULT_PENDING.swap(0, Ordering::AcqRel);
        if pending == 0 {
            return;
        }
        // Quarantine: block the domain and re-point every live bank at the
        // empty directory (paging stays ON — bypass would be the opposite of
        // containment).  Done once; later faults only add audit rows.
        let first = !CONTAINED.swap(true, Ordering::AcqRel);
        if first {
            let mut st = STATE.lock();
            if let Some(d) = st.domain.as_mut() {
                d.block();
            }
            let blocked = st.blocked_dt;
            if blocked != 0 {
                for core in 0..NPU_CORES {
                    if super::core_is_live(core) {
                        let (mut banks, n) = banks_of(core);
                        for b in &mut banks[..n] {
                            b.write(drv::REG_INT_MASK, 0);
                        }
                        let _ = drv::switch_dte(&mut banks[..n], blocked);
                    }
                }
            }
        }
        for core in 0..NPU_CORES {
            if pending & (1 << core) == 0 {
                continue;
            }
            let iova = FAULT_IOVA[core].load(Ordering::Acquire);
            let kind = FAULT_KIND[core].load(Ordering::Acquire);
            let result = if kind & KIND_PAGE_FAULT != 0 {
                AuditResult::Denied
            } else {
                AuditResult::Failure
            };
            crate::kernel::audit::audit_log(
                0,
                AuditAction::IommuFault,
                FAULT_RESOURCE[core],
                result,
                iova,
            );
            // 2026-12-17: on the UART, not a status note (log-only by
            // default): the quarantine sends every matvec to the CPU for
            // the rest of the boot, and on the Orange Pi 5 Plus nobody could
            // tell why.  The second line names what in this core's last
            // program pointed at the page (`fault_context_line`).
            let mut uart = crate::drivers::uart::Uart::new();
            uart.write_line(&alloc::format!(
                "npu iommu: FAULT core{core} iova=0x{iova:08x} {}{} - job aborted, NPU quarantined until reboot (matvecs run on the CPU)",
                if kind & KIND_WRITE != 0 { "write" } else { "read" },
                if kind & KIND_BUS_ERROR != 0 { " bus-error" } else { "" }
            ));
            uart.write_line(&fault_context_line(core, iova));
        }
        if first {
            audit_config(AuditResult::Denied, CODE_QUARANTINE);
            // Stop the stalled master instead of merely abandoning it
            // (review ruling 2026-11-01): pulse the RKNPU core resets.  The
            // CRU helper resets all three cores (srst_a/h 0-2, CRU registers
            // — always powered, the same pulse the dispatch path issues per
            // matvec); harmless here because quarantine is sticky and no NPU
            // job can run again this boot.  Whether this reset also returns
            // the IOMMU banks to bypass is UNVERIFIED (job.rs assumes a
            // separate reset line; board checklist: read STATUS/DTE_ADDR on
            // every bank after a reset) — acceptable either way, the NPU
            // stays idle.
            crate::drivers::cru_rk3588::pulse_npu_reset();
            // The banks' state after the reset is unknown, so stop reporting
            // them as translating: `iommu status` shows live=no +
            // quarantined=yes, and nothing polls/zaps them any more.
            LIVE_MASK.store(0, Ordering::Release);
        }
    }
}

// ---------------------------------------------------------------------------
// Inert implementation: no RK3588 IOMMU or `iommu` feature off.  Unreachable
// at run time (the public wrappers gate on has_hw && BUILD_ENABLED) but keeps
// the call sites free of cfg noise.
// ---------------------------------------------------------------------------
#[cfg(not(all(feature = "iommu", feature = "soc-rk3588")))]
mod live {
    use super::{MapOutcome, Prepared};

    pub(super) fn map_buffer(_pa: u32, _len: usize) -> MapOutcome {
        MapOutcome::Unmapped
    }
    pub(super) fn unmap_buffer(_iova: u32, _len: usize) {}
    pub(super) fn map_high_buffer(_pa: u64, _len: usize) -> Option<(u32, u32, usize)> {
        None
    }
    pub(super) fn unmap_high_buffer(_iova: u32, _len: usize) {}
    pub(super) fn mapped_bytes() -> usize {
        0
    }
    pub(super) fn prepare_core(_core: usize, _power_mask: u8) -> Prepared {
        Prepared::Bypass
    }
    pub(super) fn service_faults(_poll_banks: bool) {}
}
