//! Minimal RK3588 SPI master — the **Rockchip** SPI controller
//! (`rockchip,rk3588-spi`, driver `spi-rockchip.c`), NOT the generic Synopsys
//! `DW_apb_ssi`. The register map + transaction model differ: separate
//! `TXDR@0x400`/`RXDR@0x800`, `SER@0x0c`, `BAUDR@0x10`, `SR@0x24`, `DFS_8=1`,
//! and a transfer programs `CTRLR1 = frames-1` then clocks exactly that many
//! frames. Used to talk to the RK806 PMIC on SPI2 CS0.
//!
//! hw-bus task 4 (2026-11-04): `SpiMaster` is only reachable through
//! `with_spi` (per-controller lock, IEC 62304 §5.5.2); `transfer_checked`
//! returns `Result<(), SpiError>` via the pure `classify`.
//!
//! Host-mountable: `baud_divider` is crate-free; the MMIO `SpiMaster` is behind
//! `#[cfg(target_os = "none")]`.

/// Compute the Rockchip SPI BAUDR for a target SCLK: `2 * ceil(src / (2*target))`
/// (the controller divides the functional clock by BAUDR; the divisor must be
/// even). Matches `spi-rockchip.c`'s `2 * DIV_ROUND_UP(freq, 2 * speed_hz)`.
pub fn baud_divider(src_hz: u32, target_hz: u32) -> u16 {
    if target_hz == 0 {
        return 0xFFFE;
    }
    let mut d = 2 * src_hz.div_ceil(2 * target_hz);
    d = d.clamp(2, 0xFFFE);
    d as u16
}

/// Transfer mode — `CTRLR0.XFM` [19:18] (`spi-rockchip.c` `CR0_XFM_TR 0x0`,
/// `CR0_XFM_TO 0x1`, `CR0_XFM_RO 0x2`).  RX-only is how mainline's
/// `spi_write_then_read` clocks the RK806 reply: the controller generates
/// SCLK for exactly `CTRLR1+1` frames with no TX data.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Xfm {
    TxRx,
    TxOnly,
    RxOnly,
}

/// Per-transaction SPI parameters that the RK806 MISO diagnostics sweep
/// (SOAK-10).  `mode` is the SPI mode (0..=3 → SCPH bit 6 / SCPOL bit 7),
/// `rsd` the RX sample delay in SCLK cycles (`CR0_RSD` [15:14], max 3 —
/// `rockchip,rx-sample-delay-ns` in the DTS), `sclk_hz` the target bit clock.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct SpiConfig {
    pub mode: u8,
    pub rsd: u8,
    pub sclk_hz: u32,
}

impl SpiConfig {
    /// What production used before SOAK-10: mode 0, no RX sample delay,
    /// DTS `spi-max-frequency` = 1 MHz.
    pub const RK806_DEFAULT: SpiConfig = SpiConfig {
        mode: 0,
        rsd: 0,
        sclk_hz: 1_000_000,
    };
}

/// Build `CTRLR0` for an 8-bit master transfer (field placement from
/// `spi-rockchip.c`: DFS[1:0]=1, SCPH bit 6, SCPOL bit 7, BHT bit 13 = 8-bit
/// APB transform, RSD[15:14], FRF[17:16]=0 motorola, XFM[19:18], OPM bit 20 =
/// 0 host).  Pure so the bit placement is host-tested.
pub fn ctrlr0_value(cfg: SpiConfig, xfm: Xfm) -> u32 {
    const CR0_DFS_8BIT: u32 = 0x1;
    const CR0_BHT_8BIT: u32 = 0x1 << 13;
    let scph = u32::from(cfg.mode & 0b01) << 6;
    let scpol = u32::from((cfg.mode >> 1) & 0b01) << 7;
    let rsd = u32::from(cfg.rsd.min(3)) << 14;
    let xfm = match xfm {
        Xfm::TxRx => 0b00u32,
        Xfm::TxOnly => 0b01,
        Xfm::RxOnly => 0b10,
    } << 18;
    CR0_DFS_8BIT | CR0_BHT_8BIT | scph | scpol | rsd | xfm
}

/// SPI failure modes for app-reachable transfers (hw-bus task 4, 2026-11-04).
/// `Timeout`: the shifter never drained / RX never completed (dead link or
/// gated functional clock); `Busy`: the per-controller lock was not acquired
/// within the deadline; `BadArg`: bad chip-select, empty/mismatched buffers or
/// an unknown controller base.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SpiError {
    Timeout,
    Busy,
    BadArg,
}

/// Classify a finished transaction.  Pure so the Timeout contract is
/// host-tested: the transfer is good only if BUSY cleared AND every RX frame
/// arrived.  `peak_txflr` is diagnostic only (kept in the signature so the
/// RK806 forensics tuple maps 1:1).  IEC 62304 §5.5.2.
pub fn classify(_peak_txflr: u32, busy_cleared: bool, rx_complete: bool) -> Result<(), SpiError> {
    if !busy_cleared || !rx_complete {
        Err(SpiError::Timeout)
    } else {
        Ok(())
    }
}

#[cfg(target_os = "none")]
mod hw {
    // Rockchip SPI controller register offsets (spi-rockchip.c).
    const CTRLR0: usize = 0x0000;
    const CTRLR1: usize = 0x0004;
    const SSIENR: usize = 0x0008; // ENR
    const SER: usize = 0x000c;
    const BAUDR: usize = 0x0010;
    const TXFLR: usize = 0x001c; // TX FIFO level (frames currently queued)
    const RXFLR: usize = 0x0020; // RX FIFO level (frames currently received)
    const SR: usize = 0x0024;
    const TXDR: usize = 0x0400;
    const RXDR: usize = 0x0800;

    // CTRLR0 is built by `super::ctrlr0_value` (host-tested field placement);
    // CSM(bits[9:8])=0 keeps CS asserted for the whole transaction.
    use super::{classify, ctrlr0_value, SpiConfig, SpiError, Xfm};
    use crate::drivers::timer::Timer;
    use crate::kernel::memory::{RK3588S_SPI0_BASE, RK3588_SPI2_BASE, RK3588_SPI4_BASE};

    /// Lock-acquire deadline before `Busy` (same rule as `with_bus`).
    const LOCK_TIMEOUT_MS: u64 = 50;

    /// Frozen-counter belt-and-braces, same as `i2c_rk3588::Deadline` (kept
    /// local: that module is feature-gated to boards with I2C, SPI is not).
    const SPIN_CAP: u32 = 5_000_000;

    struct Deadline {
        t: Timer,
        start: u64,
        ticks: u64,
        spins: u32,
    }

    impl Deadline {
        fn ms(ms: u64) -> Self {
            let t = Timer::new();
            let ticks = t.freq_hz().saturating_mul(ms) / 1_000;
            let start = t.ticks();
            Self {
                t,
                start,
                ticks,
                spins: 0,
            }
        }
        fn expired(&mut self) -> bool {
            self.spins = self.spins.saturating_add(1);
            self.spins > SPIN_CAP
                || (self.ticks != 0 && self.t.ticks().wrapping_sub(self.start) >= self.ticks)
        }
    }

    /// One lock per exposed controller, index = [SPI0, SPI2, SPI4].  Not
    /// IRQ-safe, on purpose: no IRQ/exception path touches SPI (audit
    /// 2026-11-04 — `irq_current_el_spx_handler` services only the virtual
    /// timer and the NPU MMIO IRQ; the scheduler is cooperative).  A future
    /// IRQ-context caller MUST mask IRQs around `with_spi`.
    static LOCKS: [spin::Mutex<()>; 3] = [const { spin::Mutex::new(()) }; 3];

    fn lock_index(base: usize) -> Option<usize> {
        match base {
            RK3588S_SPI0_BASE => Some(0),
            RK3588_SPI2_BASE => Some(1),
            RK3588_SPI4_BASE => Some(2),
            _ => None,
        }
    }

    /// Run `f` with exclusive use of the SPI controller at `base`.
    ///
    /// Acquire = `try_lock` spin against a 50 ms tick deadline, then
    /// `Err(Busy)` (bounded; an accidental same-controller nesting degrades to
    /// `Busy`, never a deadlock — still, never nest).  The closure MUST NOT
    /// yield to the scheduler.  Unknown base → `Err(BadArg)`.  The RK806 PMIC
    /// (SPI2 CS0) goes through this same lock.  IEC 62304 §5.5.2 (2026-11-04).
    pub fn with_spi<R>(base: usize, f: impl FnOnce(&SpiMaster) -> R) -> Result<R, SpiError> {
        let i = lock_index(base).ok_or(SpiError::BadArg)?;
        let mut dl = Deadline::ms(LOCK_TIMEOUT_MS);
        let guard = loop {
            if let Some(g) = LOCKS[i].try_lock() {
                break g;
            }
            if dl.expired() {
                return Err(SpiError::Busy);
            }
            core::hint::spin_loop();
        };
        let m = SpiMaster { base };
        let r = f(&m);
        drop(guard);
        Ok(r)
    }

    // SR (status) bits.
    const SR_BUSY: u32 = 1 << 0;
    const SR_TF_FULL: u32 = 1 << 1;
    const SR_RF_EMPTY: u32 = 1 << 3;

    pub struct SpiMaster {
        base: usize,
    }

    impl SpiMaster {
        // 2026-11-04: no public constructor — a SpiMaster is only reachable
        // through `with_spi`, so every transaction runs under the lock.

        // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: MMIO register accessor; call overhead must vanish.
        #[allow(clippy::inline_always)]
        #[inline(always)]
        unsafe fn r(&self, off: usize) -> u32 {
            // Safety: base is the RK3588 SPI controller MMIO window (TRM
            // Chapter 26); off is a register offset within it.
            unsafe { ((self.base + off) as *const u32).read_volatile() }
        }
        // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: MMIO register accessor; call overhead must vanish.
        #[allow(clippy::inline_always)]
        #[inline(always)]
        unsafe fn w(&self, off: usize, v: u32) {
            // Safety: same SPI MMIO window contract as r().
            unsafe { ((self.base + off) as *mut u32).write_volatile(v) };
        }

        /// One full-duplex transaction on chip-select `cs_bit` (0 = CS0): clock
        /// `tx.len()` 8-bit frames, writing `tx` and capturing the received
        /// bytes into `rx` (same length). CS is held asserted for the whole
        /// transaction. Bounded: on a dead link the RX poll times out and `rx`
        /// keeps the caller's pre-set bytes (init to 0xFF to detect dead-link).
        pub fn transfer(&self, cs_bit: u8, baudr: u16, tx: &[u8], rx: &mut [u8]) {
            self.xfer(cs_bit, baudr, SpiConfig::RK806_DEFAULT, tx, rx, None);
        }

        /// Full-duplex transaction with an explicit mode / RX-sample-delay
        /// (`baudr` still supplied by the caller from `cfg.sclk_hz`).
        /// Returns `(peak_txflr, busy_cleared)` like [`transfer_diag`].
        pub fn transfer_cfg(
            &self,
            cs_bit: u8,
            baudr: u16,
            cfg: SpiConfig,
            tx: &[u8],
            rx: &mut [u8],
        ) -> (u32, bool) {
            let mut diag = (0u32, false);
            self.xfer(cs_bit, baudr, cfg, tx, rx, Some(&mut diag));
            diag
        }

        /// Mainline `spi_write_then_read` shape (`drivers/mfd/rk8xx-spi.c`
        /// `rk806_spi_bus_read` → `spi_write_then_read(spi, txbuf, 3, val, n)`):
        /// a TX-only phase for `tx`, then an RX-only phase that clocks exactly
        /// `rx.len()` frames with MOSI idle, CS (SER) held asserted across both
        /// (`spi-rockchip.c` only toggles SER on a CS change; SSIENR is dropped
        /// between transfers exactly as `rockchip_spi_transfer_one` does).
        /// SOAK-10 hypothesis (b): the RK806 may not drive MISO while MOSI is
        /// still being clocked with data in our one-shot full-duplex frame.
        /// Returns `(peak_txflr, busy_cleared)` of the TX phase; on a dead link
        /// `rx` keeps the caller's pre-set bytes.
        pub fn write_then_read(
            &self,
            cs_bit: u8,
            baudr: u16,
            cfg: SpiConfig,
            tx: &[u8],
            rx: &mut [u8],
        ) -> (u32, bool) {
            let n = rx.len();
            if tx.is_empty() || n == 0 || n > 0x1_0000 {
                return (0, false);
            }
            let mut peak_tx = 0u32;
            let mut busy_cleared = false;
            unsafe {
                // Phase 1: TX-only command bytes, CS asserted.
                self.w(SSIENR, 0);
                self.w(CTRLR0, ctrlr0_value(cfg, Xfm::TxOnly));
                self.w(BAUDR, u32::from(baudr));
                self.w(SER, 1u32 << cs_bit);
                self.w(SSIENR, 1);
                let mut ti = 0usize;
                let mut guard = 0u32;
                while ti < tx.len() {
                    while ti < tx.len() && (self.r(SR) & SR_TF_FULL) == 0 {
                        self.w(TXDR, u32::from(tx[ti]));
                        ti += 1;
                    }
                    let lvl = self.r(TXFLR) & 0xffff;
                    if lvl > peak_tx {
                        peak_tx = lvl;
                    }
                    guard += 1;
                    if guard > 2_000_000 {
                        break;
                    }
                    core::hint::spin_loop();
                }
                // Drain: TX FIFO empty and shifter idle before switching mode.
                let mut g2 = 0u32;
                while (self.r(TXFLR) & 0xffff) != 0 || (self.r(SR) & SR_BUSY) != 0 {
                    g2 += 1;
                    if g2 > 1_000_000 {
                        break;
                    }
                    core::hint::spin_loop();
                }
                if (self.r(SR) & SR_BUSY) == 0 {
                    busy_cleared = true;
                }
                // Phase 2: RX-only, CTRLR1 = frames-1, SER untouched (CS held).
                self.w(SSIENR, 0);
                self.w(CTRLR0, ctrlr0_value(cfg, Xfm::RxOnly));
                self.w(CTRLR1, (n as u32) - 1);
                self.w(BAUDR, u32::from(baudr));
                self.w(SSIENR, 1);
                let mut ri = 0usize;
                let mut g3 = 0u32;
                while ri < n {
                    while ri < n && (self.r(SR) & SR_RF_EMPTY) == 0 {
                        rx[ri] = (self.r(RXDR) & 0xff) as u8;
                        ri += 1;
                    }
                    g3 += 1;
                    if g3 > 2_000_000 {
                        break;
                    }
                    core::hint::spin_loop();
                }
                let mut g4 = 0u32;
                while (self.r(SR) & SR_BUSY) != 0 {
                    g4 += 1;
                    if g4 > 1_000_000 {
                        break;
                    }
                    core::hint::spin_loop();
                }
                self.w(SER, 0);
                self.w(SSIENR, 0);
            }
            (peak_tx, busy_cleared)
        }

        /// Checked full-duplex transaction for app-reachable callers: validates
        /// arguments, then maps the controller outcome through [`classify`].
        /// `cs_bit > 1`, empty or mismatched buffers → `BadArg`; BUSY stuck or
        /// short RX → `Timeout`.  Same register sequence as `transfer_cfg`.
        pub fn transfer_checked(
            &self,
            cs_bit: u8,
            baudr: u16,
            cfg: SpiConfig,
            tx: &[u8],
            rx: &mut [u8],
        ) -> Result<(), SpiError> {
            if cs_bit > 1 || tx.is_empty() || rx.len() != tx.len() || tx.len() > 0x1_0000 {
                return Err(SpiError::BadArg);
            }
            let mut diag = (0u32, false);
            let rx_complete = self.xfer(cs_bit, baudr, cfg, tx, rx, Some(&mut diag));
            classify(diag.0, diag.1, rx_complete)
        }

        /// Diagnostic variant of [`transfer`]: returns `(peak_txflr, busy_cleared)`
        /// captured during the transaction. A healthy, clocked controller drains
        /// the TX FIFO (peak rises then falls to 0) and `busy_cleared` is true. If
        /// the SPI2 functional clock is gated, TXDR data never shifts: `peak_txflr`
        /// stays pinned at the frame count and `busy_cleared` is false — the
        /// definitive "shifter is dead" signal that distinguishes a clock fault
        /// from a wiring/protocol fault.
        pub fn transfer_diag(
            &self,
            cs_bit: u8,
            baudr: u16,
            tx: &[u8],
            rx: &mut [u8],
        ) -> (u32, bool) {
            let mut diag = (0u32, false);
            self.xfer(
                cs_bit,
                baudr,
                SpiConfig::RK806_DEFAULT,
                tx,
                rx,
                Some(&mut diag),
            );
            diag
        }

        fn xfer(
            &self,
            cs_bit: u8,
            baudr: u16,
            cfg: SpiConfig,
            tx: &[u8],
            rx: &mut [u8],
            mut diag: Option<&mut (u32, bool)>,
        ) -> bool {
            let n = tx.len();
            if n == 0 || rx.len() != n || n > 0x1_0000 {
                return false;
            }
            unsafe {
                // Configure while disabled.
                self.w(SSIENR, 0);
                self.w(CTRLR0, ctrlr0_value(cfg, Xfm::TxRx));
                self.w(CTRLR1, (n as u32) - 1); // frame count - 1
                self.w(BAUDR, u32::from(baudr));
                self.w(SSIENR, 1);
                self.w(SER, 1u32 << cs_bit); // assert CS

                let mut ti = 0usize;
                let mut ri = 0usize;
                let mut guard = 0u32;
                let mut peak_tx = 0u32;
                while ri < n {
                    while ti < n && (self.r(SR) & SR_TF_FULL) == 0 {
                        self.w(TXDR, u32::from(tx[ti]));
                        ti += 1;
                    }
                    if diag.is_some() {
                        let lvl = self.r(TXFLR) & 0xffff;
                        if lvl > peak_tx {
                            peak_tx = lvl;
                        }
                    }
                    while ri < n && (self.r(SR) & SR_RF_EMPTY) == 0 {
                        let _ = self.r(RXFLR); // touch RXFLR (level) for parity
                        rx[ri] = (self.r(RXDR) & 0xff) as u8;
                        ri += 1;
                    }
                    guard += 1;
                    if guard > 2_000_000 {
                        break; // dead link: leave remaining rx as caller set them
                    }
                    core::hint::spin_loop();
                }

                let mut g2 = 0u32;
                let mut busy_cleared = false;
                while (self.r(SR) & SR_BUSY) != 0 {
                    g2 += 1;
                    if g2 > 1_000_000 {
                        break;
                    }
                    core::hint::spin_loop();
                }
                if (self.r(SR) & SR_BUSY) == 0 {
                    busy_cleared = true;
                }
                self.w(SER, 0); // deassert CS
                self.w(SSIENR, 0); // disable
                if let Some(d) = diag {
                    *d = (peak_tx, busy_cleared);
                }
                // 2026-11-04: report RX completion (all n frames drained) so
                // `transfer_checked` can classify a dead link as Timeout.
                ri == n
            }
        }
    }
}

#[cfg(target_os = "none")]
pub use hw::{with_spi, SpiMaster};
