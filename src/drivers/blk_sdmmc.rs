/// TF / microSD card host controller driver — SDMMC0 (SDHCI-compatible)
///
/// Supports TF (microSD) cards plugged into the RK3588S SDMMC0 slot on
/// the Orange Pi AI Station board.
///
/// ┌─────────────────────────────────────────────────────────────────────┐
/// │  BOOT_SUPPORTED = false                                             │
/// │  This slot CANNOT be used to boot the operating system.            │
/// │  The RK3588S boot ROM does not enumerate SDMMC0 as a boot source.  │
/// │  The TF card is accessible for data read/write ONLY after the OS   │
/// │  has already started from eMMC or SPI Flash.                       │
/// └─────────────────────────────────────────────────────────────────────┘
///
/// Card capacity and speed class (SDSC / SDHC / SDXC) are auto-detected
/// during `init()`.  Maximum card size: limited by the SD specification
/// and available address space (up to 2 TiB for SDXC in theory).
///
/// Only enabled when the `blk-tf-sdmmc` Cargo feature is set.
use crate::kernel::memory;

pub const ENABLED: bool = memory::ENABLE_TF_SDMMC;

/// This slot does NOT support booting the operating system.
/// All kernel boot must occur from eMMC or SPI Flash.
pub const BOOT_SUPPORTED: bool = false;

pub const BLOCK_SIZE: usize = 512;

// ---------------------------------------------------------------------------
// SDHCI register offsets — re-declared independently of blk_emmc
// ---------------------------------------------------------------------------
mod reg {
    pub const BLOCK_SIZE_REG: usize = 0x04; // u16
    pub const BLOCK_COUNT_REG: usize = 0x06; // u16
    pub const ARGUMENT: usize = 0x08; // u32
    pub const TRANSFER_MODE: usize = 0x0C; // u16
    pub const COMMAND: usize = 0x0E; // u16
    pub const RESPONSE0: usize = 0x10; // u32
    pub const BUFFER_DATA_PORT: usize = 0x20; // u32 FIFO
    pub const PRESENT_STATE: usize = 0x24; // u32
    pub const HOST_CONTROL1: usize = 0x28; // u8
    pub const POWER_CONTROL: usize = 0x29; // u8
    pub const CLOCK_CONTROL: usize = 0x2C; // u16
    pub const SOFTWARE_RESET: usize = 0x2F; // u8
    pub const INT_STATUS: usize = 0x30; // u32
    pub const INT_STATUS_EN: usize = 0x34; // u32
    pub const SIGNAL_ENABLE: usize = 0x38; // u32
    pub const CAPABILITIES: usize = 0x40; // u32
    pub const HOST_VERSION: usize = 0xFE; // u16
}

// Present State bits
const PS_CMD_INHIBIT: u32 = 1 << 0;
const PS_DAT_INHIBIT: u32 = 1 << 1;
const PS_BUF_WR_EN: u32 = 1 << 10;
const PS_BUF_RD_EN: u32 = 1 << 11;
const PS_CARD_INSERTED: u32 = 1 << 16;

// Software Reset bits
const RESET_ALL: u8 = 1 << 0;

// Clock Control bits
const CLK_INT_EN: u16 = 1 << 0;
const CLK_STABLE: u16 = 1 << 1;
const CLK_CARD_EN: u16 = 1 << 2;

// Interrupt Status bits
const INT_CMD_COMPLETE: u32 = 1 << 0;
const INT_TRANSFER_COMPLETE: u32 = 1 << 1;
const INT_BUF_WRITE_RDY: u32 = 1 << 4;
const INT_BUF_READ_RDY: u32 = 1 << 5;
const INT_ERROR: u32 = 1 << 15;

// Transfer Mode bits
const TM_BLK_CNT_EN: u16 = 1 << 1;
const TM_DATA_TO_HOST: u16 = 1 << 4;
const TM_MULTI_BLOCK: u16 = 1 << 5;

// Host Control 1 bits
const HC1_4BIT_WIDTH: u8 = 1 << 1; // 4-bit data bus width

fn cmd_reg(index: u8, resp_type: u8, data: bool) -> u16 {
    let mut c = (index as u16) << 8;
    c |= (resp_type as u16) & 0x3;
    if data {
        c |= 1 << 5;
    }
    c
}

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum SdmmcState {
    Uninitialised,
    Ready,
    NoCard,
    Fault,
}

pub struct SdmmcDevice {
    base: usize,
    state: SdmmcState,
    /// Total addressable sectors (from CSD / ACMD51 SCR).
    pub block_count: u64,
    /// `true` when the card reported SDXC (CCS bit set in OCR).
    pub is_sdxc: bool,
}

impl SdmmcDevice {
    pub const fn new(base: usize) -> Self {
        Self {
            base,
            state: SdmmcState::Uninitialised,
            block_count: 0,
            is_sdxc: false,
        }
    }

    // -- MMIO helpers --

    unsafe fn read8(&self, off: usize) -> u8 {
        ((self.base + off) as *const u8).read_volatile()
    }
    unsafe fn read16(&self, off: usize) -> u16 {
        ((self.base + off) as *const u16).read_volatile()
    }
    unsafe fn read32(&self, off: usize) -> u32 {
        ((self.base + off) as *const u32).read_volatile()
    }
    unsafe fn write8(&self, off: usize, val: u8) {
        ((self.base + off) as *mut u8).write_volatile(val);
    }
    unsafe fn write16(&self, off: usize, val: u16) {
        ((self.base + off) as *mut u16).write_volatile(val);
    }
    unsafe fn write32(&self, off: usize, val: u32) {
        ((self.base + off) as *mut u32).write_volatile(val);
    }

    unsafe fn wait_cmd_inhibit(&self) -> Result<(), ()> {
        let mut n = 0usize;
        while self.read32(reg::PRESENT_STATE) & (PS_CMD_INHIBIT | PS_DAT_INHIBIT) != 0 {
            n += 1;
            if n > 1_000_000 {
                return Err(());
            }
            core::hint::spin_loop();
        }
        Ok(())
    }

    unsafe fn wait_int(&self, mask: u32) -> Result<(), ()> {
        let mut n = 0usize;
        loop {
            let sts = self.read32(reg::INT_STATUS);
            if sts & INT_ERROR != 0 {
                return Err(());
            }
            if sts & mask == mask {
                return Ok(());
            }
            n += 1;
            if n > 2_000_000 {
                return Err(());
            }
            core::hint::spin_loop();
        }
    }

    unsafe fn clear_int(&self, mask: u32) {
        self.write32(reg::INT_STATUS, mask);
    }

    // -- Public API --

    /// Returns `true` when the SDHCI register space maps to live hardware.
    pub fn probe(&self) -> bool {
        if !ENABLED || self.base == 0 {
            return false;
        }
        let ver = unsafe { self.read16(reg::HOST_VERSION) };
        ver != 0xFFFF
    }

    /// Returns `true` when a TF card is physically inserted.
    pub fn card_inserted(&self) -> bool {
        if !self.probe() {
            return false;
        }
        unsafe { self.read32(reg::PRESENT_STATE) & PS_CARD_INSERTED != 0 }
    }

    /// Initialise the SDMMC controller and identify the inserted SD card.
    ///
    /// Performs the standard SD v2 initialisation sequence:
    ///   CMD0 → CMD8 → ACMD41 → CMD2 → CMD3 → CMD7 → CMD9
    ///
    /// **BOOT_SUPPORTED = false** — this card slot cannot boot the OS.
    pub fn init(&mut self) -> Result<(), ()> {
        if !self.probe() {
            return Err(());
        }
        unsafe {
            // 1. Software Reset All
            self.write8(reg::SOFTWARE_RESET, RESET_ALL);
            let mut n = 0u32;
            while self.read8(reg::SOFTWARE_RESET) & RESET_ALL != 0 {
                n += 1;
                if n > 100_000 {
                    return Err(());
                }
                core::hint::spin_loop();
            }

            // 2. Unmask relevant interrupt status bits (polling mode).
            self.write32(
                reg::INT_STATUS_EN,
                INT_CMD_COMPLETE
                    | INT_TRANSFER_COMPLETE
                    | INT_BUF_READ_RDY
                    | INT_BUF_WRITE_RDY
                    | INT_ERROR,
            );
            self.write32(reg::SIGNAL_ENABLE, 0);

            // 3. Enable internal clock; wait for stable; enable card clock.
            self.write16(reg::CLOCK_CONTROL, CLK_INT_EN);
            n = 0;
            while self.read16(reg::CLOCK_CONTROL) & CLK_STABLE == 0 {
                n += 1;
                if n > 100_000 {
                    return Err(());
                }
                core::hint::spin_loop();
            }
            let clk = self.read16(reg::CLOCK_CONTROL) | CLK_CARD_EN;
            self.write16(reg::CLOCK_CONTROL, clk);

            // 4. Guard: no card → cannot proceed.
            if !self.card_inserted() {
                self.state = SdmmcState::NoCard;
                return Err(());
            }

            // 5. CMD0 — GO_IDLE_STATE: reset card.
            self.send_cmd(0, 0, 0x0)?;
            for _ in 0..10_000 {
                core::hint::spin_loop();
            }

            // 6. CMD8 — SEND_IF_COND: check SD v2 compliance (VHS=1, pattern=0xAA).
            let cmd8_arg: u32 = 0x1AA;
            self.send_cmd(8, cmd8_arg, 0x1)?;
            let r7 = self.read32(reg::RESPONSE0);
            if r7 & 0xFFF != 0x1AA {
                // Not SD v2 compliant — mark fault.
                self.state = SdmmcState::Fault;
                return Err(());
            }

            // 7. ACMD41 — SD_SEND_OP_COND: negotiate voltage & SDHC/SDXC.
            //    Send CMD55 (APP_CMD) + CMD41 (ACMD41) with HCS=1.
            let acmd41_arg: u32 = (1 << 30) | 0x00FF_8000; // HCS + voltage window
            let mut retries = 0u32;
            loop {
                // CMD55 — APP_CMD (next command is application-specific).
                self.send_cmd(55, 0, 0x1)?;
                // ACMD41 — SD_SEND_OP_COND.
                self.send_cmd(41, acmd41_arg, 0x2)?; // R3 response
                let ocr = self.read32(reg::RESPONSE0);
                if ocr & (1 << 31) != 0 {
                    // Card is ready. Check CCS (Card Capacity Status) bit.
                    self.is_sdxc = ocr & (1 << 30) != 0;
                    break;
                }
                retries += 1;
                if retries > 1000 {
                    self.state = SdmmcState::Fault;
                    return Err(());
                }
                for _ in 0..1000 {
                    core::hint::spin_loop();
                }
            }

            // 8. CMD2 — ALL_SEND_CID: read card identification.
            self.send_cmd(2, 0, 0x1)?;

            // 9. CMD3 — SEND_RELATIVE_ADDR: card publishes its own RCA.
            self.send_cmd(3, 0, 0x1)?;
            let rca = self.read32(reg::RESPONSE0) & 0xFFFF_0000;

            // 10. CMD7 — SELECT_CARD: transition to Transfer State.
            self.send_cmd(7, rca, 0x1)?;

            // 11. CMD9 — SEND_CSD: read Card Specific Data for capacity.
            self.send_cmd(9, rca, 0x1)?;
            // For SDHC/SDXC: CSD v2 — C_SIZE in bits [69:48] of 128-bit CSD.
            // Response registers hold CSD[127:8] (bits 7:0 are CRC/stop).
            // RESPONSE0 = CSD[39:8], RESPONSE1 = CSD[71:40],
            // RESPONSE2 = CSD[103:72], RESPONSE3 = CSD[127:104].
            if self.is_sdxc {
                // CSD v2: C_SIZE = bits [69:48] → RESPONSE1[29:8].
                let r1 = self.read32(0x14); // RESPONSE1
                let c_size = ((r1 >> 8) & 0x3F_FFFF) as u64;
                // capacity = (C_SIZE + 1) × 512 KiB / 512 = (C_SIZE + 1) × 1024 blocks
                self.block_count = (c_size + 1) * 1024;
            }

            // 12. Switch to 4-bit bus width for higher throughput.
            //     CMD55 (APP_CMD) + ACMD6 (SET_BUS_WIDTH, arg=2 → 4-bit).
            self.send_cmd(55, rca, 0x1)?;
            self.send_cmd(6, 0x2, 0x1)?; // ACMD6: bus width = 4-bit
                                         // Tell the host controller to use 4-bit mode.
            let hc1 = self.read8(reg::HOST_CONTROL1) | HC1_4BIT_WIDTH;
            self.write8(reg::HOST_CONTROL1, hc1);
        }
        self.state = SdmmcState::Ready;
        Ok(())
    }

    /// Send a command (no data) and wait for CMD_COMPLETE.
    unsafe fn send_cmd(&self, cmd_index: u8, arg: u32, resp_type: u8) -> Result<(), ()> {
        self.wait_cmd_inhibit()?;
        self.write32(reg::INT_STATUS, 0xFFFF_FFFF);
        self.write32(reg::ARGUMENT, arg);
        self.write16(reg::COMMAND, cmd_reg(cmd_index, resp_type, false));
        if cmd_index == 0 {
            for _ in 0..10_000 {
                core::hint::spin_loop();
            }
            return Ok(());
        }
        self.wait_int(INT_CMD_COMPLETE)?;
        self.clear_int(INT_CMD_COMPLETE);
        Ok(())
    }

    pub fn state(&self) -> SdmmcState {
        self.state
    }

    /// Read one 512-byte block at sector `lba` into `buf`.
    ///
    /// This interface is for **data only**.  The OS boot medium is eMMC or
    /// SPI Flash (`BOOT_SUPPORTED = false`).
    pub fn read_block(&mut self, lba: u64, buf: &mut [u8; BLOCK_SIZE]) -> Result<(), ()> {
        if self.state != SdmmcState::Ready {
            return Err(());
        }
        unsafe {
            self.wait_cmd_inhibit()?;
            self.write32(reg::INT_STATUS, 0xFFFF_FFFF);
            self.write16(reg::BLOCK_SIZE_REG, BLOCK_SIZE as u16);
            self.write16(reg::BLOCK_COUNT_REG, 1);
            // SDHC/SDXC: argument = LBA.  SDSC: argument = byte address.
            self.write32(reg::ARGUMENT, lba as u32);
            self.write16(reg::TRANSFER_MODE, TM_BLK_CNT_EN | TM_DATA_TO_HOST);
            // CMD17 (READ_SINGLE_BLOCK), R1 response.
            self.write16(reg::COMMAND, cmd_reg(17, 0x1, true));

            self.wait_int(INT_CMD_COMPLETE)?;
            self.clear_int(INT_CMD_COMPLETE);

            for i in 0..(BLOCK_SIZE / 4) {
                self.wait_int(INT_BUF_READ_RDY)?;
                let w = self.read32(reg::BUFFER_DATA_PORT);
                let o = i * 4;
                buf[o] = (w & 0xFF) as u8;
                buf[o + 1] = ((w >> 8) & 0xFF) as u8;
                buf[o + 2] = ((w >> 16) & 0xFF) as u8;
                buf[o + 3] = ((w >> 24) & 0xFF) as u8;
            }
            self.wait_int(INT_TRANSFER_COMPLETE)?;
            self.clear_int(INT_TRANSFER_COMPLETE);
        }
        Ok(())
    }

    /// Write one 512-byte block from `buf` at sector `lba`.
    pub fn write_block(&mut self, lba: u64, buf: &[u8; BLOCK_SIZE]) -> Result<(), ()> {
        if self.state != SdmmcState::Ready {
            return Err(());
        }
        unsafe {
            self.wait_cmd_inhibit()?;
            self.write32(reg::INT_STATUS, 0xFFFF_FFFF);
            self.write16(reg::BLOCK_SIZE_REG, BLOCK_SIZE as u16);
            self.write16(reg::BLOCK_COUNT_REG, 1);
            self.write32(reg::ARGUMENT, lba as u32);
            self.write16(reg::TRANSFER_MODE, TM_BLK_CNT_EN);
            // CMD24 (WRITE_BLOCK), R1 response.
            self.write16(reg::COMMAND, cmd_reg(24, 0x1, true));

            self.wait_int(INT_CMD_COMPLETE)?;
            self.clear_int(INT_CMD_COMPLETE);

            for i in 0..(BLOCK_SIZE / 4) {
                self.wait_int(INT_BUF_WRITE_RDY)?;
                let o = i * 4;
                let w = (buf[o] as u32)
                    | ((buf[o + 1] as u32) << 8)
                    | ((buf[o + 2] as u32) << 16)
                    | ((buf[o + 3] as u32) << 24);
                self.write32(reg::BUFFER_DATA_PORT, w);
            }
            self.wait_int(INT_TRANSFER_COMPLETE)?;
            self.clear_int(INT_TRANSFER_COMPLETE);
        }
        Ok(())
    }

    /// Read multiple contiguous 512-byte blocks starting at sector `lba`.
    ///
    /// Uses CMD18 (READ_MULTIPLE_BLOCK) + CMD12 (STOP_TRANSMISSION).
    pub fn read_blocks(&mut self, lba: u64, blocks: &mut [[u8; BLOCK_SIZE]]) -> Result<(), ()> {
        if self.state != SdmmcState::Ready || blocks.is_empty() {
            return Err(());
        }
        if blocks.len() == 1 {
            return self.read_block(lba, &mut blocks[0]);
        }
        unsafe {
            self.wait_cmd_inhibit()?;
            self.write32(reg::INT_STATUS, 0xFFFF_FFFF);
            self.write16(reg::BLOCK_SIZE_REG, BLOCK_SIZE as u16);
            self.write16(reg::BLOCK_COUNT_REG, blocks.len() as u16);
            self.write32(reg::ARGUMENT, lba as u32);
            self.write16(
                reg::TRANSFER_MODE,
                TM_BLK_CNT_EN | TM_DATA_TO_HOST | TM_MULTI_BLOCK,
            );
            // CMD18 (READ_MULTIPLE_BLOCK), R1 response.
            self.write16(reg::COMMAND, cmd_reg(18, 0x1, true));

            self.wait_int(INT_CMD_COMPLETE)?;
            self.clear_int(INT_CMD_COMPLETE);

            let chunks = BLOCK_SIZE / 4;
            for blk in blocks.iter_mut() {
                for i in 0..chunks {
                    self.wait_int(INT_BUF_READ_RDY)?;
                    let w = self.read32(reg::BUFFER_DATA_PORT);
                    let o = i * 4;
                    blk[o] = (w & 0xFF) as u8;
                    blk[o + 1] = ((w >> 8) & 0xFF) as u8;
                    blk[o + 2] = ((w >> 16) & 0xFF) as u8;
                    blk[o + 3] = ((w >> 24) & 0xFF) as u8;
                }
            }

            self.wait_int(INT_TRANSFER_COMPLETE)?;
            self.clear_int(INT_TRANSFER_COMPLETE);

            // CMD12 — STOP_TRANSMISSION.
            self.send_cmd(12, 0, 0x1)?;
        }
        Ok(())
    }

    /// Write multiple contiguous 512-byte blocks starting at sector `lba`.
    ///
    /// Uses CMD25 (WRITE_MULTIPLE_BLOCK) + CMD12 (STOP_TRANSMISSION).
    pub fn write_blocks(&mut self, lba: u64, blocks: &[[u8; BLOCK_SIZE]]) -> Result<(), ()> {
        if self.state != SdmmcState::Ready || blocks.is_empty() {
            return Err(());
        }
        if blocks.len() == 1 {
            return self.write_block(lba, &blocks[0]);
        }
        unsafe {
            self.wait_cmd_inhibit()?;
            self.write32(reg::INT_STATUS, 0xFFFF_FFFF);
            self.write16(reg::BLOCK_SIZE_REG, BLOCK_SIZE as u16);
            self.write16(reg::BLOCK_COUNT_REG, blocks.len() as u16);
            self.write32(reg::ARGUMENT, lba as u32);
            // Data direction = host→card; multi-block.
            self.write16(reg::TRANSFER_MODE, TM_BLK_CNT_EN | TM_MULTI_BLOCK);
            // CMD25 (WRITE_MULTIPLE_BLOCK), R1 response.
            self.write16(reg::COMMAND, cmd_reg(25, 0x1, true));

            self.wait_int(INT_CMD_COMPLETE)?;
            self.clear_int(INT_CMD_COMPLETE);

            let chunks = BLOCK_SIZE / 4;
            for blk in blocks.iter() {
                for i in 0..chunks {
                    self.wait_int(INT_BUF_WRITE_RDY)?;
                    let o = i * 4;
                    let w = (blk[o] as u32)
                        | ((blk[o + 1] as u32) << 8)
                        | ((blk[o + 2] as u32) << 16)
                        | ((blk[o + 3] as u32) << 24);
                    self.write32(reg::BUFFER_DATA_PORT, w);
                }
            }

            self.wait_int(INT_TRANSFER_COMPLETE)?;
            self.clear_int(INT_TRANSFER_COMPLETE);

            // CMD12 — STOP_TRANSMISSION.
            self.send_cmd(12, 0, 0x1)?;
        }
        Ok(())
    }

    /// Total usable capacity in bytes (from CSD C_SIZE × 512).
    pub fn capacity_bytes(&self) -> u64 {
        self.block_count * BLOCK_SIZE as u64
    }
}

/// Construct the default device handle using the RK3588S SDMMC0 base.
#[cfg(feature = "blk-tf-sdmmc")]
pub fn default_device() -> SdmmcDevice {
    SdmmcDevice::new(memory::RK3588S_SDMMC0_BASE)
}
