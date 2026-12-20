//! Rockchip RKNPU2 kernel driver port.
//!
//! Port of `drivers/rknpu/` from `rockchip-linux/kernel develop-6.6`
//! into `NexusAI`'s no-std `AArch64` kernel.  Implements the open-source
//! GPL parts of the Rockchip NPU stack:
//!
//! ```text
//!     llm_engine::matvec_q4               ← application
//!            │
//!            ▼
//!     ??? (encoder, closed librknnrt)     ← NOT in scope here;
//!            │                              that's the missing layer
//!            ▼
//!     drivers::rknpu                      ← THIS MODULE
//!       ├ regs:  register map (rknpu_ioctl.h)
//!       ├ mem:   DMA-coherent buffer allocator (rknpu_mem.c)
//!       ├ job:   submit + poll (rknpu_job_subcore_commit_pc)
//!       └ irq:   IRQ-driven completion (rknpu_drv.c)
//!            │
//!            ▼
//!     RKNPU2 silicon (RK3588 / RK3588S)
//! ```
//!
//! What this module gives the rest of the kernel:
//!
//!   * `mem::alloc_coherent(size)`   — DMA-coherent buffer with PA
//!   * `mem::sync_to_device(buf)`    — cache-clean (write side)
//!   * `mem::sync_from_device(buf)`  — cache-invalidate (read side)
//!   * `job::submit(base, regcmd, input_pa)` — kick a job
//!   * `job::wait(base, timeout)`    — IRQ-driven completion wait,
//!     polling fallback
//!   * `job::submit_group_and_wait(jobs)` — grouped multi-core submit:
//!     one job per core (RK3588 has 3), one wait for the whole group.
//!     Used by the INT8/INT4 matvec fan-out in `drivers::npu` (e.g.
//!     core0=q, core1=k, core2=v projection splits in
//!     `int8_plan::plan_padded_multicore_rows`).
//!
//! What this module does NOT cover (deferred work, see
//! `docs/architecture/rknpu-llm-offload.md`):
//!
//!   * The encoder.  This module submits pre-compiled regcmd byte
//!     streams; producing those streams is the closed librknnrt.so
//!     piece that no kernel-side work can fix without RE.
//!   * Multi-domain IOMMU switching (vendor `rknpu_iommu.c`).  Since
//!     2026-11-01 the three cores share ONE IOMMU domain holding every
//!     `mem::alloc_coherent` buffer (identity IOVAs, `isolation`), enabled
//!     automatically on RK3588 with fail-open-with-alert; per-process
//!     domains are out of scope.
//!   * DVFS / power management.  No dynamic frequency scaling here
//!     (port of `rknpu_devfreq.c` is deferred); the LLM engine does a
//!     one-shot raise to the 900/1000 MHz OPP via
//!     `cru_rk3588::npu_boost_max()` at model load instead.

#![allow(dead_code)] // surface is consumed by Rk3588Npu/Rk3588sNpu in npu.rs

pub mod clock_plan;
pub mod fault_ctx;
pub mod int4_gen;
pub mod int8_layout;
pub mod int8_ork;
pub mod int8_plan;
#[cfg(feature = "iommu")]
pub mod iommu;
pub mod irq;
pub mod isolation;
pub mod job;
pub mod mem;
pub mod regs;

pub use isolation::{iommu_mode, iommu_set_operator_off, iommu_status, IommuStatus};
pub use job::iommu_prepare_core;
