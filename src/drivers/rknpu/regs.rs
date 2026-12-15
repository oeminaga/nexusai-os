//! RKNPU2 MMIO register map.
//!
//! Source of truth: `rockchip-linux/kernel develop-6.6
//! drivers/rknpu/include/rknpu_ioctl.h` (GPL-2.0).  These constants
//! mirror that header verbatim — keeping them in sync is straight
//! `RKNPU_OFFSET_*` → `pub const *` translation so a future driver
//! update is a mechanical patch, not a redesign.
//!
//! Only the outer (PC unit) register set is documented here.  The
//! inner compute registers (~`0x1000+` range) that the regcmd
//! instruction stream actually writes to are NOT documented publicly
//! by Rockchip — they're encoded by the closed `librknnrt.so` matmul
//! compiler.  The kernel side only programs the outer registers to
//! kick a pre-compiled regcmd; the regcmd itself targets the inner
//! ones via the NPU's PC fetch-and-execute unit.

// ── Program-Counter (PC) unit ─────────────────────────────────────
pub const PC_OP_EN: usize = 0x008;
pub const PC_DATA_ADDR: usize = 0x010;
pub const PC_DATA_AMOUNT: usize = 0x014;
pub const PC_TASK_CONTROL: usize = 0x030;
pub const PC_DMA_BASE_ADDR: usize = 0x034;
/// Per-core task-status counter. rk3588 config `pc_task_status_offset=0x3c`
/// (`rknpu_drv.c`). The kernel reads this to count completed tasks; a value that
/// advances after a strobe proves the PC unit actually executed the regcmd.
pub const PC_TASK_STATUS: usize = 0x03c;

// ── Identification ────────────────────────────────────────────────
pub const VERSION: usize = 0x000;
pub const VERSION_NUM: usize = 0x004;

// ── Interrupt control ─────────────────────────────────────────────
pub const INT_MASK: usize = 0x020;
pub const INT_CLEAR: usize = 0x024;
pub const INT_STATUS: usize = 0x028;
pub const INT_RAW_STATUS: usize = 0x02c;

// ── Core enable ───────────────────────────────────────────────────
pub const ENABLE_MASK: usize = 0xf008;

/// Per-core inner-pipeline enable registers. `rknpu_job.c` `commit_pc`, for the
/// rk3588 config (`num_irqs=3`), writes value 0xe to `PC_CORE_ENABLE0` (0x1004,
/// the CNA sub-block at core offset 0x1000) then to `PC_CORE_ENABLE1` (0x3004,
/// the DPU/core sub-block at 0x3000) BEFORE any PC programming. Without these
/// the core's compute pipeline stays disabled: `PC_OP_EN` strobes a dead core,
/// no completion ever latches, and the poll times out (`INT_RAW` stays quiescent).
/// Core 0 = 0xe; core i = 0xe + `0x1000_0000` * i.
pub const PC_CORE_ENABLE0: usize = 0x1004;
pub const PC_CORE_ENABLE1: usize = 0x3004;
pub const PC_CORE_ENABLE_VAL: u32 = 0xe;

/// INT8 DPU-done completion: the rk3588 kernel arms `INT_MASK = 0x300` and the
/// IRQ handler treats `INT_STATUS & 0x300 != 0` as "DPU finished" — per
/// `rknpu_fuzz_status` (`rknpu_job.c`) either bit of a pair counts, and mtx512's
/// `matmul_int8.c` submits with `int_mask` 0x300. Completion is in `INT_STATUS`
/// (0x28, the masked view), NEVER in `INT_RAW_STATUS`.
pub const DPU_DONE_MASK: u32 = 0x300;

// ── Magic values from the GPL driver ──────────────────────────────
/// Bitmask to clear ALL interrupt-pending bits in a single write.
/// Used by the IRQ ACK path.  Source: `RKNPU_INT_CLEAR`.
pub const INT_CLEAR_ALL: u32 = 0x1ffff;

/// Extra count added to `regcfg_amount` when computing
/// `PC_DATA_AMOUNT` — matches `RKNPU_PC_DATA_EXTRA_AMOUNT`.
pub const PC_DATA_EXTRA_AMOUNT: u32 = 4;

/// Bit field width that `task_number` occupies inside
/// `PC_TASK_CONTROL`.  The mode bits sit above it: `PC_TASK_CONTROL`
/// = `(0x6 << pc_task_number_bits) | task_number`.  RK3588 = 12.
pub const PC_TASK_NUMBER_BITS: u32 = 12;

// ── Status register decode ────────────────────────────────────────
// `INT_RAW_STATUS` carries the UNMASKED per-unit done pairs — the same
// 2-bit groups `rknpu_fuzz_status` (rknpu_job.c:615) enumerates for
// INT_STATUS: 0x3 / 0xc / 0x30 / 0xc0 / 0x300 / 0xc00.  Each pipeline
// unit (CNA, CORE, DPU, …) latches its pair as it finishes, so during a
// healthy job the raw register accumulates bits (observed on-board:
// 0x154 = group-0 done bits of four units) LONG before the DPU pair
// (0x300) — the only pair that means "output written" — asserts.  Bits
// 30/31 are outside the writable 0x1ffff clear mask and read as sticky
// on this silicon.
//
// The GPL driver NEVER classifies faults from this register: completion
// is `fuzz(INT_STATUS) == int_mask`, and the only failure signal is a
// timeout (handled by soft reset).  Earlier revisions of this module
// invented a `RAW_STATUS_FAULT_MASK = 0x1fffe` / `RAW_STATUS_DONE = 0x1`
// decode here; that misread sibling done bits as faults and a
// mid-pipeline latch as completion, making every submit look "done"
// while the DPU was still computing (all-zero output reads).  Do not
// reintroduce raw-status fault/done decoding without silicon evidence.
