//! Header UART of the RK3588: Synopsys DesignWare APB UART (16550
//! compatible), polled (2026-11-30, sensor sources).
//!
//! The console UART (`uart.rs`, UART2) is a separate driver with its own
//! history; this one serves the header UARTs the operator enables through
//! `hw_bus` (`bus enable uart0|uart3`).  Callers go through `hw_bus::uart`,
//! never here directly, so ownership, pin conflicts and the enable state
//! apply.
//!
//! Register layout: `reg-shift = 2`, `reg-io-width = 4` in the 5B DTS
//! (`serial@fd890000`, `serial@feb60000`), so register n is a 32-bit word at
//! `n * 4`.  Offsets and bits are the 16550 set plus the DesignWare `USR`
//! (DW_apb_uart databook; Linux `drivers/tty/serial/8250/8250_dw.c`).
//!
//! No interrupt: `read` is called from the service pump.  The RX FIFO holds
//! 64 bytes, which is why `hw_bus_policy::UART_DEFAULT_BAUD` is slow; an
//! overrun is counted (`overruns`) and shown to the operator, and the
//! protocol above checks every frame, so lost bytes become dropped frames,
//! never wrong values.
//!
//! BOARD-VERIFY: written from the references above, not yet run on silicon.

use core::sync::atomic::{AtomicU32, Ordering};

/// `serial@fd890000` (UART0) and `serial@feb60000` (UART3) in the 5B DTS.
const UART0_BASE: usize = 0xFD89_0000;
const UART3_BASE: usize = 0xFEB6_0000;

const RBR_THR_DLL: usize = 0x00;
const IER_DLH: usize = 0x04;
const FCR: usize = 0x08;
const LCR: usize = 0x0C;
const MCR: usize = 0x10;
const LSR: usize = 0x14;
/// DesignWare UART status register (busy flag; reading it clears the
/// busy-detect condition).
const USR: usize = 0x7C;

const LCR_8N1: u32 = 0x03;
const LCR_DLAB: u32 = 0x80;
const FCR_ENABLE_CLEAR: u32 = 0x07; // FIFO on, clear RX and TX
const LSR_DR: u32 = 1 << 0;
const LSR_OE: u32 = 1 << 1;
const LSR_THRE: u32 = 1 << 5;

/// A TX FIFO that never drains must not hang the pump.
const TX_SPIN_MAX: u32 = 200_000;
/// The DesignWare core ignores an LCR write while it is busy (a character
/// arriving during setup); retry this often.
const LCR_TRIES: u32 = 64;

static OVERRUNS: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];

/// One enabled header UART.
#[derive(Clone, Copy, Debug)]
pub struct Port {
    base: usize,
    slot: usize,
}

impl Port {
    /// `None` for a controller this driver has no verified base for.
    pub fn for_controller(n: u8) -> Option<Port> {
        match n {
            0 => Some(Port {
                base: UART0_BASE,
                slot: 0,
            }),
            3 => Some(Port {
                base: UART3_BASE,
                slot: 1,
            }),
            _ => None,
        }
    }

    fn rd(self, off: usize) -> u32 {
        // SAFETY: `base` is one of the two DTS UART windows above, inside
        // the device-mapped peripheral range; `off` is a register constant.
        unsafe { core::ptr::read_volatile((self.base + off) as *const u32) }
    }

    fn wr(self, off: usize, v: u32) {
        // SAFETY: as `rd`.
        unsafe { core::ptr::write_volatile((self.base + off) as *mut u32, v) }
    }

    /// Write LCR and prove it took (DesignWare busy-detect).
    fn set_lcr(self, v: u32) -> Result<(), &'static str> {
        for _ in 0..LCR_TRIES {
            self.wr(LCR, v);
            if self.rd(LCR) & 0xFF == v {
                return Ok(());
            }
            // Busy: drain what arrived, clear the busy condition, retry.
            self.wr(FCR, FCR_ENABLE_CLEAR);
            let _ = self.rd(RBR_THR_DLL);
            let _ = self.rd(USR);
        }
        Err("uart: line control write refused (controller busy)")
    }

    /// 8N1, FIFOs on, no interrupts, no flow control.  The clock and the
    /// pins are the caller's (`hw_bus` bring-up order: clock, this, pins).
    /// Every step is read back, so a gated clock or a wrong base is an
    /// error here, not a silent dead port.
    pub fn init(self, divisor: u16) -> Result<(), &'static str> {
        if divisor == 0 {
            return Err("uart: zero divisor");
        }
        self.wr(IER_DLH, 0);
        self.wr(FCR, FCR_ENABLE_CLEAR);
        self.wr(MCR, 0);
        self.set_lcr(LCR_DLAB | LCR_8N1)?;
        self.wr(RBR_THR_DLL, u32::from(divisor & 0xFF));
        self.wr(IER_DLH, u32::from(divisor >> 8));
        let back = (self.rd(RBR_THR_DLL) & 0xFF) | ((self.rd(IER_DLH) & 0xFF) << 8);
        self.set_lcr(LCR_8N1)?;
        if back != u32::from(divisor) {
            return Err("uart: divisor did not read back (clock off?)");
        }
        self.wr(IER_DLH, 0);
        self.wr(FCR, FCR_ENABLE_CLEAR);
        OVERRUNS[self.slot].store(0, Ordering::Relaxed);
        Ok(())
    }

    /// Whatever the RX FIFO holds, up to `buf.len()`.
    pub fn read(self, buf: &mut [u8]) -> usize {
        let mut n = 0;
        for slot in buf.iter_mut() {
            let lsr = self.rd(LSR);
            if lsr & LSR_OE != 0 {
                OVERRUNS[self.slot].fetch_add(1, Ordering::Relaxed);
            }
            if lsr & LSR_DR == 0 {
                break;
            }
            #[allow(clippy::cast_possible_truncation)]
            let byte = self.rd(RBR_THR_DLL) as u8;
            *slot = byte;
            n += 1;
        }
        n
    }

    /// Writes `bytes`; returns how many went out (fewer only when the
    /// transmitter stayed full for `TX_SPIN_MAX` polls).
    pub fn write(self, bytes: &[u8]) -> usize {
        for (i, &b) in bytes.iter().enumerate() {
            let mut spins = 0u32;
            while self.rd(LSR) & LSR_THRE == 0 {
                spins += 1;
                if spins > TX_SPIN_MAX {
                    return i;
                }
                core::hint::spin_loop();
            }
            self.wr(RBR_THR_DLL, u32::from(b));
        }
        bytes.len()
    }

    /// Receiver overruns since `init` (bytes lost because the poll was late).
    pub fn overruns(self) -> u32 {
        OVERRUNS[self.slot].load(Ordering::Relaxed)
    }
}
