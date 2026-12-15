use crate::arch::aarch64;
use core::sync::atomic::{AtomicU32, Ordering};

pub const VIRTUAL_TIMER_IRQ_ID: u32 = 27;

/// Maximum number of cores we support for per-core timer periods.
/// 8 = full RK3588 (4x A55 + 4x A76); was 4, which aliased cores 4-7 onto
/// slots 0-3 via the `% MAX_CORES` below — a secondary raising its tick rate
/// silently rewrote core 0's 200 Hz period.
pub const MAX_CORES: usize = 8;

/// Per-core timer period (in counter cycles).  Each core stores its own value
/// so that secondary cores running at different tick rates (e.g. agent worker
/// at 10 Hz) do not overwrite core 0's 200 Hz period.
///
/// Sentinel 0xDEAD lets us detect if the store never ran.
#[cfg_attr(target_os = "none", link_section = ".data")]
static IRQ_PERIOD_CYCLES: [AtomicU32; MAX_CORES] = [const { AtomicU32::new(0xDEAD) }; MAX_CORES];

pub struct Timer {
    freq_hz: u64,
    irq_period_cycles: u32,
}

impl Timer {
    pub fn new() -> Self {
        Self {
            freq_hz: aarch64::counter_frequency_hz(),
            irq_period_cycles: 0,
        }
    }

    // 2026-10-29 (IEC 62304 §5.5.2): method syntax over the global architected counter, keeping the timer driver API uniform with stateful variants.
    #[allow(clippy::unused_self)]
    pub fn ticks(&self) -> u64 {
        aarch64::counter_value()
    }

    pub fn freq_hz(&self) -> u64 {
        self.freq_hz
    }

    #[allow(dead_code)]
    pub fn delay_ms(&self, ms: u64) {
        let cycles = self.freq_hz.saturating_mul(ms) / 1_000;
        aarch64::wait_cycles(cycles.max(1));
    }

    #[allow(dead_code)]
    pub fn arm_virtual_tick_masked(&mut self, tick_hz: u64) -> Result<(), ()> {
        const ENABLED_MASKED: u32 = (1 << 0) | (1 << 1);

        if tick_hz == 0 {
            return Err(());
        }

        let cycles_u64 = self.freq_hz / tick_hz;
        if cycles_u64 == 0 || cycles_u64 > u64::from(u32::MAX) {
            return Err(());
        }

        self.irq_period_cycles = cycles_u64 as u32;
        aarch64::set_virtual_timer_tval(self.irq_period_cycles);

        aarch64::set_virtual_timer_control(ENABLED_MASKED);
        Ok(())
    }

    pub fn arm_virtual_tick_unmasked(&mut self, tick_hz: u64) -> Result<(), ()> {
        const ENABLED_UNMASKED: u32 = 1 << 0;

        if tick_hz == 0 {
            return Err(());
        }

        let cycles_u64 = self.freq_hz / tick_hz;
        if cycles_u64 == 0 || cycles_u64 > u64::from(u32::MAX) {
            return Err(());
        }

        self.irq_period_cycles = cycles_u64 as u32;
        let core_id = current_core_index();
        IRQ_PERIOD_CYCLES[core_id].store(self.irq_period_cycles, Ordering::Release);

        aarch64::set_virtual_timer_tval(self.irq_period_cycles);

        aarch64::set_virtual_timer_control(ENABLED_UNMASKED);
        Ok(())
    }

    #[allow(dead_code)]
    pub fn rearm_virtual_tick(&self) {
        if self.irq_period_cycles != 0 {
            aarch64::set_virtual_timer_tval(self.irq_period_cycles);
        }
    }

    #[allow(dead_code)]
    // 2026-10-29 (IEC 62304 §5.5.2): method syntax over the global architected counter, keeping the timer driver API uniform with stateful variants.
    #[allow(clippy::unused_self)]
    pub fn virtual_tick_pending(&self) -> bool {
        const ISTATUS_BIT: u32 = 1 << 2;
        aarch64::virtual_timer_control() & ISTATUS_BIT != 0
    }
}

pub fn handle_virtual_timer_irq() {
    let core_id = current_core_index();
    let cycles = IRQ_PERIOD_CYCLES[core_id].load(Ordering::Acquire);
    if cycles != 0 {
        aarch64::set_virtual_timer_tval(cycles);
    } else {
        // If the period is unknown, mask the timer to prevent an infinite
        // IRQ storm (ISTATUS stays asserted if we cannot re-arm).
        const ENABLED_MASKED: u32 = (1 << 0) | (1 << 1);
        aarch64::set_virtual_timer_control(ENABLED_MASKED);
    }
}

pub fn irq_period_cycles() -> u32 {
    let core_id = current_core_index();
    IRQ_PERIOD_CYCLES[core_id].load(Ordering::Relaxed)
}

/// Logical core index in [0, `MAX_CORES`).  Uses Aff0|Aff1 like
/// `arch::aarch64::get_core_id()`: QEMU-virt puts the index in Aff0, RK3588
/// puts it in Aff1 (Aff0=0) — an Aff0-only mask collapses every RK3588 core
/// to slot 0, and a bare modulo would alias cores >= `MAX_CORES` back onto
/// lower slots.
fn current_core_index() -> usize {
    (aarch64::get_core_id() as usize) % MAX_CORES
}
