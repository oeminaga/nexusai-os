//! GPU power/clock/reset bring-up.  HARDWARE-ONLY (`#[cfg(target_os = "none")]`).
//!
//! Source: panthor `panthor_gpu.c` + RK3588S DTS (PD_GPU, CLK_GPU/COREGROUP/STACKS).
//! Register constants are from `mali/regs.rs` (transcribed from panthor
//! `panthor_gpu_regs.h`).  CRU/PMU helpers live in `cru_rk3588.rs`.
//!
//! Bring-up order (per the Collabora panthor/RK3588 documented trap):
//!   1. Enable VDD_GPU regulator (PMIC) — MUST precede PD power-on.
//!   2. Ungate GPU clocks + power up PD_GPU via PMU (`power_on_pd_gpu` — single
//!      clock-ungate site; clocks-first ordering inside; re-gates on failure).
//!   3. Soft-reset (GPU_COMMAND = SOFT_RESET; poll GPU_IRQ_RESET_COMPLETED).
//!   4. Power on L2 cache (L2_PWRON_LO; poll L2_READY_LO).
//!
//! All MMIO operations are behind `#[cfg(target_os = "none")]`; host builds only
//! see the `MaliError` enum and the function signatures.
//!
//! Silicon status: VDD_GPU/PD_GPU bring-up, soft-reset and L2/shader/tiler
//! power-on verified on an Orange Pi 5B (2026-06-29 — they are prerequisites
//! of the verified MCU-boot path; see the `mali::init` banner in mod.rs).

use super::regs;

/// Errors that can occur during GPU power/clock/reset bring-up.
///
/// Variants mirror the set of bounded polls in the bring-up sequence;
/// each corresponds to one hardware-observable timeout.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MaliError {
    /// PMU did not report PD_GPU as powered on within the poll cap.
    PowerTimeout,
    /// GPU_IRQ_RESET_COMPLETED did not fire within the poll cap after SOFT_RESET.
    ResetTimeout,
    /// L2_READY_LO did not assert all L2 slices within the poll cap after L2_PWRON_LO.
    L2Timeout,
    /// CSF firmware MCU failed to reach the boot-done state.
    McuBootFailed,
    /// Global interface ACK did not arrive within the poll cap.
    GlbAckTimeout,
    /// AS (address-space) UPDATE command did not complete within the poll cap.
    AsUpdateTimeout,
    /// CS (command-stream) queue did not complete within the poll cap.
    CsTimeout,
    /// CSF firmware blob absent at build time (mali-stub-blobs sentinel).
    FirmwareAbsent,
    /// CSF firmware header magic or version check failed.
    FirmwareBad,
    /// Compute self-test read-back did not match the expected pattern.
    SelfTestMismatch,
}

// ── MMIO helpers (bare-metal only) ───────────────────────────────────────────

#[cfg(target_os = "none")]
#[inline(always)]
unsafe fn rd(base: usize, off: usize) -> u32 {
    ((base + off) as *const u32).read_volatile()
}

#[cfg(target_os = "none")]
#[inline(always)]
unsafe fn wr(base: usize, off: usize, v: u32) {
    ((base + off) as *mut u32).write_volatile(v);
}

// ── Public API (bare-metal only) ─────────────────────────────────────────────

/// Enable VDD_GPU, power on PD_GPU, and ungate GPU clocks.
///
/// Must be called before `soft_reset` or any GPU register access.
/// Logs progress via `uart` to aid hardware bring-up.
///
/// # Errors
/// Returns `Err(MaliError::PowerTimeout)` if the PMU power-on poll times out.
#[cfg(target_os = "none")]
pub fn bring_up(uart: &mut crate::drivers::uart::Uart) -> Result<(), MaliError> {
    use crate::drivers::cru_rk3588;

    uart.write_line("mali: bring-up — programming VDD_GPU regulator (best-effort)");
    // Step 1: program the VDD_GPU DVFS target via the RK806 PMIC (DCDC-REG1).
    //
    // The rail does NOT need us to ENABLE it: in the Orange Pi 5B DTS, `vdd_gpu_s0`
    // (dcdc-reg1) is `regulator-boot-on` — the PMIC brings it up at its default
    // voltage (inside the 0.55-0.95 V window) at power-on, before the kernel runs.
    // The SPI write here only sets the *target* DVFS voltage. So if the RK806 link
    // can't be verified (e.g. the SPI2 readback path is flaky on silicon), the rail
    // is STILL live at its boot-on default — we must NOT block GPU bring-up. Proceed
    // and let the GPU_ID / L2 reads downstream be the real proof the rail is powered.
    if cru_rk3588::enable_vdd_gpu(uart).is_err() {
        uart.write_line("mali: WARN — RK806 VDD_GPU program/verify failed (run `pmic diag`); rail is regulator-boot-on, proceeding on default voltage");
    }

    uart.write_line("mali: bring-up — powering PD_GPU");
    // Step 2 + 3: power_on_pd_gpu() is the SINGLE clock-ungate site.
    // It ungates GPU clocks first (clocks-first ordering), then powers the domain.
    // On failure it re-gates the clocks, so no clock leak on error.
    if !cru_rk3588::power_on_pd_gpu() {
        uart.write_line("mali: ERROR — PD_GPU power-on timed out");
        return Err(MaliError::PowerTimeout);
    }

    uart.write_line("mali: bring-up — PD_GPU on, clocks ungated");
    Ok(())
}

/// Issue a GPU soft-reset and wait for completion.
///
/// Clears all pending IRQs, issues `GPU_COMMAND = SOFT_RESET`, then polls
/// `GPU_IRQ_RESET_COMPLETED` for up to 1 000 000 iterations.
///
/// # Safety
/// `base` must be the Mali GPU MMIO base address mapped into kernel virtual
/// address space (typically `RK3588_MALI_GPU_BASE = 0xFB00_0000`).
///
/// # Errors
/// Returns `Err(MaliError::ResetTimeout)` if the IRQ does not fire within the
/// bounded poll cap.
#[cfg(target_os = "none")]
pub fn soft_reset(base: usize) -> Result<(), MaliError> {
    unsafe {
        // Clear all pending IRQs before issuing the reset command so stale bits
        // do not confuse the completion poll.
        wr(base, regs::GPU_IRQ_CLEAR, 0xFFFF_FFFF);
        wr(base, regs::GPU_COMMAND, regs::GPU_CMD_SOFT_RESET);
        for _ in 0..1_000_000 {
            if rd(base, regs::GPU_IRQ_RAWSTAT) & regs::GPU_IRQ_RESET_COMPLETED != 0 {
                // Acknowledge the IRQ.
                wr(base, regs::GPU_IRQ_CLEAR, regs::GPU_IRQ_RESET_COMPLETED);
                return Ok(());
            }
            core::hint::spin_loop();
        }
    }
    Err(MaliError::ResetTimeout)
}

/// Power on shader and tiler cores; poll until they report ready.
///
/// On Valhall CSF the MCU manages power-DOWN (hysteresis timer) but the HOST must
/// power-UP shader/tiler via SHADER_PWRON_LO / TILER_PWRON_LO before the MCU can
/// schedule fragment or tiler work.  Without this, RUN_FRAGMENT stalls: the MCU
/// grants CS execution but cannot dispatch to shader cores (SHADER_READY=0).
///
/// Call this after `l2_power_on`, before ring submission.
///
/// # Errors
/// Returns `Err(MaliError::L2Timeout)` (reused) if either poll times out.
#[cfg(target_os = "none")]
pub fn shader_tiler_power_on(
    base: usize,
    shader_present: u32,
    tiler_present: u32,
) -> Result<(), MaliError> {
    if shader_present == 0 && tiler_present == 0 {
        return Ok(());
    }
    unsafe {
        if shader_present != 0 {
            wr(base, regs::SHADER_PWRON_LO, shader_present);
        }
        if tiler_present != 0 {
            wr(base, regs::TILER_PWRON_LO, tiler_present);
        }
        // Poll shader ready (up to 1 M spins ~ 1–2 ms at 1 GHz)
        if shader_present != 0 {
            for _ in 0..1_000_000 {
                if rd(base, regs::SHADER_READY_LO) & shader_present == shader_present {
                    break;
                }
                core::hint::spin_loop();
            }
            if rd(base, regs::SHADER_READY_LO) & shader_present != shader_present {
                return Err(MaliError::L2Timeout);
            }
        }
        // Poll tiler ready
        if tiler_present != 0 {
            for _ in 0..1_000_000 {
                if rd(base, regs::TILER_READY_LO) & tiler_present == tiler_present {
                    break;
                }
                core::hint::spin_loop();
            }
            if rd(base, regs::TILER_READY_LO) & tiler_present != tiler_present {
                return Err(MaliError::L2Timeout);
            }
        }
    }
    Ok(())
}

/// Power on all L2 cache slices and wait until they report ready.
///
/// Reads `L2_PRESENT_LO` to discover which slices are fitted, writes them to
/// `L2_PWRON_LO`, then polls `L2_READY_LO` until all fitted slices report
/// ready or the bounded poll cap expires.
///
/// On the Mali-G610 MP4 in the RK3588S, `L2_PRESENT_LO` should report 4
/// slices (bits [3:0] = 0xF on some configurations; check the GPU_ID print
/// from Task 13 to confirm).
///
/// # Safety
/// `base` must be the Mali GPU MMIO base address.
///
/// # Errors
/// Returns `Err(MaliError::L2Timeout)` if `L2_READY_LO` does not satisfy
/// `(ready & present) == present` within the bounded poll cap.
#[cfg(target_os = "none")]
pub fn l2_power_on(base: usize) -> Result<(), MaliError> {
    unsafe {
        let l2 = rd(base, regs::L2_PRESENT_LO);
        if l2 == 0 {
            // No L2 slices visible — GPU not yet clocked/reset, or probing failed.
            // Treat as a soft error so the caller can diagnose via the boot banner.
            return Err(MaliError::L2Timeout);
        }
        wr(base, regs::L2_PWRON_LO, l2);
        for _ in 0..1_000_000 {
            if rd(base, regs::L2_READY_LO) & l2 == l2 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
    }
    Err(MaliError::L2Timeout)
}
