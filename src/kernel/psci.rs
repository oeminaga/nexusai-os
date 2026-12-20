const PSCI_0_2_FN_PSCI_VERSION: u32 = 0x8400_0000;
const PSCI_0_2_FN_CPU_ON: u32 = 0xC400_0003;
const PSCI_0_2_FN_SYSTEM_OFF: u32 = 0x8400_0008;
const PSCI_0_2_FN_SYSTEM_RESET: u32 = 0x8400_0009;

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: PSCI SMC call wrapper.
#[allow(clippy::inline_always)]
#[inline(always)]
unsafe fn smc_call(function_id: u32, arg1: u64, arg2: u64, arg3: u64) -> i32 {
    let mut ret: i32;
    // Conduit selection.  QEMU `virt` (no EL3 by default) routes PSCI through
    // the hypervisor call HVC.  Real RK3588 boot here runs a resident TF-A
    // BL31 at EL3 (chainloaded by the skeleton); the kernel runs NS at EL1
    // (EL3->EL2->EL1), so PSCI uses SMC — an HVC from EL1 would trap to the
    // now-empty EL2.
    #[cfg(feature = "soc-rk3588")]
    crate::arch::aarch64::drain_serror_before_smc("psci");
    #[cfg(feature = "soc-rk3588")]
    // Safety: SMC conduit to resident TF-A BL31 at EL3 (the carve-out stays
    // unmapped at NS EL1 — see the history note below); nostack, x0-x3 only.
    unsafe {
        core::arch::asm!(
            "smc #0",
            inout("x0") function_id => ret,
            in("x1") arg1,
            in("x2") arg2,
            in("x3") arg3,
            options(nostack)
        );
    }
    #[cfg(not(feature = "soc-rk3588"))]
    // Safety: HVC conduit on QEMU virt (PSCI via EL2); nostack, x0-x3 only.
    unsafe {
        core::arch::asm!(
            "hvc #0",
            inout("x0") function_id => ret,
            in("x1") arg1,
            in("x2") arg2,
            in("x3") arg3,
            options(nostack)
        );
    }
    ret
}

/// `PSCI_VERSION` — the one PSCI call with no side effects (`fault status`
/// prints it when BL31 is resident).
///
/// History: board 2026-09-14 saw EVERY SMC after early boot — including
/// this one — die with `TRAP_EC=0x21` / ESR=0x86000004 (level-0 translation
/// fault at the SMC).  Root cause (commit a932dda): the kernel mapped TF-A's
/// secure carve-out 0x0..0x110000 Normal-cacheable at EL1, so dirty NS lines
/// corrupted BL31.  vm.rs now leaves the carve-out invalid.  Since
/// 2026-10-09 (a second identical abort, this time on `reboot`) RK3588
/// resets are CRU-first unconditionally; `SYSTEM_RESET` is only attempted
/// under the `psci-system-reset` feature (QEMU `virt` still resets via
/// PSCI/HVC).
///
/// Returns the raw PSCI version word (major << 16 | minor); negative values
/// are PSCI error codes.  NEVER call on RK3588 without a resident BL31
/// (image-orangepi-5b-llm chain): the SMC then has no EL3 handler.
pub fn version() -> i32 {
    // Safety: smc_call's contract — PSCI_VERSION is side-effect-free; the conduit (SMC/HVC) is selected per platform (see smc_call's notes).
    unsafe { smc_call(PSCI_0_2_FN_PSCI_VERSION, 0, 0, 0) }
}

pub fn cpu_on(cpu_id: u64, entry_point: u64, context_id: u64) -> Result<(), i32> {
    // Safety: smc_call's contract — CPU_ON targets a parked secondary; conduit per platform.
    let result = unsafe { smc_call(PSCI_0_2_FN_CPU_ON, cpu_id, entry_point, context_id) };
    if result == 0 {
        Ok(())
    } else {
        Err(result)
    }
}

/// PSCI `SYSTEM_OFF`.  Returns only if the firmware refused (PSCI status).
pub fn system_off_request() -> i32 {
    // Safety: smc_call's contract — SYSTEM_OFF; conduit per platform.
    unsafe { smc_call(PSCI_0_2_FN_SYSTEM_OFF, 0, 0, 0) }
}

pub fn system_off() -> ! {
    let _ = system_off_request();
    loop {
        core::hint::spin_loop();
    }
}

/// PSCI `SYSTEM_RESET`.  Must not return (PSCI 1.1 §5.10); if it does, the
/// caller (`kernel::fault::platform_reset`) falls through to its fallback.
pub fn system_reset_request() -> i32 {
    // Safety: smc_call's contract — SYSTEM_RESET; conduit per platform.
    unsafe { smc_call(PSCI_0_2_FN_SYSTEM_RESET, 0, 0, 0) }
}

pub fn system_reset() -> ! {
    let _ = system_reset_request();
    loop {
        core::hint::spin_loop();
    }
}
