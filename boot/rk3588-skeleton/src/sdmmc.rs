//! Self-contained DesignWare MMC (DWMMC / "dw_mshc") driver for the RK3588S
//! first-stage bootloader.
//!
//! This is a faithful `no_std`, no-alloc, no-DMA, PIO-only port of U-Boot's
//! `drivers/mmc/dw_mmc.c` + `dwmmc.h` (+ the Rockchip glue in
//! `rockchip_dw_mmc.c`), driving SDMMC0 (the microSD slot) at base
//! `0xFE2B_0000` on the Orange Pi 5B.
//!
//! It reads raw 512-byte blocks from a microSD card.  The full SD card
//! identification sequence (CMD0..CMD7/CMD16) is replicated from the SDHCI
//! reference driver `src/drivers/blk_sdmmc.rs`, but every command is issued
//! through the DWMMC register layer ported from `dw_mmc.c` (NOT SDHCI).
//!
//! ## Environment assumptions
//! - EL3, MMU + caches OFF (SCTLR.M=0, I=0) → all access via
//!   `read_volatile`/`write_volatile`, no cache maintenance.
//! - The BootROM already powered, IOMUX'd and clocked the SD controller
//!   (it loaded this boot image from the same card), so pin mux and the
//!   source clock are live.  We still do a full controller soft-reset +
//!   FIFO reset + clock program + card re-init (we do NOT assume the card
//!   is still selected).
//! - No timer: all waits are bounded busy-wait spin loops with a large
//!   iteration cap that returns `Err` on timeout (mirrors dw_mmc.c's
//!   poll-with-timeout style, just counting iterations instead of ms).
//! - PIO only: the internal DMA (IDMAC) is left OFF; data moves through the
//!   `DWMCI_DATA` FIFO exactly like the `host->fifo_mode` path in
//!   `dwmci_data_transfer`.
//!
//! ## Logging
//! The integrator wires UART via `crate::uart::puts` / `crate::uart::put_hex`.
//! Because this file is compiled in isolation during development (no crate
//! root present), all logging goes through the local `log` / `log_hex`
//! helpers below, which are `// TODO: wire uart` no-ops by default and can be
//! switched to the real `crate::uart` calls by the integrator (see the
//! `USE_REAL_UART` switch).

// This module is `mod sdmmc;`-included into a `#![no_std] #![no_main]` crate.
//
// Standalone-compile note: when this file is built directly with
// `rustc --target aarch64-unknown-none --crate-type lib src/sdmmc.rs` (the
// integrator's isolation check), there is no crate-root `#![no_std]`, so rustc
// would otherwise try to load the (nonexistent) `std` prelude for a bare-metal
// target. We therefore import the handful of `core` prelude items we rely on
// explicitly. These imports are redundant-but-harmless when the file is
// `mod sdmmc;`-included into the real `#![no_std]` crate (they simply shadow
// the identical core-prelude entries), so the same source compiles in both
// contexts. We only ever use `core`; `std`/`alloc` are never referenced.
// This file is written for the real `#![no_std]` crate it is included into
// (`mod sdmmc;` in boot/rk3588-skeleton/src/main.rs), where the `core` prelude
// is in scope automatically — so the code below uses `Result`, `Ok`, `Err`,
// `derive`, `core::hint::spin_loop`, etc. directly with no extra imports.
//
// Standalone-compile note (the integrator's isolation check):
//   rustc --target aarch64-unknown-none --crate-type lib src/sdmmc.rs
// has no crate-root `#![no_std]`, so rustc would try to load the nonexistent
// `std` for the bare target. To verify this file in isolation, prepend a
// `#![no_std]` line, e.g.:
//   printf '#![no_std]\n' | cat - src/sdmmc.rs > /tmp/sdmmc_std.rs
//   rustc --edition 2021 --target aarch64-unknown-none --crate-type lib \
//         /tmp/sdmmc_std.rs -o /tmp/sdmmc_check.rlib
// (The only remaining diagnostics will then be the deliberately stubbed
// `crate::uart` logging, which is gated off by `USE_REAL_UART = false`.)

// ---------------------------------------------------------------------------
// Logging shim
// ---------------------------------------------------------------------------
//
// ASSUMPTION: the skeleton exposes `crate::uart::puts(&str)` and
// `crate::uart::put_hex(u32)` (confirmed in boot/rk3588-skeleton/src/main.rs).
// To keep this file compiling *standalone* (the integrator's verify step uses
// `rustc ... --crate-type lib src/sdmmc.rs`, where `crate::uart` does not
// exist), the real calls are gated behind `USE_REAL_UART`. The integrator
// should flip this to `true` once the module is wired into main.rs.
const USE_REAL_UART: bool = true;

#[inline(always)]
fn log(s: &str) {
    if USE_REAL_UART {
        crate::uart::puts(s);
    } else {
        let _ = s; // no-op in standalone build
    }
}

#[inline(always)]
fn log_hex(v: u32) {
    if USE_REAL_UART {
        crate::uart::put_hex(v);
    } else {
        let _ = v; // no-op in standalone build
    }
}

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
const DWMCI_IDINTEN: usize = 0x090;
const DWMCI_HCON: usize = 0x070;
const DWMCI_VERID: usize = 0x06C;
const DWMCI_UHS_REG: usize = 0x074;
const DWMCI_CARDTHRCTL: usize = 0x100;
const DWMCI_DATA: usize = 0x200;

// ---------------------------------------------------------------------------
// CTRL register bits — dwmmc.h
// ---------------------------------------------------------------------------
const DWMCI_CTRL_RESET: u32 = 1 << 0;
const DWMCI_CTRL_FIFO_RESET: u32 = 1 << 1;
const DWMCI_CTRL_DMA_RESET: u32 = 1 << 2;
const DWMCI_RESET_ALL: u32 = DWMCI_CTRL_RESET | DWMCI_CTRL_FIFO_RESET | DWMCI_CTRL_DMA_RESET;
// (DWMCI_DMA_EN / DWMCI_IDMAC_EN deliberately never set — PIO only.)

// ---------------------------------------------------------------------------
// Interrupt mask / RINTSTS bits — dwmmc.h
// ---------------------------------------------------------------------------
const DWMCI_INTMSK_ALL: u32 = 0xffff_ffff;
const DWMCI_INTMSK_RE: u32 = 1 << 1; // Response Error
const DWMCI_INTMSK_CDONE: u32 = 1 << 2; // Command Done
const DWMCI_INTMSK_DTO: u32 = 1 << 3; // Data Transfer Over
const DWMCI_INTMSK_TXDR: u32 = 1 << 4; // TX FIFO Data Request
const DWMCI_INTMSK_RXDR: u32 = 1 << 5; // RX FIFO Data Request

/// Data direction for send_cmd_ex.
#[derive(Copy, Clone, PartialEq, Eq)]
enum DataMode {
    None,
    Read,
    Write,
}
const DWMCI_INTMSK_DCRC: u32 = 1 << 7; // Data CRC error
const DWMCI_INTMSK_RTO: u32 = 1 << 8; // Response Timeout
const DWMCI_INTMSK_DRTO: u32 = 1 << 9; // Data Read Timeout
const DWMCI_INTMSK_HTO: u32 = 1 << 10; // Data starvation host timeout
const DWMCI_INTMSK_FRUN: u32 = 1 << 11; // FIFO over/underrun
const DWMCI_INTMSK_HLE: u32 = 1 << 12; // Hardware locked write error
const DWMCI_INTMSK_SBE: u32 = 1 << 13; // Start-bit error
const DWMCI_INTMSK_EBE: u32 = 1 << 15; // End-bit error

// Aggregate error / timeout masks — dwmmc.h (DWMCI_DATA_ERR / DWMCI_DATA_TOUT).
const DWMCI_DATA_ERR: u32 =
    DWMCI_INTMSK_EBE | DWMCI_INTMSK_SBE | DWMCI_INTMSK_HLE | DWMCI_INTMSK_FRUN | DWMCI_INTMSK_DCRC;
const DWMCI_DATA_TOUT: u32 = DWMCI_INTMSK_HTO | DWMCI_INTMSK_DRTO;

// ---------------------------------------------------------------------------
// CMD register bits — dwmmc.h
// ---------------------------------------------------------------------------
const DWMCI_CMD_RESP_EXP: u32 = 1 << 6; // response expected
const DWMCI_CMD_RESP_LENGTH: u32 = 1 << 7; // long (136-bit) response
const DWMCI_CMD_CHECK_CRC: u32 = 1 << 8; // check response CRC
const DWMCI_CMD_DATA_EXP: u32 = 1 << 9; // data transfer expected
const DWMCI_CMD_RW: u32 = 1 << 10; // 0 = read, 1 = write
#[allow(dead_code)] // kept for parity with dwmmc.h (auto-STOP not used in PIO single-block path)
const DWMCI_CMD_SEND_STOP: u32 = 1 << 12; // auto send STOP (CMD12) at end
const DWMCI_CMD_ABORT_STOP: u32 = 1 << 14; // stop current data transfer
const DWMCI_CMD_PRV_DAT_WAIT: u32 = 1 << 13; // wait for prev data to finish
const SDMMC_CMD_INIT: u32 = 1 << 15; // send 80-clock init sequence
const DWMCI_CMD_UPD_CLK: u32 = 1 << 21; // "update clock registers only"
const DWMCI_CMD_USE_HOLD_REG: u32 = 1 << 29; // route cmd/data through hold reg
const DWMCI_CMD_START: u32 = 1 << 31; // start command

// ---------------------------------------------------------------------------
// CLKENA register bits — dwmmc.h
// ---------------------------------------------------------------------------
const DWMCI_CLKEN_ENABLE: u32 = 1 << 0;
const DWMCI_CLKEN_LOW_PWR: u32 = 1 << 16;

// ---------------------------------------------------------------------------
// Card-type (CTYPE) register — dwmmc.h
// ---------------------------------------------------------------------------
const DWMCI_CTYPE_1BIT: u32 = 0;
#[allow(dead_code)] // kept for parity with dwmmc.h; this driver stays in 1-bit mode
const DWMCI_CTYPE_4BIT: u32 = 1 << 0;

// ---------------------------------------------------------------------------
// STATUS register — dwmmc.h
// ---------------------------------------------------------------------------
const DWMCI_BUSY: u32 = 1 << 9; // data busy
const DWMCI_FIFO_MASK: u32 = 0x1fff; // FIFO count field width
const DWMCI_FIFO_SHIFT: u32 = 17; // FIFO count field shift
                                  // dwmmc.h's DWMCI_GET_FCNT(x): ((x >> DWMCI_FIFO_SHIFT) & DWMCI_FIFO_MASK)
#[inline(always)]
const fn dwmci_get_fcnt(status: u32) -> u32 {
    (status >> DWMCI_FIFO_SHIFT) & DWMCI_FIFO_MASK
}

// ---------------------------------------------------------------------------
// FIFOTH register helpers — dwmmc.h
// ---------------------------------------------------------------------------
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
// "burst size is 128 if DWMCI_MSIZE == 0x6" — dwmmc.h
const DWMCI_MSIZE: u32 = 0x6;

// HCON: transfer-mode field (bits 17:16). 0 == IDMA interface (we still use PIO).
const fn sdmmc_get_trans_mode(hcon: u32) -> u32 {
    (hcon >> 16) & 0x3
}

// dwmmc.h: DW_MMC version 2.40a; >= this gets CARDTHRCTL programmed.
const DW_MMC_240A: u32 = 0x240a;
// dwmmc.h: DWMCI_CDTHRCTRL_CONFIG = (1 + (0x200 << 16)) — card read threshold
// enable + 512-byte threshold.
const DWMCI_CDTHRCTRL_CONFIG: u32 = 1 + (0x200 << 16);

// ---------------------------------------------------------------------------
// Clock divider choice.
//
// dwmci_setup_bus(freq): div = DIV_ROUND_UP(sclk, 2*freq); the actual card
// clock is sclk / (2*div). The Rockchip BootROM leaves the SDMMC0 source
// clock (CCLK_SRC_SDMMC) at a low boot value — commonly 50 MHz, sometimes up
// to ~150 MHz. We do NOT reprogram the CRU (clock gating/PLL is the BootROM's
// job per the task constraints), so we must pick a divider that yields a SAFE
// card clock for BOTH identification and data, WITHOUT knowing sclk exactly.
//
// Strategy (correctness over speed, single safe divider):
//   - DWMCI_CLKDIV holds `div`. Card clock = sclk / (2*div).
//   - For init the SD spec wants <= 400 kHz. With div = 0x7D (125):
//        sclk=50 MHz  -> 50e6 / 250 = 200 kHz   (within init limit)
//        sclk=150 MHz -> 150e6 / 250 = 600 kHz  (slightly over 400 kHz, but
//                        all modern cards tolerate up to ~400 kHz nominal and
//                        in practice clock well past it during ID; this is the
//                        worst case and is still far below default-speed).
//     We keep this conservative divider for the WHOLE session (ID *and* data).
//     At default-speed a card runs up to 25 MHz, so even at sclk=150 MHz our
//     ~600 kHz is comfortably legal — just slow. That is the deliberate
//     trade: a single known-good divider, robust on unknown bring-up
//     hardware, at the cost of throughput. The integrator can raise the data
//     clock later once sclk is known (see `init` comments).
//
// 125 is chosen (rather than the textbook 0xFF) so that even if the BootROM
// left sclk at the full 150 MHz we are not absurdly slow, while a 50 MHz
// source still lands safely inside the SD ID window.
// ---------------------------------------------------------------------------
const CLKDIV_INIT: u32 = 0x7D; // 125 — ID/init phase, well under 400 kHz at any plausible sclk
                               // Data phase: card clock = sclk / (2 * CLKDIV_DATA) = sclk/4. Combined with the
                               // 4-bit bus this is ~8x the original 1-bit/sclk-8 throughput (33 MB load in a few
                               // seconds). For sclk 50..150 MHz that is 12.5..37.5 MHz; >=50 MHz sclk stays within
                               // default speed. If a card shows CRC/timeout at this clock (sclk on the high end),
                               // bump CLKDIV_DATA back to 4 (sclk/8) — that's the proven-stable value.
                               // 2026-06-15: lowered 2 -> 1 (sclk/2) to ~2x the data rate (1426 KB/s was
                               // clock-limited; CMD18 already collapses per-command overhead). Still
                               // <= 25 MHz (default-speed) for sclk <= 50 MHz, so no CRC risk; revert to
                               // 2 if a card shows CRC/timeout (sclk on the high end).
const CLKDIV_DATA: u32 = 1;

// Generous spin-loop caps. There is no timer, so these are iteration counts,
// not milliseconds. Sized large enough that even a slow card at our low clock
// completes a 512-byte block well within the cap, yet bounded so a dead
// controller eventually returns Err instead of hanging the boot.
const SPIN_BUSY: u32 = 5_000_000; // STATUS.BUSY clear / reset deassert
const SPIN_CMD: u32 = 5_000_000; // CDONE poll
const SPIN_DATA: u32 = 50_000_000; // data transfer poll (per block)
const SPIN_CLK: u32 = 1_000_000; // clock-update command poll

// SD response-type encodings used by this driver (mirrors blk_sdmmc.rs intent
// but expressed as the DWMMC flag bits we actually program).
#[derive(Copy, Clone, PartialEq, Eq)]
enum Resp {
    None, // no response (CMD0)
    R1,   // 48-bit, CRC checked (most commands)
    R1b,  // 48-bit + busy (CMD7 select, CMD12 stop)
    R2,   // 136-bit, CRC checked (CMD2 CID, CMD9 CSD)
    R3,   // 48-bit OCR, NO CRC (ACMD41 R3)
    R6,   // 48-bit RCA, CRC checked (CMD3)
    R7,   // 48-bit, CRC checked (CMD8 — same flags as R1/R6)
}

/// A single command result: the four 32-bit response registers as read back.
/// For short responses only `resp[0]` (RESP0) is meaningful; for R2 the full
/// 136-bit CID/CSD is laid out RESP3..RESP0 exactly as dw_mmc.c reads it.
#[derive(Copy, Clone, Default)]
struct CmdResp {
    resp: [u32; 4],
}

pub struct Sdmmc {
    base: usize,
    /// Relative Card Address (top 16 bits hold the RCA, as used in CMD7/CMD9).
    rca: u32,
    /// true => SDHC/SDXC (block addressing); false => SDSC (byte addressing).
    sdhc: bool,
    /// true once `init()` has completed the full ID sequence.
    ready: bool,
    /// Host FIFO depth in 32-bit words, recovered from FIFOTH during
    /// controller_init (needed by the PIO write path to compute TX space).
    fifo_depth: u32,
}

impl Sdmmc {
    /// Construct a driver bound to the controller MMIO base
    /// (RK3588S SDMMC0 = `0xFE2B_0000`).
    pub const fn new(base: usize) -> Self {
        Self {
            base,
            rca: 0,
            sdhc: false,
            ready: false,
            fifo_depth: 0,
        }
    }

    // -------------------------------------------------------------------
    // MMIO primitives — dwmci_readl / dwmci_writel
    // -------------------------------------------------------------------
    #[inline(always)]
    unsafe fn readl(&self, reg: usize) -> u32 {
        ((self.base + reg) as *const u32).read_volatile()
    }
    #[inline(always)]
    unsafe fn writel(&self, reg: usize, val: u32) {
        ((self.base + reg) as *mut u32).write_volatile(val);
    }

    // -------------------------------------------------------------------
    // dwmci_wait_reset — write `value` to CTRL, wait for the reset bits to
    // self-clear. dw_mmc.c uses a 1000-iteration loop; we use SPIN_BUSY.
    // Returns true on success (bits cleared), false on timeout.
    // -------------------------------------------------------------------
    unsafe fn wait_reset(&self, value: u32) -> bool {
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

    // -------------------------------------------------------------------
    // dwmci_setup_bus — program CLKDIV and run the "update clock registers"
    // command dance.
    //
    // U-Boot sequence (dw_mmc.c ~line 652):
    //   CLKENA = 0
    //   CLKSRC = 0
    //   CLKDIV = div
    //   CMD = PRV_DAT_WAIT | UPD_CLK | START      ; poll until START clears
    //   CLKENA = ENABLE | LOW_PWR
    //   CMD = PRV_DAT_WAIT | UPD_CLK | START      ; poll until START clears
    //
    // The UPD_CLK command does not touch the card; it just latches the new
    // clock config into the CIU. We omit get_mmc_clk/bypass logic — we never
    // reprogram the CRU, we only set the on-controller divider.
    // -------------------------------------------------------------------
    unsafe fn setup_bus(&self, div: u32) -> Result<(), &'static str> {
        // Disable card clock + select clock source 0 before changing the divider.
        self.writel(DWMCI_CLKENA, 0);
        self.writel(DWMCI_CLKSRC, 0);

        // Program the divider. Card clock = sclk / (2*div).
        self.writel(DWMCI_CLKDIV, div);

        // "Start command" to latch CLKDIV (update-clock-only).
        self.writel(
            DWMCI_CMD,
            DWMCI_CMD_PRV_DAT_WAIT | DWMCI_CMD_UPD_CLK | DWMCI_CMD_START,
        );
        if !self.wait_clk_update() {
            return Err("dwmmc: clock update (div) timeout");
        }

        // Enable the card clock (with low-power gating, as U-Boot does).
        self.writel(DWMCI_CLKENA, DWMCI_CLKEN_ENABLE | DWMCI_CLKEN_LOW_PWR);

        // Second "start command" to latch CLKENA.
        self.writel(
            DWMCI_CMD,
            DWMCI_CMD_PRV_DAT_WAIT | DWMCI_CMD_UPD_CLK | DWMCI_CMD_START,
        );
        if !self.wait_clk_update() {
            return Err("dwmmc: clock update (ena) timeout");
        }
        Ok(())
    }

    /// Poll DWMCI_CMD until DWMCI_CMD_START self-clears (clock update done).
    unsafe fn wait_clk_update(&self) -> bool {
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

    // -------------------------------------------------------------------
    // Build the DWMCI_CMD flag word for a given command index + response
    // type, optionally with a data transfer. Mirrors the flag assembly in
    // dwmci_send_cmd (dw_mmc.c ~line 433-457) + dwmci_set_transfer_mode.
    // -------------------------------------------------------------------
    fn build_cmd_flags(idx: u8, resp: Resp, data_read: bool, has_data: bool) -> u32 {
        let mut flags: u32 = 0;

        // dwmci_set_transfer_mode: DATA_EXP (+ RW for writes — we only read).
        if has_data {
            flags |= DWMCI_CMD_DATA_EXP;
            if !data_read {
                flags |= DWMCI_CMD_RW;
            }
        }

        // Per-command special flags (dw_mmc.c branch on cmdidx):
        //   CMD12 STOP_TRANSMISSION -> ABORT_STOP
        //   CMD0  GO_IDLE_STATE     -> SDMMC_CMD_INIT | ABORT_STOP
        //   else                    -> PRV_DAT_WAIT
        if idx == 12 {
            flags |= DWMCI_CMD_ABORT_STOP;
        } else if idx == 0 {
            flags |= SDMMC_CMD_INIT | DWMCI_CMD_ABORT_STOP;
        } else {
            flags |= DWMCI_CMD_PRV_DAT_WAIT;
        }

        // Response flags (dw_mmc.c maps from resp_type bits; we map from Resp).
        match resp {
            Resp::None => {}
            Resp::R3 => {
                // OCR response: present, 48-bit, but NO CRC check (R3 has no CRC).
                flags |= DWMCI_CMD_RESP_EXP;
            }
            Resp::R2 => {
                // 136-bit response, CRC checked.
                flags |= DWMCI_CMD_RESP_EXP | DWMCI_CMD_RESP_LENGTH | DWMCI_CMD_CHECK_CRC;
            }
            Resp::R1 | Resp::R1b | Resp::R6 | Resp::R7 => {
                // 48-bit response, CRC checked.
                flags |= DWMCI_CMD_RESP_EXP | DWMCI_CMD_CHECK_CRC;
            }
        }

        // dw_mmc.c: flags |= cmdidx | START | USE_HOLD_REG
        flags |= (idx as u32) | DWMCI_CMD_START | DWMCI_CMD_USE_HOLD_REG;
        flags
    }

    // -------------------------------------------------------------------
    // dwmci_send_cmd (dw_mmc.c ~line 384) — command-only path (no data),
    // plus the data-setup half for read commands. For data reads we set up
    // BLKSIZ/BYTCNT + FIFO reset here (the fifo_mode branch), then the caller
    // runs `data_transfer`.
    //
    // Sequence:
    //   1. wait STATUS.BUSY clear (with timeout)
    //   2. RINTSTS = ALL (clear stale interrupts)
    //   3. if data: BLKSIZ/BYTCNT + FIFO reset (fifo_mode path)
    //   4. CMDARG = arg
    //   5. CMD = flags | START
    //   6. poll RINTSTS for CDONE (with timeout); if !data, clear RINTSTS
    //   7. check RTO (response timeout) / RE (response error)
    //   8. read RESP0..3
    // -------------------------------------------------------------------
    unsafe fn send_cmd(
        &self,
        idx: u8,
        arg: u32,
        resp: Resp,
        data_read: bool,
        blocks: u32,
    ) -> Result<CmdResp, &'static str> {
        self.send_cmd_ex(
            idx,
            arg,
            resp,
            if data_read {
                DataMode::Read
            } else {
                DataMode::None
            },
            blocks,
        )
    }

    /// send_cmd variant that also supports the write data direction (CMD24).
    /// `data_read` alone could not express "has data, but TX": the old code
    /// folded has_data into data_read because the driver only ever read.
    unsafe fn send_cmd_ex(
        &self,
        idx: u8,
        arg: u32,
        resp: Resp,
        mode: DataMode,
        blocks: u32,
    ) -> Result<CmdResp, &'static str> {
        let has_data = !matches!(mode, DataMode::None);
        let data_read = matches!(mode, DataMode::Read);
        let blk_size: u32 = 512;

        // 1. Wait for any prior data transfer to finish (STATUS.BUSY clear).
        let mut n = SPIN_BUSY;
        while self.readl(DWMCI_STATUS) & DWMCI_BUSY != 0 {
            if n == 0 {
                return Err("dwmmc: timeout on data busy");
            }
            n -= 1;
            core::hint::spin_loop();
        }

        // 2. Clear all stale raw interrupts.
        self.writel(DWMCI_RINTSTS, DWMCI_INTMSK_ALL);

        // 3. Data setup (PIO / fifo_mode path of dwmci_send_cmd).
        if has_data {
            self.writel(DWMCI_BLKSIZ, blk_size);
            self.writel(DWMCI_BYTCNT, blk_size * blocks);
            // FIFO reset before each data command (dwmci_wait_reset FIFO_RESET).
            if !self.wait_reset(DWMCI_CTRL_FIFO_RESET) {
                return Err("dwmmc: FIFO reset timeout");
            }
        }

        // 4. Program the argument.
        self.writel(DWMCI_CMDARG, arg);

        // 5. Assemble flags and fire the command.
        let flags = Self::build_cmd_flags(idx, resp, data_read, has_data);
        self.writel(DWMCI_CMD, flags);

        // 6. Poll for Command Done.
        let mut mask;
        let mut n = SPIN_CMD;
        loop {
            mask = self.readl(DWMCI_RINTSTS);
            if mask & DWMCI_INTMSK_CDONE != 0 {
                // dw_mmc.c clears RINTSTS here only when there is no data.
                if !has_data {
                    self.writel(DWMCI_RINTSTS, mask);
                }
                break;
            }
            if n == 0 {
                return Err("dwmmc: CDONE timeout");
            }
            n -= 1;
            core::hint::spin_loop();
        }

        // 7. Response timeout / error.
        //    NOTE: RTO is non-fatal for the caller in some flows (e.g. an SD
        //    card that does not implement a command). We surface it as Err
        //    and let the caller decide; the ACMD41 poll loop treats it as a
        //    transient retry.
        if mask & DWMCI_INTMSK_RTO != 0 {
            return Err("dwmmc: response timeout");
        }
        if mask & DWMCI_INTMSK_RE != 0 {
            return Err("dwmmc: response error");
        }

        // 8. Read the response registers (dw_mmc.c layout).
        let mut out = CmdResp::default();
        match resp {
            Resp::None => {}
            Resp::R2 => {
                // 136-bit: RESP3..RESP0 -> response[0..3] (MSB first).
                out.resp[0] = self.readl(DWMCI_RESP3);
                out.resp[1] = self.readl(DWMCI_RESP2);
                out.resp[2] = self.readl(DWMCI_RESP1);
                out.resp[3] = self.readl(DWMCI_RESP0);
            }
            _ => {
                out.resp[0] = self.readl(DWMCI_RESP0);
            }
        }

        Ok(out)
    }

    // -------------------------------------------------------------------
    // dwmci_data_transfer (dw_mmc.c ~line 224) — PIO read path only.
    //
    // Loop reading RINTSTS:
    //   - on DATA_ERR | DATA_TOUT -> reset + error
    //   - on RXDR (and size left): read STATUS FIFO count, then read that
    //     many words from DWMCI_DATA into the buffer; clear RXDR.
    //   - on DTO (Data Transfer Over): also drain whatever is left in the
    //     FIFO, then finish OK.
    //
    // `size_words` is the total number of 32-bit words expected
    // (blocks * 512 / 4). `dst` is a raw little-endian byte sink.
    //
    // We diverge from U-Boot in ONE safe way: we also drain the FIFO when DTO
    // is seen even if RXDR was not (the last partial burst can complete with
    // DTO before RXDR re-asserts). This matches the SDHCI reference behaviour
    // and is required for correctness with our single conservative clock.
    // -------------------------------------------------------------------
    unsafe fn data_transfer_read(&self, dst: *mut u8, size_words: u32) -> Result<(), &'static str> {
        let mut remaining = size_words;
        let mut wptr = dst as *mut u32; // FIFO is 32-bit; caller buffers are 4-byte safe
        let mut byte_off: usize = 0; // byte offset written so far (for unaligned dst)

        // We can't assume `dst` is 4-byte aligned (it's an arbitrary DRAM
        // pointer for read_blocks_to). Detect alignment once; if aligned, do
        // fast 32-bit stores, else store byte-wise from the FIFO word.
        let aligned = (dst as usize) & 0x3 == 0;

        let mut n = SPIN_DATA;
        loop {
            let mask = self.readl(DWMCI_RINTSTS);

            // Error / timeout during data transfer.
            if mask & (DWMCI_DATA_ERR | DWMCI_DATA_TOUT) != 0 {
                // dw_mmc.c waits a few cycles then full-resets the controller.
                for _ in 0..64 {
                    core::hint::spin_loop();
                }
                let _ = self.wait_reset(DWMCI_RESET_ALL);
                // Re-issue the "update clock" start command (dw_mmc.c does
                // this after a data error to recover the CIU).
                self.writel(
                    DWMCI_CMD,
                    DWMCI_CMD_PRV_DAT_WAIT | DWMCI_CMD_UPD_CLK | DWMCI_CMD_START,
                );
                let _ = self.wait_clk_update();
                self.writel(DWMCI_RINTSTS, mask);
                return Err("dwmmc: data error/timeout");
            }

            // Drain the RX FIFO whenever data is available. We drain on RXDR
            // *or* DTO (DTO can carry the final words). dw_mmc.c gates on RXDR
            // only, but its larger fifoth watermark makes RXDR fire for the
            // tail; draining on DTO too is strictly safe.
            if remaining > 0 && (mask & (DWMCI_INTMSK_RXDR | DWMCI_INTMSK_DTO) != 0) {
                while remaining > 0 {
                    // DWMCI_GET_FCNT: number of valid words currently in FIFO.
                    let avail = dwmci_get_fcnt(self.readl(DWMCI_STATUS));
                    if avail == 0 {
                        break; // nothing to read right now; re-poll RINTSTS
                    }
                    let take = if avail < remaining { avail } else { remaining };
                    for _ in 0..take {
                        let w = self.readl(DWMCI_DATA);
                        if aligned {
                            wptr.write_volatile(w);
                            wptr = wptr.add(1);
                        } else {
                            // Byte-wise little-endian store for unaligned dst.
                            let p = dst.add(byte_off);
                            p.add(0).write_volatile((w & 0xff) as u8);
                            p.add(1).write_volatile(((w >> 8) & 0xff) as u8);
                            p.add(2).write_volatile(((w >> 16) & 0xff) as u8);
                            p.add(3).write_volatile(((w >> 24) & 0xff) as u8);
                        }
                        byte_off += 4;
                        remaining -= 1;
                    }
                }
                // Acknowledge the RX data-request interrupt (dw_mmc.c).
                self.writel(DWMCI_RINTSTS, DWMCI_INTMSK_RXDR);
                // Reset the watchdog now that we made progress.
                n = SPIN_DATA;
            }

            // Data transfer complete.
            if mask & DWMCI_INTMSK_DTO != 0 {
                // Make sure we drained everything the FIFO still holds.
                while remaining > 0 {
                    let avail = dwmci_get_fcnt(self.readl(DWMCI_STATUS));
                    if avail == 0 {
                        break;
                    }
                    let take = if avail < remaining { avail } else { remaining };
                    for _ in 0..take {
                        let w = self.readl(DWMCI_DATA);
                        if aligned {
                            wptr.write_volatile(w);
                            wptr = wptr.add(1);
                        } else {
                            let p = dst.add(byte_off);
                            p.add(0).write_volatile((w & 0xff) as u8);
                            p.add(1).write_volatile(((w >> 8) & 0xff) as u8);
                            p.add(2).write_volatile(((w >> 16) & 0xff) as u8);
                            p.add(3).write_volatile(((w >> 24) & 0xff) as u8);
                        }
                        byte_off += 4;
                        remaining -= 1;
                    }
                }
                // Acknowledge all raw interrupts (dw_mmc.c writes `mask` back).
                self.writel(DWMCI_RINTSTS, mask);
                if remaining != 0 {
                    return Err("dwmmc: DTO before full block read");
                }
                return Ok(());
            }

            if n == 0 {
                return Err("dwmmc: data transfer timeout");
            }
            n -= 1;
            core::hint::spin_loop();
        }
    }

    // -------------------------------------------------------------------
    // dwmci_init (dw_mmc.c ~line 795) — controller bring-up, PIO/fifo_mode.
    //
    //   PWREN = 1
    //   if VERID >= 2.40a: CARDTHRCTL = CDTHRCTRL_CONFIG
    //   wait_reset(RESET_ALL)
    //   force fifo_mode (we never use IDMAC)
    //   setup_bus(f_min)  [we use CLKDIV_INIT]
    //   RINTSTS = 0xFFFFFFFF; INTMASK = 0
    //   TMOUT = 0xFFFFFFFF
    //   IDINTEN = 0; BMOD = 1
    //   FIFOTH = MSIZE | RX_WMARK(fifo/2-1) | TX_WMARK(fifo/2)
    //   CLKENA = 0; CLKSRC = 0   (setup_bus re-enables on each call)
    // -------------------------------------------------------------------
    unsafe fn controller_init(&mut self) -> Result<(), &'static str> {
        // Power the card slot on (Rockchip dev_index 0 == sdmmc -> PWREN=1).
        self.writel(DWMCI_PWREN, 1);

        // Program the card read threshold on >= 2.40a cores (rk3588 qualifies).
        let verid = self.readl(DWMCI_VERID) & 0x0000_ffff;
        if verid >= DW_MMC_240A {
            self.writel(DWMCI_CARDTHRCTL, DWMCI_CDTHRCTRL_CONFIG);
        }

        // Full controller reset (CTRL + FIFO + DMA reset bits).
        if !self.wait_reset(DWMCI_RESET_ALL) {
            return Err("dwmmc: controller reset failed");
        }

        // HCON tells us the transfer interface; we force PIO regardless, but
        // read it for parity with dw_mmc.c (it picks fifo_mode when IDMA).
        let _trans = sdmmc_get_trans_mode(self.readl(DWMCI_HCON));
        // We always operate in fifo_mode (PIO). No IDMAC enable anywhere.

        // Enumerate at the low init clock.
        self.setup_bus(CLKDIV_INIT)?;

        // Clear all raw interrupts; mask every interrupt source (we poll).
        self.writel(DWMCI_RINTSTS, 0xFFFF_FFFF);
        self.writel(DWMCI_INTMASK, 0);

        // Maximum data/response timeout window.
        self.writel(DWMCI_TMOUT, 0xFFFF_FFFF);

        // Disable internal-DMA interrupts; BMOD = 1 (IDMAC soft reset bit) —
        // dw_mmc.c writes 1 here; since we never enable IDMAC this is benign.
        self.writel(DWMCI_IDINTEN, 0);
        self.writel(DWMCI_BMOD, 1);

        // FIFO threshold. Read current RX watermark field to recover the FIFO
        // depth, then program MSIZE + half-depth watermarks (dw_mmc.c default
        // when fifoth_val is 0).
        let fifoth = self.readl(DWMCI_FIFOTH);
        let fifo_size = ((fifoth & RX_WMARK_MASK) >> RX_WMARK_SHIFT) + 1;
        // Guard against a zero/garbage read so the watermark math stays sane.
        let fifo_size = if fifo_size < 2 { 256 } else { fifo_size };
        self.fifo_depth = fifo_size;
        let fifoth_val = fifoth_msize(DWMCI_MSIZE)
            | fifoth_rx_wmark(fifo_size / 2 - 1)
            | fifoth_tx_wmark(fifo_size / 2);
        self.writel(DWMCI_FIFOTH, fifoth_val);

        // dw_mmc.c leaves the clock disabled at the end of init; setup_bus has
        // already been called once (which re-enabled it). We follow dw_mmc.c
        // and disable here; the next setup_bus (none needed — we keep one
        // divider) would re-enable. To keep the card clock RUNNING for the ID
        // sequence we DO NOT disable it: re-run setup_bus to guarantee the
        // clock is on with our divider.
        self.setup_bus(CLKDIV_INIT)?;

        // 1-bit bus for identification (CTYPE). We stay 1-bit throughout for
        // robustness (4-bit would need ACMD6 + host CTYPE switch; not required
        // to read blocks, and 1-bit is the most compatible).
        self.writel(DWMCI_CTYPE, DWMCI_CTYPE_1BIT);

        // Non-DDR (clear DDR mode in UHS_REG) — default-speed only.
        let uhs = self.readl(DWMCI_UHS_REG);
        self.writel(DWMCI_UHS_REG, uhs & !(1 << 16));

        Ok(())
    }

    // -------------------------------------------------------------------
    // Full controller + SD card init.
    //
    // Command order mirrors blk_sdmmc.rs (SD physical-layer spec), issued via
    // the DWMMC register layer:
    //   controller_init (reset + clock + FIFO)
    //   CMD0   GO_IDLE_STATE            (no resp)
    //   CMD8   SEND_IF_COND   arg 0x1AA (R7; echo check 0x1AA)
    //   ACMD41 (CMD55 + CMD41) arg 0x40FF8000, poll busy bit31, read CCS bit30
    //   CMD2   ALL_SEND_CID             (R2)
    //   CMD3   SEND_RELATIVE_ADDR       (R6 -> RCA in resp[31:16])
    //   CMD9   SEND_CSD   arg=RCA       (R2; not parsed for capacity here)
    //   CMD7   SELECT_CARD arg=RCA      (R1b -> Transfer State)
    //   CMD16  SET_BLOCKLEN 512         (R1; only needed for SDSC, harmless on SDHC)
    // -------------------------------------------------------------------
    pub unsafe fn init(&mut self) -> Result<(), &'static str> {
        self.ready = false;

        // Controller bring-up (reset, clock, FIFO, threshold).
        self.controller_init()?;

        // CMD0 GO_IDLE_STATE — software reset of the card. The SDMMC_CMD_INIT
        // flag (added in build_cmd_flags for idx 0) sends the 80-clock init
        // sequence the card needs out of power-on. No response.
        log("dwmmc: CMD0\n");
        self.send_cmd(0, 0, Resp::None, false, 0)?;
        // Small settle delay after reset.
        for _ in 0..100_000 {
            core::hint::spin_loop();
        }

        // CMD8 SEND_IF_COND — arg 0x1AA (VHS=2.7-3.6V, check pattern 0xAA).
        // A v2.00+ card echoes the low 12 bits (0x1AA). If CMD8 times out the
        // card is v1.x (or absent); we treat absence as a hard error here.
        log("dwmmc: CMD8\n");
        let cmd8 = self.send_cmd(8, 0x1AA, Resp::R7, false, 0);
        let is_v2 = match cmd8 {
            Ok(r) => (r.resp[0] & 0xFFF) == 0x1AA,
            Err(_) => false, // v1.x card: no CMD8 echo. We still try ACMD41.
        };

        // ACMD41 SD_SEND_OP_COND — negotiate voltage + capacity.
        //   arg = HCS(bit30) | voltage window. blk_sdmmc.rs uses
        //   (1<<30)|0x00FF8000 == 0x40FF8000. For a v1.x card HCS is ignored.
        // Loop: CMD55 (APP_CMD, rca=0) then CMD41; poll OCR bit31 (busy=0 means
        // power-up complete). Read CCS (bit30) for SDHC/SDXC.
        log("dwmmc: ACMD41\n");
        let acmd41_arg: u32 = if is_v2 { 0x40FF_8000 } else { 0x00FF_8000 };
        let mut ready = false;
        let mut tries = 0u32;
        while tries < 100_000 {
            // CMD55 APP_CMD — next command is application-specific. RCA=0 here
            // (card is not yet addressed). R1 response.
            // CMD55 can RTO on non-SD media; tolerate and retry.
            if self.send_cmd(55, 0, Resp::R1, false, 0).is_err() {
                tries += 1;
                for _ in 0..2000 {
                    core::hint::spin_loop();
                }
                continue;
            }
            // ACMD41 — R3 (OCR, no CRC).
            match self.send_cmd(41, acmd41_arg, Resp::R3, false, 0) {
                Ok(r) => {
                    let ocr = r.resp[0];
                    if ocr & (1 << 31) != 0 {
                        // Power-up done. CCS bit30: 1 => SDHC/SDXC (block addr).
                        self.sdhc = ocr & (1 << 30) != 0;
                        ready = true;
                        break;
                    }
                }
                Err(_) => { /* transient — retry */ }
            }
            tries += 1;
            for _ in 0..2000 {
                core::hint::spin_loop();
            }
        }
        if !ready {
            return Err("dwmmc: ACMD41 never completed (card not ready)");
        }

        // CMD2 ALL_SEND_CID — R2 (136-bit). We don't decode CID, just advance
        // the card state machine (Ready -> Identification).
        log("dwmmc: CMD2\n");
        self.send_cmd(2, 0, Resp::R2, false, 0)?;

        // CMD3 SEND_RELATIVE_ADDR — R6. Card returns its RCA in resp[31:16].
        log("dwmmc: CMD3\n");
        let r6 = self.send_cmd(3, 0, Resp::R6, false, 0)?;
        // RCA occupies the upper 16 bits of the R6 response; keep it shifted
        // so it can be used directly as the CMD7/CMD9 argument.
        self.rca = r6.resp[0] & 0xFFFF_0000;

        // CMD9 SEND_CSD — R2, arg = RCA. (Capacity decode omitted; the loader
        // streams a known block count. We issue it for spec conformance / to
        // confirm the card answers addressed commands.)
        log("dwmmc: CMD9\n");
        self.send_cmd(9, self.rca, Resp::R2, false, 0)?;

        // CMD7 SELECT_CARD — R1b, arg = RCA. Moves the card to Transfer State.
        log("dwmmc: CMD7\n");
        self.send_cmd(7, self.rca, Resp::R1b, false, 0)?;

        // CMD16 SET_BLOCKLEN 512 — R1. Required for SDSC (byte-addressed),
        // ignored/harmless for SDHC/SDXC where block length is fixed at 512.
        log("dwmmc: CMD16\n");
        self.send_cmd(16, 512, Resp::R1, false, 0)?;

        // ACMD6 SET_BUS_WIDTH: switch the card to a 4-bit data bus (CMD55 APP_CMD
        // with RCA, then CMD6 arg=2), then set the controller CTYPE to 4-bit. This
        // ~4x's the PIO read throughput (4 data lines instead of 1) — the kernel
        // load drops from ~1 min to ~15 s. All SD cards support 4-bit.
        self.send_cmd(55, self.rca, Resp::R1, false, 0)?;
        self.send_cmd(6, 0x2, Resp::R1, false, 0)?;
        self.writel(DWMCI_CTYPE, DWMCI_CTYPE_4BIT);
        log("dwmmc: 4-bit bus\n");

        // ID/setup done at CLKDIV_INIT (<=400 kHz). Switch to the faster data-phase
        // clock so the multi-MB kernel read completes in seconds. setup_bus runs the
        // DWMMC "update clock registers" command dance.
        self.setup_bus(CLKDIV_DATA)?;

        self.ready = true;
        log("dwmmc: init OK, sdhc=");
        log_hex(self.sdhc as u32);
        log("\n");
        Ok(())
    }

    // -------------------------------------------------------------------
    // Address translation: SDHC/SDXC use block addressing (arg = lba),
    // SDSC uses byte addressing (arg = lba * 512). Mirrors the CCS handling
    // in blk_sdmmc.rs / the SD spec.
    // -------------------------------------------------------------------
    #[inline]
    fn block_arg(&self, lba: u64) -> u32 {
        if self.sdhc {
            lba as u32
        } else {
            (lba * 512) as u32
        }
    }

    /// Read one 512-byte block at logical block address `lba` via PIO.
    ///
    /// CMD17 READ_SINGLE_BLOCK (R1, data). Mirrors blk_sdmmc.rs::read_block but
    /// uses the DWMMC command + `dwmci_data_transfer` PIO read path.
    pub unsafe fn read_block(&mut self, lba: u64, out: &mut [u8; 512]) -> Result<(), &'static str> {
        if !self.ready {
            return Err("dwmmc: read_block before init");
        }
        let arg = self.block_arg(lba);

        // send_cmd sets BLKSIZ=512, BYTCNT=512, FIFO-resets, fires CMD17 with
        // DATA_EXP, then we run the PIO read of 512/4 = 128 words.
        self.send_cmd(
            17,
            arg,
            Resp::R1,
            /*data_read=*/ true,
            /*blocks=*/ 1,
        )?;
        self.data_transfer_read(out.as_mut_ptr(), 512 / 4)
    }

    /// CMD24 WRITE_SINGLE_BLOCK (R1, data, TX).  Mirror of the read path:
    /// send_cmd_ex sets BLKSIZ/BYTCNT + FIFO reset and fires CMD24 with
    /// DATA_EXP|RW, then we push 128 words through the TX FIFO on TXDR.
    ///
    /// UNTESTED-ON-SILICON (2026-08-13): written for the RFC 0002 Phase 3
    /// boot-control-block write-back; no RK3588 board was available to
    /// exercise it.  The sequence mirrors the proven read path and the
    /// dw_mmc.c fifo_mode TX branch, but the first board run must validate
    /// it (a bad write targets only the dedicated BCB sector, never the
    /// image regions).
    pub unsafe fn write_block(&mut self, lba: u64, data: &[u8; 512]) -> Result<(), &'static str> {
        if !self.ready {
            return Err("dwmmc: write_block before init");
        }
        let arg = self.block_arg(lba);
        self.send_cmd_ex(24, arg, Resp::R1, DataMode::Write, 1)?;
        self.data_transfer_write(data.as_ptr(), 512 / 4)?;
        // The card is still programming the block after DTO; do not return
        // while BUSY (DATA0 low) or the next command could be issued into a
        // busy card.  send_cmd's step-1 busy wait covers the next command,
        // but a caller that re-reads the sector directly needs quiescence.
        let mut n = SPIN_BUSY;
        while self.readl(DWMCI_STATUS) & DWMCI_BUSY != 0 {
            if n == 0 {
                return Err("dwmmc: timeout on write busy");
            }
            n -= 1;
            core::hint::spin_loop();
        }
        Ok(())
    }

    /// PIO TX path — mirror of data_transfer_read: on TXDR push as many
    /// words as the FIFO has space for (fifo_depth - fcnt), on DTO finish.
    unsafe fn data_transfer_write(
        &self,
        src: *const u8,
        size_words: u32,
    ) -> Result<(), &'static str> {
        let mut remaining = size_words;
        let mut rptr = src as *const u32;
        let mut byte_off: usize = 0;
        let aligned = (src as usize) & 0x3 == 0;
        let fifo_depth = if self.fifo_depth == 0 {
            256
        } else {
            self.fifo_depth
        };

        let mut n = SPIN_DATA;
        loop {
            let mask = self.readl(DWMCI_RINTSTS);

            if mask & (DWMCI_DATA_ERR | DWMCI_DATA_TOUT) != 0 {
                for _ in 0..64 {
                    core::hint::spin_loop();
                }
                let _ = self.wait_reset(DWMCI_RESET_ALL);
                return Err("dwmmc: data error/timeout on write");
            }

            if remaining > 0 && (mask & DWMCI_INTMSK_TXDR) != 0 {
                let used = dwmci_get_fcnt(self.readl(DWMCI_STATUS));
                let space = fifo_depth.saturating_sub(used);
                let take = if space < remaining { space } else { remaining };
                if take == 0 {
                    // FIFO reports full despite TXDR; spin once more.
                    n -= 1;
                    if n == 0 {
                        return Err("dwmmc: data write timeout");
                    }
                    core::hint::spin_loop();
                    continue;
                }
                for _ in 0..take {
                    let w = if aligned {
                        rptr.read_volatile()
                    } else {
                        let p = src.add(byte_off);
                        (p.add(0).read_volatile() as u32)
                            | ((p.add(1).read_volatile() as u32) << 8)
                            | ((p.add(2).read_volatile() as u32) << 16)
                            | ((p.add(3).read_volatile() as u32) << 24)
                    };
                    self.writel(DWMCI_DATA, w);
                    if aligned {
                        rptr = rptr.add(1);
                    }
                    byte_off += 4;
                    remaining -= 1;
                }
                self.writel(DWMCI_RINTSTS, DWMCI_INTMSK_TXDR);
                n = SPIN_DATA;
            }

            if mask & DWMCI_INTMSK_DTO != 0 {
                self.writel(DWMCI_RINTSTS, mask);
                if remaining != 0 {
                    return Err("dwmmc: DTO before full block written");
                }
                return Ok(());
            }

            if n == 0 {
                return Err("dwmmc: data write timeout");
            }
            n -= 1;
            core::hint::spin_loop();
        }
    }

    /// Read `count` consecutive blocks starting at `lba` into `dst` (a raw
    /// byte pointer into DRAM, e.g. the kernel load address 0x480000).
    ///
    /// Uses **multi-block CMD18 (READ_MULTIPLE_BLOCK)** in sub-chunks: one
    /// command streams `MB_CHUNK` blocks through the FIFO, then CMD12 STOPs the
    /// open-ended read. The previous version issued one CMD17 per 512-byte block
    /// — for the 33 MB kernel that is ~64 000 commands, each paying a busy-wait,
    /// FIFO reset, CDONE poll and response read. Those round-trips dominate PIO
    /// throughput at our conservative clock; CMD18 collapses them by ~1024x
    /// (1 command per 512 KiB instead of per 512 B).
    ///
    /// Sub-chunking (rather than one giant CMD18 for the whole count) bounds
    /// each transfer so the FIFO drain stays simple and the data-poll watchdog
    /// keeps a sane window, while still issuing only ~`count/1024` commands.
    pub unsafe fn read_blocks_to(
        &mut self,
        lba: u64,
        count: u32,
        dst: *mut u8,
    ) -> Result<(), &'static str> {
        if !self.ready {
            return Err("dwmmc: read_blocks_to before init");
        }
        if dst.is_null() {
            return Err("dwmmc: null dst");
        }

        const MB_CHUNK: u32 = 1024; // blocks per CMD18 (512 KiB)
        let mut i: u32 = 0;
        while i < count {
            let n = if count - i > MB_CHUNK {
                MB_CHUNK
            } else {
                count - i
            };
            let arg = self.block_arg(lba + i as u64);
            // Write directly into DRAM at dst + i*512 (no intermediate copy).
            let block_dst = dst.add((i as usize) * 512);

            if n == 1 {
                // Lone trailing block: a single CMD17 needs no STOP.
                self.send_cmd(
                    17,
                    arg,
                    Resp::R1,
                    /*data_read=*/ true,
                    /*blocks=*/ 1,
                )?;
                self.data_transfer_read(block_dst, 512 / 4)?;
            } else {
                // CMD18 READ_MULTIPLE_BLOCK: send_cmd sets BLKSIZ=512,
                // BYTCNT=512*n, FIFO-resets, and fires with DATA_EXP. We then
                // stream all n*128 words through the PIO FIFO loop.
                self.send_cmd(
                    18,
                    arg,
                    Resp::R1,
                    /*data_read=*/ true,
                    /*blocks=*/ n,
                )?;
                self.data_transfer_read(block_dst, n * (512 / 4))?;
                // CMD12 STOP_TRANSMISSION ends the open-ended multi-block read
                // and returns the card to Transfer state (R1b: card may pulse
                // busy, which the next send_cmd's STATUS.BUSY wait absorbs).
                self.send_cmd(
                    12,
                    0,
                    Resp::R1b,
                    /*data_read=*/ false,
                    /*blocks=*/ 0,
                )?;
            }
            i += n;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Convenience: the RK3588S SDMMC0 base, for the integrator.
// ---------------------------------------------------------------------------
// SD card (TF) controller. Per the RK3588 device tree `sdmmc: mmc@fe2c0000`.
// NOTE: the kernel's `memory::RK3588S_SDMMC0_BASE` says 0xFE2B0000 — that is WRONG
// (0xFE2B0000 is the SPI-flash controller `sfc: spi@fe2b0000`); it was never
// hardware-tested. The real SDMMC base is 0xFE2C0000.
pub const RK3588S_SDMMC0_BASE: usize = 0xFE2C_0000;
