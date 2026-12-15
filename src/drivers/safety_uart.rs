//! Second PL011 of the QEMU `virt` machine (2026-11-21, feature
//! `safety-link-qemu`): the bench transport of the safety link.
//!
//! On the ICU monitor the safety MCU hangs off SPI; QEMU has no such bus, so
//! `make test-safety-host-link` runs the link over the machine's second
//! serial port (`-serial chardev:...` twice gives `pl011@9040000`, QEMU
//! `hw/arm/virt.c` VIRT_SECURE_UART slot, non-secure when EL3 is off) to
//! `tools/safety_mcu_emu`.  Never built for a board (`safety_link_svc.rs`
//! refuses `safety-link-qemu` + `soc-rk3588`).
//!
//! The port exists ONLY when QEMU was given a second `-serial`; touching the
//! address otherwise is an external abort.  That is why this driver is behind
//! the bench feature and not probed at runtime.
//!
//! Polled, no interrupt: QEMU holds bytes back while the RX FIFO is full
//! (`pl011_can_receive`), so a slow poll delays frames but loses none.  The
//! low 1 GiB of the QEMU map is device memory (`vm.rs`), so the window is
//! mapped.  Core 0 only (called from `safety_link_svc::tick`).

const BASE: usize = 0x0904_0000;
const DR: usize = 0x00;
const FR: usize = 0x18;
const IBRD: usize = 0x24;
const FBRD: usize = 0x28;
const LCRH: usize = 0x2c;
const CR: usize = 0x30;
const IMSC: usize = 0x38;
const ICR: usize = 0x44;
const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;
const LCRH_FEN: u32 = 1 << 4;
const LCRH_WLEN_8BIT: u32 = 0b11 << 5;
const CR_UARTEN: u32 = 1 << 0;
const CR_TXE: u32 = 1 << 8;
const CR_RXE: u32 = 1 << 9;
/// A full TX FIFO that never drains (no peer on the socket) must not hang
/// the pump: after this many polls the rest of the frame is dropped.  The
/// link treats a cut frame as a CRC failure and the peer resynchronises.
const TX_SPIN_MAX: u32 = 200_000;

fn rd(off: usize) -> u32 {
    // Safety: BASE is the PL011 MMIO window of QEMU `virt`'s second UART,
    // present because this module is only built for the QEMU bench; `off` is
    // one of the register constants above.
    unsafe { core::ptr::read_volatile((BASE + off) as *const u32) }
}

fn wr(off: usize, v: u32) {
    // Safety: as `rd`.
    unsafe { core::ptr::write_volatile((BASE + off) as *mut u32, v) }
}

/// 8N1, FIFOs on, no interrupts.  The baud divisors are ignored by QEMU and
/// set only so the registers hold a legal value (115200 at 24 MHz).
pub fn init() {
    wr(CR, 0);
    wr(IMSC, 0);
    wr(ICR, 0x7ff);
    wr(IBRD, 13);
    wr(FBRD, 1);
    wr(LCRH, LCRH_FEN | LCRH_WLEN_8BIT);
    wr(CR, CR_UARTEN | CR_TXE | CR_RXE);
}

/// Whatever the RX FIFO holds, up to `buf.len()`.
pub fn read(buf: &mut [u8]) -> usize {
    let mut n = 0;
    for slot in buf.iter_mut() {
        if rd(FR) & FR_RXFE != 0 {
            break;
        }
        #[allow(clippy::cast_possible_truncation)]
        let byte = rd(DR) as u8;
        *slot = byte;
        n += 1;
    }
    n
}

/// Writes `bytes`; returns how many went out (fewer only when the FIFO
/// stayed full for `TX_SPIN_MAX` polls).
pub fn write(bytes: &[u8]) -> usize {
    for (i, &b) in bytes.iter().enumerate() {
        let mut spins = 0u32;
        while rd(FR) & FR_TXFF != 0 {
            spins += 1;
            if spins > TX_SPIN_MAX {
                return i;
            }
            core::hint::spin_loop();
        }
        wr(DR, u32::from(b));
    }
    bytes.len()
}
