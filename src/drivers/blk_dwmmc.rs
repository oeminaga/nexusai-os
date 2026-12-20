//! DesignWare MMC (DWMMC / "dw_mshc") microSD driver for RK3588(S).
//!
//! This is a faithful port of the proven first-stage boot loader
//! driver at `boot/rk3588-skeleton/src/sdmmc.rs` (which successfully loads the
//! kernel from the SD card at boot).  It exists so the running kernel can
//! stream the local LLM model blob (`disk-blob:<LBA>`) off the SAME boot
//! microSD on RK3588 boards, where there is no virtio-blk device.
//!
//! IMPORTANT — controller identity:
//!   The RK3588 microSD slot is a DesignWare `dw_mshc` controller at
//!   `0xFE2C_0000` (device tree `sdmmc: mmc@fe2c0000`), NOT an SDHCI core.
//!   `src/drivers/blk_sdmmc.rs` is SDHCI and `memory::RK3588S_SDMMC0_BASE`
//!   (0xFE2B_0000) is actually the SPI-flash controller — neither is correct
//!   for the boot microSD.  This driver hard-codes the verified DWMMC base.
//!
//! Only enabled with the `blk-tf-sdmmc` Cargo feature.  Write support
//! (CMD24/CMD25, PIO FIFO fill) exists for exactly one consumer: the
//! persistent kernel FS region on the boot card (`kernel::fs` backend
//! `DwmmcSd`, base LBA 4 GiB — past every blob the SD image builder places).
//! The write path mirrors the read path's wait/FIFO/timeout structure, but
//! has NO IDMAC variant and NO clock-downshift retry ladder: a failed write
//! is reported to the FS, whose metadata HMAC turns a torn region into a
//! fail-closed reformat on next boot rather than gambling on re-driven
//! sectors.
//!
//! Module-level API mirrors `blk_virtio` (`SECTOR_SIZE`, `init`,
//! `capacity_sectors`, `read_block`, `read_blocks`, `write_block`,
//! `write_blocks`) so the disk-blob loader can switch backends with a single
//! `use ... as diskblk` alias.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use spin::Mutex;

/// SD card (TF) controller base — RK3588 device tree `sdmmc: mmc@fe2c0000`.
/// See the module doc: this is the correct DWMMC base (the kernel's
/// `memory::RK3588S_SDMMC0_BASE` = 0xFE2B_0000 points at the SPI-flash core).
const SDMMC0_DWMMC_BASE: usize = 0xFE2C_0000;

/// 512-byte sector, matching `blk_virtio::SECTOR_SIZE`.
pub const SECTOR_SIZE: usize = 512;

// ---------------------------------------------------------------------------
// DWMMC register offsets — verbatim from dwmmc.h
// ---------------------------------------------------------------------------
const DWMCI_CTRL: usize = 0x000;
const DWMCI_PWREN: usize = 0x004;
const DWMCI_CLKDIV: usize = 0x008;
const DWMCI_CLKSRC: usize = 0x00C;
const DWMCI_CLKENA: usize = 0x010;
const DWMCI_TMOUT: usize = 0x014;
const DWMCI_CTYPE: usize = 0x018;
const DWMCI_BLKSIZ: usize = 0x01C;
const DWMCI_BYTCNT: usize = 0x020;
const DWMCI_INTMASK: usize = 0x024;
const DWMCI_CMDARG: usize = 0x028;
const DWMCI_CMD: usize = 0x02C;
const DWMCI_RESP0: usize = 0x030;
const DWMCI_RESP1: usize = 0x034;
const DWMCI_RESP2: usize = 0x038;
const DWMCI_RESP3: usize = 0x03C;
const DWMCI_RINTSTS: usize = 0x044;
const DWMCI_STATUS: usize = 0x048;
const DWMCI_FIFOTH: usize = 0x04C;
const DWMCI_BMOD: usize = 0x080;
const DWMCI_DBADDR: usize = 0x088;
const DWMCI_IDSTS: usize = 0x08C;
const DWMCI_IDINTEN: usize = 0x090;
const DWMCI_HCON: usize = 0x070;
const DWMCI_VERID: usize = 0x06C;
const DWMCI_UHS_REG: usize = 0x074;
const DWMCI_CARDTHRCTL: usize = 0x100;
const DWMCI_DATA: usize = 0x200;

// CTRL register bits — dwmmc.h
const DWMCI_CTRL_RESET: u32 = 1 << 0;
const DWMCI_CTRL_FIFO_RESET: u32 = 1 << 1;
const DWMCI_CTRL_DMA_RESET: u32 = 1 << 2;
const DWMCI_CTRL_DMA_ENABLE: u32 = 1 << 5;
const DWMCI_CTRL_USE_IDMAC: u32 = 1 << 25;
const DWMCI_RESET_ALL: u32 = DWMCI_CTRL_RESET | DWMCI_CTRL_FIFO_RESET | DWMCI_CTRL_DMA_RESET;

// Interrupt mask / RINTSTS bits — dwmmc.h
const DWMCI_INTMSK_ALL: u32 = 0xffff_ffff;
const DWMCI_INTMSK_RE: u32 = 1 << 1; // Response Error
const DWMCI_INTMSK_CDONE: u32 = 1 << 2; // Command Done
const DWMCI_INTMSK_DTO: u32 = 1 << 3; // Data Transfer Over
const DWMCI_INTMSK_TXDR: u32 = 1 << 4; // TX FIFO Data Request (write path)
const DWMCI_INTMSK_RXDR: u32 = 1 << 5; // RX FIFO Data Request
const DWMCI_INTMSK_DCRC: u32 = 1 << 7; // Data CRC error
const DWMCI_INTMSK_RTO: u32 = 1 << 8; // Response Timeout
const DWMCI_INTMSK_DRTO: u32 = 1 << 9; // Data Read Timeout
const DWMCI_INTMSK_HTO: u32 = 1 << 10; // Data starvation host timeout
const DWMCI_INTMSK_FRUN: u32 = 1 << 11; // FIFO over/underrun
const DWMCI_INTMSK_HLE: u32 = 1 << 12; // Hardware locked write error
const DWMCI_INTMSK_SBE: u32 = 1 << 13; // Start-bit error
const DWMCI_INTMSK_EBE: u32 = 1 << 15; // End-bit error

const DWMCI_DATA_ERR: u32 =
    DWMCI_INTMSK_EBE | DWMCI_INTMSK_SBE | DWMCI_INTMSK_HLE | DWMCI_INTMSK_FRUN | DWMCI_INTMSK_DCRC;
const DWMCI_DATA_TOUT: u32 = DWMCI_INTMSK_HTO | DWMCI_INTMSK_DRTO;

// Internal-DMA status bits.  We poll instead of enabling interrupts.
const DWMCI_IDSTS_TI: u32 = 1 << 0;
const DWMCI_IDSTS_RI: u32 = 1 << 1;
const DWMCI_IDSTS_FBE: u32 = 1 << 2;
const DWMCI_IDSTS_DU: u32 = 1 << 4;
const DWMCI_IDSTS_CES: u32 = 1 << 5;
const DWMCI_IDSTS_NI: u32 = 1 << 8;
const DWMCI_IDSTS_AIS: u32 = 1 << 9;
const DWMCI_IDSTS_ALL: u32 = 0x337;
const DWMCI_IDSTS_ERR: u32 = DWMCI_IDSTS_FBE | DWMCI_IDSTS_DU | DWMCI_IDSTS_CES | DWMCI_IDSTS_AIS;

const DWMCI_BMOD_SWR: u32 = 1 << 0;
const DWMCI_BMOD_FB: u32 = 1 << 1;
const DWMCI_BMOD_DE: u32 = 1 << 7;

// CMD register bits — dwmmc.h
const DWMCI_CMD_RESP_EXP: u32 = 1 << 6;
const DWMCI_CMD_RESP_LENGTH: u32 = 1 << 7;
const DWMCI_CMD_CHECK_CRC: u32 = 1 << 8;
const DWMCI_CMD_DATA_EXP: u32 = 1 << 9;
const DWMCI_CMD_RW: u32 = 1 << 10;
const DWMCI_CMD_ABORT_STOP: u32 = 1 << 14;
const DWMCI_CMD_PRV_DAT_WAIT: u32 = 1 << 13;
const SDMMC_CMD_INIT: u32 = 1 << 15;
const DWMCI_CMD_UPD_CLK: u32 = 1 << 21;
const DWMCI_CMD_USE_HOLD_REG: u32 = 1 << 29;
const DWMCI_CMD_START: u32 = 1 << 31;

// CLKENA register bits — dwmmc.h
const DWMCI_CLKEN_ENABLE: u32 = 1 << 0;
const DWMCI_CLKEN_LOW_PWR: u32 = 1 << 16;

// Card-type (CTYPE) register — dwmmc.h
const DWMCI_CTYPE_1BIT: u32 = 0;
const DWMCI_CTYPE_4BIT: u32 = 1 << 0;

// STATUS register — dwmmc.h
const DWMCI_BUSY: u32 = 1 << 9;
const DWMCI_FIFO_MASK: u32 = 0x1fff;
const DWMCI_FIFO_SHIFT: u32 = 17;

#[inline(always)]
const fn dwmci_get_fcnt(status: u32) -> u32 {
    (status >> DWMCI_FIFO_SHIFT) & DWMCI_FIFO_MASK
}

// FIFOTH register helpers — dwmmc.h
#[inline(always)]
const fn fifoth_msize(x: u32) -> u32 {
    x << 28
}
#[inline(always)]
const fn fifoth_rx_wmark(x: u32) -> u32 {
    x << 16
}
#[inline(always)]
const fn fifoth_tx_wmark(x: u32) -> u32 {
    x
}
const RX_WMARK_SHIFT: u32 = 16;
const RX_WMARK_MASK: u32 = 0xfff << RX_WMARK_SHIFT;
// DMA multiple-transaction size (FIFOTH bits [30:28]).  Both references use
// 0x2 (= 8-transfer bursts) with the fifo/2 watermarks: U-Boot dw_mmc.c
// `fifoth_val = MSIZE(0x2) | RX_WMARK(fifo_depth/2 - 1) | TX_WMARK(...)`
// and Linux dw_mmc.c `SDMMC_SET_FIFOTH(0x2, ...)`.  The previous 0x6
// (128-beat bursts) sat at the FIFO-depth legality boundary — PIO never
// exercises MSIZE, but the IDMAC's DMA handshake does.
const DWMCI_MSIZE: u32 = 0x2;

const fn sdmmc_get_trans_mode(hcon: u32) -> u32 {
    (hcon >> 16) & 0x3
}

const DW_MMC_240A: u32 = 0x240a;
const DWMCI_CDTHRCTRL_CONFIG: u32 = 1 + (0x200 << 16);

// Clock dividers (U-Boot drivers/mmc/dw_mmc.c `dwmci_setup_bus`): card
// clock = sclk / (2*div) for div >= 1, and div == 0 is BYPASS (card clock
// = sclk).
//
// The first-stage skeleton programs sclk (cclk_sd, secure-CRU
// CLKSEL_CON3) from the LIVE GPLL rate right before the kernel handoff —
// `cclk_policy_hz` below is the kernel-side mirror of that policy — and
// the data-phase divider is chosen per negotiated bus mode via
// `div_for_max` (DS <= 25 MHz, HS <= 50, SDR50 <= 100, SDR104 <= 208).
// On data errors the automatic downshift ladder in `read_blocks_to`
// (0 -> 1 -> 2 -> 4) recovers one rung at a time, mirroring how U-Boot's
// mmc core retries a failed transfer after CMD12 — which also covers a
// stale-first-stage clock mismatch.
const CLKDIV_INIT: u32 = 0x7D; // 125 — ID-phase floor (see controller_init)
const CLKDIV_DATA_DEFAULT: u32 = 1;

/// Next (slower) rung of the data-clock downshift ladder; `None` = give up.
fn next_clkdiv_rung(cur: u32) -> Option<u32> {
    // Every divider the mode ladder can program (0=bypass, 1=SDR50,
    // 2=HS, 3=DS at the 148.5 MHz source) must have a slower rung —
    // DS mode previously fell off the ladder (div 3 -> None) and a single
    // transient error aborted the read in the very fallback mode where
    // robustness matters most.
    match cur {
        0 => Some(1),
        1 => Some(2),
        2 => Some(3),
        3 => Some(4),
        4 => Some(6),
        _ => None,
    }
}

/// Inverse of `next_clkdiv_rung`: one rung FASTER, or `None` at the top.
fn prev_clkdiv_rung(cur: u32) -> Option<u32> {
    match cur {
        1 => Some(0),
        2 => Some(1),
        3 => Some(2),
        4 => Some(3),
        6 => Some(4),
        _ => None,
    }
}

/// Divider to move to when recovering from a downshift: one rung faster, but
/// never past `best` — the divider the mode negotiation settled on, which is
/// the fastest rate this card was ever shown to accept.  `None` when already
/// at (or above) `best`, or when the ladder has no faster rung.
///
/// Pure so the host tests can pin it: the downshift ladder is otherwise a
/// one-way ratchet, and getting the bound wrong would clock the card ABOVE
/// its negotiated mode.
fn clkdiv_upshift_target(cur: u32, best: u32) -> Option<u32> {
    if cur <= best {
        return None;
    }
    let faster = prev_clkdiv_rung(cur)?;
    Some(faster.max(best))
}

/// PIO bytes moved between IDMAC rearm attempts after the failure latch
/// tripped.  Was a CHUNK count (64, doubling to 4096) until board-measured
/// 2026-10-02: a 380 MB model-pack read took 258 s (~1.5 MB/s) because the
/// latch tripped on the first-read-after-boot transient and 64 chunks at the
/// 8 MiB bounce-chunk size is ~512 MiB of PIO before the FIRST retry — the
/// whole ~48-chunk load finished long before the rearm could ever fire.
/// Byte-based cadence: at the documented PIO floor (~5 MB/s, see
/// `idmac_chunk_blocks`) 32 MiB is ~6 s of PIO between attempts, so recovery
/// is reachable inside the load that needs it.  Doubles (to
/// `IDMAC_REARM_BYTES_MAX`) each time a rearm attempt fails, so a genuinely
/// dead DMA engine converges on the old always-PIO behaviour instead of
/// paying the poll-timeout forever.
const IDMAC_REARM_BYTES: u64 = 32 * 1024 * 1024;
const IDMAC_REARM_BYTES_MAX: u64 = 256 * 1024 * 1024;
/// Rearm attempts allowed inside ONE `read_blocks_to` call.  A failed
/// attempt costs up to two IDMAC poll-timeouts before the latch re-trips,
/// and a genuinely broken IDMAC must not turn every long read into a retry
/// storm: 4 attempts bound the worst-case stall a single load pays for
/// recovery, then the read stays PIO to the end.  The NEXT read starts with
/// a fresh budget; the escalating byte backoff above keeps cross-call
/// probing rare.
const IDMAC_REARM_PER_READ: u32 = 4;
/// Consecutive re-tunes allowed at the negotiated best rung before accepting
/// a downshift (mmc_retune semantics: on a data error in a tuned mode the
/// Linux mmc core re-runs tuning and retries at the SAME speed; only
/// repeated retune failure lowers the speed).  Bounded so a rung whose link
/// is truly broken still falls down the ladder; reset to full on every clean
/// chunk, so a drift-prone-but-workable link holds top speed at the cost of
/// an occasional tuning sweep instead of collapsing to the floor.
const BEST_RUNG_RETUNES: u32 = 2;
// Consecutive clean bytes at a downshifted clock before stepping one rung
// back up — moved to `sd_math` (`CLK_UPSHIFT_BYTES` /
// `next_upshift_threshold`) so host tests mount the real policy.  Byte-based
// since 2026-10-10: the previous chunk-count cadence (128 chunks, doubling
// to 8192) needed 1 GiB of clean reads after ONE downshift and 32 GiB after
// five, so a marginal patch during a 1 GiB pack load pinned the clock at
// the ladder floor (div 6 ≈ 5.9 MB/s) for the rest of the boot.
// 2026-10-20 "hold SDR104": the cap dropped 256 -> 64 MiB and every
// successful upshift now HALVES the threshold again
// (`prev_upshift_threshold`), with a full reset once a clean chunk completes
// at the best rung — a transient episode costs seconds, not the load.

// ── UHS-I (1.8 V signalling) support ─────────────────────────────────────
//
// CMD11 voltage-switch sequence orchestrated exactly like the Linux mmc
// core (drivers/mmc/core/core.c `mmc_set_uhs_voltage` +
// `mmc_host_set_uhs_voltage`): CMD11 R1 → card drives DAT low → gate SDCLK
// ≥ 5 ms (Linux waits 10) → vqmmc to 1.8 V (RK806 PLDO5 on this board) +
// UHS_REG.1.8V → ungate → card releases DAT within 1 ms.  The controller
// side mirrors drivers/mmc/host/dw_mmc.c: `SDMMC_UHS_18V` is UHS_REG bit 0
// and CMD11 carries the CMD-register VOLT_SWITCH bit (bit 28,
// `SDMMC_CMD_VOLT_SWITCH`), which is also set on clock-update commands
// during the switch window so the CIU does not wait on the (deliberately
// low) DAT lines.
const DWMCI_UHS_REG_18V: u32 = 1 << 0;
const DWMCI_CMD_VOLT_SWITCH: u32 = 1 << 28;

/// ACMD41 S18R request / OCR S18A accepted bit (SD spec 5.1).
const OCR_S18: u32 = 1 << 24;

// CMD6 function-group-1 access modes (SD spec 4.3.10.4).  At 3.3 V fn 1 is
// High-Speed; after the 1.8 V switch the same group selects the UHS modes.
const SD_FN_HS: u32 = 1;
const SD_FN_SDR50: u32 = 2;
const SD_FN_SDR104: u32 = 3;

/// Card-clock ceilings per bus mode (SD spec).
const DS_MAX_HZ: u64 = 25_000_000;
const HS_MAX_HZ: u64 = 50_000_000;
const SDR50_MAX_HZ: u64 = 100_000_000;
const SDR104_MAX_HZ: u64 = 208_000_000;
const ID_MAX_HZ: u64 = 400_000;

/// Negotiated bus mode, for `dwmmc info`.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum BusMode {
    Ds = 0,
    Hs = 1,
    Sdr50 = 2,
    Sdr104 = 3,
}

pub use crate::drivers::sd_math::{
    best_phase_index, cclk_policy_hz, div_for_max, drv_phase_deg, next_upshift_threshold,
    prev_upshift_threshold, sample_phase_raw, CLK_UPSHIFT_BYTES, RETUNE_INTERVAL_BYTES,
    SAME_RUNG_RETRIES,
};

/// Decode the live GPLL rate from the main CRU (NS-accessible, unlike the
/// SCRU).  Same registers/formula as the first-stage: Linux clk-rk3588.c
/// GPLL at `RK3588_PLL_CON(112)` (CRU+0x1C0) + MODE_CON0 (0x280, field at
/// bits [3:2]); clk-pll.c `rockchip_rk3588_pll_get_params`:
/// rate = 24 MHz * (m + k/65535) / p >> s, mode!=normal or PWRDOWN → 24 MHz.
fn gpll_hz() -> u64 {
    const CRU_BASE: usize = 0xFD7C_0000;
    // SAFETY: identity-mapped MMIO reads of main-CRU PLL status registers.
    unsafe {
        let rd = |off: usize| ((CRU_BASE + off) as *const u32).read_volatile();
        let mode = (rd(0x280) >> 2) & 0x3;
        let con0 = rd(112 * 4);
        let con1 = rd(113 * 4);
        let con2 = rd(114 * 4);
        if mode != 1 || con1 & (1 << 13) != 0 {
            return 24_000_000;
        }
        let m = (con0 & 0x3ff) as u64;
        let p = (con1 & 0x3f) as u64;
        let s = (con1 >> 6) & 0x7;
        let k = (con2 & 0xffff) as u64;
        if p == 0 {
            return 0;
        }
        let mut rate = 24_000_000 * m / p;
        if k != 0 {
            rate += 24_000_000 * k / (p * 65_535);
        }
        // Board-measured 2x correction — MUST stay in lockstep with the
        // first-stage `gpll_rate_hz` (boot/rk3588-skeleton), which carries the
        // full rationale.  Short version: with CLKSEL_CON3 divider field 3
        // (div 4) the bus measured 74.25 MHz, so GPLL is 297 MHz where this
        // decode returned 594.
        rate >> (s + 1)
    }
}

/// What the last SCMI cclk_sd exchange saw (kHz at the card, CLKDIV 0):
/// before, after; 0 = unknown.  For `dwmmc info` / the boot line.
static SCMI_CCLK_BEFORE_KHZ: AtomicU64 = AtomicU64::new(0);
static SCMI_CCLK_AFTER_KHZ: AtomicU64 = AtomicU64::new(0);
/// Card base clock (Hz) once BL31 confirmed it; 0 = not yet.
static SCMI_CARD_BASE_HZ: AtomicU64 = AtomicU64::new(0);
/// The one console line about the SCMI exchange has been printed.
static SCMI_REPORTED: AtomicBool = AtomicBool::new(false);

/// Card base clock (kHz, CLKDIV 0) before and after the SCMI request, when
/// this board asks BL31 for cclk_sd (Orange Pi 5 Plus).  `(0, 0)` elsewhere.
pub fn scmi_cclk_khz() -> (u64, u64) {
    (
        SCMI_CCLK_BEFORE_KHZ.load(Ordering::Relaxed),
        SCMI_CCLK_AFTER_KHZ.load(Ordering::Relaxed),
    )
}

/// Orange Pi 5 Plus (2026-12-17): set cclk_sd through TF-A's SCMI clock
/// server to the same rate the 5B's first stage programs, and return the
/// card base clock (Hz, CLKDIV 0) BL31 reports afterwards.
///
/// Board evidence for why: the vendor SPL leaves cclk_sd at ~49.5 MHz
/// (GPLL/24), the kernel's policy mirror assumed 297 MHz, so `mode=hs
/// div=2` ran the card at 6.2 MHz and a 1 GiB pack loaded at 3.1 MB/s.
/// BL31's get_rate reads the live SCRU field, so this is the first REAL
/// readback of cclk_sd the kernel has (the mirror cannot detect a wrong
/// source clock — see `cclk_policy_hz`).  `None` = BL31 did not answer;
/// the caller keeps the policy value and prints why.
#[cfg(all(feature = "board-orangepi-5-plus", not(feature = "board-orangepi-5b")))]
fn scmi_program_cclk_sd() -> Option<u64> {
    use crate::drivers::scmi_msg as m;
    use crate::drivers::scmi_rk3588 as scmi;
    // Once per boot: cclk_sd keeps its rate across controller resets, so a
    // bring-up retry (card outage back-off, `reinit_card`) reuses the
    // readback instead of repeating the SMCs and the console line — the
    // 2026-12-13 outage fix keeps every retry silent (review 2026-12-17).
    let known = SCMI_CARD_BASE_HZ.load(Ordering::Relaxed);
    if known != 0 {
        return Some(known);
    }
    if SCMI_REPORTED.swap(true, Ordering::Relaxed) {
        // A previous attempt failed and was reported; try again quietly.
        let req = m::cclk_sd_request_hz(gpll_hz())?;
        let _ = scmi::clock_rate_set(m::SCMI_CCLK_SD, req);
        let hz = scmi::clock_rate_get(m::SCMI_CCLK_SD)
            .ok()
            .and_then(m::decode_cclk_sd_rate)
            .map(|(parent, div)| m::card_base_hz(parent, div, gpll_hz()))
            .filter(|&h| h > 0)?;
        SCMI_CARD_BASE_HZ.store(hz, Ordering::Relaxed);
        return Some(hz);
    }
    let g = gpll_hz();
    let card_hz = |rate: u64| {
        m::decode_cclk_sd_rate(rate).map(|(parent, div)| m::card_base_hz(parent, div, g))
    };
    let before = scmi::clock_rate_get(m::SCMI_CCLK_SD).ok();
    let before_card = before.and_then(card_hz);
    SCMI_CCLK_BEFORE_KHZ.store(before_card.unwrap_or(0) / 1000, Ordering::Relaxed);
    let set = match m::cclk_sd_request_hz(g) {
        Some(req) => scmi::clock_rate_set(m::SCMI_CCLK_SD, req),
        None => Err(-2),
    };
    let after = scmi::clock_rate_get(m::SCMI_CCLK_SD).ok();
    let after_card = after.and_then(card_hz);
    SCMI_CCLK_AFTER_KHZ.store(after_card.unwrap_or(0) / 1000, Ordering::Relaxed);

    let mut uart = crate::drivers::uart::Uart::new();
    uart.write(b"sd: cclk_sd via SCMI: before=");
    uart.write_dec(before.map_or(0, |r| (r / 1000) as u32));
    uart.write(b" kHz after=");
    uart.write_dec(after.map_or(0, |r| (r / 1000) as u32));
    uart.write(b" kHz card_base=");
    uart.write_dec(after_card.map_or(0, |h| (h / 1000) as u32));
    uart.write(b" kHz set=");
    match set {
        Ok(()) => uart.write(b"ok"),
        Err(e) => {
            uart.write(b"err ");
            uart.write_dec(e.unsigned_abs());
        }
    }
    uart.write_line("");
    let hz = after_card.filter(|&h| h > 0)?;
    SCMI_CARD_BASE_HZ.store(hz, Ordering::Relaxed);
    Some(hz)
}

/// Raw GPLL PLL_CON words, so the postdiv field behind the 2x correction in
/// `gpll_hz` can be pinned from a single boot instead of another flash cycle.
fn gpll_con_words() -> (u32, u32, u32) {
    const CRU_BASE: usize = 0xFD7C_0000;
    // SAFETY: identity-mapped MMIO reads of main-CRU PLL status registers.
    unsafe {
        let rd = |off: usize| ((CRU_BASE + off) as *const u32).read_volatile();
        (rd(112 * 4), rd(113 * 4), rd(114 * 4))
    }
}

/// SDMMC phase registers — main CRU `RK3588_SDMMC_CON0` (0xC30, drive) and
/// `RK3588_SDMMC_CON1` (0xC34, sample), NS-accessible (Linux clk.h).  Field
/// layout per drivers/clk/rockchip/clk-mmc-phase.c: an 11-bit field at
/// register shift 1 (HIWORD-masked): [1:0] 90° quadrant, [9:2] fine delay
/// elements (~60 ps each), [10] fine-delay enable.  RK3588 uses the
/// rk3288-compatible dw_mmc-rockchip data (internal_phase = false), so BOTH
/// phases go through these CRU registers, not the host TIMING_CON regs.
const CRU_SDMMC_CON0: usize = 0xFD7C_0000 + 0xC30;
const CRU_SDMMC_CON1: usize = 0xFD7C_0000 + 0xC34;

fn set_sample_phase(rate_hz: u64, degrees: u32) {
    let raw = sample_phase_raw(rate_hz, degrees);
    // SAFETY: HIWORD-masked MMIO write to the main-CRU phase register.
    unsafe {
        ((CRU_SDMMC_CON1) as *mut u32).write_volatile((0x07FFu32 << (16 + 1)) | (raw << 1));
    }
}

/// Drive (output) phase — same encoding, CON0.  Never programming this (the
/// pre-2026-10-10 state) left the drive phase at the BootROM/reset default
/// in EVERY mode, while dw_mmc-rockchip.c `dw_mci_rk3288_set_ios` runs 90°
/// normally and 180° at SDR104 for hold-time margin ("at 150 MHz, 90° adds
/// 1.67 ns, only just meeting the 0.8 ns min hold time") — a plausible root
/// cause of data errors at 148.5 MHz despite a clean CMD19 sample sweep.
fn set_drv_phase(rate_hz: u64, degrees: u32) {
    let raw = sample_phase_raw(rate_hz, degrees);
    // SAFETY: HIWORD-masked MMIO write to the main-CRU phase register.
    unsafe {
        ((CRU_SDMMC_CON0) as *mut u32).write_volatile((0x07FFu32 << (16 + 1)) | (raw << 1));
    }
}

/// Standard 4-bit tuning block (SD spec / Linux
/// drivers/mmc/core/mmc_ops.c `tuning_blk_pattern_4bit`) — the 64 bytes a
/// card returns for CMD19 during SDR104/SDR50 tuning.
const TUNING_BLK_PATTERN_4BIT: [u8; 64] = [
    0xff, 0x0f, 0xff, 0x00, 0xff, 0xcc, 0xc3, 0xcc, 0xc3, 0x3c, 0xcc, 0xff, 0xfe, 0xff, 0xfe, 0xef,
    0xff, 0xdf, 0xff, 0xdd, 0xff, 0xfb, 0xff, 0xfb, 0xbf, 0xff, 0x7f, 0xff, 0x77, 0xf7, 0xbd, 0xef,
    0xff, 0xf0, 0xff, 0xf0, 0x0f, 0xfc, 0xcc, 0x3c, 0xcc, 0x33, 0xcc, 0xcf, 0xff, 0xef, 0xff, 0xee,
    0xff, 0xfd, 0xff, 0xfd, 0xdf, 0xff, 0xbf, 0xff, 0xbb, 0xff, 0xf7, 0xff, 0xf7, 0x7f, 0x7b, 0xde,
];

/// Number of sample phases swept during tuning.  dw_mmc-rockchip sweeps
/// 0..360° (`rockchip,desired-num-phases`, default 360); 10° steps keep
/// card init fast — passing windows are tens of degrees wide.
const TUNING_NUM_PHASES: usize = 36;

/// Minimum passing-window width (in phase steps of `TUNING_NUM_PHASES`,
/// i.e. 10° each) `execute_tuning` will accept. A genuinely clean eye at
/// 148.5 MHz SDR104 is tens of degrees wide; a window this narrow is more
/// likely a marginal post-warm-reset read than a real stable phase, and
/// gets treated as a tuning failure so callers fall back to a lower rung
/// instead of committing to CRC errors in transfer (2026-10-10).
const MIN_TUNING_WINDOW_PHASES: usize = 3;

// Iteration-count spin caps (no timer available).
const SPIN_BUSY: u32 = 5_000_000;
const SPIN_CMD: u32 = 5_000_000;
const SPIN_DATA: u32 = 50_000_000;
const SPIN_CLK: u32 = 1_000_000;

// 2048 descriptors × 4 KiB = 8 MiB per CMD18 burst.  Was 128 (512 KiB),
// then 512 (2 MiB): bench showed 35.4 MB/s at SDR104/148.5 MHz where the bus
// tops out near 74 MB/s — the ~7.7 ms of per-chunk fixed cost (CMD18 setup,
// CMD12 stop, FIFO/DMA reset, completion poll) ate half the wall clock at
// 2 MiB (~28 ms wire + ~7.7 ms fixed).  At 8 MiB the wire time is ~113 ms
// against the same ~7.7 ms fixed → ~66-69 MB/s expected (model-load reads
// are ~1 GiB, so this is the difference between ~28 s and ~15 s).  The
// descriptor table is a static (IDMAC_DESCS Mutex) so this costs 32 KiB of
// BSS, not stack.
const IDMAC_MAX_DESCS: usize = 2048;
const IDMAC_BUF_BYTES: usize = 4096;
const IDMAC_MAX_BYTES: usize = IDMAC_MAX_DESCS * IDMAC_BUF_BYTES;
/// Smallest low-DRAM DMA bounce still worth using.  Below this the per-chunk
/// fixed cost (CMD18 setup, CMD12 stop, FIFO/DMA reset, completion poll)
/// dominates the wire time and PIO is the simpler loss.
const BOUNCE_MIN_BYTES: usize = 64 * 1024;
const IDMAC_DESC_OWN: u32 = 1 << 31;
const IDMAC_DESC_DIC: u32 = 1 << 1;
const IDMAC_DESC_LD: u32 = 1 << 2;
const IDMAC_DESC_FS: u32 = 1 << 3;
const IDMAC_DESC_CH: u32 = 1 << 4;

#[derive(Copy, Clone, PartialEq, Eq)]
enum Resp {
    None,
    R1,
    R1b,
    R2,
    R3,
    R6,
    R7,
}

#[derive(Copy, Clone, Default)]
struct CmdResp {
    resp: [u32; 4],
}

/// Which data path carried a chunk.  Per-read PIO accounting (2026-10-02)
/// needs this even when the chunk ultimately succeeded: an IDMAC attempt
/// that fails inside `read_chunk_once` is silently carried by the PIO
/// fallback, and only the caller can count that share.
#[derive(Copy, Clone, PartialEq, Eq)]
enum ChunkPath {
    Idmac,
    Pio,
}

#[repr(C, align(32))]
#[derive(Copy, Clone)]
struct IdmacDesc {
    des0: u32,
    des1: u32,
    des2: u32,
    des3: u32,
}

impl IdmacDesc {
    const fn zero() -> Self {
        Self {
            des0: 0,
            des1: 0,
            des2: 0,
            des3: 0,
        }
    }
}

struct Sdmmc {
    base: usize,
    rca: u32,
    sdhc: bool,
    ready: bool,
    idmac_available: bool,
    /// Card accepted a CMD6 group-1 switch above Default-Speed.
    high_speed: bool,
    /// Divider currently programmed for the data phase (CLKDIV register
    /// value; card clock = sclk / (2*div), div 0 = bypass).
    data_clkdiv: u32,
    verid: u32,
    /// Raw HCON hardware-configuration register (for `dwmmc info`).
    hcon: u32,
    /// Consecutive IDMAC chunk failures; at 2 the driver stops attempting
    /// IDMAC for the rest of the boot (PIO carries the load instead of
    /// paying a poll-timeout per chunk).
    idmac_fail_streak: u32,
    /// Hardware CAN do IDMAC (HCON decode at `controller_init`).  Distinct
    /// from `idmac_available`, the runtime enable the failure latch clears:
    /// re-arming must never switch IDMAC on for a core that lacks it.
    idmac_capable: bool,
    /// Bytes read on PIO since the latch tripped; at
    /// `idmac_rearm_after_bytes` the driver retries IDMAC once.  Byte-based
    /// since 2026-10-02 (see `IDMAC_REARM_BYTES`): a chunk count could never
    /// fire inside a single model load.
    idmac_pio_bytes: u64,
    /// Backoff for that retry, doubling each time a rearm attempt fails.
    idmac_rearm_after_bytes: u64,
    /// A rearm attempt is in flight: set by `maybe_rearm_idmac`, cleared when
    /// the first IDMAC chunk after it succeeds (counted in
    /// `STAT_IDMAC_REARM_OK` — the "transient, recovered" signal) or when the
    /// latch re-trips (which is what escalates the backoff).
    idmac_rearm_probe: bool,
    /// Fastest (numerically smallest) data divider the mode negotiation
    /// settled on.  The downshift ladder moves away from it; the upshift
    /// recovery may move back toward it but never past it.
    data_clkdiv_best: u32,
    /// Bytes read without a data error at the current rung.
    clean_bytes: u64,
    /// Backoff (bytes) for the clock upshift, doubling on every downshift
    /// and halving again on every successful upshift (2026-10-20).
    clk_upshift_after: u64,
    /// Clean bytes since the last CMD19 tuning sweep at the best rung;
    /// at `RETUNE_INTERVAL_BYTES` `maybe_drift_retune` re-sweeps
    /// proactively (drift compensation, 2026-10-20).
    drift_retune_bytes: u64,
    /// The negotiated best rung runs CMD19-tuned (SDR104, or SDR50 above
    /// 50 MHz): an upshift BACK to `data_clkdiv_best` must re-tune before
    /// trusting the rung — the errors that drove the ladder down happened at
    /// the phase tuned at init, which may have drifted since.
    best_rung_tuned: bool,
    /// Remaining re-tune-and-retry attempts at the best rung before a data
    /// error there is allowed to downshift (`BEST_RUNG_RETUNES`).
    retune_budget: u32,
    /// Drive phase currently programmed, in degrees (-1 = never set).
    drv_phase: i32,
    /// CIU source clock, mirrored from the first-stage policy (see
    /// `cclk_policy_hz`).
    cclk_hz: u64,
    /// Negotiated bus mode.
    bus_mode: BusMode,
    /// 1.8 V signalling active (CMD11 + PLDO5 switch succeeded).
    vqmmc_1v8: bool,
    /// Sample phase chosen by CMD19 tuning (-1 = default/untouched).
    sample_phase_deg: i32,
    /// One UHS attempt per boot: a failed switch power-cycles the card and
    /// re-initialises at 3.3 V without retrying UHS.
    uhs_blocked: bool,
    /// Lazily-allocated low-DRAM DMA bounce (IDMAC_MAX_BYTES), VA (0 = not
    /// yet allocated).  IDMAC descriptors carry 32-bit buffer addresses, so
    /// destinations in high DRAM (≥ 4 GiB — e.g. the MODEL_HEAP resident
    /// pack window) DMA into this bounce and memcpy out.  Allocated from
    /// `BOOT_ALLOCATOR` explicitly: the low heap ends at RK3588_HEAP_CEILING (< 4 GiB), so
    /// the PA always fits the descriptor field.
    bounce: usize,
    /// Bytes actually granted for `bounce` (0 = not yet allocated).  The
    /// request halves from `IDMAC_MAX_BYTES` down to `BOUNCE_MIN_BYTES`, so a
    /// tight low heap costs extra CMD18 chunks instead of the whole IDMAC
    /// path.
    bounce_bytes: usize,
    /// Every bounce size was refused; stop asking the allocator on each chunk
    /// (and let `dwmmc info` report `bounce_kib=0`).
    bounce_failed: bool,
    /// TX/RX FIFO depth in 32-bit words, decoded from FIFOTH at
    /// `controller_init` (RX-watermark field = depth-1, per U-Boot
    /// dw_mmc.c's fifo-depth decode).  `fill_fifo` needs it to know how
    /// many words fit before the card must drain; 256 is the conservative
    /// fallback the init path already uses.
    fifo_depth: u32,
    /// Raw CSD captured at CMD9 (resp[0] = CSD[127:96] … resp[3] = CSD[31:0],
    /// the R2 word order `send_cmd` already produces).  Decoded by
    /// `real_capacity_sectors`; all-zero until CMD9 succeeds.
    csd: [u32; 4],
    /// Bytes moved by the current/last `read_blocks_to` call, split by data
    /// path.  Lets `dwmmc info` distinguish "transient, recovered" (small
    /// PIO share) from "PIO-locked whole read" — the 2026-10-02 incident
    /// shape, which the boot-lifetime counters cannot express.
    read_bytes: u64,
    read_pio_bytes: u64,
}

/// Blocks to move in one IDMAC chunk: `remaining` capped by the CMD18 burst
/// limit (`max_chunk`), and — when the chunk's destination range reaches above
/// the 32-bit IDMAC descriptor limit and so must transfer through the low-DRAM
/// bounce — by the bounce grant.
///
/// `bounce_bytes == 0` means no bounce is available; the chunk is left at its
/// full size and `read_chunk_once` takes the PIO fallback.  Capping here is
/// what keeps a small bounce on the IDMAC path instead of dropping the whole
/// load to PIO (~69 -> ~5 MB/s).  Pure so the host tests can pin the edges.
fn idmac_chunk_blocks(
    block_dst: usize,
    remaining: u32,
    max_chunk: u32,
    bounce_bytes: usize,
) -> u32 {
    let n = remaining.min(max_chunk);
    if n == 0 || bounce_bytes == 0 {
        return n;
    }
    // Recomputed from `n`, not the caller's probe: a chunk that no longer
    // crosses the limit needs no cap.
    if block_dst.saturating_add(n as usize * 512) <= u32::MAX as usize {
        return n;
    }
    let cap = (bounce_bytes / 512) as u32;
    if cap == 0 {
        n
    } else {
        n.min(cap)
    }
}

impl Sdmmc {
    const fn new(base: usize) -> Self {
        Self {
            base,
            rca: 0,
            sdhc: false,
            ready: false,
            idmac_available: false,
            high_speed: false,
            data_clkdiv: CLKDIV_DATA_DEFAULT,
            verid: 0,
            hcon: 0,
            idmac_fail_streak: 0,
            idmac_capable: false,
            idmac_pio_bytes: 0,
            idmac_rearm_after_bytes: IDMAC_REARM_BYTES,
            idmac_rearm_probe: false,
            data_clkdiv_best: CLKDIV_DATA_DEFAULT,
            clean_bytes: 0,
            clk_upshift_after: CLK_UPSHIFT_BYTES,
            drift_retune_bytes: 0,
            best_rung_tuned: false,
            retune_budget: BEST_RUNG_RETUNES,
            drv_phase: -1,
            cclk_hz: 0,
            bus_mode: BusMode::Ds,
            vqmmc_1v8: false,
            sample_phase_deg: -1,
            uhs_blocked: false,
            bounce: 0,
            bounce_bytes: 0,
            bounce_failed: false,
            fifo_depth: 256,
            csd: [0; 4],
            read_bytes: 0,
            read_pio_bytes: 0,
        }
    }

    /// Get (lazily allocating) the low-DRAM bounce buffer for IDMAC reads
    /// whose destination lies above the 32-bit descriptor limit.  Returns the
    /// buffer and the size actually granted.
    ///
    /// The request starts at `IDMAC_MAX_BYTES` and halves to
    /// `BOUNCE_MIN_BYTES` before giving up.  It used to be all-or-nothing:
    /// one failed 8 MiB alloc returned `None`, `read_chunk_once` saw a null
    /// destination, and EVERY read for the rest of the boot silently took the
    /// PIO path — a ~69 -> ~5 MB/s cliff on model loads, with `dwmmc info`
    /// still reporting `idmac=1` because this path never latched.  A smaller
    /// bounce just means more CMD18 chunks.
    fn bounce_ptr(&mut self) -> Option<(*mut u8, usize)> {
        if self.bounce != 0 {
            return Some((self.bounce as *mut u8, self.bounce_bytes));
        }
        if self.bounce_failed {
            return None;
        }
        let mut size = IDMAC_MAX_BYTES;
        while size >= BOUNCE_MIN_BYTES {
            if let Some(p) = crate::kernel::allocator::BOOT_ALLOCATOR.alloc(size, 64) {
                self.bounce = p as usize;
                self.bounce_bytes = size;
                return Some((p, size));
            }
            size /= 2;
        }
        self.bounce_failed = true;
        None
    }

    // -- MMIO primitives --
    #[inline(always)]
    unsafe fn readl(&self, reg: usize) -> u32 {
        unsafe { ((self.base + reg) as *const u32).read_volatile() }
    }
    #[inline(always)]
    unsafe fn writel(&self, reg: usize, val: u32) {
        unsafe { ((self.base + reg) as *mut u32).write_volatile(val) }
    }

    unsafe fn wait_reset(&self, value: u32) -> bool {
        unsafe {
            self.writel(DWMCI_CTRL, value);
            let mut n = SPIN_BUSY;
            while n > 0 {
                if self.readl(DWMCI_CTRL) & DWMCI_RESET_ALL == 0 {
                    return true;
                }
                n -= 1;
                core::hint::spin_loop();
            }
            false
        }
    }

    unsafe fn setup_bus(&self, div: u32) -> Result<(), ()> {
        unsafe {
            self.writel(DWMCI_CLKENA, 0);
            self.writel(DWMCI_CLKSRC, 0);
            self.writel(DWMCI_CLKDIV, div);
            self.writel(
                DWMCI_CMD,
                DWMCI_CMD_PRV_DAT_WAIT | DWMCI_CMD_UPD_CLK | DWMCI_CMD_START,
            );
            if !self.wait_clk_update() {
                return Err(());
            }
            self.writel(DWMCI_CLKENA, DWMCI_CLKEN_ENABLE | DWMCI_CLKEN_LOW_PWR);
            self.writel(
                DWMCI_CMD,
                DWMCI_CMD_PRV_DAT_WAIT | DWMCI_CMD_UPD_CLK | DWMCI_CMD_START,
            );
            if !self.wait_clk_update() {
                return Err(());
            }
            Ok(())
        }
    }

    unsafe fn wait_clk_update(&self) -> bool {
        unsafe {
            let mut n = SPIN_CLK;
            while n > 0 {
                if self.readl(DWMCI_CMD) & DWMCI_CMD_START == 0 {
                    return true;
                }
                n -= 1;
                core::hint::spin_loop();
            }
            false
        }
    }

    fn build_cmd_flags(idx: u8, resp: Resp, data_read: bool, has_data: bool) -> u32 {
        let mut flags: u32 = 0;
        if has_data {
            flags |= DWMCI_CMD_DATA_EXP;
            if !data_read {
                flags |= DWMCI_CMD_RW;
            }
        }
        if idx == 12 {
            flags |= DWMCI_CMD_ABORT_STOP;
        } else if idx == 0 {
            flags |= SDMMC_CMD_INIT | DWMCI_CMD_ABORT_STOP;
        } else {
            flags |= DWMCI_CMD_PRV_DAT_WAIT;
        }
        if idx == 11 {
            // dw_mmc.c: CMD11 carries SDMMC_CMD_VOLT_SWITCH so the CIU runs
            // the voltage-switch protocol (and does not treat the card's
            // deliberate DAT-low as busy).
            flags |= DWMCI_CMD_VOLT_SWITCH;
        }
        match resp {
            Resp::None => {}
            Resp::R3 => flags |= DWMCI_CMD_RESP_EXP,
            Resp::R2 => flags |= DWMCI_CMD_RESP_EXP | DWMCI_CMD_RESP_LENGTH | DWMCI_CMD_CHECK_CRC,
            Resp::R1 | Resp::R1b | Resp::R6 | Resp::R7 => {
                flags |= DWMCI_CMD_RESP_EXP | DWMCI_CMD_CHECK_CRC
            }
        }
        flags |= (idx as u32) | DWMCI_CMD_START | DWMCI_CMD_USE_HOLD_REG;
        flags
    }

    unsafe fn send_cmd_data(
        &self,
        idx: u8,
        arg: u32,
        resp: Resp,
        data_read: bool,
        blocks: u32,
        block_bytes: u32,
    ) -> Result<CmdResp, ()> {
        unsafe {
            let has_data = data_read;

            let mut n = SPIN_BUSY;
            while self.readl(DWMCI_STATUS) & DWMCI_BUSY != 0 {
                if n == 0 {
                    return Err(());
                }
                n -= 1;
                core::hint::spin_loop();
            }

            self.writel(DWMCI_RINTSTS, DWMCI_INTMSK_ALL);

            if has_data {
                self.writel(DWMCI_BLKSIZ, block_bytes);
                self.writel(DWMCI_BYTCNT, block_bytes * blocks);
                if !self.wait_reset(DWMCI_CTRL_FIFO_RESET) {
                    return Err(());
                }
            }

            self.writel(DWMCI_CMDARG, arg);
            let flags = Self::build_cmd_flags(idx, resp, data_read, has_data);
            self.writel(DWMCI_CMD, flags);

            // CMD11 is special (Linux dw_mmc.c "Check volt switch first,
            // since it can look like an error"): right after the R1 the
            // card pulls CMD/DAT low, which the CIU can misread as a
            // response error/timeout, and the volt-switch completion is
            // signalled on the HTO status bit (SDMMC_INT_VOLT_SWITCH
            // overloads it during CMD11).  Accept HTO as completion and do
            // not fail on RTO/RE — the real success check is the DAT
            // busy/release handshake in `switch_voltage_1v8`.
            let volt_switch = idx == 11;
            let done_bits = DWMCI_INTMSK_CDONE | if volt_switch { DWMCI_INTMSK_HTO } else { 0 };
            let mut mask;
            let mut n = SPIN_CMD;
            loop {
                mask = self.readl(DWMCI_RINTSTS);
                if mask & done_bits != 0 {
                    if !has_data {
                        self.writel(DWMCI_RINTSTS, mask);
                    }
                    break;
                }
                if n == 0 {
                    if volt_switch {
                        LAST_CMD11_RINTSTS.store(mask, Ordering::Relaxed);
                    }
                    return Err(());
                }
                n -= 1;
                core::hint::spin_loop();
            }
            if volt_switch {
                LAST_CMD11_RINTSTS.store(mask, Ordering::Relaxed);
            }

            if !volt_switch && mask & DWMCI_INTMSK_RTO != 0 {
                return Err(());
            }
            if !volt_switch && mask & DWMCI_INTMSK_RE != 0 {
                return Err(());
            }

            let mut out = CmdResp::default();
            match resp {
                Resp::None => {}
                Resp::R2 => {
                    out.resp[0] = self.readl(DWMCI_RESP3);
                    out.resp[1] = self.readl(DWMCI_RESP2);
                    out.resp[2] = self.readl(DWMCI_RESP1);
                    out.resp[3] = self.readl(DWMCI_RESP0);
                }
                _ => out.resp[0] = self.readl(DWMCI_RESP0),
            }
            Ok(out)
        }
    }

    unsafe fn send_cmd(
        &self,
        idx: u8,
        arg: u32,
        resp: Resp,
        data_read: bool,
        blocks: u32,
    ) -> Result<CmdResp, ()> {
        unsafe { self.send_cmd_data(idx, arg, resp, data_read, blocks, 512) }
    }

    /// Write-direction sibling of `send_cmd_data` (CMD24/CMD25).  Same
    /// busy-wait / response / timeout handling, but BLKSIZ/BYTCNT and the
    /// FIFO reset are ALWAYS armed (a write always carries data) and
    /// `build_cmd_flags` gets `data_read = false`, which sets the
    /// `DWMCI_CMD_RW` host-to-card direction bit.  RINTSTS is deliberately
    /// NOT cleared on CDONE — the data phase below consumes TXDR/DTO.
    unsafe fn send_cmd_write_data(
        &self,
        idx: u8,
        arg: u32,
        resp: Resp,
        blocks: u32,
        block_bytes: u32,
    ) -> Result<CmdResp, ()> {
        unsafe {
            let mut n = SPIN_BUSY;
            while self.readl(DWMCI_STATUS) & DWMCI_BUSY != 0 {
                if n == 0 {
                    return Err(());
                }
                n -= 1;
                core::hint::spin_loop();
            }

            self.writel(DWMCI_RINTSTS, DWMCI_INTMSK_ALL);

            self.writel(DWMCI_BLKSIZ, block_bytes);
            self.writel(DWMCI_BYTCNT, block_bytes * blocks);
            if !self.wait_reset(DWMCI_CTRL_FIFO_RESET) {
                return Err(());
            }

            self.writel(DWMCI_CMDARG, arg);
            let flags = Self::build_cmd_flags(idx, resp, false, true);
            self.writel(DWMCI_CMD, flags);

            let mut mask;
            let mut n = SPIN_CMD;
            loop {
                mask = self.readl(DWMCI_RINTSTS);
                if mask & DWMCI_INTMSK_CDONE != 0 {
                    break;
                }
                if n == 0 {
                    return Err(());
                }
                n -= 1;
                core::hint::spin_loop();
            }

            if mask & DWMCI_INTMSK_RTO != 0 {
                return Err(());
            }
            if mask & DWMCI_INTMSK_RE != 0 {
                return Err(());
            }

            let mut out = CmdResp::default();
            match resp {
                Resp::None => {}
                Resp::R2 => {
                    out.resp[0] = self.readl(DWMCI_RESP3);
                    out.resp[1] = self.readl(DWMCI_RESP2);
                    out.resp[2] = self.readl(DWMCI_RESP1);
                    out.resp[3] = self.readl(DWMCI_RESP0);
                }
                _ => out.resp[0] = self.readl(DWMCI_RESP0),
            }
            Ok(out)
        }
    }

    unsafe fn send_cmd_dma_read(
        &self,
        idx: u8,
        arg: u32,
        resp: Resp,
        blocks: u32,
    ) -> Result<CmdResp, ()> {
        unsafe {
            let mut n = SPIN_BUSY;
            while self.readl(DWMCI_STATUS) & DWMCI_BUSY != 0 {
                if n == 0 {
                    return Err(());
                }
                n -= 1;
                core::hint::spin_loop();
            }

            // NO FIFO/DMA reset here: the caller armed the IDMAC
            // (descriptors, DBADDR, BMOD.DE, CTRL.USE_IDMAC) just before
            // this call, and CTRL.DMA_RESET at this point resets the armed
            // DMAC — the transfer then stalls on a full FIFO and neither
            // DTO nor any IDSTS bit ever fires (hardware-hit on the Orange
            // Pi 5B, 2026-07-02: every chunk timed out).  U-Boot dw_mmc.c
            // resets the FIFO FIRST in dwmci_prepare_data, then arms the
            // IDMAC, then dwmci_send_cmd issues the command with no reset
            // in between; `read_blocks_idmac_chunk` now mirrors that order.
            self.writel(DWMCI_RINTSTS, DWMCI_INTMSK_ALL);
            self.writel(DWMCI_IDSTS, DWMCI_IDSTS_ALL);
            self.writel(DWMCI_BLKSIZ, 512);
            self.writel(DWMCI_BYTCNT, 512 * blocks);

            self.writel(DWMCI_CMDARG, arg);
            let flags = Self::build_cmd_flags(idx, resp, true, true);
            self.writel(DWMCI_CMD, flags);

            let mut mask;
            let mut n = SPIN_CMD;
            loop {
                mask = self.readl(DWMCI_RINTSTS);
                if mask & DWMCI_INTMSK_CDONE != 0 {
                    break;
                }
                if n == 0 {
                    return Err(());
                }
                n -= 1;
                core::hint::spin_loop();
            }

            if mask & DWMCI_INTMSK_RTO != 0 {
                return Err(());
            }
            if mask & DWMCI_INTMSK_RE != 0 {
                return Err(());
            }

            let mut out = CmdResp::default();
            match resp {
                Resp::None => {}
                Resp::R2 => {
                    out.resp[0] = self.readl(DWMCI_RESP3);
                    out.resp[1] = self.readl(DWMCI_RESP2);
                    out.resp[2] = self.readl(DWMCI_RESP1);
                    out.resp[3] = self.readl(DWMCI_RESP0);
                }
                _ => out.resp[0] = self.readl(DWMCI_RESP0),
            }
            Ok(out)
        }
    }

    unsafe fn data_transfer_read(&self, dst: *mut u8, size_words: u32) -> Result<(), ()> {
        unsafe {
            let mut remaining = size_words;
            let mut wptr = dst as *mut u32;
            let mut byte_off: usize = 0;
            let aligned = (dst as usize) & 0x3 == 0;

            let mut n = SPIN_DATA;
            loop {
                let mask = self.readl(DWMCI_RINTSTS);

                if mask & (DWMCI_DATA_ERR | DWMCI_DATA_TOUT) != 0 {
                    for _ in 0..64 {
                        core::hint::spin_loop();
                    }
                    let _ = self.wait_reset(DWMCI_RESET_ALL);
                    self.writel(
                        DWMCI_CMD,
                        DWMCI_CMD_PRV_DAT_WAIT | DWMCI_CMD_UPD_CLK | DWMCI_CMD_START,
                    );
                    let _ = self.wait_clk_update();
                    self.writel(DWMCI_RINTSTS, mask);
                    return Err(());
                }

                if remaining > 0 && (mask & (DWMCI_INTMSK_RXDR | DWMCI_INTMSK_DTO) != 0) {
                    self.drain_fifo(dst, aligned, &mut wptr, &mut byte_off, &mut remaining);
                    self.writel(DWMCI_RINTSTS, DWMCI_INTMSK_RXDR);
                    n = SPIN_DATA;
                }

                if mask & DWMCI_INTMSK_DTO != 0 {
                    self.drain_fifo(dst, aligned, &mut wptr, &mut byte_off, &mut remaining);
                    self.writel(DWMCI_RINTSTS, mask);
                    if remaining != 0 {
                        return Err(());
                    }
                    return Ok(());
                }

                if n == 0 {
                    return Err(());
                }
                n -= 1;
                core::hint::spin_loop();
            }
        }
    }

    unsafe fn drain_fifo(
        &self,
        dst: *mut u8,
        aligned: bool,
        wptr: &mut *mut u32,
        byte_off: &mut usize,
        remaining: &mut u32,
    ) {
        unsafe {
            while *remaining > 0 {
                let avail = dwmci_get_fcnt(self.readl(DWMCI_STATUS));
                if avail == 0 {
                    break;
                }
                let take = if avail < *remaining {
                    avail
                } else {
                    *remaining
                };
                for _ in 0..take {
                    let w = self.readl(DWMCI_DATA);
                    if aligned {
                        core::ptr::write(*wptr, w);
                        *wptr = (*wptr).add(1);
                    } else {
                        let p = dst.add(*byte_off);
                        core::ptr::write(p.add(0), (w & 0xff) as u8);
                        core::ptr::write(p.add(1), ((w >> 8) & 0xff) as u8);
                        core::ptr::write(p.add(2), ((w >> 16) & 0xff) as u8);
                        core::ptr::write(p.add(3), ((w >> 24) & 0xff) as u8);
                    }
                    *byte_off += 4;
                    *remaining -= 1;
                }
            }
        }
    }

    /// Push `size_words` 32-bit words from `src` into the TX FIFO while the
    /// card drains it — the mirror image of `data_transfer_read`.
    /// Completion is RINTSTS.DTO; the error bits (DCRC/EBE/SBE/HLE/FRUN) and
    /// the timeout/reset recovery are identical in shape to the read path.
    /// PIO only (no IDMAC write path): the source is CPU-readable memory, so
    /// no cache maintenance is needed.
    unsafe fn data_transfer_write(&self, src: *const u8, size_words: u32) -> Result<(), ()> {
        unsafe {
            let mut remaining = size_words;
            let mut rptr = src as *const u32;
            let mut byte_off: usize = 0;
            let aligned = (src as usize) & 0x3 == 0;

            let mut n = SPIN_DATA;
            loop {
                let mask = self.readl(DWMCI_RINTSTS);

                if mask & (DWMCI_DATA_ERR | DWMCI_DATA_TOUT) != 0 {
                    for _ in 0..64 {
                        core::hint::spin_loop();
                    }
                    let _ = self.wait_reset(DWMCI_RESET_ALL);
                    self.writel(
                        DWMCI_CMD,
                        DWMCI_CMD_PRV_DAT_WAIT | DWMCI_CMD_UPD_CLK | DWMCI_CMD_START,
                    );
                    let _ = self.wait_clk_update();
                    self.writel(DWMCI_RINTSTS, mask);
                    return Err(());
                }

                if remaining > 0 && (mask & (DWMCI_INTMSK_TXDR | DWMCI_INTMSK_DTO) != 0) {
                    self.fill_fifo(src, aligned, &mut rptr, &mut byte_off, &mut remaining);
                    self.writel(DWMCI_RINTSTS, DWMCI_INTMSK_TXDR);
                    n = SPIN_DATA;
                }

                if mask & DWMCI_INTMSK_DTO != 0 {
                    self.writel(DWMCI_RINTSTS, mask);
                    if remaining != 0 {
                        return Err(());
                    }
                    return Ok(());
                }

                if n == 0 {
                    return Err(());
                }
                n -= 1;
                core::hint::spin_loop();
            }
        }
    }

    /// Write-side counterpart of `drain_fifo`: push as many words as the TX
    /// FIFO currently has room for (depth − STATUS fill count).  Handles
    /// unaligned sources byte-wise, same as the read path.
    unsafe fn fill_fifo(
        &self,
        src: *const u8,
        aligned: bool,
        rptr: &mut *const u32,
        byte_off: &mut usize,
        remaining: &mut u32,
    ) {
        unsafe {
            while *remaining > 0 {
                let used = dwmci_get_fcnt(self.readl(DWMCI_STATUS));
                let avail = self.fifo_depth.saturating_sub(used);
                if avail == 0 {
                    break;
                }
                let take = if avail < *remaining {
                    avail
                } else {
                    *remaining
                };
                for _ in 0..take {
                    let w = if aligned {
                        let w = core::ptr::read(*rptr);
                        *rptr = (*rptr).add(1);
                        w
                    } else {
                        let p = src.add(*byte_off);
                        u32::from_le_bytes([
                            core::ptr::read(p.add(0)),
                            core::ptr::read(p.add(1)),
                            core::ptr::read(p.add(2)),
                            core::ptr::read(p.add(3)),
                        ])
                    };
                    self.writel(DWMCI_DATA, w);
                    *byte_off += 4;
                    *remaining -= 1;
                }
            }
        }
    }

    unsafe fn reset_idmac(&self) -> Result<(), ()> {
        unsafe {
            self.writel(DWMCI_BMOD, DWMCI_BMOD_SWR);
            let mut n = SPIN_BUSY;
            while self.readl(DWMCI_BMOD) & DWMCI_BMOD_SWR != 0 {
                if n == 0 {
                    return Err(());
                }
                n -= 1;
                core::hint::spin_loop();
            }
            Ok(())
        }
    }

    unsafe fn disable_idmac(&self) {
        unsafe {
            let ctrl = self.readl(DWMCI_CTRL);
            self.writel(
                DWMCI_CTRL,
                ctrl & !(DWMCI_CTRL_DMA_ENABLE | DWMCI_CTRL_USE_IDMAC),
            );
            self.writel(DWMCI_IDINTEN, 0);
            self.writel(DWMCI_IDSTS, DWMCI_IDSTS_ALL);
            self.writel(DWMCI_BMOD, 0);
        }
    }

    unsafe fn data_transfer_read_idmac(&self, dst: *mut u8, bytes: usize) -> Result<(), ()> {
        unsafe {
            // Completion condition per U-Boot drivers/mmc/dw_mmc.c
            // `dwmci_data_transfer`: RINTSTS.DTO alone signals the end of an
            // IDMAC transfer — U-Boot never polls IDSTS for completion at
            // all.  (Requiring IDSTS.TI/RI/NI in addition, as this driver
            // originally did, timed out every chunk on the Orange Pi 5B even
            // though the DMA had finished — 2026-07-02 board result.)
            // After DTO we still give the IDMAC a short bounded grace window
            // to raise its descriptor-done status (covers the FIFO->memory
            // drain tail); if it stays silent we proceed anyway and count it
            // in `idmac_dto_only` for `dwmmc info`.  Sized for the job: the
            // largest post-DTO residue is one FIFO (1 KiB), tens of µs on
            // the AXI — 20k poll iterations is comfortably past that.  (The
            // earlier 1M-iteration window cost ~1 s per chunk whenever the
            // IDSTS handshake never arrived.)
            const GRACE_SPINS: u32 = 20_000;
            let mut n = SPIN_DATA;
            let mut grace: u32 = GRACE_SPINS;
            let mut dto_seen = false;
            loop {
                let rint = self.readl(DWMCI_RINTSTS);
                let idsts = self.readl(DWMCI_IDSTS);
                if rint & (DWMCI_DATA_ERR | DWMCI_DATA_TOUT) != 0 || idsts & DWMCI_IDSTS_ERR != 0 {
                    // Freeze the words for `dwmmc info` — WHICH error bit
                    // (FRUN? DU? FBE? CES?) decides the next fix.
                    STAT_IDMAC_ERRORS.fetch_add(1, Ordering::Relaxed);
                    LAST_IDMAC_RINTSTS.store(rint, Ordering::Relaxed);
                    LAST_IDMAC_IDSTS.store(idsts, Ordering::Relaxed);
                    self.disable_idmac();
                    let _ = self.wait_reset(DWMCI_CTRL_FIFO_RESET | DWMCI_CTRL_DMA_RESET);
                    self.writel(DWMCI_RINTSTS, rint);
                    self.writel(DWMCI_IDSTS, idsts);
                    return Err(());
                }

                dto_seen = dto_seen || rint & DWMCI_INTMSK_DTO != 0;
                let idmac_done = idsts & (DWMCI_IDSTS_TI | DWMCI_IDSTS_RI | DWMCI_IDSTS_NI) != 0;
                if dto_seen {
                    if !idmac_done && grace > 0 {
                        grace -= 1;
                        core::hint::spin_loop();
                        continue;
                    }
                    if !idmac_done {
                        STAT_IDMAC_DTO_ONLY.fetch_add(1, Ordering::Relaxed);
                    }
                    crate::arch::aarch64::flush_data_cache_range(
                        dst as usize,
                        dst as usize + bytes,
                    );
                    self.writel(DWMCI_RINTSTS, rint);
                    self.writel(DWMCI_IDSTS, idsts);
                    self.disable_idmac();
                    return Ok(());
                }

                if n == 0 {
                    // Timeout diagnostics: freeze the final RINTSTS/IDSTS so
                    // `dwmmc info` can say WHY the DMA never signalled (with
                    // the DTO-based completion above, landing here means DTO
                    // itself never fired — the transfer never ran).
                    STAT_IDMAC_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
                    LAST_IDMAC_RINTSTS.store(rint, Ordering::Relaxed);
                    LAST_IDMAC_IDSTS.store(idsts, Ordering::Relaxed);
                    self.disable_idmac();
                    let _ = self.wait_reset(DWMCI_CTRL_FIFO_RESET | DWMCI_CTRL_DMA_RESET);
                    return Err(());
                }
                n -= 1;
                core::hint::spin_loop();
            }
        }
    }

    unsafe fn read_blocks_idmac_chunk(
        &self,
        lba: u64,
        blocks: u32,
        dst: *mut u8,
        descs: &mut [IdmacDesc; IDMAC_MAX_DESCS],
    ) -> Result<(), ()> {
        unsafe {
            if blocks == 0 {
                return Ok(());
            }
            let bytes = blocks as usize * 512;
            if bytes > IDMAC_MAX_BYTES || dst.is_null() {
                return Err(());
            }
            if (dst as usize) & 0x3 != 0 {
                return Err(());
            }

            let desc_count = (bytes + IDMAC_BUF_BYTES - 1) / IDMAC_BUF_BYTES;
            if desc_count == 0 || desc_count > descs.len() {
                return Err(());
            }
            let desc_base = descs.as_ptr() as usize;
            // Full 32-bit DMA window check (descriptor ring + destination):
            // above the BL31 carve-out floor AND inside the u32-addressable
            // range the IDMAC descriptors can encode.
            if !crate::kernel::memory::dma_pa_ok(desc_base as u64)
                || !crate::kernel::memory::dma_pa_ok(dst as u64)
            {
                return Err(());
            }

            // Zero ONLY the used descriptors (2026-09-18): at 2048 entries
            // the full-table clear was a 32 KiB memset per chunk; the HW
            // never walks past desc_count — the last descriptor clears CH
            // and sets LD, terminating the chain.  All four fields of every
            // used descriptor are written below regardless.
            for desc in descs.iter_mut().take(desc_count) {
                *desc = IdmacDesc::zero();
            }
            let mut offset = 0usize;
            for i in 0..desc_count {
                let len = core::cmp::min(IDMAC_BUF_BYTES, bytes - offset);
                // Per Linux dw_mmc.c `dw_mci_prepare_desc32`: OWN|DIC|CH on
                // every descriptor, but the LAST clears DIC and CH and sets
                // LD instead.  DIC on the last descriptor suppresses the
                // IDSTS.RI completion status entirely — the completion poll
                // below then spins to timeout on every chunk even though
                // the DMA finished (hardware-hit on the Orange Pi 5B,
                // 2026-07-02: 'llm open' crawled because each 512 KiB chunk
                // burned the full poll budget before the PIO fallback).
                let mut des0 = IDMAC_DESC_OWN | IDMAC_DESC_CH | IDMAC_DESC_DIC;
                if i == 0 {
                    des0 |= IDMAC_DESC_FS;
                }
                if i + 1 == desc_count {
                    des0 &= !(IDMAC_DESC_CH | IDMAC_DESC_DIC);
                    des0 |= IDMAC_DESC_LD;
                }
                descs[i].des0 = des0;
                descs[i].des1 = len as u32;
                descs[i].des2 = (dst as usize + offset) as u32;
                descs[i].des3 = if i + 1 == desc_count {
                    0
                } else {
                    (desc_base + (i + 1) * core::mem::size_of::<IdmacDesc>()) as u32
                };
                offset += len;
            }

            crate::arch::aarch64::flush_data_cache_range(dst as usize, dst as usize + bytes);
            crate::arch::aarch64::clean_data_cache_range(
                desc_base,
                desc_base + desc_count * core::mem::size_of::<IdmacDesc>(),
            );

            // FIFO/DMA reset BEFORE arming the IDMAC (U-Boot dw_mmc.c
            // dwmci_prepare_data order) — resetting after arming kills the
            // armed DMAC; see the comment in `send_cmd_dma_read`.
            if !self.wait_reset(DWMCI_CTRL_FIFO_RESET | DWMCI_CTRL_DMA_RESET) {
                return Err(());
            }
            self.reset_idmac()?;
            self.writel(DWMCI_DBADDR, desc_base as u32);
            self.writel(DWMCI_IDSTS, DWMCI_IDSTS_ALL);
            // Linux dw_mmc.c `dw_mci_idmac_start_dma` programs
            // IDINTEN = NI|RI|TI when kicking the IDMAC — on some cores the
            // IDSTS summary bits do not latch with IDINTEN cleared.  The
            // chip-level interrupt stays masked (CTRL.INT_ENABLE is never
            // set and INTMASK is 0), so this only affects status latching,
            // not the GIC.
            self.writel(
                DWMCI_IDINTEN,
                DWMCI_IDSTS_NI | DWMCI_IDSTS_RI | DWMCI_IDSTS_TI,
            );
            self.writel(DWMCI_BMOD, DWMCI_BMOD_FB | DWMCI_BMOD_DE);
            let ctrl = self.readl(DWMCI_CTRL);
            self.writel(
                DWMCI_CTRL,
                ctrl | DWMCI_CTRL_DMA_ENABLE | DWMCI_CTRL_USE_IDMAC,
            );

            let arg = self.block_arg(lba);
            let cmd = if blocks == 1 { 17 } else { 18 };
            self.send_cmd_dma_read(cmd, arg, Resp::R1, blocks)?;
            let transfer = self.data_transfer_read_idmac(dst, bytes);
            if blocks > 1 {
                let _ = self.send_cmd(12, 0, Resp::R1b, false, 0);
            }
            transfer
        }
    }

    /// One attempt at reading `n` blocks at the CURRENT data clock: IDMAC
    /// first, PIO FIFO fallback second.  `Some(path)` on success (which path
    /// carried the data — the caller accounts the PIO share per read);
    /// `None` leaves retry/downshift policy to the caller (`read_blocks_to`).
    unsafe fn read_chunk_once(
        &mut self,
        lba: u64,
        n: u32,
        block_dst: *mut u8,
        descs: &mut [IdmacDesc; IDMAC_MAX_DESCS],
    ) -> Option<ChunkPath> {
        unsafe {
            if self.idmac_available {
                // IDMAC descriptors carry 32-bit buffer addresses.  For a
                // destination in high DRAM (≥ 4 GiB — MODEL_HEAP resident
                // pack windows), DMA into the low bounce and memcpy out.
                // Without this the chunk silently degraded to PIO — the
                // "llm open takes minutes at a healthy 35 MB/s SDR104" bug
                // (board-diagnosed 2026-07-04).  The copy costs ~GB/s;
                // negligible next to the SD transfer itself.
                let bytes = n as usize * 512;
                let dst_high = (block_dst as usize).saturating_add(bytes) > u32::MAX as usize;
                let dma_dst = if dst_high {
                    // `read_blocks_to` already capped this chunk to the bounce
                    // grant; a chunk larger than the grant would overrun it,
                    // so refuse (PIO) rather than corrupt low DRAM.
                    match self.bounce_ptr() {
                        Some((p, granted)) if granted >= bytes => p,
                        _ => core::ptr::null_mut(),
                    }
                } else {
                    block_dst
                };
                if !dma_dst.is_null() {
                    if n > 1 {
                        STAT_CMD18.fetch_add(1, Ordering::Relaxed);
                    }
                    if self.read_blocks_idmac_chunk(lba, n, dma_dst, descs).is_ok() {
                        if dst_high {
                            core::ptr::copy_nonoverlapping(dma_dst, block_dst, bytes);
                        }
                        STAT_IDMAC_READS.fetch_add(1, Ordering::Relaxed);
                        self.idmac_fail_streak = 0;
                        if core::mem::take(&mut self.idmac_rearm_probe) {
                            // The rearm gamble paid off — count recoveries so
                            // `dwmmc info` separates "transient, recovered"
                            // from "PIO-locked whole read".
                            STAT_IDMAC_REARM_OK.fetch_add(1, Ordering::Relaxed);
                        }
                        return Some(ChunkPath::Idmac);
                    }
                    // Two consecutive IDMAC failures: stop attempting it and
                    // let PIO carry the load rather than pay a poll-timeout on
                    // every chunk.  Visible in `dwmmc info` as idmac=0.
                    //
                    // This used to be permanent for the boot, so two transient
                    // errors (a marginal chunk during the tuning window, say)
                    // left a ~1 GB model load crawling on PIO to the end.
                    // `maybe_rearm_idmac` now retries on a backoff.
                    self.idmac_fail_streak += 1;
                    if self.idmac_fail_streak >= 2 {
                        self.idmac_available = false;
                        self.idmac_pio_bytes = 0;
                        // Escalate the backoff only when this latch consumed a
                        // REARM attempt: the first latch of a boot (e.g. the
                        // first-read-after-boot transient documented in
                        // llm_engine.rs) must not push the first recovery
                        // window out to 64 MiB — that delay is exactly what
                        // PIO-locked the 380 MB load on 2026-10-02.
                        if core::mem::take(&mut self.idmac_rearm_probe) {
                            self.idmac_rearm_after_bytes = self
                                .idmac_rearm_after_bytes
                                .saturating_mul(2)
                                .min(IDMAC_REARM_BYTES_MAX);
                        }
                        STAT_IDMAC_LATCHES.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }

            self.disable_idmac();
            STAT_PIO_FALLBACK_READS.fetch_add(1, Ordering::Relaxed);
            let arg = self.block_arg(lba);
            let ok = if n == 1 {
                self.send_cmd(17, arg, Resp::R1, true, 1).is_ok()
                    && self.data_transfer_read(block_dst, 512 / 4).is_ok()
            } else {
                STAT_CMD18.fetch_add(1, Ordering::Relaxed);
                let ok = self.send_cmd(18, arg, Resp::R1, true, n).is_ok()
                    && self.data_transfer_read(block_dst, n * (512 / 4)).is_ok();
                // CMD12 STOP belongs to every CMD18, successful or not.
                let stop = self.send_cmd(12, 0, Resp::R1b, false, 0);
                ok && stop.is_ok()
            };
            if ok {
                Some(ChunkPath::Pio)
            } else {
                None
            }
        }
    }

    /// Program the drive phase for `mode` and (for untuned modes) the
    /// default sample phase — dw_mmc-rockchip.c `dw_mci_rk3288_set_ios`
    /// semantics: drv 180° at SDR104, 90° otherwise, sample 0 below
    /// tuning territory.  Called at controller init and on every mode
    /// switch BEFORE tuning, matching the Linux set_ios → execute_tuning
    /// order (the sweep must run at the final drive settings).
    fn program_mode_phases(&mut self, mode: BusMode, tuned: bool) {
        let drv = drv_phase_deg(mode == BusMode::Sdr104);
        set_drv_phase(self.cclk_hz.max(1), drv);
        self.drv_phase = drv as i32;
        if !tuned {
            set_sample_phase(self.cclk_hz.max(1), 0);
            self.sample_phase_deg = -1;
        }
    }

    unsafe fn controller_init(&mut self) -> Result<(), ()> {
        unsafe {
            self.writel(DWMCI_PWREN, 1);

            let verid = self.readl(DWMCI_VERID) & 0x0000_ffff;
            self.verid = verid;
            if verid >= DW_MMC_240A {
                self.writel(DWMCI_CARDTHRCTL, DWMCI_CDTHRCTRL_CONFIG);
            }

            if !self.wait_reset(DWMCI_RESET_ALL) {
                return Err(());
            }

            // Linux drivers/mmc/host/dw_mmc.h: SDMMC_GET_TRANS_MODE(HCON) =
            // bits [17:16] (0 = internal DMAC present) and
            // SDMMC_GET_ADDR_CONFIG(HCON) = bit 27 (1 = the core is
            // configured for 64-bit IDMAC descriptors).  Our descriptor
            // format is the 16-byte 32-bit `idmac_desc`; feeding it to a
            // 64-bit-configured core misplaces the buffer addresses (wild
            // DMA), so IDMAC stays disabled there until the
            // `dw_mci_prepare_desc64` 32-byte format is ported.
            let hcon = self.readl(DWMCI_HCON);
            self.hcon = hcon;
            self.idmac_capable = sdmmc_get_trans_mode(hcon) == 0 && (hcon >> 27) & 0x1 == 0;
            self.idmac_available = self.idmac_capable;

            // Identification-phase divider computed from the live CIU clock
            // (<= 400 kHz per spec — at the 148.5 MHz UHS source that is
            // div 186, well inside the 8-bit CLKDIV field).
            let init_div = div_for_max(self.cclk_hz, ID_MAX_HZ).max(CLKDIV_INIT);
            self.setup_bus(init_div)?;

            self.writel(DWMCI_RINTSTS, 0xFFFF_FFFF);
            self.writel(DWMCI_INTMASK, 0);
            self.writel(DWMCI_TMOUT, 0xFFFF_FFFF);
            self.writel(DWMCI_IDINTEN, 0);
            self.writel(DWMCI_IDSTS, DWMCI_IDSTS_ALL);
            self.writel(DWMCI_BMOD, DWMCI_BMOD_SWR);

            let fifoth = self.readl(DWMCI_FIFOTH);
            let fifo_size = ((fifoth & RX_WMARK_MASK) >> RX_WMARK_SHIFT) + 1;
            let fifo_size = if fifo_size < 2 { 256 } else { fifo_size };
            self.fifo_depth = fifo_size;
            let fifoth_val = fifoth_msize(DWMCI_MSIZE)
                | fifoth_rx_wmark(fifo_size / 2 - 1)
                | fifoth_tx_wmark(fifo_size / 2);
            self.writel(DWMCI_FIFOTH, fifoth_val);

            self.setup_bus(init_div)?;

            self.writel(DWMCI_CTYPE, DWMCI_CTYPE_1BIT);

            let uhs = self.readl(DWMCI_UHS_REG);
            self.writel(DWMCI_UHS_REG, uhs & !(1 << 16));

            // Known phase state from the ID phase on (Linux set_ios runs at
            // every ios update; BootROM leftovers are not a phase plan).
            self.program_mode_phases(BusMode::Ds, false);

            Ok(())
        }
    }

    /// Busy-wait roughly `ms` milliseconds off the architectural counter.
    fn delay_ms(ms: u64) {
        let f = crate::arch::aarch64::counter_frequency_hz();
        crate::arch::aarch64::wait_cycles(f / 1000 * ms.max(1));
    }

    /// Gate/ungate the card clock without touching CLKDIV.  `volt_switch`
    /// mirrors Linux dw_mmc.c: during the CMD11 window the update-clock
    /// command carries SDMMC_CMD_VOLT_SWITCH so the CIU does not wait on
    /// the card's deliberately-low DAT lines.
    unsafe fn clock_gate(&self, enable: bool, volt_switch: bool) -> Result<(), ()> {
        unsafe {
            self.writel(
                DWMCI_CLKENA,
                if enable {
                    DWMCI_CLKEN_ENABLE | DWMCI_CLKEN_LOW_PWR
                } else {
                    0
                },
            );
            let mut cmd = DWMCI_CMD_PRV_DAT_WAIT | DWMCI_CMD_UPD_CLK | DWMCI_CMD_START;
            if volt_switch {
                cmd |= DWMCI_CMD_VOLT_SWITCH;
            }
            self.writel(DWMCI_CMD, cmd);
            if self.wait_clk_update() {
                Ok(())
            } else {
                Err(())
            }
        }
    }

    /// CMD11 signal-voltage switch to 1.8 V — the Linux mmc-core sequence
    /// (`mmc_set_uhs_voltage` + `mmc_host_set_uhs_voltage`) with the RK806
    /// PLDO5 (`vccio_sd_s0`) as vqmmc.  On any failure the caller must
    /// power-cycle the card (it may be half-switched).
    unsafe fn switch_voltage_1v8(&mut self) -> Result<(), ()> {
        unsafe {
            if self.send_cmd(11, 0, Resp::R1, false, 0).is_err() {
                uhs_step(UHS_CMD11_FAILED);
                return Err(());
            }
            // "The card should drive cmd and dat[0:3] low immediately after
            // the response of cmd11, but wait 1 ms to be sure" (core.c).
            Self::delay_ms(1);
            if self.readl(DWMCI_STATUS) & DWMCI_BUSY == 0 {
                uhs_step(UHS_BUSY_CHECK_FAILED);
                return Err(());
            }
            // Clock must be gated >= 5 ms during the switch (spec); Linux
            // keeps it gated 10 ms.
            if self.clock_gate(false, true).is_err() {
                uhs_step(UHS_CLOCK_GATE_FAILED);
                return Err(());
            }
            crumb(b'V');
            // Best-effort rail write: on this board the RK806 MISO reads 0
            // even though the controller shifts the frame, so we CANNOT
            // trust a readback verify — but the write (MOSI) does reach the
            // chip.  Only abort if the SPI controller never shifted at all
            // (clock/pinmux dead); otherwise proceed and let the card's
            // DAT-release handshake below be the real proof the 1.8 V
            // switch took.  A wrong/failed write just means the card holds
            // DAT low -> UHS_DAT_STUCK_LOW -> power-cycle -> HS fallback,
            // exactly as before, so this can only unblock, never regress.
            if !crate::drivers::rk806::set_vccio_sd_uv_best_effort(
                crate::drivers::rk806::VCCIO_SD_1V8_UV,
            ) {
                uhs_step(UHS_PMIC_FAILED);
                return Err(());
            }
            let uhs = self.readl(DWMCI_UHS_REG);
            self.writel(DWMCI_UHS_REG, uhs | DWMCI_UHS_REG_18V);
            Self::delay_ms(10);
            if self.clock_gate(true, true).is_err() {
                uhs_step(UHS_CLOCK_GATE_FAILED);
                return Err(());
            }
            // Card releases DAT within 1 ms; still-low means the switch
            // failed and a power cycle is required.
            Self::delay_ms(1);
            if self.readl(DWMCI_STATUS) & DWMCI_BUSY != 0 {
                uhs_step(UHS_DAT_STUCK_LOW);
                return Err(());
            }
            uhs_step(UHS_OK);
            self.vqmmc_1v8 = true;
            Ok(())
        }
    }

    /// Return the card + rails to the cold 3.3 V state: vqmmc back to
    /// 3.3 V, controller signalling back to 3.3 V, sample phase reset, and
    /// the card's VDD (vcc_3v3_sd_s0, GPIO4_B5 active-LOW enable per the
    /// Orange Pi 5 DTS) cycled so the card leaves 1.8 V mode — the only
    /// spec-defined way out of a (half-)switched state.
    unsafe fn power_cycle_card(&mut self) {
        crumb(b'P');
        // Orange Pi 5 Plus (board 2026-12-19: `mode=hs vqmmc_1v8=0
        // uhs=adopted-1v8`, 17 MB/s): the card's VDD is the always-on RK806
        // DCDC8, there is nothing to cycle, and GPIO4_B5 is the 5B's switch,
        // not this board's.  A card that is at 1.8 V signalling STAYS there,
        // so raising vqmmc to 3.3 V only puts host and card at different
        // levels.  Leave rail, controller level and `vqmmc_1v8` as they are;
        // reset the phases only.  The re-init then runs at the card's level
        // (`init_card` adopts 1.8 V when the rail is not there yet).
        // BOARD-UNVERIFIED.
        #[cfg(all(feature = "board-orangepi-5-plus", not(feature = "board-orangepi-5b")))]
        {
            set_sample_phase(self.cclk_hz.max(1), 0);
            set_drv_phase(self.cclk_hz.max(1), 90);
            self.drv_phase = 90;
            self.sample_phase_deg = -1;
            return;
        }
        #[cfg(not(all(feature = "board-orangepi-5-plus", not(feature = "board-orangepi-5b"))))]
        {
            unsafe {
                let _ =
                    crate::drivers::rk806::set_vccio_sd_uv(crate::drivers::rk806::VCCIO_SD_3V3_UV);
                let uhs = self.readl(DWMCI_UHS_REG);
                self.writel(DWMCI_UHS_REG, uhs & !DWMCI_UHS_REG_18V);
            }
            set_sample_phase(self.cclk_hz.max(1), 0);
            set_drv_phase(self.cclk_hz.max(1), 90);
            self.drv_phase = 90;

            use crate::drivers::gpio_rk3588::{self as gpio, Direction, GpioPin};
            // GPIO4's pclk MUST be ungated first — an MMIO access to an
            // unclocked GPIO bank stalls the bus with no abort (froze the board
            // on 2026-07-02 when this path ran with the bank gate closed).
            crate::drivers::cru_rk3588::enable_gpio4();
            let vmmc_en = GpioPin::from_group(4, 1, 5); // GPIO4_B5, active-low
            gpio::set_direction(vmmc_en, Direction::Output);
            gpio::write_pin(vmmc_en, true); // off
                                            // Generous off-time: bulk caps on vcc_3v3_sd hold the rail up for
                                            // tens of ms; 50 ms proved marginal on the 5B (the follow-up
                                            // ACMD41 timed out once before the card came back).
            Self::delay_ms(150);
            gpio::write_pin(vmmc_en, false); // on
            Self::delay_ms(50);

            self.vqmmc_1v8 = false;
            self.sample_phase_deg = -1;
        }
    }

    /// CMD6 SWITCH_FUNC: query (`mode_set = false`) or set group-1 access
    /// mode `group1_fn`, returning the 64-byte switch-status block.
    unsafe fn sd_switch(
        &mut self,
        mode_set: bool,
        group1_fn: u32,
        status: &mut [u8; 64],
    ) -> Result<(), ()> {
        unsafe {
            let arg = (if mode_set { 0x8000_0000 } else { 0 }) | 0x00FF_FFF0 | (group1_fn & 0xF);
            self.send_cmd_data(6, arg, Resp::R1, true, 1, 64)?;
            self.data_transfer_read(status.as_mut_ptr(), (status.len() / 4) as u32)
        }
    }

    /// One CMD19 tuning-block read at the current sample phase; `true` when
    /// the 64 bytes match the standard 4-bit pattern.
    unsafe fn tuning_block_ok(&mut self) -> bool {
        unsafe {
            let mut blk = [0u8; 64];
            self.send_cmd_data(19, 0, Resp::R1, true, 1, 64).is_ok()
                && self
                    .data_transfer_read(blk.as_mut_ptr(), (blk.len() / 4) as u32)
                    .is_ok()
                && blk == TUNING_BLK_PATTERN_4BIT
        }
    }

    /// Clean up after a failed tuning block so the NEXT phase is judged on
    /// its own (2026-12-18, Orange Pi 5 Plus: `tuning pass=2/36 mask=0x3`,
    /// then the mode ladder's `setup_bus` failed and init fell to `mode=hs`,
    /// 17.6 MB/s).  At a bad sample phase the RESPONSE of CMD19 is lost as
    /// often as its data; `send_cmd_data` then returns before the data
    /// phase with the CIU still expecting a block, and nothing reset it:
    /// the next command queued behind PRV_DAT_WAIT and every later phase
    /// failed whatever its real result.  The 5B never showed it because its
    /// sweep passes 36/36.  Linux dw_mmc.c does the same on a command or
    /// data error with data expected: stop/abort (CMD12) and a controller
    /// reset followed by a clock update.  Every result is ignored - a card
    /// already back in tran state may not answer CMD12.  BOARD-UNVERIFIED.
    unsafe fn tuning_recover(&mut self) {
        unsafe {
            let _ = self.wait_reset(DWMCI_RESET_ALL);
            self.writel(
                DWMCI_CMD,
                DWMCI_CMD_PRV_DAT_WAIT | DWMCI_CMD_UPD_CLK | DWMCI_CMD_START,
            );
            let _ = self.wait_clk_update();
            self.writel(DWMCI_RINTSTS, DWMCI_INTMSK_ALL);
            let _ = self.send_cmd(12, 0, Resp::R1, false, 0);
            let mut n = SPIN_BUSY;
            while n > 0 && self.readl(DWMCI_STATUS) & DWMCI_BUSY != 0 {
                n -= 1;
                core::hint::spin_loop();
            }
            self.writel(DWMCI_RINTSTS, DWMCI_INTMSK_ALL);
        }
    }

    /// Real reads at the sample phase now programmed: four single blocks
    /// and one 16-block CMD18, PIO, from the start of the card.  `Err` holds
    /// RINTSTS of the failed transfer; the controller is cleaned up as after
    /// a failed tuning block.  Contents are not checked - the CRC is.
    unsafe fn phase_read_check(&mut self) -> Result<(), u32> {
        unsafe {
            let mut buf = [0u32; 16 * 512 / 4];
            let dst = buf.as_mut_ptr().cast::<u8>();
            let mut good = true;
            for lba in 0..4u64 {
                let arg = self.block_arg(lba);
                good = self.send_cmd(17, arg, Resp::R1, true, 1).is_ok()
                    && self.data_transfer_read(dst, 512 / 4).is_ok();
                if !good {
                    break;
                }
            }
            if good {
                let arg = self.block_arg(0);
                good = self.send_cmd(18, arg, Resp::R1, true, 16).is_ok()
                    && self.data_transfer_read(dst, 16 * (512 / 4)).is_ok();
                if good {
                    good = self.send_cmd(12, 0, Resp::R1b, false, 0).is_ok();
                }
            }
            if good {
                return Ok(());
            }
            let rint = self.readl(DWMCI_RINTSTS);
            self.tuning_recover();
            Err(rint)
        }
    }

    /// CMD19 sample-phase tuning — port of dw_mmc-rockchip.c
    /// `dw_mci_rk3288_execute_tuning`: sweep the sample phase over 360°,
    /// pick the middle of the longest passing window.
    ///
    /// Rejects a window narrower than `MIN_TUNING_WINDOW_PHASES`: a warm
    /// reboot (`GLB_SRST_FST`) re-runs this sweep but skips the analog
    /// pad/PHY calibration a cold POR gets from BootROM/TF-A, so the first
    /// passing window after a warm reset can be real but marginal. Taking
    /// it anyway was observed to pass init and then CRC out at the first
    /// sustained SDR104 burst, landing on the `errors=6 downshifts=5` floor
    /// (2026-10-10). Treating a narrow window as a tuning failure routes
    /// through the existing mode-downgrade / downshift fallbacks instead.
    unsafe fn execute_tuning(&mut self) -> Result<(), ()> {
        unsafe {
            crumb(b'T');
            // The tuning block is read PIO (`tuning_block_ok` ->
            // `data_transfer_read`), but the DWMMC hands the data phase to
            // the internal DMAC whenever CTRL.USE_IDMAC is still armed from
            // the previous chunk.  Every call site that is a MID-READ sweep
            // (the 2026-10-20 drift retune, the upshift retune after a clean
            // IDMAC chunk) runs in exactly that state; the error-path retune
            // never saw it because a failed chunk funnels through the PIO
            // tail of `read_chunk_once`, which disarms IDMAC first.  With
            // IDMAC armed the CMD19 data never reaches the CPU FIFO: each of
            // the 36 phases spins out the SPIN_DATA cap and takes the
            // RESET_ALL error branch — a multi-second wedge right after the
            // `T` crumb, board-hit 2026-10-21 (pack load frozen at ~120 MiB,
            // i.e. the second 64 MiB drift boundary).  Disarm for the sweep;
            // the next `read_blocks_idmac_chunk` re-arms DBADDR/BMOD/CTRL
            // per chunk, so nothing here needs restoring.
            self.disable_idmac();
            let mut ok = [false; TUNING_NUM_PHASES];
            for (i, slot) in ok.iter_mut().enumerate() {
                set_sample_phase(self.cclk_hz, (i * 360 / TUNING_NUM_PHASES) as u32);
                *slot = self.tuning_block_ok();
                if !*slot {
                    self.tuning_recover();
                }
            }
            // Retain the pass bitmap: the width of the passing window is
            // independent evidence about the REAL card clock.  At a genuine
            // 148.5 MHz most phases must fail (the eye is tens of degrees
            // wide); a sweep that passes at every phase means the card is
            // being clocked far below what needs tuning at all.
            let mut mask = 0u64;
            for (i, slot) in ok.iter().enumerate() {
                if *slot {
                    mask |= 1u64 << i;
                }
            }
            TUNING_OK_MASK.store(mask, Ordering::Relaxed);
            match best_phase_index(&ok) {
                Some((best, width)) if width >= MIN_TUNING_WINDOW_PHASES => {
                    // A phase is accepted only after REAL block reads at it
                    // (2026-12-19, Orange Pi 5 Plus: 31/36 phases passed
                    // CMD19, the middle of the window was taken, and the
                    // superblock read then failed twice; the same is on
                    // record for the RK3528 with this controller).  CMD19
                    // moves one 64-byte block; it does not prove 512-byte
                    // and multi-block reads.  Candidates in order: the
                    // middle of the window (mainline Linux), the middle of
                    // its part at or below 270 degrees (Rockchip's kernel
                    // trusts nothing above), then the exact quadrants.
                    // None reads = this mode is refused and the caller's
                    // ladder goes one mode down.  BOARD-UNVERIFIED.
                    let n = TUNING_NUM_PHASES;
                    let start = (best + n - width / 2) % n;
                    let low_len = (0..width)
                        .take_while(|k| (start + k) % n <= 27 && start + k < n)
                        .count();
                    let vendor = if low_len > 0 {
                        start + low_len / 2
                    } else {
                        best
                    };
                    let cands = [best, vendor, 18, 9, 27, 0];
                    for (ci, &c) in cands.iter().enumerate() {
                        if !ok[c] || cands[..ci].contains(&c) {
                            continue;
                        }
                        let deg = (c * 360 / n) as u32;
                        set_sample_phase(self.cclk_hz, deg);
                        match self.phase_read_check() {
                            Ok(()) => {
                                self.sample_phase_deg = deg as i32;
                                return Ok(());
                            }
                            Err(rint) => {
                                let mut uart = crate::drivers::uart::Uart::new();
                                uart.write(b"sd: tuned phase ");
                                uart.write_dec(deg);
                                uart.write(b" deg failed the read check rintsts=");
                                uart.write_hex_u64(u64::from(rint));
                                uart.write_line("");
                            }
                        }
                    }
                    set_sample_phase(self.cclk_hz, 0);
                    self.sample_phase_deg = -1;
                    Err(())
                }
                _ => {
                    set_sample_phase(self.cclk_hz, 0);
                    self.sample_phase_deg = -1;
                    Err(())
                }
            }
        }
    }

    unsafe fn init(&mut self) -> Result<(), ()> {
        unsafe {
            self.cclk_hz = cclk_policy_hz(gpll_hz());
            // 5 Plus: no first stage of ours programmed cclk_sd; ask BL31.
            // A failure leaves the policy value unless BL31 told us the real
            // rate, in which case the dividers are computed from THAT.
            #[cfg(all(feature = "board-orangepi-5-plus", not(feature = "board-orangepi-5b")))]
            if let Some(real) = scmi_program_cclk_sd() {
                self.cclk_hz = real;
            }
            if self.init_card(!self.uhs_blocked).is_ok() {
                return Ok(());
            }
            // One more try at the top mode before settling for 3.3 V
            // (2026-12-18, owner: the highest rate by default, after a reset
            // too).  One failed UHS attempt used to pin the whole boot to
            // `mode=hs` (about 18 MB/s against 60-70).  After the power
            // cycle the card is either cold again (5B: S18A + CMD11 as on a
            // first boot) or, where its supply cannot be cut (5 Plus), still
            // at 1.8 V and adopted by `init_card`.  Costs one extra init on
            // a card that truly cannot do UHS.  BOARD-UNVERIFIED.
            if !self.uhs_blocked {
                self.power_cycle_card();
                if self.init_card(true).is_ok() {
                    return Ok(());
                }
            }
            // A failed UHS attempt can leave the card half-switched; the
            // spec-defined recovery is a power cycle, then plain 3.3 V init.
            // Two attempts: a freshly power-cycled card occasionally needs
            // longer than one ACMD41 window (seen on the 5B, 2026-07-02).
            self.uhs_blocked = true;
            self.power_cycle_card();
            if self.init_card(false).is_ok() {
                return Ok(());
            }
            Self::delay_ms(100);
            self.init_card(false)
        }
    }

    unsafe fn init_card(&mut self, try_uhs: bool) -> Result<(), ()> {
        unsafe {
            self.ready = false;
            self.high_speed = false;
            self.bus_mode = BusMode::Ds;
            self.best_rung_tuned = false;
            crumb(b'A');
            self.controller_init()?;

            crumb(b'B');
            // CMD0 GO_IDLE_STATE.
            self.send_cmd(0, 0, Resp::None, false, 0)?;
            for _ in 0..100_000 {
                core::hint::spin_loop();
            }

            // CMD8 SEND_IF_COND — arg 0x1AA.
            let cmd8 = self.send_cmd(8, 0x1AA, Resp::R7, false, 0);
            let is_v2 = match cmd8 {
                Ok(r) => (r.resp[0] & 0xFFF) == 0x1AA,
                Err(_) => false,
            };

            crumb(b'C');
            // ACMD41 SD_SEND_OP_COND — request 1.8 V signalling (S18R) when
            // attempting UHS on a v2 card.
            let acmd41_arg: u32 = if is_v2 { 0x40FF_8000 } else { 0x00FF_8000 }
                | if try_uhs && is_v2 { OCR_S18 } else { 0 };
            let mut ready = false;
            let mut ocr = 0u32;
            // SD spec: initialization completes within 1 s of ACMD41 start.
            // The previous iteration-count bound (100k tries) multiplied by
            // per-try command timeouts into HOURS when a card wedged after
            // a failed voltage switch — an effective freeze.
            let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
            let deadline = crate::kernel::metrics::uptime_ticks().wrapping_add(freq);
            loop {
                if crate::kernel::metrics::uptime_ticks() >= deadline {
                    break;
                }
                if self.send_cmd(55, 0, Resp::R1, false, 0).is_err() {
                    for _ in 0..2000 {
                        core::hint::spin_loop();
                    }
                    continue;
                }
                match self.send_cmd(41, acmd41_arg, Resp::R3, false, 0) {
                    Ok(r) => {
                        ocr = r.resp[0];
                        if ocr & (1 << 31) != 0 {
                            self.sdhc = ocr & (1 << 30) != 0;
                            ready = true;
                            break;
                        }
                    }
                    Err(_) => {}
                }
                for _ in 0..2000 {
                    core::hint::spin_loop();
                }
            }
            if !ready {
                return Err(());
            }

            // S18A: the card accepted 1.8 V signalling — run CMD11 now
            // (between ACMD41 and CMD2, per SD spec figure 4-2).
            if try_uhs {
                if ocr & OCR_S18 != 0 {
                    crumb(b'D');
                    self.switch_voltage_1v8()?;
                    crumb(b'U');
                } else {
                    uhs_step(UHS_NO_S18A);
                }
            }

            crumb(b'F');
            // CMD2 ALL_SEND_CID.
            self.send_cmd(2, 0, Resp::R2, false, 0)?;

            // CMD3 SEND_RELATIVE_ADDR — RCA in resp[31:16].
            let r6 = self.send_cmd(3, 0, Resp::R6, false, 0)?;
            self.rca = r6.resp[0] & 0xFFFF_0000;

            // CMD9 SEND_CSD.  Capture the CSD: `real_capacity_sectors` decodes
            // C_SIZE from it — bigfs refuses to mount on a guessed capacity,
            // so this is what unlocks the recording volume on hardware.
            let r2_csd = self.send_cmd(9, self.rca, Resp::R2, false, 0)?;
            self.csd = r2_csd.resp;

            // CMD7 SELECT_CARD.
            self.send_cmd(7, self.rca, Resp::R1b, false, 0)?;

            // CMD16 SET_BLOCKLEN 512.
            self.send_cmd(16, 512, Resp::R1, false, 0)?;

            // ACMD6 SET_BUS_WIDTH -> 4-bit, then controller CTYPE 4-bit.
            self.send_cmd(55, self.rca, Resp::R1, false, 0)?;
            self.send_cmd(6, 0x2, Resp::R1, false, 0)?;
            self.writel(DWMCI_CTYPE, DWMCI_CTYPE_4BIT);

            // Group-1 mode selection: query support (CMD6 mode 0; support
            // bitmask for functions 0-7 is switch-status byte 13, SD spec
            // bits 407:400), pick the best mode the voltage allows, then
            // walk down until a switch + (where required) tuning succeeds.
            crumb(b'G');
            let mut status = [0u8; 64];
            let support = if self.sd_switch(false, 0xF, &mut status).is_ok() {
                status[13]
            } else {
                0
            };
            // Card already at 1.8 V signalling (2026-12-18, Orange Pi 5 Plus:
            // 17.7 MB/s `mode=hs` after a restart, 60-70 MB/s before).  A
            // card leaves 1.8 V mode only when its VDD is cut.  On the 5 Plus
            // VDD is the always-on RK806 DCDC8 (no switch in the DT), so a
            // restart that does not drop that rail hands us a card still in
            // the mode the previous boot negotiated: ACMD41 then answers
            // without S18A, and CMD11 is not allowed.  The card tells us so
            // itself: group-1 functions SDR50/SDR104 are listed ONLY at
            // 1.8 V signalling (SD spec; Linux sd.c `mmc_sd_card_using_v18`
            // and its re-init at 1.8 V).  Then only the HOST side moves:
            // clock gated, vqmmc + controller to 1.8 V, clock back - the
            // host half of `switch_voltage_1v8`, no CMD11.  A failed rail
            // write leaves everything as it was and the card runs HS.
            // BOARD-UNVERIFIED.
            const UHS_FNS: u8 = (1 << SD_FN_SDR50) | (1 << SD_FN_SDR104);
            // The rail follows the CARD whether or not a UHS mode is wanted
            // (2026-12-19): the 3.3 V fallback init of a card that is at
            // 1.8 V must still talk to it at 1.8 V.
            if !self.vqmmc_1v8 && support & UHS_FNS != 0 {
                crumb(b'R');
                if self.clock_gate(false, false).is_ok() {
                    let rail = crate::drivers::rk806::set_vccio_sd_uv_best_effort(
                        crate::drivers::rk806::VCCIO_SD_1V8_UV,
                    );
                    if rail {
                        let uhs = self.readl(DWMCI_UHS_REG);
                        self.writel(DWMCI_UHS_REG, uhs | DWMCI_UHS_REG_18V);
                        Self::delay_ms(10);
                    }
                    self.clock_gate(true, false)?;
                    if rail {
                        self.vqmmc_1v8 = true;
                        uhs_step(UHS_ADOPTED_1V8);
                    }
                }
            }
            let mut mode = if try_uhs && self.vqmmc_1v8 && support & (1 << SD_FN_SDR104) != 0 {
                BusMode::Sdr104
            } else if try_uhs && self.vqmmc_1v8 && support & (1 << SD_FN_SDR50) != 0 {
                BusMode::Sdr50
            } else if support & (1 << SD_FN_HS) != 0 {
                BusMode::Hs
            } else {
                BusMode::Ds
            };

            loop {
                let (group1_fn, max_hz) = match mode {
                    BusMode::Sdr104 => (SD_FN_SDR104, SDR104_MAX_HZ),
                    BusMode::Sdr50 => (SD_FN_SDR50, SDR50_MAX_HZ),
                    BusMode::Hs => (SD_FN_HS, HS_MAX_HZ),
                    BusMode::Ds => {
                        self.data_clkdiv = div_for_max(self.cclk_hz, DS_MAX_HZ);
                        self.data_clkdiv_best = self.data_clkdiv;
                        self.setup_bus(self.data_clkdiv)?;
                        self.program_mode_phases(BusMode::Ds, false);
                        break;
                    }
                };
                let switched = self.sd_switch(true, group1_fn, &mut status).is_ok()
                    && status[16] & 0x0F == group1_fn as u8;
                if switched {
                    self.data_clkdiv = div_for_max(self.cclk_hz, max_hz);
                    self.data_clkdiv_best = self.data_clkdiv;
                    self.setup_bus(self.data_clkdiv)?;
                    // Tuning is mandatory for SDR104 and needed for SDR50
                    // above 50 MHz (SD spec; dw_mmc-rockchip tunes both).
                    let card_hz = if self.data_clkdiv == 0 {
                        self.cclk_hz
                    } else {
                        self.cclk_hz / (2 * self.data_clkdiv as u64)
                    };
                    let needs_tuning = matches!(mode, BusMode::Sdr104)
                        || (matches!(mode, BusMode::Sdr50) && card_hz > HS_MAX_HZ);
                    // Drive phase per mode BEFORE the sweep (Linux set_ios →
                    // execute_tuning order): tuning must run at the final
                    // drive settings.
                    self.program_mode_phases(mode, needs_tuning);
                    if !needs_tuning || self.execute_tuning().is_ok() {
                        self.best_rung_tuned = needs_tuning;
                        break;
                    }
                }
                // One rung down and try again.
                mode = match mode {
                    BusMode::Sdr104 => BusMode::Sdr50,
                    BusMode::Sdr50 => BusMode::Hs,
                    _ => BusMode::Ds,
                };
            }

            self.bus_mode = mode;
            self.high_speed = mode != BusMode::Ds;
            self.ready = true;
            crumb(b'I');
            crumb(b'\n');
            Ok(())
        }
    }

    #[inline]
    fn block_arg(&self, lba: u64) -> u32 {
        if self.sdhc {
            lba as u32
        } else {
            (lba * 512) as u32
        }
    }

    unsafe fn read_block(&mut self, lba: u64, out: &mut [u8; 512]) -> Result<(), ()> {
        unsafe {
            if !self.ready {
                return Err(());
            }
            let arg = self.block_arg(lba);
            self.send_cmd(17, arg, Resp::R1, true, 1)?;
            self.data_transfer_read(out.as_mut_ptr(), 512 / 4)
        }
    }

    /// Read `count` consecutive blocks starting at `lba` into `dst` using
    /// multi-block CMD18 in sub-chunks (bounded FIFO drains + one CMD12 STOP
    /// per chunk).  `dst` must point at `count * 512` writable bytes.
    /// Retry IDMAC after the failure latch tripped.  See the latch site in
    /// `read_chunk_once` for why the latch exists and why it must not be
    /// permanent.  No-op for a controller whose HCON says it cannot DMA.
    ///
    /// `budget` is the per-`read_blocks_to` rearm allowance
    /// (`IDMAC_REARM_PER_READ`): each attempt spends one, so a genuinely
    /// broken IDMAC costs a bounded number of poll-timeouts per read instead
    /// of a storm — while the byte-based `idmac_rearm_after_bytes` cadence
    /// (2026-10-02) keeps the FIRST recovery attempt reachable inside a
    /// single multi-hundred-MB load.
    fn maybe_rearm_idmac(&mut self, budget: &mut u32) {
        if self.idmac_available || !self.idmac_capable {
            return;
        }
        if *budget == 0 || self.idmac_pio_bytes < self.idmac_rearm_after_bytes {
            return;
        }
        *budget -= 1;
        self.idmac_pio_bytes = 0;
        self.idmac_fail_streak = 0;
        self.idmac_rearm_probe = true;
        self.idmac_available = true;
        STAT_IDMAC_REARMS.fetch_add(1, Ordering::Relaxed);
    }

    /// Step the data clock one rung back toward the negotiated rate after a
    /// long clean run.  The downshift ladder is otherwise a one-way ratchet:
    /// a single data error permanently quartered the clock for the rest of
    /// the boot, which on a model load is the difference between ~69 MB/s and
    /// single digits.  Bounded by `data_clkdiv_best` so recovery can never
    /// clock the card above the mode it negotiated.
    ///
    /// When the upshift returns to the tuned rung (SDR104 / fast SDR50), the
    /// CMD19 tuning is re-run first: the errors that drove the ladder down
    /// happened at the phase tuned at init, which may have drifted
    /// (temperature/voltage) or been the middle of a marginal window — the
    /// Linux mmc core re-tunes on error (`mmc_retune`) for the same reason.
    /// A failed re-tune drops straight back to the rung that was working.
    fn maybe_upshift_clock(&mut self) {
        if self.clean_bytes < self.clk_upshift_after {
            return;
        }
        let Some(faster) = clkdiv_upshift_target(self.data_clkdiv, self.data_clkdiv_best) else {
            return;
        };
        self.clean_bytes = 0;
        // SAFETY: reprograms CLKDIV on the device; every call site is inside
        // `read_blocks_to`, which holds the device lock.  A failed reprogram
        // leaves `data_clkdiv` at the slower rung — the safe direction.
        if unsafe { self.setup_bus(faster) }.is_err() {
            return;
        }
        if faster == self.data_clkdiv_best && self.best_rung_tuned && mid_read_retune_enabled() {
            // SAFETY: same device-lock context; CMD19 runs between chunks,
            // the card is in transfer state.  Skipped entirely when the
            // mid-read retune kill switch is off (2026-10-21 board
            // regression): the upshift then runs at the phase tuned at
            // init, exactly the pre-2026-10-20 behaviour.
            if unsafe { self.execute_tuning() }.is_err() {
                let prev = self.data_clkdiv;
                // SAFETY: device lock held; reverting to the working rung.
                let _ = unsafe { self.setup_bus(prev) };
                return;
            }
            // Fresh sweep just ran: restart the drift-retune interval.
            self.drift_retune_bytes = 0;
        }
        self.data_clkdiv = faster;
        // The rung held: halve the escalation the downshifts stacked up, so
        // the next rung is re-proportionally cheaper to reach (2026-10-20).
        self.clk_upshift_after = prev_upshift_threshold(self.clk_upshift_after);
        STAT_CLOCK_UPSHIFTS.fetch_add(1, Ordering::Relaxed);
    }

    /// Proactive CMD19 re-tune at the negotiated best rung every
    /// `RETUNE_INTERVAL_BYTES` of clean traffic (2026-10-20 "hold SDR104").
    /// The phase tuned at init drifts with temperature/voltage over a
    /// sustained burst; re-sweeping while the eye is merely narrowing
    /// corrects the phase BEFORE it closes into a CRC error — the
    /// `errors=6 downshifts=5` floor the 46 MB/s pack load landed on.  A
    /// failed sweep is NON-fatal here: `execute_tuning` has already fallen
    /// back to phase 0, and the same-rung-retry / retune / downshift ladder
    /// in `read_blocks_to` remains the backstop for the next real error.
    fn maybe_drift_retune(&mut self) {
        if !mid_read_retune_enabled()
            || self.data_clkdiv != self.data_clkdiv_best
            || !self.best_rung_tuned
            || self.drift_retune_bytes < RETUNE_INTERVAL_BYTES
        {
            return;
        }
        self.drift_retune_bytes = 0;
        // SAFETY: same device-lock context as the error-path retune; CMD19
        // runs between chunks with the card in transfer state.
        if unsafe { self.execute_tuning() }.is_ok() {
            STAT_DRIFT_RETUNES.fetch_add(1, Ordering::Relaxed);
        } else {
            STAT_DRIFT_RETUNE_FAILS.fetch_add(1, Ordering::Relaxed);
        }
    }

    unsafe fn read_blocks_to(
        &mut self,
        lba: u64,
        count: u32,
        dst: *mut u8,
        descs: &mut [IdmacDesc; IDMAC_MAX_DESCS],
    ) -> Result<(), ()> {
        unsafe {
            if !self.ready || dst.is_null() {
                return Err(());
            }
            const MB_CHUNK: u32 = (IDMAC_MAX_BYTES / 512) as u32; // 8 MiB per CMD18
            let mut i: u32 = 0;
            // Per-call rearm budget and PIO accounting (2026-10-02): the
            // budget bounds what a broken IDMAC can cost one read; the
            // accounting lets `dwmmc info` show whether THIS read recovered.
            let mut rearm_budget = IDMAC_REARM_PER_READ;
            self.read_bytes = 0;
            self.read_pio_bytes = 0;
            while i < count {
                // Both degradations below are one-way ratchets, so retry
                // each on a backoff before committing to this chunk.
                self.maybe_rearm_idmac(&mut rearm_budget);
                self.maybe_upshift_clock();
                self.maybe_drift_retune();

                let want = if count - i > MB_CHUNK {
                    MB_CHUNK
                } else {
                    count - i
                };
                let block_dst = dst.add((i as usize) * 512);

                // A destination above the 32-bit IDMAC descriptor limit (the
                // MODEL_HEAP resident pack window) transfers through the
                // low-DRAM bounce.  Only reach for the bounce when this chunk
                // actually needs one — a low-DRAM-only board must not pay the
                // allocation at all.
                let needs_bounce =
                    (block_dst as usize).saturating_add(want as usize * 512) > u32::MAX as usize;
                let bounce_grant = if needs_bounce && self.idmac_available {
                    self.bounce_ptr().map(|(_, granted)| granted).unwrap_or(0)
                } else {
                    0
                };
                let n = idmac_chunk_blocks(block_dst as usize, count - i, MB_CHUNK, bounce_grant);

                // Retry the chunk across a three-tier ladder (2026-10-20
                // "hold SDR104" ordering):
                //   1. plain same-clock retries — card-internal ECC/GC
                //      stalls produce transient failures no clock or phase
                //      change can fix, and previously each one cost a
                //      downshift rung outright;
                //   2. at the tuned best rung, re-tune and retry at the SAME
                //      clock (Linux mmc_retune semantics) for sample-phase
                //      drift;
                //   3. the clock-downshift ladder (0 -> 1 -> 2 -> 4 ...), so
                //      a card that genuinely cannot hold the negotiated rate
                //      degrades instead of failing (mirrors U-Boot's mmc-core
                //      stop+retry after a failed CMD18).
                let mut same_rung_retries = SAME_RUNG_RETRIES;
                loop {
                    if let Some(path) = self.read_chunk_once(lba + i as u64, n, block_dst, descs) {
                        let chunk_bytes = u64::from(n) * 512;
                        self.read_bytes = self.read_bytes.saturating_add(chunk_bytes);
                        self.clean_bytes = self.clean_bytes.saturating_add(chunk_bytes);
                        self.drift_retune_bytes =
                            self.drift_retune_bytes.saturating_add(chunk_bytes);
                        // A clean chunk proves the rung holds: restore the
                        // re-tune budget for the next error at the top rung.
                        self.retune_budget = BEST_RUNG_RETUNES;
                        if self.data_clkdiv == self.data_clkdiv_best {
                            // Full recovery proven: drop the upshift backoff
                            // the downshifts stacked up (2026-10-20).
                            self.clk_upshift_after = CLK_UPSHIFT_BYTES;
                        }
                        if path == ChunkPath::Pio {
                            self.read_pio_bytes = self.read_pio_bytes.saturating_add(chunk_bytes);
                            if !self.idmac_available {
                                self.idmac_pio_bytes =
                                    self.idmac_pio_bytes.saturating_add(chunk_bytes);
                            }
                        }
                        break;
                    }
                    STAT_DATA_ERRORS.fetch_add(1, Ordering::Relaxed);
                    self.clean_bytes = 0;
                    self.drift_retune_bytes = 0;
                    // Return the card to `tran` state before retrying — the
                    // failed transfer may have left it mid-stream (U-Boot's
                    // mmc_read_blocks sends CMD12 on any failed read).
                    let _ = self.send_cmd(12, 0, Resp::R1b, false, 0);
                    // Tier 1: plain retry at the same clock.
                    if same_rung_retries > 0 {
                        same_rung_retries -= 1;
                        STAT_SAME_RUNG_RETRIES.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    // Tier 2: re-tune and retry at the SAME clock when the
                    // error hit the negotiated best rung of a tuned mode
                    // (Linux mmc_retune semantics): drift since the
                    // init-time CMD19 sweep is recoverable without giving up
                    // the speed.  Budgeted so a genuinely broken rung still
                    // falls down the ladder after BEST_RUNG_RETUNES failures.
                    // Gated on the mid-read retune kill switch (2026-10-21
                    // board regression): with it off, an error at the best
                    // rung goes straight to the tier-3 downshift — the
                    // pre-2026-10-20 proven path.
                    if mid_read_retune_enabled()
                        && self.data_clkdiv == self.data_clkdiv_best
                        && self.best_rung_tuned
                        && self.retune_budget > 0
                    {
                        self.retune_budget -= 1;
                        STAT_RETUNES.fetch_add(1, Ordering::Relaxed);
                        if self.execute_tuning().is_ok() {
                            // Fresh sweep: restart the drift-retune interval.
                            self.drift_retune_bytes = 0;
                            continue;
                        }
                        // Tuning itself found no passing phase — fall
                        // through to the downshift ladder.
                    }
                    // Tier 3: one rung slower.
                    let Some(slower) = next_clkdiv_rung(self.data_clkdiv) else {
                        return Err(());
                    };
                    self.data_clkdiv = slower;
                    self.setup_bus(slower)?;
                    // This rung is marginal: be more reluctant to climb back.
                    self.clk_upshift_after = next_upshift_threshold(self.clk_upshift_after);
                    // A transient at the NEW rung should not cascade straight
                    // down the ladder either — re-arm the plain retries.
                    same_rung_retries = SAME_RUNG_RETRIES;
                    STAT_CLOCK_DOWNSHIFTS.fetch_add(1, Ordering::Relaxed);
                }
                i += n;
            }
            Ok(())
        }
    }

    /// CMD13 SEND_STATUS poll for the C-BLK `flush()` contract (OTA-1,
    /// 2026-10-10): block until the card reports `READY_FOR_DATA` (card
    /// status bit 8) with `CURRENT_STATE == tran` (bits [12:9] == 4), i.e.
    /// any internal post-program busy window from the preceding CMD24/CMD25
    /// has actually drained. SD Physical Layer Simplified Spec §4.10.1
    /// (card status register) — **BOARD-UNVERIFIED**: written against the
    /// TRM bit layout, never exercised against silicon timing; OTA-15 B-3
    /// is the board-verify task. The SD cache (CMD48/49) is never enabled
    /// on this driver, so there is no separate cache-flush command to issue
    /// here — CMD13 draining is the whole flush.
    unsafe fn wait_ready(&self) -> Result<(), ()> {
        unsafe {
            const READY_FOR_DATA: u32 = 1 << 8;
            const CURRENT_STATE_SHIFT: u32 = 9;
            const CURRENT_STATE_MASK: u32 = 0xF;
            const CURRENT_STATE_TRAN: u32 = 4;
            let mut n = SPIN_CMD;
            loop {
                let r1 = self.send_cmd(13, self.rca, Resp::R1, false, 0)?;
                let status = r1.resp[0];
                let current_state = (status >> CURRENT_STATE_SHIFT) & CURRENT_STATE_MASK;
                if status & READY_FOR_DATA != 0 && current_state == CURRENT_STATE_TRAN {
                    return Ok(());
                }
                if n == 0 {
                    return Err(());
                }
                n -= 1;
                core::hint::spin_loop();
            }
        }
    }

    /// CMD24 WRITE_SINGLE_BLOCK at `lba`.  No CMD12 (single-block commands
    /// self-terminate); the card's post-program busy time is absorbed by the
    /// wait-not-busy at the head of the NEXT command, same discipline as the
    /// read path.
    unsafe fn write_block(&mut self, lba: u64, data: &[u8; 512]) -> Result<(), ()> {
        unsafe {
            if !self.ready {
                return Err(());
            }
            let arg = self.block_arg(lba);
            self.send_cmd_write_data(24, arg, Resp::R1, 1, 512)?;
            self.data_transfer_write(data.as_ptr(), 512 / 4)
        }
    }

    /// Write `count` consecutive blocks starting at `lba` from `src`
    /// (`count * 512` readable bytes) via CMD25 `WRITE_MULTIPLE_BLOCK` in
    /// sub-chunks, one CMD12 STOP per chunk — the write mirror of
    /// `read_blocks_to`.  PIO only (no IDMAC write path).
    ///
    /// Unlike the read path there is deliberately NO clock-downshift retry
    /// ladder: a failed write may have left the card mid-program, and the FS
    /// layer above detects a torn region via the metadata HMAC and reformats
    /// (fail-closed) instead of gambling on a re-driven sector.
    unsafe fn write_blocks_from(&mut self, lba: u64, count: u32, src: *const u8) -> Result<(), ()> {
        unsafe {
            if !self.ready || src.is_null() {
                return Err(());
            }
            // 256 KiB per CMD25 — bounds the blast radius of a single failed
            // multi-block write; per-chunk fixed cost is irrelevant at FS
            // write rates (768 metadata blocks per persist at most).
            const WB_CHUNK: u32 = 512;
            let mut i: u32 = 0;
            while i < count {
                let n = if count - i > WB_CHUNK {
                    WB_CHUNK
                } else {
                    count - i
                };
                let block_src = src.add((i as usize) * 512);
                let arg = self.block_arg(lba + i as u64);
                if n == 1 {
                    self.send_cmd_write_data(24, arg, Resp::R1, 1, 512)?;
                    self.data_transfer_write(block_src, 512 / 4)?;
                } else {
                    let ok = self.send_cmd_write_data(25, arg, Resp::R1, n, 512).is_ok()
                        && self.data_transfer_write(block_src, n * (512 / 4)).is_ok();
                    // CMD12 STOP belongs to every CMD25, successful or not —
                    // same discipline as the CMD18 read path.
                    let stop = self.send_cmd(12, 0, Resp::R1b, false, 0);
                    if !ok || stop.is_err() {
                        return Err(());
                    }
                }
                i += n;
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Module-level singleton — mirrors the `blk_virtio` free-function surface so
// the disk-blob loader can alias one backend to the other.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Instrumentation (phase A of the throughput work).  Counters are cheap
// relaxed atomics bumped on the read paths; snapshot via `info()`.
// ---------------------------------------------------------------------------

/// Where the last UHS (1.8 V) attempt got to — `dwmmc info` prints this so
/// a failed switch is diagnosable in one round-trip.
pub const UHS_NOT_ATTEMPTED: u8 = 0;
pub const UHS_NO_S18A: u8 = 1;
pub const UHS_CMD11_FAILED: u8 = 2;
pub const UHS_BUSY_CHECK_FAILED: u8 = 3;
pub const UHS_CLOCK_GATE_FAILED: u8 = 4;
pub const UHS_PMIC_FAILED: u8 = 5;
pub const UHS_DAT_STUCK_LOW: u8 = 6;
pub const UHS_OK: u8 = 7;
/// No S18A, but the card listed UHS functions: it was already at 1.8 V
/// (not power-cycled since the last boot) and the host followed it.
pub const UHS_ADOPTED_1V8: u8 = 8;
static UHS_STEP: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
/// RINTSTS at CMD11 completion/timeout — which bits the CIU actually
/// raised during the voltage-switch command (forensics for `dwmmc info`).
static LAST_CMD11_RINTSTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

fn uhs_step(step: u8) {
    UHS_STEP.store(step, Ordering::Relaxed);
}

/// Single-character init breadcrumb straight to the UART.  The card-init
/// path has repeatedly frozen the board via unclocked-block bus stalls
/// (no trap, no output) — with breadcrumbs, a freeze names its exact
/// stage: A=controller B=cmd0 C=acmd41 D=cmd11 V=pmic U=uhs-ok
/// P=power-cycle F=cid/rca G=mode-select T=tuning I=init-done.
fn crumb(c: u8) {
    // Quiet while a card outage is being retried (see `init_backoff_secs`):
    // the first failed round has already named its stage, and the letters
    // of every later retry buried the console (board 2026-12-13).
    if INIT_FAIL_STREAK.load(Ordering::Relaxed) != 0 {
        return;
    }
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write_byte(c);
}

static STAT_CMD18: AtomicU64 = AtomicU64::new(0);
static STAT_IDMAC_READS: AtomicU64 = AtomicU64::new(0);
static STAT_PIO_FALLBACK_READS: AtomicU64 = AtomicU64::new(0);
static STAT_DATA_ERRORS: AtomicU64 = AtomicU64::new(0);
static STAT_CLOCK_DOWNSHIFTS: AtomicU64 = AtomicU64::new(0);
/// Recoveries from the one-way degradations: IDMAC latch re-armed, and data
/// clock stepped back up toward the negotiated rung.
static STAT_IDMAC_REARMS: AtomicU64 = AtomicU64::new(0);
static STAT_CLOCK_UPSHIFTS: AtomicU64 = AtomicU64::new(0);
/// Re-tune-and-retry passes at the negotiated best rung (mmc_retune-style,
/// `BEST_RUNG_RETUNES` budget per error streak).  retunes>0 with
/// downshifts==0 is the "drift recovered at full speed" signature.
static STAT_RETUNES: AtomicU64 = AtomicU64::new(0);
/// Plain same-clock chunk retries (tier 1 of the 2026-10-20 "hold SDR104"
/// retry ladder) — transient card-internal stalls absorbed without touching
/// the clock or phase.
static STAT_SAME_RUNG_RETRIES: AtomicU64 = AtomicU64::new(0);
/// Proactive CMD19 re-tunes at the best rung (drift compensation at
/// `RETUNE_INTERVAL_BYTES` cadence, 2026-10-20) and sweeps that found no
/// passing window.  `drift_retunes>0` with `downshifts==0` is the "drift
/// corrected BEFORE it became a CRC error" signature.
static STAT_DRIFT_RETUNES: AtomicU64 = AtomicU64::new(0);
static STAT_DRIFT_RETUNE_FAILS: AtomicU64 = AtomicU64::new(0);
/// Times the consecutive-failure IDMAC latch tripped this boot.  Paired with
/// the rearm counters, this separates "transient, recovered" (rearm_ok > 0)
/// from "PIO-locked" (latches > 0, rearm_ok == 0) — the 2026-10-02 incident
/// needed exactly this split.
static STAT_IDMAC_LATCHES: AtomicU64 = AtomicU64::new(0);
/// Rearm attempts that produced at least one successful IDMAC chunk — the
/// "transient, recovered" half of the rearm story (a rearm whose probe
/// re-latches shows up in `STAT_IDMAC_LATCHES` instead).
static STAT_IDMAC_REARM_OK: AtomicU64 = AtomicU64::new(0);
static STAT_IDMAC_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
/// Completions where DTO fired but the IDMAC never raised TI/RI/NI within
/// the grace window (accepted per U-Boot's DTO-only completion semantics).
static STAT_IDMAC_DTO_ONLY: AtomicU64 = AtomicU64::new(0);
/// IDMAC transfers aborted on an error status (RINTSTS data error / IDSTS
/// FBE/DU/CES) — the frozen status words say which bit.
static STAT_IDMAC_ERRORS: AtomicU64 = AtomicU64::new(0);
/// RINTSTS/IDSTS frozen at the moment of the most recent IDMAC poll
/// timeout — the "why didn't the DMA signal" evidence for `dwmmc info`.
static LAST_IDMAC_RINTSTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static LAST_IDMAC_IDSTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// CMD19 tuning pass bitmap, bit `i` = phase `i * 360 / TUNING_NUM_PHASES`
/// degrees passed.  0 when tuning never ran (DS/HS modes).
static TUNING_OK_MASK: AtomicU64 = AtomicU64::new(0);

/// Snapshot of controller/card state + read-path counters for `dwmmc info`.
#[derive(Copy, Clone, Default)]
pub struct DwmmcInfo {
    pub ready: bool,
    pub sdhc: bool,
    pub high_speed: bool,
    pub data_clkdiv: u32,
    pub bus_4bit: bool,
    pub idmac_available: bool,
    /// Low-DRAM DMA bounce granted for high-DRAM destinations, in KiB.  0
    /// while the pack window sits in high DRAM means every pack read fell
    /// back to PIO — the ~5 MB/s load.
    pub bounce_kib: u32,
    pub verid: u32,
    /// Negotiated bus mode (0=DS 1=HS 2=SDR50 3=SDR104).
    pub bus_mode: u32,
    /// CIU source clock per the first-stage policy mirror.  NOT a readback —
    /// see `gpll_live_hz` for the one number that can falsify it.
    pub cclk_hz: u64,
    /// GPLL as it reads RIGHT NOW (NS-accessible, unlike the secure CRU).
    /// The mirror above is `gpll/ceil(gpll/150MHz)`, which yields 148.5 MHz
    /// for GPLL 297, 594, 1188 and 2376 alike — so printing the raw GPLL is
    /// what makes a 2x-off clock visible from the kernel side.
    pub gpll_live_hz: u64,
    /// Raw GPLL PLL_CON(112/113/114) words — evidence for the postdiv field.
    pub gpll_con: (u32, u32, u32),
    /// 1.8 V signalling active.
    pub vqmmc_1v8: bool,
    /// CMD19-tuned sample phase in degrees (-1 = default).
    pub sample_phase_deg: i32,
    /// Last UHS-attempt progress (UHS_* constants).
    pub uhs_step: u8,
    /// RINTSTS captured at CMD11 completion/timeout.
    pub cmd11_rintsts: u32,
    pub cmd18_count: u64,
    pub idmac_reads: u64,
    pub pio_fallback_reads: u64,
    pub data_errors: u64,
    pub clock_downshifts: u64,
    /// Recoveries: IDMAC latch re-armed / clock stepped back up.
    pub idmac_rearms: u64,
    pub clock_upshifts: u64,
    /// Re-tunes at the best rung (drift recovery without downshifting).
    pub retunes: u64,
    /// Plain same-clock retries (transient-stall absorption, 2026-10-20).
    pub same_rung_retries: u64,
    /// Proactive best-rung re-tunes and their failures (drift compensation
    /// BEFORE errors, 2026-10-20).
    pub drift_retunes: u64,
    pub drift_retune_fails: u64,
    /// Drive phase currently programmed, degrees (-1 = never set).
    pub drv_phase_deg: i32,
    /// Times the IDMAC failure latch tripped this boot, and how many rearm
    /// attempts recovered (≥1 successful IDMAC chunk after the rearm).
    /// `rearm_ok == 0` with `idmac_latches > 0` is the PIO-locked signature.
    pub idmac_latches: u64,
    pub idmac_rearm_ok: u64,
    /// Bytes moved by the last `read_blocks_to` call, total and on the PIO
    /// path.  `last_read_pio_bytes` ≈ `last_read_bytes` = PIO-locked whole
    /// read (the 2026-10-02 258 s / 380 MB load); a small PIO share =
    /// transient, recovered in-flight.
    pub last_read_bytes: u64,
    pub last_read_pio_bytes: u64,
    pub idmac_timeouts: u64,
    pub idmac_dto_only: u64,
    pub idmac_errors: u64,
    pub last_idmac_rintsts: u32,
    pub last_idmac_idsts: u32,
    pub hcon: u32,
    /// CMD19 tuning pass bitmap (`TUNING_NUM_PHASES` bits, LSB = 0°).
    pub tuning_mask: u64,
    /// Number of phases swept, so consumers can read `tuning_mask` without
    /// duplicating `TUNING_NUM_PHASES`.
    pub tuning_phases: u32,
}

/// Force-clear the IDMAC failure latch so the next read re-tries the DMA
/// path (2026-10-09).  Motivation: the first big read after boot can wedge
/// the IDMAC (the llm_engine.rs first-read transient), and the byte-threshold
/// rearm in `maybe_rearm_idmac` never fires when reads fail before
/// transferring anything — `rearms=0` on the 5B model-heap autoload, where
/// the boot console-ready pack read fell to PIO and died PackReadFailed,
/// while a manual `llm open selected` on the settled system loaded fine.
/// Called between pack-read retries (`disk_read_blocks_retry`) so attempt
/// N+1 re-tries IDMAC instead of PIO-failing to the same verdict.
pub fn rearm_idmac() {
    let mut dev = DEVICE.lock();
    dev.idmac_fail_streak = 0;
    dev.idmac_pio_bytes = 0;
    if dev.idmac_capable {
        dev.idmac_available = true;
    }
}

/// Full card recovery: power-cycle the card (VDD + vqmmc back to the cold
/// 3.3 V state) and re-run init (2026-10-29).  Last resort for a read path
/// that exhausted its retries -- `rearm_idmac` only clears the IDMAC latch and
/// cannot help when the CARD is wedged (left in 1.8 V UHS / half-transfer
/// state by a reset that never dropped its VDD, e.g. a watchdog or fault
/// reset that bypassed `prepare_for_reboot`).  Returns true when the card is
/// ready again.  Callers must not hold any read in flight.
pub fn reinit_card() -> bool {
    let mut dev = DEVICE.lock();
    // SAFETY: device lock held; same GPIO/PMIC sequence as prepare_for_reboot,
    // followed by the normal init path (which itself power-cycles on failure).
    let ok = unsafe {
        dev.power_cycle_card();
        dev.ready = false;
        INITIALIZED.store(false, Ordering::Release);
        dev.init().is_ok()
    };
    if ok {
        INITIALIZED.store(true, Ordering::Release);
    }
    note_init_result(ok);
    ok
}

/// `reinit_card` with the UHS modes ruled out for the rest of the boot
/// (2026-12-18, Orange Pi 5 Plus: init reached `I` twice - `ABCDVUFGTI`,
/// then `PABCFGRTI` after the power cycle - and the superblock read failed
/// both times, so the boot ran without persistence).  A tuning sweep that
/// passes on 64-byte CMD19 blocks is no proof that real data reads work at
/// that phase; when they do not, the slow mode that reads is worth more
/// than the fast one that does not.  The cost is the load rate (about
/// 18 MB/s `mode=hs` against 60-70).  BOARD-UNVERIFIED.
pub fn reinit_card_no_uhs() -> bool {
    DEVICE.lock().uhs_blocked = true;
    reinit_card()
}

/// Controller/card snapshot.  Initialises the card on first use (same as the
/// read entry points); `None` when the card cannot be brought up.
pub fn info() -> Option<DwmmcInfo> {
    if !init() {
        return None;
    }
    let dev = DEVICE.lock();
    Some(DwmmcInfo {
        ready: dev.ready,
        sdhc: dev.sdhc,
        high_speed: dev.high_speed,
        data_clkdiv: dev.data_clkdiv,
        // SAFETY: MMIO read of CTYPE under the device lock.
        bus_4bit: unsafe { dev.readl(DWMCI_CTYPE) & DWMCI_CTYPE_4BIT != 0 },
        idmac_available: dev.idmac_available,
        bounce_kib: (dev.bounce_bytes / 1024) as u32,
        verid: dev.verid,
        bus_mode: dev.bus_mode as u32,
        cclk_hz: dev.cclk_hz,
        gpll_live_hz: gpll_hz(),
        gpll_con: gpll_con_words(),
        vqmmc_1v8: dev.vqmmc_1v8,
        sample_phase_deg: dev.sample_phase_deg,
        uhs_step: UHS_STEP.load(Ordering::Relaxed),
        cmd11_rintsts: LAST_CMD11_RINTSTS.load(Ordering::Relaxed),
        cmd18_count: STAT_CMD18.load(Ordering::Relaxed),
        idmac_reads: STAT_IDMAC_READS.load(Ordering::Relaxed),
        pio_fallback_reads: STAT_PIO_FALLBACK_READS.load(Ordering::Relaxed),
        data_errors: STAT_DATA_ERRORS.load(Ordering::Relaxed),
        clock_downshifts: STAT_CLOCK_DOWNSHIFTS.load(Ordering::Relaxed),
        idmac_rearms: STAT_IDMAC_REARMS.load(Ordering::Relaxed),
        clock_upshifts: STAT_CLOCK_UPSHIFTS.load(Ordering::Relaxed),
        retunes: STAT_RETUNES.load(Ordering::Relaxed),
        same_rung_retries: STAT_SAME_RUNG_RETRIES.load(Ordering::Relaxed),
        drift_retunes: STAT_DRIFT_RETUNES.load(Ordering::Relaxed),
        drift_retune_fails: STAT_DRIFT_RETUNE_FAILS.load(Ordering::Relaxed),
        drv_phase_deg: dev.drv_phase,
        idmac_latches: STAT_IDMAC_LATCHES.load(Ordering::Relaxed),
        idmac_rearm_ok: STAT_IDMAC_REARM_OK.load(Ordering::Relaxed),
        last_read_bytes: dev.read_bytes,
        last_read_pio_bytes: dev.read_pio_bytes,
        idmac_timeouts: STAT_IDMAC_TIMEOUTS.load(Ordering::Relaxed),
        idmac_dto_only: STAT_IDMAC_DTO_ONLY.load(Ordering::Relaxed),
        idmac_errors: STAT_IDMAC_ERRORS.load(Ordering::Relaxed),
        last_idmac_rintsts: LAST_IDMAC_RINTSTS.load(Ordering::Relaxed),
        last_idmac_idsts: LAST_IDMAC_IDSTS.load(Ordering::Relaxed),
        hcon: dev.hcon,
        tuning_mask: TUNING_OK_MASK.load(Ordering::Relaxed),
        tuning_phases: TUNING_NUM_PHASES as u32,
    })
}

/// Override the data-phase clock divider, returning the previous value.
///
/// This is the clock-bound-vs-card-bound discriminator, and it is the only
/// way to measure the REAL card clock from NS-EL2: `cclk_hz` is a mirror of
/// first-stage policy, not a readback (any secure-CRU access faults), so it
/// cannot be trusted to report the rate the card is actually clocked at.
/// Bench at div N and again at div N+1 — if throughput tracks the clock, the
/// transfer is pinned to the bus and the mirror's rate is the one to doubt;
/// if it barely moves, the card is the streaming limit and the bus has idle
/// headroom.
///
/// That is exactly how the 2026-08-23 half-clock bug was caught: 35.69 MB/s
/// at div 0 versus 17.96 at div 1 (ratio 1.987) proved the card was clocked
/// at 74.25 MHz while `dwmmc info` reported 148.5.
///
/// Callers MUST restore the previous divider — a forced divider otherwise
/// slows every subsequent read until reboot.
pub fn set_data_clkdiv_override(div: u32) -> Option<u32> {
    if !init() {
        return None;
    }
    let mut dev = DEVICE.lock();
    let prev = dev.data_clkdiv;
    // SAFETY: device lock held; this is the same clock-reprogram path the
    // downshift ladder in `read_blocks_to` takes after a data error.
    if unsafe { dev.setup_bus(div) }.is_err() {
        return None;
    }
    dev.data_clkdiv = div;
    // An explicit override becomes the new ceiling, or the upshift recovery
    // would immediately drag the clock back off it.
    dev.data_clkdiv_best = div;
    Some(prev)
}

/// Kill switch for ALL mid-read CMD19 tuning sweeps (2026-10-21, board
/// regression): the 2026-10-20 "hold SDR104" rework made tuning a MID-READ
/// event — the proactive drift retune, the tier-2 same-clock retune after
/// a chunk error, and the re-tune on upshift back to the tuned rung.  On
/// the 5B those sweeps still poison the read path even with the
/// IDMAC-disarm fix: the pack load now FAILS at a retune boundary (~672
/// MiB into the 1 GiB pull, board transcript 2026-10-21) instead of
/// wedging, and background SD readers (boot autoload, error-triage
/// retries) made the console freeze-and-recover in bursts.  Default OFF
/// restores the pre-2026-10-20 proven behaviour — init-time tuning plus
/// the plain retry/downshift ladder — while keeping the sweep one
/// `dwmmc retune on` away for field A/B.  Session-scoped on purpose: an
/// operator experimenting must not brick the next boot's pack load.
static MID_READ_RETUNE_ENABLED: AtomicBool = AtomicBool::new(false);

/// Whether mid-read CMD19 tuning sweeps are armed.  See
/// [`MID_READ_RETUNE_ENABLED`].
pub fn mid_read_retune_enabled() -> bool {
    MID_READ_RETUNE_ENABLED.load(Ordering::Relaxed)
}

/// Arm/disarm mid-read CMD19 tuning (`dwmmc retune on|off`); returns the
/// previous state.  Takes effect on the next chunk — no device lock
/// needed, the flag is only read under it.
pub fn set_mid_read_retune(enabled: bool) -> bool {
    MID_READ_RETUNE_ENABLED.swap(enabled, Ordering::Relaxed)
}

/// Decode `cclk_sd` in Hz from the SCRU `CLKSEL_CON(3)` (0xFD7D030C) value.
/// Field layout per TF-A plat/rockchip/rk3588/drivers/scmi/rk3588_clk.c
/// (`clk_scmi_cclk_sdmmc_get_rate`): mux bits [13:12]: 0 = GPLL 1188 MHz,
/// 1 = SPLL 702 MHz, 2 = xin24m; divider bits [11:6]: rate = parent/(div+1).
///
/// KERNEL MUST NOT TOUCH THAT REGISTER: hardware-verified on the Orange Pi
/// 5B (2026-07-02) that ANY NS-EL2 access to the secure CRU — reads
/// included — takes a synchronous external abort (DFSC=0x10,
/// FAR=0xFD7D030C).  Only the first-stage (EL3, secure) may program
/// `cclk_sd`; see boot/rk3588-skeleton.  This pure decode survives so host
/// tests pin the field layout the first-stage write relies on.
pub fn decode_scru_cclk_sd(clksel: u32) -> u64 {
    let parent: u64 = match (clksel >> 12) & 0x3 {
        0 => 1_188_000_000,
        1 => 702_000_000,
        2 => 24_000_000,
        _ => return 0,
    };
    let div = ((clksel >> 6) & 0x3f) as u64;
    parent / (div + 1)
}

static DEVICE: Mutex<Sdmmc> = Mutex::new(Sdmmc::new(SDMMC0_DWMMC_BASE));
static IDMAC_DESCS: Mutex<[IdmacDesc; IDMAC_MAX_DESCS]> =
    Mutex::new([IdmacDesc::zero(); IDMAC_MAX_DESCS]);
static INITIALIZED: AtomicBool = AtomicBool::new(false);

/// Conservative capacity floor (2 TiB in sectors).  We deliberately do NOT
/// parse the CSD here: over-declaring capacity is safe (a read past the real
/// card end fails cleanly with a DWMMC data error → `Err`), whereas a wrong
/// under-declaration would reject valid in-range reads.  The disk-blob loader's
/// real bound is the blob header magic + declared `pack_bytes`.
const CAPACITY_SECTORS_FLOOR: u64 = (2u64 << 40) / SECTOR_SIZE as u64;

/// Failed card bring-ups in a row since the last success, and the counter
/// tick before which `init` does not try again.
static INIT_FAIL_STREAK: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static INIT_RETRY_AT: AtomicU64 = AtomicU64::new(0);

/// Seconds to wait before the next bring-up after `streak` failures in a
/// row: 2, 4, 8, 16, 32, then 60.  Board 2026-12-13: the card stopped
/// answering ACMD41 mid-session and EVERY filesystem access (the
/// interaction log alone retries each 2 s) ran a full bring-up - three 1 s
/// ACMD41 windows plus a 150 ms power cycle - under the device lock, so
/// the console stalled for seconds per command and filled with stage
/// letters.  A card that is gone is now asked at most once per window;
/// between tries every caller fails at once.
pub const fn init_backoff_secs(streak: u32) -> u64 {
    match streak {
        0 => 0,
        1..=5 => 1u64 << streak,
        _ => 60,
    }
}

/// A card outage in progress: (failed bring-ups in a row, seconds until
/// `init` tries again).  `None` while the card works or was never tried.
pub fn outage() -> Option<(u32, u64)> {
    let streak = INIT_FAIL_STREAK.load(Ordering::Relaxed);
    if streak == 0 {
        return None;
    }
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let left = INIT_RETRY_AT
        .load(Ordering::Relaxed)
        .saturating_sub(crate::kernel::metrics::uptime_ticks());
    Some((streak, left.div_ceil(freq)))
}

/// Record the result of one bring-up for the back-off above.
fn note_init_result(ok: bool) {
    if ok {
        INIT_FAIL_STREAK.store(0, Ordering::Relaxed);
        return;
    }
    let streak = INIT_FAIL_STREAK
        .fetch_add(1, Ordering::Relaxed)
        .saturating_add(1);
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    INIT_RETRY_AT.store(
        crate::kernel::metrics::uptime_ticks()
            .wrapping_add(init_backoff_secs(streak).saturating_mul(freq)),
        Ordering::Relaxed,
    );
    if streak == 1 {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line("");
        uart.write_line(
            "sd: the card does not answer; retrying in the background with a growing pause (2 s to 60 s). Files are unavailable until it answers; `dwmmc info` shows the state, `dwmmc reinit` tries now",
        );
    }
}

/// Initialise the microSD controller + card once.  Returns true when the card
/// is ready for reads.  Safe to call repeatedly (idempotent).
pub fn init() -> bool {
    if INITIALIZED.load(Ordering::Acquire) {
        return true;
    }
    if INIT_FAIL_STREAK.load(Ordering::Relaxed) != 0
        && crate::kernel::metrics::uptime_ticks() < INIT_RETRY_AT.load(Ordering::Relaxed)
    {
        return false;
    }
    let mut dev = DEVICE.lock();
    if dev.ready {
        INITIALIZED.store(true, Ordering::Release);
        return true;
    }
    // SAFETY: single MMIO controller at the identity-mapped DWMMC base; the
    // lock serialises all access to the device state.
    let ok = unsafe { dev.init().is_ok() };
    if ok {
        INITIALIZED.store(true, Ordering::Release);
    }
    note_init_result(ok);
    ok
}

/// Total addressable sectors (see `CAPACITY_SECTORS_FLOOR`).  `None` until the
/// card is initialised.
pub fn capacity_sectors() -> Option<u64> {
    if !init() {
        return None;
    }
    Some(CAPACITY_SECTORS_FLOOR)
}

/// Read a single 512-byte sector at `block_index`.
pub fn read_block(block_index: usize, out: &mut [u8; SECTOR_SIZE]) -> Result<(), ()> {
    if !init() {
        return Err(());
    }
    let mut dev = DEVICE.lock();
    // SAFETY: `out` is a 512-byte caller buffer; the lock serialises the device.
    unsafe { dev.read_block(block_index as u64, out) }
}

/// Restore the card to the cold 3.3 V state before a warm reboot.  A card
/// left in 1.8 V UHS mode keeps signalling at 1.8 V across an SoC-only
/// reset (its VDD never drops), and the BootROM can then no longer read it
/// — the board would not boot again until physically power-cycled.  Cheap
/// no-op when UHS never engaged.
pub fn prepare_for_reboot() {
    if !INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    let mut dev = DEVICE.lock();
    if dev.vqmmc_1v8 {
        // SAFETY: device lock held; GPIO/PMIC restore sequence.
        unsafe { dev.power_cycle_card() };
        dev.ready = false;
        INITIALIZED.store(false, Ordering::Release);
    }
}

/// Fault-path variant of [`prepare_for_reboot`] (FAULT 2026-09-29): never
/// blocks.  `safe_reset` runs from panics and fatal traps, which may have
/// fired while THIS core held `DEVICE` — a plain `lock()` would deadlock the
/// reset path forever.  Returns `false` when the controller is busy (card
/// state unknown: it may stay at 1.8 V and need a power cycle).
pub fn try_prepare_for_reboot() -> bool {
    if !INITIALIZED.load(Ordering::Acquire) {
        return true;
    }
    // Another core may hold DEVICE mid-transfer (a secondary trapped, or
    // core 0 panicked inside the driver).  Its critical sections are short:
    // retry for up to ~200 ms.  If it is still held, the holder is dead or
    // is us — a reset is imminent, driver-state consistency no longer
    // matters, and a card left at 1.8 V would make the BootROM fail and
    // brick the board until a power cycle (FAULT final review I5), so take
    // the lock by force and run the lock-free GPIO/PMIC sequence anyway.
    let freq = crate::arch::aarch64::counter_frequency_hz();
    let give_up = crate::arch::aarch64::counter_value().saturating_add(freq / 5);
    let mut dev = loop {
        if let Some(d) = DEVICE.try_lock() {
            break d;
        }
        if crate::arch::aarch64::counter_value() >= give_up {
            // SAFETY: fault path, reset imminent; the holder never resumes.
            unsafe { DEVICE.force_unlock() };
            match DEVICE.try_lock() {
                Some(d) => break d,
                None => return false,
            }
        }
        core::hint::spin_loop();
    };
    if dev.vqmmc_1v8 {
        // SAFETY: device lock held; same GPIO/PMIC restore sequence as
        // prepare_for_reboot (lock-free MMIO + counter delays only).
        unsafe { dev.power_cycle_card() };
        dev.ready = false;
        INITIALIZED.store(false, Ordering::Release);
    }
    true
}

/// Bulk read of `out.len()/512` contiguous sectors starting at `start_block`.
/// `out.len()` must be a non-zero multiple of `SECTOR_SIZE`.
pub fn read_blocks(start_block: usize, out: &mut [u8]) -> Result<(), ()> {
    if out.is_empty() || out.len() % SECTOR_SIZE != 0 {
        return Err(());
    }
    if !init() {
        return Err(());
    }
    let count = (out.len() / SECTOR_SIZE) as u32;
    let mut dev = DEVICE.lock();
    let mut descs = IDMAC_DESCS.lock();
    // SAFETY: `out` is `count*512` writable bytes; the lock serialises the device.
    unsafe { dev.read_blocks_to(start_block as u64, count, out.as_mut_ptr(), &mut descs) }
}

/// Write a single 512-byte sector at `block_index` (CMD24, PIO FIFO).
///
/// Exists for the persistent kernel FS on the boot card
/// (`kernel::fs::StorageBackendKind::DwmmcSd`, region at
/// `fs::FS_SD_BASE_LBA` = 4 GiB); the OTA window (`kernel::block_dev`,
/// OTA-1, 2026-10-10) is the second sanctioned writer of the boot media —
/// nothing else should mutate it.
pub fn write_block(block_index: usize, data: &[u8; SECTOR_SIZE]) -> Result<(), ()> {
    if !init() {
        return Err(());
    }
    let mut dev = DEVICE.lock();
    // SAFETY: `data` is a 512-byte caller buffer; the lock serialises the device.
    unsafe { dev.write_block(block_index as u64, data) }
}

/// Bulk write of `data.len()` contiguous sectors starting at `start_block`
/// (CMD25 in 512-block chunks, PIO FIFO).  Mirrors `read_blocks`.
pub fn write_blocks(start_block: usize, data: &[[u8; SECTOR_SIZE]]) -> Result<(), ()> {
    if data.is_empty() {
        return Err(());
    }
    if !init() {
        return Err(());
    }
    let count = data.len() as u32;
    let mut dev = DEVICE.lock();
    // SAFETY: `data` is `count*512` readable bytes; the lock serialises the device.
    unsafe { dev.write_blocks_from(start_block as u64, count, data.as_ptr() as *const u8) }
}

/// Block until every completed CMD24/CMD25 write is durable on the card
/// (C-BLK `BlockDevice::flush`, OTA-1, 2026-10-10): polls CMD13 SEND_STATUS
/// via [`Sdmmc::wait_ready`] until `READY_FOR_DATA` + `CURRENT_STATE ==
/// tran`. **BOARD-UNVERIFIED** — see `wait_ready` doc; board-verify tracked
/// under OTA-15 B-3.
pub fn flush() -> Result<(), ()> {
    if !init() {
        return Err(());
    }
    let dev = DEVICE.lock();
    // SAFETY: the lock serialises the device; CMD13 carries no data phase.
    unsafe { dev.wait_ready() }
}

/// Real card capacity decoded from the CSD captured at CMD9.  Returns `None`
/// when the card is not initialised or the CSD is not SD v2 (SDHC/SDXC) —
/// bigfs and other *writers* must refuse to mount on `None` rather than
/// guess.  Do NOT substitute `CAPACITY_SECTORS_FLOOR` here: that 2 TiB figure
/// is a deliberately safe OVER-declaration for reads (out-of-range reads fail
/// cleanly with a data error), never a bound a writer may trust.
///
/// SD Physical Layer Spec, CSD v2.0: CSD_STRUCTURE at bits [127:126] == 1,
/// C_SIZE (22 bits) at [69:48], capacity = (C_SIZE + 1) × 512 KiB.  With the
/// R2 word order from `send_cmd` (resp[0] = CSD[127:96] … resp[3] =
/// CSD[31:0]): CSD_STRUCTURE = resp[0] >> 30, C_SIZE = (resp[1] & 0x3F) << 16
/// | resp[2] >> 16.  CSD v1 (plain SDSC, ≤ 2 GiB) uses a different formula
/// and cannot hold the bigfs region anyway → `None`.
pub fn real_capacity_sectors() -> Option<u64> {
    if !init() {
        return None;
    }
    let dev = DEVICE.lock();
    if !dev.ready {
        return None;
    }
    let csd = dev.csd;
    drop(dev);
    if (csd[0] >> 30) & 0x3 != 1 {
        return None;
    }
    let c_size = (((csd[1] & 0x3F) as u64) << 16) | ((csd[2] >> 16) as u64);
    Some((c_size + 1) * 1024)
}
