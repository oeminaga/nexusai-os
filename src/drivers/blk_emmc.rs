/// eMMC host controller driver — SDHCI 3.0 compatible
///
/// Supports eMMC devices up to 256 GB in HS400 / HS200 modes.  The
/// RK3588S eMMC SDHCI controller at `RK3588S_EMMC_BASE` supports CQE
/// (Command Queue Engine) for write-back cache and hardware parallelism.
///
/// **Boot support:** The RK3588S boot ROM can load from eMMC by default.
/// This driver brings the eMMC to Transfer State so the kernel can use it
/// for both the root filesystem and data storage.
///
/// Only enabled when the `blk-emmc` Cargo feature is set.
use crate::kernel::memory;

pub const ENABLED: bool = memory::ENABLE_EMMC;

/// Maximum supported device capacity.
pub const MAX_BYTES: u64 = 256 * 1024 * 1024 * 1024;
/// Standard SDHCI block size.
pub const BLOCK_SIZE: usize = 512;
/// OS boot from eMMC is supported.
pub const BOOT_SUPPORTED: bool = true;

// ---------------------------------------------------------------------------
// SDHCI 3.0 register offsets
// ---------------------------------------------------------------------------
mod reg {
    pub const DMA_ADDRESS: usize = 0x00;
    pub const BLOCK_SIZE: usize = 0x04; // u16: transfer block size
    pub const BLOCK_COUNT: usize = 0x06; // u16: blocks per transfer
    pub const ARGUMENT: usize = 0x08; // u32: command argument
    pub const TRANSFER_MODE: usize = 0x0C; // u16: DMA/block count/direction
    pub const COMMAND: usize = 0x0E; // u16: command register
    pub const RESPONSE0: usize = 0x10; // u32
    pub const RESPONSE1: usize = 0x14; // u32
    pub const RESPONSE2: usize = 0x18; // u32
    pub const RESPONSE3: usize = 0x1C; // u32
    pub const BUFFER_DATA_PORT: usize = 0x20; // u32: data FIFO
    pub const PRESENT_STATE: usize = 0x24; // u32
    pub const HOST_CONTROL1: usize = 0x28; // u8
    pub const POWER_CONTROL: usize = 0x29; // u8
    pub const BLOCK_GAP_CTRL: usize = 0x2A; // u8
    pub const WAKEUP_CTRL: usize = 0x2B; // u8
    pub const CLOCK_CONTROL: usize = 0x2C; // u16
    pub const TIMEOUT_CONTROL: usize = 0x2E; // u8
    pub const SOFTWARE_RESET: usize = 0x2F; // u8
    pub const INT_STATUS: usize = 0x30; // u32
    pub const INT_STATUS_EN: usize = 0x34; // u32
    pub const SIGNAL_ENABLE: usize = 0x38; // u32
    pub const HOST_CONTROL2: usize = 0x3E; // u16
    pub const CAPABILITIES_LO: usize = 0x40; // u32
    pub const CAPABILITIES_HI: usize = 0x44; // u32
    pub const HOST_VERSION: usize = 0xFE; // u16
}

// Software Reset bits
const RESET_ALL: u8 = 1 << 0;
const RESET_CMD: u8 = 1 << 1;
const RESET_DATA: u8 = 1 << 2;

// Present State bits
const PS_CMD_INHIBIT: u32 = 1 << 0;
const PS_DAT_INHIBIT: u32 = 1 << 1;
const PS_BUFFER_RE: u32 = 1 << 11; // buffer read enable
const PS_BUFFER_WE: u32 = 1 << 10; // buffer write enable
const PS_CARD_INSERTED: u32 = 1 << 16;

// Clock Control bits (u16)
const CLK_INTERNAL_EN: u16 = 1 << 0;
const CLK_STABLE: u16 = 1 << 1;
const CLK_CARD_EN: u16 = 1 << 2;

// Interrupt Status bits
const INT_CMD_COMPLETE: u32 = 1 << 0;
const INT_TRANSFER_COMPLETE: u32 = 1 << 1;
const INT_BUFFER_READ_RDY: u32 = 1 << 5;
const INT_BUFFER_WRITE_RDY: u32 = 1 << 4;
const INT_ERROR: u32 = 1 << 15;

// Transfer Mode bits (u16)
const TM_DMA_EN: u16 = 1 << 0;
const TM_BLK_CNT_EN: u16 = 1 << 1;
const TM_DATA_TO_HOST: u16 = 1 << 4; // read direction
const TM_MULTI_BLOCK: u16 = 1 << 5;

// Command register helpers (u16)
fn cmd_reg(cmd_index: u8, resp_type: u8, data_present: bool) -> u16 {
    let mut c = (cmd_index as u16) << 8;
    c |= (resp_type as u16) & 0x3;
    if data_present {
        c |= 1 << 5;
    }
    c
}

// Host Control 2 — UHS / HS400 mode bits
const HC2_HS400: u16 = 0x0007;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum EmmcState {
    Uninitialised,
    Ready,
    NoCard,
    Fault,
}

pub struct EmmcDevice {
    base: usize,
    state: EmmcState,
    /// Total addressable sectors (populated from EXT_CSD SEC_COUNT).
    pub block_count: u64,
    /// OCR bit 30 (sector addressing).  Devices of 2 GB and less are byte
    /// addressed (JEDEC eMMC 5.1 §6.6.4): the data-command argument is the
    /// byte offset there (found by QEMU's 64 MiB emmc, 2026-12-09).
    sector_mode: bool,
    /// Whether the host controller reported HS400 capability.
    pub hs400_capable: bool,
}

impl EmmcDevice {
    pub const fn new(base: usize) -> Self {
        Self {
            base,
            state: EmmcState::Uninitialised,
            block_count: 0,
            sector_mode: true,
            hs400_capable: false,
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

    /// Returns `true` if the SDHCI host register space appears live.
    pub fn probe(&self) -> bool {
        if !ENABLED || self.base == 0 {
            return false;
        }
        // HOST_VERSION = 0xFFFF on absent peripherals.
        let ver = unsafe { self.read16(reg::HOST_VERSION) };
        ver != 0xFFFF
    }

    /// Reset and initialise the eMMC host controller and card.
    ///
    /// Performs SDHCI software reset, enables the internal clock, checks
    /// card presence, reads CAPABILITIES for HS400, then runs the full
    /// eMMC card initialisation sequence:
    ///   CMD0 (GO_IDLE) → CMD1 (SEND_OP_COND) → CMD2 (ALL_SEND_CID) →
    ///   CMD3 (SET_RELATIVE_ADDR) → CMD7 (SELECT_CARD) → CMD8 (SEND_EXT_CSD).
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

            // 2. Enable normal and error interrupt status bits.
            self.write32(
                reg::INT_STATUS_EN,
                INT_CMD_COMPLETE
                    | INT_TRANSFER_COMPLETE
                    | INT_BUFFER_READ_RDY
                    | INT_BUFFER_WRITE_RDY
                    | INT_ERROR,
            );
            // Use polling mode: mask all interrupt signals.
            self.write32(reg::SIGNAL_ENABLE, 0);

            // 3. Enable internal clock; wait for stable.
            self.write16(reg::CLOCK_CONTROL, CLK_INTERNAL_EN);
            n = 0;
            while self.read16(reg::CLOCK_CONTROL) & CLK_STABLE == 0 {
                n += 1;
                if n > 100_000 {
                    return Err(());
                }
                core::hint::spin_loop();
            }
            // Enable SD/eMMC clock output to the card.
            let clk = self.read16(reg::CLOCK_CONTROL) | CLK_CARD_EN;
            self.write16(reg::CLOCK_CONTROL, clk);

            // 4. Check eMMC is wired (card-detect is tied low for eMMC slots).
            if self.read32(reg::PRESENT_STATE) & PS_CARD_INSERTED == 0 {
                self.state = EmmcState::NoCard;
                return Err(());
            }

            // 5. Read CAPABILITIES for HS400 support (bit 13).
            let caps_hi = self.read32(reg::CAPABILITIES_HI);
            self.hs400_capable = caps_hi & (1 << 13) != 0;

            // 6. CMD0 — GO_IDLE_STATE: reset card to Idle state.
            self.send_cmd(0, 0, 0x0, false)?;

            // 7. CMD1 — SEND_OP_COND: negotiate voltage & sector addressing.
            //    Argument: bit 30 = sector mode, bits [23:15] = voltage window.
            //    Poll until bit 31 (busy) is set in the response.
            let op_cond_arg: u32 = (1 << 30) | 0x00FF_8000; // sector + 2.7–3.6V
            let mut retries = 0u32;
            loop {
                self.send_cmd(1, op_cond_arg, 0x2, false)?; // R3 response
                let r = self.read32(reg::RESPONSE0);
                if r & (1 << 31) != 0 {
                    self.sector_mode = r & (1 << 30) != 0;
                    break;
                } // card ready
                retries += 1;
                if retries > 1000 {
                    self.state = EmmcState::Fault;
                    return Err(());
                }
                for _ in 0..1000 {
                    core::hint::spin_loop();
                }
            }

            // 8. CMD2 — ALL_SEND_CID: read 128-bit Card Identification.
            self.send_cmd(2, 0, 0x1, false)?; // R2 response (136 bits)

            // 9. CMD3 — SET_RELATIVE_ADDR: assign RCA = 1.
            let rca: u32 = 1;
            self.send_cmd(3, rca << 16, 0x1, false)?;

            // 10. CMD7 — SELECT_CARD: bring card to Transfer State.
            self.send_cmd(7, rca << 16, 0x1, false)?;

            // 11. CMD8 — SEND_EXT_CSD: read 512-byte EXT_CSD to get SEC_COUNT.
            self.write32(reg::INT_STATUS, 0xFFFF_FFFF);
            self.write16(reg::BLOCK_SIZE, BLOCK_SIZE as u16);
            self.write16(reg::BLOCK_COUNT, 1);
            self.write32(reg::ARGUMENT, 0);
            self.write16(reg::TRANSFER_MODE, TM_BLK_CNT_EN | TM_DATA_TO_HOST);
            self.write16(reg::COMMAND, cmd_reg(8, 0x1, true));
            self.wait_int(INT_CMD_COMPLETE)?;
            self.clear_int(INT_CMD_COMPLETE);

            // Read 512 bytes of EXT_CSD and extract SEC_COUNT at bytes [215:212].
            let mut ext_csd = [0u8; 512];
            let chunks = BLOCK_SIZE / 4;
            for i in 0..chunks {
                self.wait_int(INT_BUFFER_READ_RDY)?;
                let word = self.read32(reg::BUFFER_DATA_PORT);
                let off = i * 4;
                ext_csd[off] = (word & 0xFF) as u8;
                ext_csd[off + 1] = ((word >> 8) & 0xFF) as u8;
                ext_csd[off + 2] = ((word >> 16) & 0xFF) as u8;
                ext_csd[off + 3] = ((word >> 24) & 0xFF) as u8;
            }
            self.wait_int(INT_TRANSFER_COMPLETE)?;
            self.clear_int(INT_TRANSFER_COMPLETE);

            // SEC_COUNT: EXT_CSD[215:212], little-endian u32.
            self.block_count = (ext_csd[212] as u64)
                | ((ext_csd[213] as u64) << 8)
                | ((ext_csd[214] as u64) << 16)
                | ((ext_csd[215] as u64) << 24);

            // 12. Switch to HS200/HS400 if supported.
            if self.hs400_capable {
                // CMD6 — SWITCH: set HS_TIMING to HS200 (value 2 at index 185).
                let switch_arg: u32 = (0x03 << 24) | (185 << 16) | (2 << 8);
                self.send_cmd(6, switch_arg, 0x1, false)?;
                // Wait for card to settle.
                for _ in 0..10_000 {
                    core::hint::spin_loop();
                }
                // Set Host Control 2 to HS400 mode.
                self.write16(reg::HOST_CONTROL2, HC2_HS400);
            }
        }
        self.state = EmmcState::Ready;
        Ok(())
    }

    /// Send a command (no data) and wait for CMD_COMPLETE.
    unsafe fn send_cmd(
        &self,
        cmd_index: u8,
        arg: u32,
        resp_type: u8,
        data: bool,
    ) -> Result<(), ()> {
        self.wait_cmd_inhibit()?;
        self.write32(reg::INT_STATUS, 0xFFFF_FFFF);
        self.write32(reg::ARGUMENT, arg);
        self.write16(reg::COMMAND, cmd_reg(cmd_index, resp_type, data));
        if cmd_index == 0 {
            // CMD0 has no response — just a short delay.
            for _ in 0..10_000 {
                core::hint::spin_loop();
            }
            return Ok(());
        }
        self.wait_int(INT_CMD_COMPLETE)?;
        self.clear_int(INT_CMD_COMPLETE);
        Ok(())
    }

    /// Data-command argument for sector `lba`: the sector number, or the
    /// byte offset on a byte-addressed (<= 2 GB) device.
    fn data_arg(&self, lba: u64) -> u32 {
        if self.sector_mode {
            lba as u32
        } else {
            (lba * BLOCK_SIZE as u64) as u32
        }
    }

    pub fn state(&self) -> EmmcState {
        self.state
    }

    /// Read one 512-byte block at sector `lba` into `buf`.
    pub fn read_block(&mut self, lba: u64, buf: &mut [u8; BLOCK_SIZE]) -> Result<(), ()> {
        if self.state != EmmcState::Ready {
            return Err(());
        }
        unsafe {
            self.wait_cmd_inhibit()?;
            // Configure single-block transfer.
            self.write32(reg::INT_STATUS, 0xFFFF_FFFF); // clear pending
            self.write16(reg::BLOCK_SIZE, BLOCK_SIZE as u16);
            self.write16(reg::BLOCK_COUNT, 1);
            self.write32(reg::ARGUMENT, self.data_arg(lba));
            // Transfer mode: single block, data direction = card→host.
            self.write16(reg::TRANSFER_MODE, TM_BLK_CNT_EN | TM_DATA_TO_HOST);
            // CMD17 (READ_SINGLE_BLOCK): response type R1 (0x1).
            self.write16(reg::COMMAND, cmd_reg(17, 0x1, true));

            self.wait_int(INT_CMD_COMPLETE)?;
            self.clear_int(INT_CMD_COMPLETE);

            // Drain the data FIFO 4 bytes at a time.
            let chunks = BLOCK_SIZE / 4;
            for i in 0..chunks {
                self.wait_int(INT_BUFFER_READ_RDY)?;
                let word = self.read32(reg::BUFFER_DATA_PORT);
                let off = i * 4;
                buf[off] = (word & 0xFF) as u8;
                buf[off + 1] = ((word >> 8) & 0xFF) as u8;
                buf[off + 2] = ((word >> 16) & 0xFF) as u8;
                buf[off + 3] = ((word >> 24) & 0xFF) as u8;
            }

            self.wait_int(INT_TRANSFER_COMPLETE)?;
            self.clear_int(INT_TRANSFER_COMPLETE);
        }
        Ok(())
    }

    /// Write one 512-byte block from `buf` at sector `lba`.
    pub fn write_block(&mut self, lba: u64, buf: &[u8; BLOCK_SIZE]) -> Result<(), ()> {
        if self.state != EmmcState::Ready {
            return Err(());
        }
        unsafe {
            self.wait_cmd_inhibit()?;
            self.write32(reg::INT_STATUS, 0xFFFF_FFFF);
            self.write16(reg::BLOCK_SIZE, BLOCK_SIZE as u16);
            self.write16(reg::BLOCK_COUNT, 1);
            self.write32(reg::ARGUMENT, self.data_arg(lba));
            // Data direction = host→card (TM_DATA_TO_HOST bit NOT set).
            self.write16(reg::TRANSFER_MODE, TM_BLK_CNT_EN);
            // CMD24 (WRITE_BLOCK): response type R1 (0x1).
            self.write16(reg::COMMAND, cmd_reg(24, 0x1, true));

            self.wait_int(INT_CMD_COMPLETE)?;
            self.clear_int(INT_CMD_COMPLETE);

            let chunks = BLOCK_SIZE / 4;
            for i in 0..chunks {
                self.wait_int(INT_BUFFER_WRITE_RDY)?;
                let off = i * 4;
                let word = (buf[off] as u32)
                    | ((buf[off + 1] as u32) << 8)
                    | ((buf[off + 2] as u32) << 16)
                    | ((buf[off + 3] as u32) << 24);
                self.write32(reg::BUFFER_DATA_PORT, word);
            }

            self.wait_int(INT_TRANSFER_COMPLETE)?;
            self.clear_int(INT_TRANSFER_COMPLETE);
        }
        Ok(())
    }

    /// Read multiple contiguous 512-byte blocks starting at sector `lba`.
    ///
    /// Uses CMD18 (READ_MULTIPLE_BLOCK) + CMD12 (STOP_TRANSMISSION) for
    /// higher throughput than repeated single-block reads.
    pub fn read_blocks(&mut self, lba: u64, blocks: &mut [[u8; BLOCK_SIZE]]) -> Result<(), ()> {
        if self.state != EmmcState::Ready || blocks.is_empty() {
            return Err(());
        }
        if blocks.len() == 1 {
            return self.read_block(lba, &mut blocks[0]);
        }
        unsafe {
            self.wait_cmd_inhibit()?;
            self.write32(reg::INT_STATUS, 0xFFFF_FFFF);
            self.write16(reg::BLOCK_SIZE, BLOCK_SIZE as u16);
            self.write16(reg::BLOCK_COUNT, blocks.len() as u16);
            self.write32(reg::ARGUMENT, self.data_arg(lba));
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
                    self.wait_int(INT_BUFFER_READ_RDY)?;
                    let word = self.read32(reg::BUFFER_DATA_PORT);
                    let off = i * 4;
                    blk[off] = (word & 0xFF) as u8;
                    blk[off + 1] = ((word >> 8) & 0xFF) as u8;
                    blk[off + 2] = ((word >> 16) & 0xFF) as u8;
                    blk[off + 3] = ((word >> 24) & 0xFF) as u8;
                }
            }

            self.wait_int(INT_TRANSFER_COMPLETE)?;
            self.clear_int(INT_TRANSFER_COMPLETE);

            // CMD12 — STOP_TRANSMISSION.
            self.send_cmd(12, 0, 0x1, false)?;
        }
        Ok(())
    }

    /// Write multiple contiguous 512-byte blocks starting at sector `lba`.
    ///
    /// Uses CMD25 (WRITE_MULTIPLE_BLOCK) + CMD12 (STOP_TRANSMISSION).
    pub fn write_blocks(&mut self, lba: u64, blocks: &[[u8; BLOCK_SIZE]]) -> Result<(), ()> {
        if self.state != EmmcState::Ready || blocks.is_empty() {
            return Err(());
        }
        if blocks.len() == 1 {
            return self.write_block(lba, &blocks[0]);
        }
        unsafe {
            self.wait_cmd_inhibit()?;
            self.write32(reg::INT_STATUS, 0xFFFF_FFFF);
            self.write16(reg::BLOCK_SIZE, BLOCK_SIZE as u16);
            self.write16(reg::BLOCK_COUNT, blocks.len() as u16);
            self.write32(reg::ARGUMENT, self.data_arg(lba));
            // Data direction = host→card; multi-block.
            self.write16(reg::TRANSFER_MODE, TM_BLK_CNT_EN | TM_MULTI_BLOCK);
            // CMD25 (WRITE_MULTIPLE_BLOCK), R1 response.
            self.write16(reg::COMMAND, cmd_reg(25, 0x1, true));

            self.wait_int(INT_CMD_COMPLETE)?;
            self.clear_int(INT_CMD_COMPLETE);

            let chunks = BLOCK_SIZE / 4;
            for blk in blocks.iter() {
                for i in 0..chunks {
                    self.wait_int(INT_BUFFER_WRITE_RDY)?;
                    let off = i * 4;
                    let word = (blk[off] as u32)
                        | ((blk[off + 1] as u32) << 8)
                        | ((blk[off + 2] as u32) << 16)
                        | ((blk[off + 3] as u32) << 24);
                    self.write32(reg::BUFFER_DATA_PORT, word);
                }
            }

            self.wait_int(INT_TRANSFER_COMPLETE)?;
            self.clear_int(INT_TRANSFER_COMPLETE);

            // CMD12 — STOP_TRANSMISSION.
            self.send_cmd(12, 0, 0x1, false)?;
        }
        Ok(())
    }

    /// Erase a range of sectors from `start_lba` to `end_lba` (inclusive).
    ///
    /// Uses CMD35 (ERASE_GROUP_START) + CMD36 (ERASE_GROUP_END) + CMD38 (ERASE).
    /// The eMMC controller decides the erase granularity; the data in the
    /// specified range becomes undefined (typically all-zeros or all-ones).
    pub fn erase(&mut self, start_lba: u64, end_lba: u64) -> Result<(), ()> {
        if self.state != EmmcState::Ready {
            return Err(());
        }
        if start_lba > end_lba {
            return Err(());
        }
        unsafe {
            // CMD35 — ERASE_GROUP_START
            self.send_cmd(35, self.data_arg(start_lba), 0x1, false)?;
            // CMD36 — ERASE_GROUP_END
            self.send_cmd(36, self.data_arg(end_lba), 0x1, false)?;
            // CMD38 — ERASE (arg 0 = standard erase)
            self.send_cmd(38, 0, 0x1, false)?;
            // Erase can take a while — poll CMD_INHIBIT until card is ready.
            self.wait_cmd_inhibit()?;
        }
        Ok(())
    }

    /// Total usable capacity in bytes (from EXT_CSD SEC_COUNT × 512).
    pub fn capacity_bytes(&self) -> u64 {
        self.block_count * BLOCK_SIZE as u64
    }
}

/// Construct the default device handle using the RK3588S eMMC base.
#[cfg(feature = "blk-emmc")]
pub fn default_device() -> EmmcDevice {
    EmmcDevice::new(memory::RK3588S_EMMC_BASE)
}
