//! RK3588 TRNG_NS driver — `rockchip,rk3588-rng` @ 0xFE37_8000 (ENT,
//! gap review 2026-09-29 security-crypto-trust-05).
//!
//! Register map and sequence are taken verbatim from mainline Linux
//! `drivers/char/hw_random/rockchip-rng.c` (TRNG_V1: `rk3588_rng_init`,
//! `rk3588_rng_read`; quality 999/1024 "as determined by actual testing")
//! and the node `rng@fe378000` in `arch/arm64/boot/dts/rockchip/
//! rk3588-base.dtsi` (reg size 0x200, clock SCMI_HCLK_SECURE_NS, reset
//! SCMI_SRST_H_TRNG_NS).  BOARD-VERIFY: base, VERSION code, SEEDED/ready
//! behaviour — see docs/superpowers/plans/2026-09-29-gap-entropy.md.
//!
//! Clock/reset: TF-A's `clk_scmi_hclk_secure_ns_set_status()` is a no-op
//! (the NS TRNG bus clock is never gated by the secure world) and the reset
//! is optional in Linux (`reset_optional = true`).  The kernel therefore
//! does NOT touch the secure CRU — any NS access to it takes an external
//! abort on the 5B (blk_dwmmc.rs, board 2026-07-02).
//!
//! Host-mountable: everything except the `hw` module is crate-free; the
//! sequence runs over the `TrngRegs` trait so tests drive a fake register
//! file.  Every path writes CTRL = NOP before returning, so a timeout can
//! never leave the generator running.

use sha2::{Digest, Sha256};

/// TRNG_NS base (rk3588-base.dtsi `rng@fe378000`).  BOARD-VERIFY.
pub const TRNG_NS_BASE: usize = 0xFE37_8000;

pub const TRNG_V1_CTRL: usize = 0x0000;
pub const TRNG_V1_CTRL_NOP: u32 = 0x00;
pub const TRNG_V1_CTRL_RAND: u32 = 0x01;
pub const TRNG_V1_STAT: usize = 0x0004;
pub const TRNG_V1_STAT_SEEDED: u32 = 1 << 9;
pub const TRNG_V1_STAT_GENERATING: u32 = 1 << 30;
pub const TRNG_V1_STAT_RESEEDING: u32 = 1 << 31;
pub const TRNG_V1_MODE: usize = 0x0008;
pub const TRNG_V1_MODE_256_BIT: u32 = 0x01 << 3;
pub const TRNG_V1_ISTAT: usize = 0x0014;
pub const TRNG_V1_ISTAT_RAND_RDY: u32 = 1 << 0;
pub const TRNG_V1_RAND0: usize = 0x0020;
pub const TRNG_V1_AUTO_RQSTS: usize = 0x0060;
pub const TRNG_V1_VERSION: usize = 0x00F0;
pub const TRNG_V1_VERSION_CODE: u32 = 0x46bc;
/// Linux `RK_TRNG_V1_AUTO_RESEED_CNT` (bytes); the register takes /16.
pub const TRNG_V1_AUTO_RESEED_BYTES: u32 = 16000;
/// Poll iterations.  One MMIO read is ≥ 100 ns on the RK3588 peripheral
/// bus, so 200 000 polls ≥ 20 ms — double Linux's 10 ms
/// RK_RNG_POLL_TIMEOUT_US without depending on a timer.
pub const POLL_BUDGET: u32 = 200_000;

/// Register access abstraction (MMIO on the device, a fake in tests).
pub trait TrngRegs {
    fn read32(&self, off: usize) -> u32;
    fn write32(&self, off: usize, v: u32);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrngError {
    BadVersion(u32),
    SeedTimeout(u32),
    ReadyTimeout(u32),
    StuckOutput,
    NotProbed,
}

impl TrngError {
    pub fn label(&self) -> &'static str {
        match self {
            TrngError::BadVersion(_) => "bad-version",
            TrngError::SeedTimeout(_) => "seed-timeout",
            TrngError::ReadyTimeout(_) => "ready-timeout",
            TrngError::StuckOutput => "stuck-output",
            TrngError::NotProbed => "not-probed",
        }
    }
    pub fn value(&self) -> u32 {
        match *self {
            TrngError::BadVersion(v) | TrngError::SeedTimeout(v) | TrngError::ReadyTimeout(v) => v,
            TrngError::StuckOutput | TrngError::NotProbed => 0,
        }
    }
}

/// `(STAT & (SEEDED|GENERATING|RESEEDING)) == SEEDED` — Linux's init poll.
pub fn seeded_idle(stat: u32) -> bool {
    stat & (TRNG_V1_STAT_SEEDED | TRNG_V1_STAT_GENERATING | TRNG_V1_STAT_RESEEDING)
        == TRNG_V1_STAT_SEEDED
}

/// `rk3588_rng_init` minus clock enable (never gated; see module docs).
pub fn init<R: TrngRegs>(r: &R, budget: u32) -> Result<u32, TrngError> {
    let version = r.read32(TRNG_V1_VERSION);
    if version != TRNG_V1_VERSION_CODE {
        return Err(TrngError::BadVersion(version));
    }
    let mut stat = 0;
    let mut ready = false;
    for _ in 0..budget {
        stat = r.read32(TRNG_V1_STAT);
        if seeded_idle(stat) {
            ready = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !ready {
        return Err(TrngError::SeedTimeout(stat));
    }
    // Linux: clear ISTAT ("downstream advises … to avoid auto-reseeding on
    // power on"), then auto-reseed every 16000 bytes.
    let istat = r.read32(TRNG_V1_ISTAT);
    r.write32(TRNG_V1_ISTAT, istat);
    r.write32(TRNG_V1_AUTO_RQSTS, TRNG_V1_AUTO_RESEED_BYTES / 16);
    Ok(version)
}

/// `rk3588_rng_read` for one 256-bit block.  RAND0..7 are read as LE words,
/// byte-identical to Linux's `memcpy_fromio` on this little-endian SoC.
pub fn read_256<R: TrngRegs>(r: &R, budget: u32, out: &mut [u8; 32]) -> Result<(), TrngError> {
    let istat = r.read32(TRNG_V1_ISTAT);
    r.write32(TRNG_V1_ISTAT, istat);
    r.write32(TRNG_V1_MODE, TRNG_V1_MODE_256_BIT);
    r.write32(TRNG_V1_CTRL, TRNG_V1_CTRL_RAND);
    let mut reg = 0;
    let mut ready = false;
    for _ in 0..budget {
        reg = r.read32(TRNG_V1_ISTAT);
        if reg & TRNG_V1_ISTAT_RAND_RDY != 0 {
            ready = true;
            break;
        }
        core::hint::spin_loop();
    }
    if ready {
        for i in 0..8 {
            let w = r.read32(TRNG_V1_RAND0 + 4 * i);
            out[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
        }
    }
    r.write32(TRNG_V1_ISTAT, reg);
    r.write32(TRNG_V1_CTRL, TRNG_V1_CTRL_NOP);
    if ready {
        Ok(())
    } else {
        Err(TrngError::ReadyTimeout(reg))
    }
}

/// 128-bit SHA-256 fingerprint of a block — the continuous test keeps this,
/// not the raw (seed-material) block.
pub fn fingerprint(block: &[u8; 32]) -> [u8; 16] {
    let d = Sha256::digest(block);
    let mut fp = [0u8; 16];
    fp.copy_from_slice(&d[..16]);
    fp
}

/// FIPS 140-2 §4.9.2-style continuous test: a constant block, or a block
/// identical to the previous one, is a stuck generator.
pub fn block_is_stuck(prev_fp: Option<&[u8; 16]>, cur: &[u8; 32]) -> bool {
    cur.iter().all(|&b| b == cur[0]) || prev_fp == Some(&fingerprint(cur))
}

#[cfg(target_os = "none")]
mod hw {
    use super::{
        block_is_stuck, fingerprint, init, read_256, TrngError, TrngRegs, POLL_BUDGET, TRNG_NS_BASE,
    };
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    struct Mmio {
        base: usize,
    }

    impl TrngRegs for Mmio {
        fn read32(&self, off: usize) -> u32 {
            // SAFETY: TRNG_NS_BASE + off (< 0x200) lies in the RK3588 device
            // window mapped Device-nGnRnE by vm::bootstrap_identity_map.
            unsafe { ((self.base + off) as *const u32).read_volatile() }
        }
        fn write32(&self, off: usize, v: u32) {
            // SAFETY: as above.
            unsafe { ((self.base + off) as *mut u32).write_volatile(v) }
        }
    }

    static READY: AtomicBool = AtomicBool::new(false);
    static VERSION: AtomicU32 = AtomicU32::new(0);
    static LAST_FP: spin::Mutex<Option<[u8; 16]>> = spin::Mutex::new(None);

    /// `NEXUSAI_RK3588_TRNG=off` (build env) skips the probe — board
    /// bring-up bisect only (SOC2 CC7.1, ISO 27001 A.8.24,
    /// IEC 81001-5-1 §5.4.5: a skipped probe leaves no hardware source,
    /// which the HIPAA gate then refuses).
    pub fn enabled_by_build() -> bool {
        option_env!("NEXUSAI_RK3588_TRNG") != Some("off")
    }

    pub fn probe() -> Result<u32, TrngError> {
        let v = init(&Mmio { base: TRNG_NS_BASE }, POLL_BUDGET)?;
        VERSION.store(v, Ordering::Release);
        READY.store(true, Ordering::Release);
        Ok(v)
    }

    pub fn is_ready() -> bool {
        READY.load(Ordering::Acquire)
    }

    pub fn version() -> Option<u32> {
        if is_ready() {
            Some(VERSION.load(Ordering::Acquire))
        } else {
            None
        }
    }

    pub fn read_block(out: &mut [u8; 32]) -> Result<(), TrngError> {
        if !is_ready() {
            return Err(TrngError::NotProbed);
        }
        read_256(&Mmio { base: TRNG_NS_BASE }, POLL_BUDGET, out)?;
        let mut last = LAST_FP.lock();
        if block_is_stuck(last.as_ref(), out) {
            out.fill(0);
            return Err(TrngError::StuckOutput);
        }
        *last = Some(fingerprint(out));
        Ok(())
    }
}

#[cfg(target_os = "none")]
pub use hw::{enabled_by_build, is_ready, probe, read_block, version};
