use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::arch::aarch64;
use crate::drivers::{gic, npu, timer};

// Safety: __exception_vectors_start is defined by the linker script and placed at the 2 KiB-aligned exception vector table; only its address is taken (via addr_of!), never dereferenced.
unsafe extern "C" {
    static __exception_vectors_start: u8;
    static __text_end: u8;
    static __stack_guard_start: u8;
    static __stack_guard_end: u8;
}

static TIMER_TICK_PENDING: AtomicBool = AtomicBool::new(false);
static IRQ_COUNTER: AtomicU32 = AtomicU32::new(0);
/// RK3588 freeze deadman (input bring-up debug): armed with a timer-tick
/// countdown right before a suspected-fatal operation. If the operation
/// completes, the caller disarms; if the core wedges, the timer IRQ keeps
/// firing, the countdown expires, and the handler prints the interrupted
/// PC (ELR) so the stuck address can be symbolicated offline. Re-arms
/// itself for up to 3 samples spaced ~1 s to show whether the PC moves.
static DEADMAN_TICKS: AtomicU32 = AtomicU32::new(0);
static DEADMAN_SAMPLES: AtomicU32 = AtomicU32::new(0);

pub fn arm_deadman(ticks: u32) {
    DEADMAN_SAMPLES.store(0, Ordering::Relaxed);
    DEADMAN_TICKS.store(ticks, Ordering::Release);
}

pub fn disarm_deadman() {
    DEADMAN_TICKS.store(0, Ordering::Release);
    DEADMAN_SAMPLES.store(0, Ordering::Relaxed);
}

#[inline]
fn deadman_tick() {
    let v = DEADMAN_TICKS.load(Ordering::Relaxed);
    if v == 0 {
        return;
    }
    if v > 1 {
        DEADMAN_TICKS.store(v - 1, Ordering::Relaxed);
        return;
    }
    // Countdown expired: sample the interrupted context. ELR_EL1 still holds
    // the preempted PC at this point (no nested exception has retired).
    let elr: u64;
    let spsr: u64;
    let sample = DEADMAN_SAMPLES.fetch_add(1, Ordering::Relaxed);
    // Safety: mrs reads of EL1 exception-return registers inside the IRQ
    // handler; both are valid here.
    unsafe {
        core::arch::asm!("mrs {}, elr_el1", out(reg) elr, options(nomem, nostack));
        core::arch::asm!("mrs {}, spsr_el1", out(reg) spsr, options(nomem, nostack));
    }
    let mut u = crate::drivers::uart::Uart::new();
    u.write(b"nexusai: deadman sample=");
    u.write_dec(sample);
    u.write(b" pc=0x");
    u.write_hex_u64(elr);
    u.write(b" spsr=0x");
    u.write_hex_u64(spsr);
    u.write_line("");
    if sample + 1 < 3 {
        DEADMAN_TICKS.store(500, Ordering::Relaxed); // ~1 s at the 500 Hz tick
    } else {
        DEADMAN_TICKS.store(0, Ordering::Relaxed);
    }
}
/// Last IRQ id observed by the GIC handler that we did not recognise.
/// Written from the IRQ handler with `Release`; read from EL1 task context
/// (e.g. CLI status) with `Acquire` so the read is never torn relative to
/// the matching write.
static UNKNOWN_IRQ_LAST: AtomicU32 = AtomicU32::new(0xFFFF);

pub fn install_vectors() {
    let base = core::ptr::addr_of!(__exception_vectors_start) as usize;
    aarch64::set_vbar_el1(base);
}

pub fn init_irq_routing() {
    gic::init_distributor();
    gic::enable_irq(timer::VIRTUAL_TIMER_IRQ_ID, 0x20);
    gic::enable_irq(npu::NPU_IRQ_ID, 0x40);
    gic::init_cpu_interface();
}

pub fn init_secondary_irq_routing() {
    // Secondary cores only need their private virtual timer PPI and a live
    // CPU interface. Shared SPIs remain routed through the primary core.
    gic::enable_irq(timer::VIRTUAL_TIMER_IRQ_ID, 0x20);
    gic::init_cpu_interface();
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: per-tick timer signal helpers.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn signal_timer_tick() {
    TIMER_TICK_PENDING.store(true, Ordering::Release);
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: per-tick timer signal helpers.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn take_timer_tick() -> bool {
    TIMER_TICK_PENDING.swap(false, Ordering::AcqRel)
}

/// RAII end-of-interrupt guard.
///
/// `gic::end_interrupt(irq_id)` MUST be called for every IRQ that
/// `acknowledge_interrupt` returned, otherwise the GIC keeps the priority
/// raised and that IRQ is permanently masked.  Wrapping the EOI in `Drop`
/// guarantees it fires even if the handler body panics, diverges, or is
/// rewritten to early-return on some path.
struct EoiGuard {
    irq_id: u32,
}

impl Drop for EoiGuard {
    #[inline]
    fn drop(&mut self) {
        gic::end_interrupt(self.irq_id);
    }
}

fn handle_irq() -> bool {
    let mut timer_tick = false;
    if let Some(irq_id) = gic::acknowledge_interrupt() {
        // Establish the EOI guard *first*: any divergence below (panic in
        // the handler body, future early-return path) still drops the guard
        // and signals end-of-interrupt to the GIC.
        let _eoi = EoiGuard { irq_id };
        IRQ_COUNTER.fetch_add(1, Ordering::Relaxed);
        if irq_id == timer::VIRTUAL_TIMER_IRQ_ID {
            timer_tick = true;
            timer::handle_virtual_timer_irq();
            if aarch64::get_core_id() == 0 {
                crate::kernel::rtos_service::on_tick(aarch64::counter_value());
                signal_timer_tick();
                deadman_tick();
                // FAULT: IRQ-side watchdog pet, gated on proven progress.
                // `test-no-timer-irq` drops it to mimic the 5B no-BL31 chain.
                if !cfg!(feature = "test-no-timer-irq") {
                    crate::kernel::fault::on_timer_irq();
                }
            }
        } else if irq_id == npu::NPU_IRQ_ID {
            npu::handle_mmio_irq();
        } else if cfg!(feature = "codec-es8388")
            && Some(irq_id) == crate::drivers::audio_es8388::I2S_IRQ_ID
        {
            // Live speech playback (2026-12-13): refill the codec I2S TX
            // FIFO from the PCM ring.  Lock-free and heap-free by
            // construction.  2026-12-16: the id is the board table's I2S
            // `interrupts` (5B I2S1 = 213 as before, 5 Plus / 5 Ultra
            // I2S0 = 212), gated on the codec feature, not the 5B.
            crate::drivers::audio_es8388::handle_tx_irq();
        } else {
            UNKNOWN_IRQ_LAST.store(irq_id, Ordering::Release);
        }
        #[cfg(feature = "driver-modules")]
        crate::kernel::el1_service::handle_irq(irq_id);
        // `_eoi` drops here, calling `gic::end_interrupt(irq_id)`.
    }
    timer_tick
}

#[unsafe(no_mangle)]
pub extern "C" fn irq_current_el_spx_handler() {
    handle_irq();
}

#[unsafe(no_mangle)]
pub extern "C" fn irq_lower_el_aarch64_handler(frame: *mut crate::kernel::process::SavedRegisters) {
    let timer_tick = handle_irq();
    #[cfg(feature = "rtos-preempt")]
    if timer_tick && !frame.is_null() && aarch64::get_core_id() == 0 {
        crate::kernel::rtos_service::note_preemption();
        // Safety: the lower-EL assembly entry supplies its complete live trap
        // frame. The selector copies another saved frame before ERET.
        unsafe {
            crate::kernel::process::switch_from_trap(&mut *frame);
        }
    }
    #[cfg(not(feature = "rtos-preempt"))]
    let _ = (timer_tick, frame);
}

pub fn irq_counter() -> u32 {
    IRQ_COUNTER.load(Ordering::Relaxed)
}

pub fn unknown_irq_last() -> u32 {
    // Acquire pairs with the Release write inside the IRQ handler so EL1
    // task readers always observe a non-torn value.
    UNKNOWN_IRQ_LAST.load(Ordering::Acquire)
}

#[cold]
#[unsafe(no_mangle)]
pub extern "C" fn exception_default_handler(saved_regs: *const u64) -> ! {
    // Fatal path.  Mask all exceptions on this core (no IRQ re-entry mid-dump)
    // and seize the UART so the dump prints contiguously even while sibling
    // cores are mid-write.  Without the panic gate, the TX lock's force-break
    // recovery lets another core steal the UART and shred the trap output.
    crate::arch::aarch64::disable_interrupts();
    crate::drivers::uart::begin_panic_uart();
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write_line("!!! EXCEPTION TRAP !!!");
    let esr: u64;
    let elr: u64;
    let far: u64;
    let sp_val: u64;
    let spsr: u64;
    // Safety: mrs reads from EL1 system registers (ESR_EL1, ELR_EL1, FAR_EL1, SPSR_EL1) which are valid and accessible at EL1; the out(reg) constraints correctly bind the output to local u64 variables with no aliasing.
    unsafe {
        core::arch::asm!("mrs {}, esr_el1", out(reg) esr);
        core::arch::asm!("mrs {}, elr_el1", out(reg) elr);
        core::arch::asm!("mrs {}, far_el1", out(reg) far);
        core::arch::asm!("mov {}, sp", out(reg) sp_val);
        core::arch::asm!("mrs {}, spsr_el1", out(reg) spsr);
    }
    uart.write("CORE=".as_bytes());
    // Logical core id (Aff0|Aff1): RK3588 numbers cores in Aff1, so the
    // raw `mpidr & 0xFF` printed CORE=0 for every core on the board.
    uart.write_dec(crate::arch::aarch64::get_core_id() as u32);
    uart.write_line("");
    uart.write("ESR=0x".as_bytes());
    uart.write_hex_u64(esr);
    uart.write(" ELR=0x".as_bytes());
    uart.write_hex_u64(elr);
    uart.write(" FAR=0x".as_bytes());
    uart.write_hex_u64(far);
    uart.write_line("");
    uart.write("SP=0x".as_bytes());
    uart.write_hex_u64(sp_val);
    // Decode exception class from ESR bits [31:26]
    let ec = (esr >> 26) & 0x3F;
    let il = (esr >> 25) & 0x1;
    let iss = esr & 0x01FF_FFFF;
    uart.write(" EC=".as_bytes());
    uart.write_hex_u64(ec);
    uart.write(" IL=".as_bytes());
    uart.write_hex_u64(il);
    uart.write(" ISS=0x".as_bytes());
    uart.write_hex_u64(iss);
    uart.write_line("");

    // SPSR with PSTATE.IL (bit 20) broken out: lets us distinguish a genuine
    // UDF/undefined-encoding execution (EC=0x00, IL clear) from an illegal
    // exception-return / illegal-execution-state event without a manual decode.
    uart.write("SPSR=0x".as_bytes());
    uart.write_hex_u64(spsr);
    uart.write(" PSTATE.IL=".as_bytes());
    uart.write_hex_u64((spsr >> 20) & 0x1);
    uart.write_line("");

    if ec == 0x20 || ec == 0x21 {
        // Instruction Abort (lower/current EL).  ISS carries IFSC (no WnR).
        // This is what a corrupted RET/BLR into the now-NX low DRAM raises:
        // FAR holds the wild branch target and ELR the faulting fetch address.
        let ifsc = iss & 0x3F;
        uart.write("IA: IFSC=0x".as_bytes());
        uart.write_hex_u64(ifsc);
        uart.write(" IA_CLASS=".as_bytes());
        match ifsc {
            0x04..=0x07 => uart.write("translation".as_bytes()),
            0x08..=0x0B => uart.write("access_flag".as_bytes()),
            0x0C..=0x0F => uart.write("permission".as_bytes()),
            0x10 => uart.write("sync_external".as_bytes()),
            0x14..=0x17 => uart.write("sync_external_table_walk".as_bytes()),
            _ => uart.write("other".as_bytes()),
        }
        uart.write_line("");
    }

    if ec == 0x24 || ec == 0x25 {
        // Data Abort details are encoded in ISS for EC 0x24/0x25.
        let dfsc = iss & 0x3F;
        let wnr = (iss >> 6) & 0x1;
        let s1ptw = (iss >> 7) & 0x1;
        let fnv = (iss >> 10) & 0x1;
        let isv = (iss >> 24) & 0x1;
        uart.write("DA: DFSC=0x".as_bytes());
        uart.write_hex_u64(dfsc);
        uart.write(" WnR=".as_bytes());
        uart.write_hex_u64(wnr);
        uart.write(" S1PTW=".as_bytes());
        uart.write_hex_u64(s1ptw);
        uart.write(" FnV=".as_bytes());
        uart.write_hex_u64(fnv);
        uart.write(" ISV=".as_bytes());
        uart.write_hex_u64(isv);
        uart.write_line("");

        uart.write("DA_CLASS=".as_bytes());
        match dfsc {
            0x04..=0x07 => uart.write("translation".as_bytes()),
            0x08..=0x0B => uart.write("access_flag".as_bytes()),
            0x0C..=0x0F => uart.write("permission".as_bytes()),
            0x10 => uart.write("sync_external".as_bytes()),
            0x11 => uart.write("sync_tag_check_or_external_lvl1".as_bytes()),
            0x14..=0x17 => uart.write("sync_external_table_walk".as_bytes()),
            0x18 => uart.write("sync_parity_or_ecc".as_bytes()),
            0x1C..=0x1F => uart.write("parity_or_ecc_table_walk".as_bytes()),
            0x21 => uart.write("alignment".as_bytes()),
            0x22 => uart.write("debug_event".as_bytes()),
            _ => uart.write("other".as_bytes()),
        }
        uart.write_line("");
    }

    if !saved_regs.is_null() {
        /// Maximum register slot index in the boot.S trap-frame.
        const MAX_REG_SLOT: usize = 31;
        let saved_slot = |slot: usize| -> u64 {
            if slot > MAX_REG_SLOT {
                return 0xDEAD_DEAD_DEAD_DEAD;
            }
            // Safety: `saved_regs` points to the register save area created by
            // the exception vector entry in boot.S. It contains 32 u64 slots.
            unsafe { *saved_regs.add(slot) }
        };
        let reg = |num: usize| -> u64 {
            match num {
                0 => saved_slot(30),
                1 => saved_slot(31),
                2 => saved_slot(28),
                3 => saved_slot(29),
                4 => saved_slot(26),
                5 => saved_slot(27),
                6 => saved_slot(24),
                7 => saved_slot(25),
                8 => saved_slot(22),
                9 => saved_slot(23),
                10 => saved_slot(20),
                11 => saved_slot(21),
                12 => saved_slot(18),
                13 => saved_slot(19),
                14 => saved_slot(16),
                15 => saved_slot(17),
                16 => saved_slot(14),
                17 => saved_slot(15),
                18 => saved_slot(12),
                19 => saved_slot(13),
                20 => saved_slot(10),
                21 => saved_slot(11),
                22 => saved_slot(8),
                23 => saved_slot(9),
                24 => saved_slot(6),
                25 => saved_slot(7),
                26 => saved_slot(4),
                27 => saved_slot(5),
                28 => saved_slot(2),
                29 => saved_slot(3),
                30 => saved_slot(0),
                _ => 0xDEAD_DEAD_DEAD_DEAD,
            }
        };
        uart.write("X0=0x".as_bytes());
        uart.write_hex_u64(reg(0));
        uart.write(" X1=0x".as_bytes());
        uart.write_hex_u64(reg(1));
        uart.write(" X2=0x".as_bytes());
        uart.write_hex_u64(reg(2));
        uart.write(" X3=0x".as_bytes());
        uart.write_hex_u64(reg(3));
        uart.write_line("");
        uart.write("X20=0x".as_bytes());
        uart.write_hex_u64(reg(20));
        uart.write(" X21=0x".as_bytes());
        uart.write_hex_u64(reg(21));
        uart.write(" X24=0x".as_bytes());
        uart.write_hex_u64(reg(24));
        uart.write(" X28=0x".as_bytes());
        uart.write_hex_u64(reg(28));
        uart.write_line("");
        uart.write("X29=0x".as_bytes());
        uart.write_hex_u64(reg(29));
        uart.write(" X30=0x".as_bytes());
        uart.write_hex_u64(reg(30));
        uart.write_line("");

        // Call-clobbered scratch + indirect-call holders. X16/X17 are the
        // AArch64 IP0/IP1 scratch registers — PLT-style indirect call
        // sequences typically load the target into X16 (or X17) and `blr` it,
        // so a wild branch target is most often still resident in one of
        // these slots at trap time.
        uart.write("X8=0x".as_bytes());
        uart.write_hex_u64(reg(8));
        uart.write(" X9=0x".as_bytes());
        uart.write_hex_u64(reg(9));
        uart.write(" X10=0x".as_bytes());
        uart.write_hex_u64(reg(10));
        uart.write(" X11=0x".as_bytes());
        uart.write_hex_u64(reg(11));
        uart.write_line("");
        uart.write("X12=0x".as_bytes());
        uart.write_hex_u64(reg(12));
        uart.write(" X13=0x".as_bytes());
        uart.write_hex_u64(reg(13));
        uart.write(" X14=0x".as_bytes());
        uart.write_hex_u64(reg(14));
        uart.write(" X15=0x".as_bytes());
        uart.write_hex_u64(reg(15));
        uart.write_line("");
        uart.write("X16=0x".as_bytes());
        uart.write_hex_u64(reg(16));
        uart.write(" X17=0x".as_bytes());
        uart.write_hex_u64(reg(17));
        uart.write(" X18=0x".as_bytes());
        uart.write_hex_u64(reg(18));
        uart.write(" X19=0x".as_bytes());
        uart.write_hex_u64(reg(19));
        uart.write_line("");

        // Dump the 32-bit instruction word at ELR if it points into the
        // 1 GiB RAM window we know is mapped (QEMU virt RAM is 0x40000000+,
        // kernel image + heap fit comfortably below 0x48000000). For EC=0x25
        // this is the load/store that actually faulted; for EC=0x21 it is
        // the bogus first instruction the CPU tried to fetch. Either way the
        // raw bits let us decode which base register decided FAR.
        // Dump the instruction word at ELR if it lands in mapped DRAM.  The
        // window is board-specific: the rk3588 image links text at 0x0048_0000
        // and identity-maps DRAM up to the 0xF000_0000 peripheral base, so the
        // old QEMU-only 0x4000_0000..0x4800_0000 guard never fired on hardware
        // (e.g. the observed 0x2DB900 trap printed no INSN_AT_ELR at all).
        // On rk3588 the only mapped-RAM hole in [0x20_0000, 0xF000_0000) is the
        // stack-guard page (deliberately invalidated). Reading there would
        // nested-fault the dumper, so exclude it. (NX-below-text is still mapped
        // for *reads*, so it stays in-window.)
        #[cfg(feature = "soc-rk3588")]
        let elr_in_dram = {
            let gs = core::ptr::addr_of!(__stack_guard_start) as u64;
            let ge = core::ptr::addr_of!(__stack_guard_end) as u64;
            elr >= 0x0020_0000 && elr < 0xF000_0000 && (elr & 0x3) == 0 && !(elr >= gs && elr < ge)
        };
        #[cfg(not(feature = "soc-rk3588"))]
        let elr_in_dram = (0x4000_0000..0x8000_0000).contains(&elr) && elr.trailing_zeros() >= 2;
        if elr_in_dram {
            // Safety: aligned 4-byte read inside the RAM window mapped at
            // boot; best-effort crash telemetry on an already-fatal path.
            let insn = unsafe { *(elr as *const u32) };
            uart.write("INSN_AT_ELR=0x".as_bytes());
            uart.write_hex_u64(u64::from(insn));
            uart.write_line("");
        }

        let fp0 = reg(29);
        let lr0 = reg(30);
        uart.write("BT0_FP=0x".as_bytes());
        uart.write_hex_u64(fp0);
        uart.write(" BT0_LR=0x".as_bytes());
        uart.write_hex_u64(lr0);
        uart.write_line("");

        // Guard against re-trapping on wild frame pointers by only walking
        // addresses that look like nearby, aligned stack frames.
        let plausible_stack = |addr: u64, sp_base: u64| -> bool {
            if (addr & 0x7) != 0 {
                return false;
            }
            let min = sp_base.saturating_sub(2 * 1024 * 1024);
            let max = sp_base.saturating_add(2 * 1024 * 1024);
            addr >= min && addr <= max
        };

        let mut fp = fp0;
        let mut depth = 1u32;
        while depth <= 24 {
            if !plausible_stack(fp, sp_val) {
                uart.write("BT_STOP_BAD_FP=0x".as_bytes());
                uart.write_hex_u64(fp);
                uart.write_line("");
                break;
            }
            // Safety: guarded by `plausible_stack` (aligned and near current SP)
            // and read-only; this is best-effort crash telemetry.
            let next_fp = unsafe { *(fp as *const u64) };
            // Safety: `fp + 8` is the saved LR slot in AArch64 frame records.
            let next_lr = unsafe { *((fp as *const u64).add(1)) };
            uart.write("BT".as_bytes());
            uart.write_dec(depth);
            uart.write("_FP=0x".as_bytes());
            uart.write_hex_u64(next_fp);
            uart.write(" LR=0x".as_bytes());
            uart.write_hex_u64(next_lr);
            uart.write_line("");
            if next_fp <= fp {
                uart.write("BT_STOP_NON_MONO".as_bytes());
                uart.write_line("");
                break;
            }
            fp = next_fp;
            depth += 1;
        }

        // Compact text-range scan: walk 64 words above SP and print only
        // words that fall inside [__exception_vectors_start, __text_end).
        // This survives the expect-script 20 s UART budget regardless of
        // how many words are scanned, and exposes the first real call-site
        // LR even when the BT walk stops inside the gap.
        let text_lo = core::ptr::addr_of!(__exception_vectors_start) as u64;
        let text_hi = core::ptr::addr_of!(__text_end) as u64;
        let sp = sp_val as *const u64;
        uart.write("TS:".as_bytes());
        uart.write_line("");
        let mut i = 0u32;
        while i < 512 {
            // Safety: EL1 stack, fixed small window, crash telemetry only.
            let word = unsafe { *sp.add(i as usize) };
            if word >= text_lo && word < text_hi && word.trailing_zeros() >= 2 {
                uart.write("TS+0x".as_bytes());
                uart.write_hex_u64(u64::from(i) * 8);
                uart.write("=0x".as_bytes());
                uart.write_hex_u64(word);
                uart.write_line("");
            }
            i += 1;
        }

        // Memory-agent hard-fault capture. Runs AFTER the UART dump above so the
        // existing diagnostics are never perturbed, and BEFORE the halt loop.
        // We capture only Data Aborts (EC 0x24 = lower EL, 0x25 = current EL).
        // The boot.S prologue stores the trap frame as 16 reverse-ordered pairs
        // (slot 0 = x30, slot 1 = xzr, slot 2 = x28 ... slot 30 = x0, slot 31 =
        // x1), so we reconstruct the logical x0..x30 array via the SAME `reg()`
        // indexing the dump above already trusts — we never raw-cast the frame.
        #[cfg(feature = "memory-agent")]
        {
            if ec == 0x24 || ec == 0x25 {
                let mut logical: [u64; 31] = [0u64; 31];
                let mut n = 0usize;
                while n < 31 {
                    logical[n] = reg(n);
                    n += 1;
                }
                crate::kernel::memory_agent::record_hard_fault(&logical, esr, elr, far, sp_val);
            }
        }
    }
    // FAULT (2026-09-29): a fatal trap is a defined fault response, not a
    // park (review core-kernel-03, reliability-resilience-02,
    // audit-logging-observability-09).  Every EC — not only the data aborts
    // the memory agent captured above — lands in the persisted reset record;
    // the next boot prints and audits it.  fault-halt-debug builds park
    // inside safe_reset_with after releasing the UART, so a surviving
    // primary keeps its console (the pre-2026-09-29 behaviour).
    let mut rec = crate::kernel::fault_policy::ResetRecord::empty(
        crate::kernel::fault_policy::ResetReason::FatalTrap,
    );
    rec.core = crate::arch::aarch64::get_core_id() as u8;
    rec.esr = esr;
    rec.elr = elr;
    rec.far = far;
    crate::kernel::fault::note_core_faulted(rec.core as usize);
    crate::kernel::fault::safe_reset_with(rec)
}
