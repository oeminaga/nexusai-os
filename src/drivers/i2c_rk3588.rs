//! RK3588 I2C controller driver
//!
//! The RK3588 has 9 I2C controllers (I2C0–I2C8).  This driver implements
//! the master-mode byte-level transfer protocol using the RK3588's
//! dedicated I2C peripheral (not bit-banged GPIO).
//!
//! Register layout follows RK3588 TRM §29 (I2C).
//!
//! Supports:
//!  - 7-bit addressing (standard and fast mode up to 400 kHz)
//!  - Single and multi-byte read/write transactions
//!  - PMIC (RK806), sensor, and EEPROM access
//!  - Raw write / read / repeated-start `write_read`, chunked through the
//!    32-byte FIFO, configurable SCL, tick-based timeouts and a per-bus lock
//!    (`with_bus`) — hw-bus task 3, 2026-11-04 (IEC 62304 §5.5.2).
//!
//! Host-mountable (`tests/kernel_unit_tests.rs` `i2c_rk3588_under_test`): the
//! planning helpers (`clkdiv`, `plan_chunks`, `on_wait_result`,
//! `classify_nak`) and `I2cError` are crate-free; the MMIO `I2cBus`, the lock
//! table and the timer use are behind `#[cfg(target_os = "none")]`, the same
//! split as `spi_rk3588.rs`.

// ── I2C controller base addresses (RK3588 TRM Table 2-1) ────────────────────

const I2C_BASES: [usize; 9] = [
    0xFD88_0000, // I2C0 — PMIC (RK806)
    0xFEA9_0000, // I2C1
    0xFEAA_0000, // I2C2
    0xFEAB_0000, // I2C3
    0xFEAC_0000, // I2C4
    0xFEAD_0000, // I2C5
    0xFEC8_0000, // I2C6 — audio codec (ES8388) on Orange Pi 5B
    0xFEC9_0000, // I2C7
    0xFECA_0000, // I2C8
];
// I2C6–I2C8 bases corrected 2026-07-12: the RK3588 TRM Table 2-1 / mainline
// rk3588-base.dtsi place these controllers at 0xFEC8_0000/0xFEC9_0000/0xFECA_0000
// (i2c6: i2c@fec80000, i2c7: i2c@fec90000, i2c8: i2c@feca0000 — see
// .state/hdmi-ref/linux/rk3588-base.dtsi lines 2648-2674). The previous
// 0xFE58/0xFE59/0xFE5A addresses were wrong and made every ES8388 codec write on
// the Orange Pi 5B NACK. Buses 6–8 had no in-tree callers before this fix
// (only buses 0 and 2 are used elsewhere), so no other code depended on the old
// values.

/// Number of I2C controllers (I2C0–I2C8) — one lock per controller.
pub const NUM_BUSES: usize = I2C_BASES.len();

/// TX / RX FIFO depth in bytes (TXDATA0..7 / RXDATA0..7, 8 × u32).
pub const FIFO_BYTES: usize = 32;

/// Functional clock the CRU leaves on `clk_i2cN` (`mux_200m_100m_p`, 200 MHz
/// branch — see `cru_rk3588::enable_i2c`).
pub const I2C_SRC_HZ: u32 = 200_000_000;

/// CLKDIV that `init()` programs: (249 << 16) | 249 = 500 per half-pair →
/// 200 MHz / (8 × 500) ≈ 50 kHz real SCL.  2026-11-04 fix round 1: the old
/// comment called this "400 kHz" from a `src / (2 × div)` formula; the
/// Rockchip formula (i2c-rk3x.c) carries a further /8.  Kept VERBATIM, not
/// recomputed: the kernel codec (i2c6), HYM8563 RTC (i2c6), CPU-big rails
/// (i2c0) and the marginal i2c2 NPU-rail link were all board-qualified at
/// this divider, so they must see no speed change.  App buses use
/// `init_freq` with a real-Hz target.
pub const LEGACY_CLKDIV: u32 = 0x00F9_00F9; // (249 << 16) | 249

/// Per-flag wait deadline (tick-based, `drivers::timer`).
pub const XFER_TIMEOUT_MS: u64 = 25;

/// `with_bus` lock-acquire deadline before returning `Busy`.
pub const LOCK_TIMEOUT_MS: u64 = 50;

// ── Public types ────────────────────────────────────────────────────────────

/// Transfer outcome.  2026-11-04 (hw-bus task 3): the old single `Nak` was
/// split into `NakAddr` (nobody answered the address byte — wrong address /
/// absent device) and `NakData` (the device answered but refused a later
/// byte); `Busy` = another holder kept the bus past `LOCK_TIMEOUT_MS`;
/// `BadArg` = a request the controller cannot express (empty read, address
/// > 0x7F, repeated-start write phase outside 1..=3 bytes).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum I2cError {
    NakAddr,
    NakData,
    Timeout,
    InvalidBus,
    Busy,
    BadArg,
}

// ── Pure planning helpers (host-tested) ─────────────────────────────────────

/// CLKDIV value for a target SCL, Rockchip formula (i2c-rk3x.c):
/// `SCL = src / (8 * (divl + 1 + divh + 1))`, packed `(divh << 16) | divl`.
/// `total = ceil(src / (8*scl))` clamped to `[2, 2*0x10000]`, split
/// `divl = ceil(total/2) - 1`, `divh = total - ceil(total/2) - 1` — the
/// division rounds UP so SCL never exceeds the target (0 Hz → slowest).
/// `clkdiv(200 MHz, 100 kHz) == (124 << 16) | 124` (exactly 100 kHz);
/// 400 kHz → divl 31 / divh 30 (396.8 kHz).
pub fn clkdiv(src_hz: u32, scl_hz: u32) -> u32 {
    const MAX_TOTAL: u64 = 2 * 0x1_0000;
    let total = if scl_hz == 0 {
        MAX_TOTAL
    } else {
        u64::from(src_hz)
            .div_ceil(8 * u64::from(scl_hz))
            .clamp(2, MAX_TOTAL)
    };
    let lo = total.div_ceil(2); // divl + 1
    let hi = total - lo; // divh + 1
                         // Both halves are in 1..=0x10000 after the clamp, so `- 1` fits 16 bits.
    let div_low = u32::try_from(lo - 1).unwrap_or(0xFFFF);
    let div_high = u32::try_from(hi - 1).unwrap_or(0xFFFF);
    (div_high << 16) | div_low
}

/// Iterator form of [`plan_chunks`] — the MMIO path walks this so a transfer
/// never allocates.  `fifo == 0` is treated as 1 (no infinite loop).
pub fn chunks(op_len: usize, fifo: usize) -> impl Iterator<Item = (usize, usize)> {
    let step = fifo.max(1);
    (0..op_len)
        .step_by(step)
        .map(move |off| (off, step.min(op_len - off)))
}

/// `(offset, len)` slices of at most `fifo` bytes covering `0..op_len`.
/// For a write `op_len` counts the address byte (byte 0 of the first TX
/// chunk); for a read it is the receive length.
pub fn plan_chunks(op_len: usize, fifo: usize) -> alloc::vec::Vec<(usize, usize)> {
    chunks(op_len, fifo).collect()
}

/// Decide what a finished flag wait means: a `Timeout` asks the caller to
/// run `recover()` exactly once (mainline rk3x "disable and re-enable after
/// timeouts to fix stuck low SDA"); NAKs and success never do.
pub fn on_wait_result(r: Result<(), I2cError>) -> (Result<(), I2cError>, bool) {
    let recover = matches!(r, Err(I2cError::Timeout));
    (r, recover)
}

/// Classify an IPD.NAKRCV.  The controller has one NAK flag for every byte,
/// so the phase is inferred: a NAK in the FIRST chunk with FCNT (finished
/// byte count, 0x020) still 0 means not even the address byte completed →
/// `NakAddr`; any later NAK is `NakData`.  FCNT's exact counting of the
/// address byte is TRM-ambiguous — board-verify pending (2026-11-04); a
/// data-NAK on the very first data byte could surface as `NakAddr` if the
/// controller does not count the address byte.  Likewise a NAK on the
/// register/memory-address byte of `write_read` (MRXRADDR phase) with FCNT
/// still 0 reports `NakAddr` (board-verify pending).  Callers in-tree treat
/// both as "transfer failed".
pub fn classify_nak(first_chunk: bool, fcnt: u32) -> I2cError {
    // FCNT[5:0] = finished byte count.  Mask form kept over clippy's
    // `trailing_zeros` rewrite: it reads as the TRM field (review 2026-11-04).
    #[allow(clippy::verbose_bit_mask)]
    if first_chunk && fcnt & 0x3F == 0 {
        I2cError::NakAddr
    } else {
        I2cError::NakData
    }
}

#[cfg(target_os = "none")]
mod hw {
    use super::{
        chunks, classify_nak, clkdiv, on_wait_result, I2cError, FIFO_BYTES, I2C_BASES, I2C_SRC_HZ,
        LEGACY_CLKDIV, LOCK_TIMEOUT_MS, NUM_BUSES, XFER_TIMEOUT_MS,
    };
    use crate::drivers::timer::Timer;

    // ── Register offsets (RK3588 TRM §29 / i2c-rk3x.c) ──────────────────────
    mod reg {
        pub const CON: usize = 0x000; // Control register
        pub const CLKDIV: usize = 0x004; // Clock divider
        pub const MRXADDR: usize = 0x008; // Master RX address
        pub const MRXRADDR: usize = 0x00C; // Master RX register address
        pub const MTXCNT: usize = 0x010; // Master TX byte count
        pub const MRXCNT: usize = 0x014; // Master RX byte count
        pub const IPD: usize = 0x01C; // Interrupt pending (write-1-to-clear)
        pub const FCNT: usize = 0x020; // Finished count (read-only)
        pub const TXDATA0: usize = 0x100; // TX data FIFO (8 × u32 = 32 bytes)
        pub const RXDATA0: usize = 0x200; // RX data FIFO (8 × u32 = 32 bytes)
    }

    // CON register bits.  2026-11-04: bits 5/6 renamed to their i2c-rk3x.c
    // names — the old `CON_ACK`/`CON_NAK` comments were wrong: BIT(5) is
    // LASTACK (send NAK after the LAST received byte of this MRXCNT chunk;
    // must be clear on non-final chunks) and BIT(6) is ACTACK (stop the
    // transfer when the slave NAKs).  The values written are unchanged.
    const CON_EN: u32 = 1 << 0; // I2C enable
    const CON_MODE_TX: u32 = 0 << 1; // TX: send TXDATA (addr byte first)
    const CON_MODE_REG_TX: u32 = 1 << 1; // MRXADDR(+MRXRADDR), restart, RX
    const CON_MODE_RX_ONLY: u32 = 2 << 1; // RX continuation (no addr phase)
    const CON_START: u32 = 1 << 3; // Generate START condition
    const CON_STOP: u32 = 1 << 4; // Generate STOP condition
    const CON_LASTACK: u32 = 1 << 5; // NAK the last byte of the RX chunk
    const CON_ACTACK: u32 = 1 << 6; // Abort on slave NAK

    // IPD (interrupt pending) bits
    const IPD_MBTFIPD: u32 = 1 << 2; // Master byte TX finished
    const IPD_MBRFIPD: u32 = 1 << 3; // Master byte RX finished
    const IPD_STARTIPD: u32 = 1 << 4; // START condition detected
    const IPD_STOPIPD: u32 = 1 << 5; // STOP condition detected
    const IPD_NAKRCVIPD: u32 = 1 << 6; // NAK received
    const IPD_ALL: u32 = 0x7F;

    /// MRXADDR / MRXRADDR "byte i valid" bits (i2c-rk3x.c `REG_MRXADDR_VALID`).
    const fn valid(i: usize) -> u32 {
        1 << (24 + i)
    }

    /// Frozen-counter belt-and-braces: `aarch64::wait_cycles` documents boots
    /// where CNTVCT did not advance; the tick deadline alone would then spin
    /// forever.  Far above any real 25/50 ms wait in iterations.
    const SPIN_CAP: u32 = 5_000_000;

    /// Tick deadline helper over the architected counter.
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

    // ── Low-level MMIO ──────────────────────────────────────────────────────

    #[inline]
    fn i2c_read(base: usize, offset: usize) -> u32 {
        // Safety: base is an RK3588 I2C controller MMIO window (TRM Table
        // 2-1, `I2C_BASES`); offset is a register offset within it.
        unsafe { ((base + offset) as *const u32).read_volatile() }
    }

    #[inline]
    fn i2c_write(base: usize, offset: usize, val: u32) {
        // Safety: same I2C MMIO window contract as i2c_read().
        unsafe { ((base + offset) as *mut u32).write_volatile(val) }
    }

    /// An I2C controller handle (0–8).  Only reachable through [`with_bus`]
    /// (2026-11-04): neither constructible nor copyable outside this module,
    /// so every transaction runs under that controller's lock.
    pub struct I2cBus {
        base: usize,
    }

    /// One lock per controller.  Not an IRQ-safe lock: no IRQ/exception
    /// path touches I2C (audit 2026-11-04 — `irq_current_el_spx_handler`
    /// services only the virtual timer and the NPU MMIO IRQ, and the
    /// scheduler is cooperative), so IRQs stay unmasked while held.  A
    /// future IRQ-context caller MUST mask IRQs around `with_bus`.
    static LOCKS: [spin::Mutex<()>; NUM_BUSES] = [const { spin::Mutex::new(()) }; NUM_BUSES];

    /// Run `f` with exclusive use of controller `bus`.
    ///
    /// Acquire = `try_lock` spin with a `LOCK_TIMEOUT_MS` (50 ms) deadline,
    /// then `Err(Busy)` — bounded, never a hang (so an accidental same-core
    /// nesting degrades to `Busy`, not a deadlock; still: never nest
    /// `with_bus` on the same bus).  The closure MUST NOT yield to the
    /// scheduler (no `scheduler::yield_now`, no blocking console I/O): the
    /// lock is a spinlock and another task on this core would spin on it
    /// until its deadline.  Busy-waits inside (`wait_cycles` ramp delays,
    /// retries) are fine.  The closure is responsible for `init()` /
    /// `init_freq()` — `with_bus` does not touch the controller.
    /// IEC 62304 §5.5.2 (2026-11-04).
    pub fn with_bus<R>(bus: u8, f: impl FnOnce(&I2cBus) -> R) -> Result<R, I2cError> {
        let i = bus as usize;
        if i >= NUM_BUSES {
            return Err(I2cError::InvalidBus);
        }
        let mut dl = Deadline::ms(LOCK_TIMEOUT_MS);
        let guard = loop {
            if let Some(g) = LOCKS[i].try_lock() {
                break g;
            }
            if dl.expired() {
                return Err(I2cError::Busy);
            }
            core::hint::spin_loop();
        };
        let b = I2cBus { base: I2C_BASES[i] };
        let r = f(&b);
        drop(guard);
        Ok(r)
    }

    /// [`with_bus`] with ONE non-waiting `try_lock`: `Err(Busy)` at once when
    /// another driver holds the controller (2026-11-16, USB MTP final-review
    /// Important 2).  For callers that may run while that holder is on the
    /// stack below them (the Type-C VBUS-off safety tick runs from
    /// `fault::note_checkpoint`, which can be reached with I2C6 held by the
    /// RTC / codec path): a 50 ms spin there would only time out.  Same
    /// closure rules as `with_bus`.
    pub fn try_with_bus<R>(bus: u8, f: impl FnOnce(&I2cBus) -> R) -> Result<R, I2cError> {
        let i = bus as usize;
        if i >= NUM_BUSES {
            return Err(I2cError::InvalidBus);
        }
        let guard = LOCKS[i].try_lock().ok_or(I2cError::Busy)?;
        let b = I2cBus { base: I2C_BASES[i] };
        let r = f(&b);
        drop(guard);
        Ok(r)
    }

    impl I2cBus {
        /// Initialise the controller with [`super::LEGACY_CLKDIV`] (~50 kHz
        /// real SCL at the 200 MHz functional clock) — the exact register
        /// value every kernel caller was qualified at (see the constant).
        /// Clears pending interrupts.
        ///
        /// Assumes the parent CRU has already enabled the I2C clock at 200 MHz.
        pub fn init(&self) {
            i2c_write(self.base, reg::CLKDIV, LEGACY_CLKDIV);
            i2c_write(self.base, reg::IPD, IPD_ALL);
        }

        /// Program CLKDIV for `scl_hz` (see [`super::clkdiv`]) assuming the
        /// 200 MHz functional clock, and clear pending interrupts.  `scl_hz`
        /// is the REAL bus rate (Rockchip /8 formula).  Note the per-flag
        /// `XFER_TIMEOUT_MS` (25 ms) deadline covers one FIFO chunk (32 B ≈
        /// 288 SCL cycles): below ~12 kHz real SCL a full chunk outlasts it
        /// (50 kHz legacy ≈ 5.8 ms, 100 kHz ≈ 2.9 ms per chunk).
        pub fn init_freq(&self, scl_hz: u32) {
            i2c_write(self.base, reg::CLKDIV, clkdiv(I2C_SRC_HZ, scl_hz));
            i2c_write(self.base, reg::IPD, IPD_ALL);
        }

        /// Bus recovery for a stuck-low SDA (slave wedged mid-transaction):
        /// per the mainline rk3x fix ("i2c: rk3x: disable and reenable I2C
        /// after timeouts to fix stuck low SDA"), force a STOP condition, then
        /// disable and re-enable the controller.  Safe to call any time.
        /// Deliberately does NOT use `wait_flag` (which calls back here on a
        /// timeout) — its own bounded loop keeps recovery non-recursive.
        pub fn recover(&self) {
            i2c_write(self.base, reg::IPD, IPD_ALL);
            i2c_write(self.base, reg::CON, CON_EN | CON_STOP);
            let mut n = 0u32;
            while i2c_read(self.base, reg::IPD) & IPD_STOPIPD == 0 {
                n += 1;
                if n > 100_000 {
                    break;
                }
                core::hint::spin_loop();
            }
            i2c_write(self.base, reg::IPD, IPD_ALL);
            i2c_write(self.base, reg::CON, 0);
            // Brief settle, then a disable->enable pulse.
            for _ in 0..10_000 {
                core::hint::spin_loop();
            }
            i2c_write(self.base, reg::CON, CON_EN);
            i2c_write(self.base, reg::CON, 0);
        }

        /// Raw write: START → [addr+W] → data… → STOP, chunked through the
        /// FIFO.  Empty `data` = address probe (only the address byte).
        pub fn write(&self, addr: u8, data: &[u8]) -> Result<(), I2cError> {
            self.tx(addr, &[], data)
        }

        /// Raw read: START → [addr+R] → `buf.len()` bytes → STOP.  Empty
        /// `buf` → `BadArg`.  First chunk runs in `MODE_REG_TX` with no valid
        /// MRXRADDR bytes — that is how i2c-rk3x.c sends the address for a
        /// plain read ("We have to transmit the target addr first. Use
        /// `MOD_REGISTER_TX` for that purpose."); `MODE_RX_ONLY` is used for the
        /// continuation chunks, which carry no address phase.
        pub fn read(&self, addr: u8, buf: &mut [u8]) -> Result<(), I2cError> {
            self.rx(addr, &[], buf)
        }

        /// Repeated-start write-then-read: START → [addr+W] → `wr` →
        /// RESTART → [addr+R] → `rd` → STOP.  `wr` (1..=3 bytes, e.g. an
        /// 8/16-bit memory address) rides in MRXRADDR, exactly like
        /// i2c-rk3x.c merges a short write + read; otherwise `BadArg`.
        pub fn write_read(&self, addr: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), I2cError> {
            if wr.is_empty() || wr.len() > 3 {
                return Err(I2cError::BadArg);
            }
            self.rx(addr, wr, rd)
        }

        /// Write `data` to device `addr` at register `reg_addr` — thin
        /// wrapper kept for the in-tree callers (codec, RTC, rail bucks):
        /// START → [addr+W] → [`reg_addr`] → [data...] → STOP.  2026-11-04:
        /// no longer capped at 30 data bytes (chunked).
        pub fn write_reg(&self, addr: u8, reg_addr: u8, data: &[u8]) -> Result<(), I2cError> {
            self.tx(addr, &[reg_addr], data)
        }

        /// Read `buf.len()` bytes from register `reg_addr` — thin wrapper
        /// over `write_read(addr, &[reg_addr], buf)`.  2026-11-04: no longer
        /// capped at 32 bytes (chunked); empty `buf` is now `BadArg` (was
        /// `Timeout`; no caller passes one).
        pub fn read_reg(&self, addr: u8, reg_addr: u8, buf: &mut [u8]) -> Result<(), I2cError> {
            self.write_read(addr, &[reg_addr], buf)
        }

        // ── Transaction engine ──────────────────────────────────────────────

        /// Three-phase START per Linux drivers/i2c/busses/i2c-rk3x.c
        /// (`rk3x_i2c_start` + `rk3x_i2c_handle_start`):
        ///   1. CON = EN|mode|START|ACTACK -> hardware generates START and
        ///      raises IPD.START (BIT 4).
        ///   2. Ack IPD.START, then CLEAR the START bit in CON.
        ///   3. Only then (caller) fill TXDATA + MTXCNT / arm MRXCNT.
        ///
        /// Getting this wrong in either direction is fatal on silicon:
        /// FIFO-before-enable is silently ignored, and transmitting with
        /// START still set wedges the bus (both variants hardware-hit on
        /// the Orange Pi 5B, 2026-07-02).
        fn start(&self, bits: u32) -> Result<(), I2cError> {
            i2c_write(self.base, reg::IPD, IPD_ALL);
            i2c_write(self.base, reg::CON, CON_EN | CON_START | bits);
            if let Err(e) = self.wait_flag(IPD_STARTIPD, true) {
                return self.abort(e);
            }
            i2c_write(self.base, reg::CON, CON_EN | bits);
            Ok(())
        }

        /// Failure epilogue: ALWAYS leave the bus idle for later users.  A
        /// `Timeout` already ran `recover()` (STOP + disable) inside
        /// `wait_flag`; anything else gets STOP → wait STOP → disable, the
        /// `rk3x_i2c_stop` sequence.
        fn abort(&self, e: I2cError) -> Result<(), I2cError> {
            if e != I2cError::Timeout {
                i2c_write(self.base, reg::CON, CON_EN | CON_STOP);
                let _ = self.wait_flag(IPD_STOPIPD, false);
            }
            i2c_write(self.base, reg::CON, 0);
            Err(e)
        }

        /// Success epilogue: STOP, wait for it, disable.
        fn finish(&self) -> Result<(), I2cError> {
            i2c_write(self.base, reg::CON, CON_EN | CON_STOP);
            let stopped = self.wait_flag(IPD_STOPIPD, false);
            i2c_write(self.base, reg::CON, 0);
            stopped
        }

        /// TX stream = [addr<<1 | W] ++ head ++ data, `FIFO_BYTES` per
        /// MTXCNT chunk (`rk3x_i2c_fill_transmit_buf`: continuation chunks
        /// just refill TXDATA and re-arm MTXCNT, no new START).
        fn tx(&self, addr: u8, head: &[u8], data: &[u8]) -> Result<(), I2cError> {
            if addr > 0x7F {
                return Err(I2cError::BadArg);
            }
            let total = 1 + head.len() + data.len();
            let byte = |i: usize| -> u8 {
                if i == 0 {
                    addr << 1 // write bit = 0
                } else if i - 1 < head.len() {
                    head[i - 1]
                } else {
                    data[i - 1 - head.len()]
                }
            };
            self.start(CON_MODE_TX | CON_ACTACK)?;
            for (idx, (off, len)) in chunks(total, FIFO_BYTES).enumerate() {
                for w in 0..len.div_ceil(4) {
                    let mut word = 0u32;
                    for b in 0..4 {
                        let k = w * 4 + b;
                        if k < len {
                            word |= u32::from(byte(off + k)) << (8 * b);
                        }
                    }
                    i2c_write(self.base, reg::TXDATA0 + w * 4, word);
                }
                // MTXCNT starts the transmission of this chunk.
                // len <= FIFO_BYTES (32): lossless.
                #[allow(clippy::cast_possible_truncation)]
                i2c_write(self.base, reg::MTXCNT, len as u32);
                if let Err(e) = self.wait_flag(IPD_MBTFIPD, idx == 0) {
                    return self.abort(e);
                }
            }
            self.finish()
        }

        /// RX: first chunk `MODE_REG_TX` with MRXADDR = addr (+ up to 3 valid
        /// MRXRADDR bytes for a repeated-start register/memory address),
        /// continuation chunks `MODE_RX_ONLY` (`rk3x_i2c_prepare_read`).
        /// LASTACK only on the final chunk so the slave sees ACKs across
        /// chunk boundaries and a NAK only after the very last byte.
        fn rx(&self, addr: u8, wr: &[u8], buf: &mut [u8]) -> Result<(), I2cError> {
            if buf.is_empty() || addr > 0x7F || wr.len() > 3 {
                return Err(I2cError::BadArg);
            }
            let n = buf.len();
            let last_ack = |off: usize, len: usize| if off + len == n { CON_LASTACK } else { 0 };
            let first_len = n.min(FIFO_BYTES);
            self.start(CON_MODE_REG_TX | CON_ACTACK | last_ack(0, first_len))?;

            // Slave address + register address, then MRXCNT last (arming
            // MRXCNT starts the transaction).  The `| 1` read bit is what the
            // board-proven read_reg always wrote (2026-07-02 bring-up);
            // i2c-rk3x.c sets it explicitly for a plain read.
            i2c_write(
                self.base,
                reg::MRXADDR,
                (u32::from(addr) << 1) | 1 | valid(0),
            );
            let mut raddr = 0u32;
            for (i, b) in wr.iter().enumerate() {
                raddr |= (u32::from(*b) << (8 * i)) | valid(i);
            }
            i2c_write(self.base, reg::MRXRADDR, raddr);

            for (idx, (off, len)) in chunks(n, FIFO_BYTES).enumerate() {
                if idx > 0 {
                    i2c_write(
                        self.base,
                        reg::CON,
                        CON_EN | CON_MODE_RX_ONLY | CON_ACTACK | last_ack(off, len),
                    );
                }
                // len <= FIFO_BYTES (32): lossless.
                #[allow(clippy::cast_possible_truncation)]
                i2c_write(self.base, reg::MRXCNT, len as u32);
                if let Err(e) = self.wait_flag(IPD_MBRFIPD, idx == 0) {
                    return self.abort(e);
                }
                for w in 0..len.div_ceil(4) {
                    let word = i2c_read(self.base, reg::RXDATA0 + w * 4);
                    for b in 0..4 {
                        let k = w * 4 + b;
                        if k < len {
                            buf[off + k] = (word >> (8 * b)).to_le_bytes()[0];
                        }
                    }
                }
            }
            self.finish()
        }

        /// Poll for an IPD flag with a `XFER_TIMEOUT_MS` (25 ms) tick
        /// deadline.  2026-11-04: was a 500 000-iteration spin whose wall
        /// time depended on MMIO latency.  NAK → classified (`classify_nak`,
        /// FCNT read before the IPD clear) and returned for the caller's
        /// `abort` to STOP; timeout → `recover()` once (`on_wait_result`).
        fn wait_flag(&self, flag: u32, first_chunk: bool) -> Result<(), I2cError> {
            let mut dl = Deadline::ms(XFER_TIMEOUT_MS);
            let r = loop {
                let ipd = i2c_read(self.base, reg::IPD);
                if ipd & IPD_NAKRCVIPD != 0 {
                    let fcnt = i2c_read(self.base, reg::FCNT);
                    i2c_write(self.base, reg::IPD, IPD_ALL);
                    break Err(classify_nak(first_chunk, fcnt));
                }
                if ipd & flag != 0 {
                    i2c_write(self.base, reg::IPD, flag);
                    break Ok(());
                }
                if dl.expired() {
                    break Err(I2cError::Timeout);
                }
                core::hint::spin_loop();
            };
            let (r, recover) = on_wait_result(r);
            if recover {
                self.recover();
            }
            r
        }
    }
}

#[cfg(target_os = "none")]
pub use hw::{try_with_bus, with_bus, I2cBus};

// ── Well-known I2C buses on Orange Pi 5 Ultra ────────────────────────────────

/// I2C0 — PMIC (RK806 at address 0x20).
pub const PMIC_BUS: u8 = 0;
pub const PMIC_ADDR: u8 = 0x20;

/// I2C2 — Sensor/EEPROM expansion bus (exposed on 40-pin header).
pub const EXPANSION_BUS: u8 = 2;
