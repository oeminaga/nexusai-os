//! Generic Interrupt Controller.
//!
//! Two implementations are selected at compile time and expose the identical
//! public surface (`init_distributor`, `init_cpu_interface`, `enable_irq`,
//! `disable_irq`, `acknowledge_interrupt`, `end_interrupt`):
//!
//!   * default (QEMU `virt`): **`GICv2`** with a memory-mapped CPU interface
//!     (GICD @ `0x0800_0000`, GICC @ `0x0801_0000`).
//!   * `soc-rk3588`: **`GICv3`** — a distributor (GICD @ `0xFE60_0000`), a bank of
//!     per-core redistributors (GICR @ `0xFE68_0000`, 0x20000 stride), and a CPU
//!     interface reached through the `ICC_*_EL1` system registers rather than
//!     MMIO.  PPIs/SGIs (the virtual-timer tick on PPI 27) are configured in
//!     the calling core's redistributor; SPIs in the distributor with an
//!     affinity route.

#[cfg(not(feature = "soc-rk3588"))]
mod gicv2 {
    use crate::kernel::memory;

    const GICD_CTLR: usize = 0x000;
    const GICD_ISENABLER0: usize = 0x100; // ISENABLER[0] covers IRQ 0–31 (SGI/PPI)
    const GICD_IPRIORITYR0: usize = 0x400;

    // Each ISENABLER register covers 32 IRQ lines.  For SPI N (N >= 32) the
    // register is GICD_ISENABLER[N/32] and the bit is N%32.
    const GICD_ISENABLER_STRIDE: usize = 4; // bytes between successive registers

    const GICC_CTLR: usize = 0x000;
    const GICC_PMR: usize = 0x004;
    const GICC_IAR: usize = 0x00C;
    const GICC_EOIR: usize = 0x010;

    const GICC_IAR_INTERRUPT_ID_MASK: u32 = 0x03FF;
    const GICC_SPURIOUS_INTERRUPT_ID: u32 = 1023;

    fn reg32(base: usize, offset: usize) -> *mut u32 {
        (base + offset) as *mut u32
    }

    pub fn init_cpu_interface() {
        // Safety: `QEMU_GICC_BASE` is the GIC CPU-interface MMIO base; GICC_PMR and GICC_CTLR
        // are within the GIC register map; single-threaded cooperative kernel prevents concurrent access.
        unsafe {
            reg32(memory::QEMU_GICC_BASE, GICC_PMR).write_volatile(0xFF);
            reg32(memory::QEMU_GICC_BASE, GICC_CTLR).write_volatile(0x1);
        }
    }

    pub fn init_distributor() {
        // Safety: `QEMU_GICD_BASE` is the GIC distributor MMIO base; GICD_CTLR is within the
        // GIC register map; single-threaded cooperative kernel prevents concurrent access.
        unsafe {
            reg32(memory::QEMU_GICD_BASE, GICD_CTLR).write_volatile(0x1);
        }
    }

    pub fn enable_irq(irq_id: u32, priority: u8) {
        // GIC-400 supports up to 1020 interrupt lines (IRQ IDs 0–1019).
        // Clamp to a safe maximum to prevent out-of-bounds MMIO access.
        if irq_id >= 1020 {
            return;
        }

        let reg_index = (irq_id / 32) as usize;
        let enable_bit = 1u32 << (irq_id % 32);

        // Safety: `QEMU_GICD_BASE` is the GIC distributor MMIO base; GICD_ISENABLER0 and the
        // computed priority register offset are within the GIC register map; `irq_id` is
        // validated to be < 1020 above; single-threaded cooperative kernel prevents concurrent access.
        unsafe {
            let isenabler = reg32(
                memory::QEMU_GICD_BASE,
                GICD_ISENABLER0 + reg_index * GICD_ISENABLER_STRIDE,
            );
            isenabler.write_volatile(enable_bit);

            let priority_reg = reg32(memory::QEMU_GICD_BASE, GICD_IPRIORITYR0 + irq_id as usize);
            priority_reg.cast::<u8>().write_volatile(priority);
        }
    }

    pub fn disable_irq(irq_id: u32) {
        if irq_id >= 1020 {
            return;
        }
        let reg_index = (irq_id / 32) as usize;
        unsafe {
            reg32(
                memory::QEMU_GICD_BASE,
                0x180 + reg_index * GICD_ISENABLER_STRIDE,
            )
            .write_volatile(1u32 << (irq_id % 32));
        }
    }

    pub fn acknowledge_interrupt() -> Option<u32> {
        // Safety: `QEMU_GICC_BASE` is the GIC CPU-interface MMIO base; GICC_IAR is within the
        // GIC register map; volatile prevents the read from being optimized away.
        let iar = unsafe { reg32(memory::QEMU_GICC_BASE, GICC_IAR).read_volatile() };
        let irq_id = iar & GICC_IAR_INTERRUPT_ID_MASK;

        if irq_id == GICC_SPURIOUS_INTERRUPT_ID {
            None
        } else {
            Some(irq_id)
        }
    }

    pub fn end_interrupt(irq_id: u32) {
        // Safety: `QEMU_GICC_BASE` is the GIC CPU-interface MMIO base; GICC_EOIR is within the
        // GIC register map; single-threaded cooperative kernel prevents concurrent access.
        unsafe {
            reg32(memory::QEMU_GICC_BASE, GICC_EOIR).write_volatile(irq_id);
        }
    }
}

#[cfg(not(feature = "soc-rk3588"))]
pub use gicv2::*;

#[cfg(feature = "soc-rk3588")]
mod gicv3 {
    use crate::kernel::memory;

    const GICD_BASE: usize = memory::RK3588_GICD_BASE;
    const GICR_BASE: usize = memory::RK3588_GICR_BASE;
    /// RD_base + SGI_base = 0x10000 + 0x10000 per redistributor.
    const GICR_STRIDE: usize = 0x2_0000;
    const GICR_SGI_OFFSET: usize = 0x1_0000;

    // Distributor registers.
    const GICD_CTLR: usize = 0x0000;
    const GICD_IGROUPR: usize = 0x0080;
    const GICD_ISENABLER: usize = 0x0100;
    const GICD_IPRIORITYR: usize = 0x0400;
    const GICD_IROUTER: usize = 0x6000; // 64-bit per SPI

    const GICD_CTLR_EN_GRP1NS: u32 = 1 << 1; // EnableGrp1A when ARE_NS = 1
    const GICD_CTLR_ARE_NS: u32 = 1 << 4;
    const GICD_CTLR_RWP: u32 = 1 << 31; // Register Write Pending

    // Redistributor RD_base registers.
    const GICR_TYPER: usize = 0x0008; // 64-bit
    const GICR_WAKER: usize = 0x0014;
    const GICR_WAKER_PROCESSOR_SLEEP: u32 = 1 << 1;
    const GICR_WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;
    const GICR_TYPER_LAST: u64 = 1 << 4;

    // Redistributor SGI_base registers (RD_base + 0x10000).
    const GICR_IGROUPR0: usize = GICR_SGI_OFFSET + 0x0080;
    const GICR_ISENABLER0: usize = GICR_SGI_OFFSET + 0x0100;
    const GICR_IPRIORITYR: usize = GICR_SGI_OFFSET + 0x0400;

    #[inline(always)]
    unsafe fn r32(addr: usize) -> u32 {
        unsafe { (addr as *const u32).read_volatile() }
    }
    #[inline(always)]
    unsafe fn w32(addr: usize, val: u32) {
        unsafe { (addr as *mut u32).write_volatile(val) }
    }
    #[inline(always)]
    unsafe fn r64(addr: usize) -> u64 {
        unsafe { (addr as *const u64).read_volatile() }
    }
    #[inline(always)]
    unsafe fn w64(addr: usize, val: u64) {
        unsafe { (addr as *mut u64).write_volatile(val) }
    }

    /// This core's affinity, packed like `GICR_TYPER[63:32]` /
    /// `GICD_IROUTER[39:0]`: `Aff3.Aff2.Aff1.Aff0`.
    unsafe fn this_core_affinity() -> u64 {
        let mpidr: u64;
        unsafe {
            core::arch::asm!("mrs {}, mpidr_el1", out(reg) mpidr,
                options(nomem, nostack, preserves_flags));
        }
        let aff0 = mpidr & 0xFF;
        let aff1 = (mpidr >> 8) & 0xFF;
        let aff2 = (mpidr >> 16) & 0xFF;
        let aff3 = (mpidr >> 32) & 0xFF;
        (aff3 << 24) | (aff2 << 16) | (aff1 << 8) | aff0
    }

    /// Walk the redistributor bank for the frame whose `GICR_TYPER` affinity
    /// matches this core.  Falls back to the first frame if no match is found
    /// (single-core / unexpected topology), which is correct for the boot core.
    unsafe fn this_core_gicr() -> usize {
        let want = this_core_affinity();
        let mut frame = GICR_BASE;
        // RK3588 has 8 cores; cap the walk so a malformed TYPER can't loop.
        for _ in 0..8 {
            let typer = unsafe { r64(frame + GICR_TYPER) };
            let aff = (typer >> 32) & 0xFFFF_FFFF;
            if aff == want {
                return frame;
            }
            if typer & GICR_TYPER_LAST != 0 {
                break;
            }
            frame += GICR_STRIDE;
        }
        GICR_BASE
    }

    pub fn init_distributor() {
        // Enable affinity routing + non-secure Group 1 at the distributor.
        // TF-A typically pre-initialises this, so read-modify-write rather than
        // clobber, then wait for the write to retire (RWP).
        // Safety: GICD_BASE is the distributor MMIO window; single-threaded boot.
        unsafe {
            let mut ctlr = r32(GICD_BASE + GICD_CTLR);
            ctlr |= GICD_CTLR_ARE_NS | GICD_CTLR_EN_GRP1NS;
            w32(GICD_BASE + GICD_CTLR, ctlr);
            while r32(GICD_BASE + GICD_CTLR) & GICD_CTLR_RWP != 0 {}
        }
    }

    pub fn init_cpu_interface() {
        // Safety: programs this core's redistributor MMIO and the per-core
        // ICC_*_EL1 system registers; single-threaded cooperative kernel.
        unsafe {
            // 1. Wake this core's redistributor and wait for it to power up.
            let gicr = this_core_gicr();
            let waker = r32(gicr + GICR_WAKER) & !GICR_WAKER_PROCESSOR_SLEEP;
            w32(gicr + GICR_WAKER, waker);
            while r32(gicr + GICR_WAKER) & GICR_WAKER_CHILDREN_ASLEEP != 0 {}

            // 2. Enable system-register access to the CPU interface (SRE.SRE=1).
            let mut sre: u64;
            core::arch::asm!("mrs {}, ICC_SRE_EL1", out(reg) sre,
                options(nomem, nostack, preserves_flags));
            sre |= 1;
            core::arch::asm!("msr ICC_SRE_EL1, {}", "isb", in(reg) sre,
                options(nostack, preserves_flags));

            // 3. Unmask all priorities, EOImode=0 (drop+deactivate together),
            //    enable Group 1 interrupts at the CPU interface.
            core::arch::asm!("msr ICC_PMR_EL1, {}", in(reg) 0xFFu64,
                options(nomem, nostack, preserves_flags));
            core::arch::asm!("msr ICC_CTLR_EL1, {}", in(reg) 0u64,
                options(nomem, nostack, preserves_flags));
            core::arch::asm!("msr ICC_IGRPEN1_EL1, {}", "isb", in(reg) 1u64,
                options(nostack, preserves_flags));
        }
    }

    pub fn enable_irq(irq_id: u32, priority: u8) {
        if irq_id >= 1020 {
            return;
        }
        // Safety: writes within the distributor / this core's redistributor MMIO
        // windows; `irq_id` is bounds-checked; single-threaded boot/IRQ setup.
        unsafe {
            if irq_id < 32 {
                // SGI/PPI (e.g. virtual-timer PPI 27): per-core redistributor.
                let gicr = this_core_gicr();
                let grp = r32(gicr + GICR_IGROUPR0) | (1 << irq_id);
                w32(gicr + GICR_IGROUPR0, grp); // Group 1 NS
                ((gicr + GICR_IPRIORITYR + irq_id as usize) as *mut u8).write_volatile(priority);
                w32(gicr + GICR_ISENABLER0, 1 << irq_id);
            } else {
                // SPI: distributor, routed to this core by affinity.
                let reg_index = (irq_id / 32) as usize;
                let bit = 1u32 << (irq_id % 32);
                let igroupr = GICD_BASE + GICD_IGROUPR + reg_index * 4;
                w32(igroupr, r32(igroupr) | bit); // Group 1 NS
                ((GICD_BASE + GICD_IPRIORITYR + irq_id as usize) as *mut u8)
                    .write_volatile(priority);
                w64(
                    GICD_BASE + GICD_IROUTER + (irq_id as usize) * 8,
                    this_core_affinity(),
                );
                w32(GICD_BASE + GICD_ISENABLER + reg_index * 4, bit);
            }
        }
    }

    pub fn disable_irq(irq_id: u32) {
        if irq_id >= 1020 {
            return;
        }
        unsafe {
            if irq_id < 32 {
                let gicr = this_core_gicr();
                w32(gicr + 0x180, 1 << irq_id);
            } else {
                let reg_index = (irq_id / 32) as usize;
                w32(GICD_BASE + 0x180 + reg_index * 4, 1 << (irq_id % 32));
            }
        }
    }

    pub fn acknowledge_interrupt() -> Option<u32> {
        let iar: u64;
        // Safety: reading ICC_IAR1_EL1 acknowledges the highest-priority pending
        // Group 1 interrupt; volatile via asm so it is not reordered/elided.
        unsafe {
            core::arch::asm!("mrs {}, ICC_IAR1_EL1", out(reg) iar,
                options(nomem, nostack, preserves_flags));
        }
        let irq = (iar & 0x00FF_FFFF) as u32; // INTID is 24 bits in GICv3
        if irq >= 1020 {
            None // 1020–1023 are special/spurious IDs
        } else {
            Some(irq)
        }
    }

    pub fn end_interrupt(irq_id: u32) {
        // Safety: ICC_EOIR1_EL1 must be written exactly once per acknowledged
        // Group 1 interrupt; single-threaded cooperative kernel.
        unsafe {
            core::arch::asm!("msr ICC_EOIR1_EL1, {}", in(reg) irq_id as u64,
                options(nomem, nostack, preserves_flags));
        }
    }
}

#[cfg(feature = "soc-rk3588")]
pub use gicv3::*;
