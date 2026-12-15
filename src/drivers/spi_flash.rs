/// SPI NOR Flash ROM — 16 MB (W25Q128 / GD25Q128 / MX25L128)
///
/// Connected to the RK3588S SPI0 master controller at `RK3588S_SPI0_BASE`.
/// This device holds the boot firmware image, secure-enclave payload, and
/// immutable configuration data.  It is write-protected in production; the
/// driver exposes read-only access for normal operation, and an explicit
/// erase + program path that requires the write-enable handshake.
///
/// SPI controller: DesignWare APB SPI (DW_apb_ssi) as used in RK3588.
/// Flash command set: JEDEC-compatible (W25Q / GD25Q / MX25L compatible).
///
/// Only enabled when the `blk-spi-flash` Cargo feature is set.
use crate::kernel::memory;

pub const ENABLED: bool = memory::ENABLE_SPI_FLASH;

/// Total capacity: 16 MiB = 128 Mbit.
pub const FLASH_SIZE_BYTES: usize = 16 * 1024 * 1024;
/// Sector erase granularity: 4 KiB.
pub const ERASE_SECTOR_SIZE: usize = 4 * 1024;
/// Page-program granularity: 256 bytes.
pub const PAGE_SIZE: usize = 256;

// ---------------------------------------------------------------------------
// JEDEC IDs (Manufacturer | MemType | Capacity — 3 bytes packed as u32)
// ---------------------------------------------------------------------------
const JEDEC_WINBOND_W25Q128: u32 = 0x00EF4018; // W25Q128JV
const JEDEC_GIGADEVICE_Q128: u32 = 0x00C84018; // GD25Q128
const JEDEC_MACRONIX_MX25L128: u32 = 0x00C22018; // MX25L12835

// ---------------------------------------------------------------------------
// W25Q-compatible SPI NOR command bytes
// ---------------------------------------------------------------------------
mod cmd {
    pub const JEDEC_ID: u8 = 0x9F; // Read JEDEC ID
    pub const READ_DATA: u8 = 0x03; // Read Data (up to 33 MHz)
    pub const FAST_READ: u8 = 0x0B; // Fast Read (needs 8 dummy clocks)
    pub const QUAD_READ: u8 = 0x6B; // Quad Output Read (1-1-4)
    pub const QUAD_IO_READ: u8 = 0xEB; // Quad I/O Read (1-4-4)
    pub const READ_STATUS1: u8 = 0x05; // Read Status Register 1
    pub const READ_STATUS2: u8 = 0x35; // Read Status Register 2
    pub const WRITE_STATUS2: u8 = 0x31; // Write Status Register 2
    pub const WRITE_ENABLE: u8 = 0x06; // Write Enable
    pub const WRITE_DISABLE: u8 = 0x04; // Write Disable
    pub const PAGE_PROGRAM: u8 = 0x02; // Page Program (256 B)
    pub const SECTOR_ERASE: u8 = 0x20; // Sector Erase (4 KiB)
    pub const BLOCK_ERASE32: u8 = 0x52; // Block Erase (32 KiB)
    pub const BLOCK_ERASE64: u8 = 0xD8; // Block Erase (64 KiB)
    pub const CHIP_ERASE: u8 = 0xC7; // Chip Erase
    pub const RELEASE_PD: u8 = 0xAB; // Release Power-Down
    pub const ENABLE_RESET: u8 = 0x66; // Enable Reset
    pub const RESET_DEVICE: u8 = 0x99; // Reset Device
}

// Status Register 1 bits
const SR1_BUSY: u8 = 1 << 0; // Write-in-progress
const SR1_WEL: u8 = 1 << 1; // Write-enable latch

// ---------------------------------------------------------------------------
// DesignWare APB SPI controller register offsets (RK3588 SPI0)
// Source: DesignWare DW_apb_ssi Databook, 3.23a; RK3588 TRM §SPI
// ---------------------------------------------------------------------------
mod spi_reg {
    pub const CTRLR0: usize = 0x0000; // Control Register 0
    pub const CTRLR1: usize = 0x0004; // Control Register 1 (NDF frames)
    pub const SSIENR: usize = 0x0008; // SSI Enable
    pub const SER: usize = 0x0010; // Slave Enable (CS assert, bit 0 = CS0)
    pub const BAUDR: usize = 0x0014; // Baud Rate = ssi_clk / BAUDR
    pub const TXFLR: usize = 0x0020; // TX FIFO Level
    pub const RXFLR: usize = 0x0024; // RX FIFO Level
    pub const SR: usize = 0x0028; // Status Register
    pub const DR0: usize = 0x0060; // Data Register / FIFO entry 0
}

// SR bits
const SPI_SR_BUSY: u32 = 1 << 0; // SSI busy flag (serialiser active)
const SPI_SR_TFNF: u32 = 1 << 1; // TX FIFO not full
const SPI_SR_RFNE: u32 = 1 << 3; // RX FIFO not empty

// CTRLR0 mode bits for Standard / Dual / Quad SPI
const CTRLR0_SPI_FRF_STD: u32 = 0b00 << 21; // Standard SPI
const CTRLR0_SPI_FRF_DUAL: u32 = 0b01 << 21; // Dual SPI
const CTRLR0_SPI_FRF_QUAD: u32 = 0b10 << 21; // Quad SPI
const CTRLR0_TMOD_RX: u32 = 0b10 << 8; // Transfer mode: receive only
const CTRLR0_DFS_8: u32 = 7; // Data frame size: 8-bit

// Status Register 2 bits
const SR2_QE: u8 = 1 << 1; // Quad Enable bit

// ---------------------------------------------------------------------------
// Driver
// ---------------------------------------------------------------------------

pub struct SpiFlashDevice {
    spi_base: usize,
    jedec_id: u32,
}

impl SpiFlashDevice {
    pub const fn new(spi_base: usize) -> Self {
        Self {
            spi_base,
            jedec_id: 0,
        }
    }

    // -- Low-level MMIO helpers --

    #[inline(always)]
    unsafe fn read32(&self, off: usize) -> u32 {
        ((self.spi_base + off) as *const u32).read_volatile()
    }

    #[inline(always)]
    unsafe fn write32(&self, off: usize, val: u32) {
        ((self.spi_base + off) as *mut u32).write_volatile(val);
    }

    unsafe fn spi_enable(&self) {
        self.write32(spi_reg::SSIENR, 1);
    }
    unsafe fn spi_disable(&self) {
        self.write32(spi_reg::SSIENR, 0);
    }
    unsafe fn cs_assert(&self) {
        self.write32(spi_reg::SER, 1);
    }
    unsafe fn cs_deassert(&self) {
        self.write32(spi_reg::SER, 0);
    }

    unsafe fn wait_not_busy(&self) {
        let mut n = 0usize;
        while self.read32(spi_reg::SR) & SPI_SR_BUSY != 0 {
            n += 1;
            if n > 1_000_000 {
                break;
            }
            core::hint::spin_loop();
        }
    }

    /// Full-duplex transfer of one byte: write `tx`, return received byte.
    unsafe fn xfer(&self, tx: u8) -> u8 {
        while self.read32(spi_reg::SR) & SPI_SR_TFNF == 0 {
            core::hint::spin_loop();
        }
        self.write32(spi_reg::DR0, tx as u32);
        while self.read32(spi_reg::SR) & SPI_SR_RFNE == 0 {
            core::hint::spin_loop();
        }
        (self.read32(spi_reg::DR0) & 0xFF) as u8
    }

    // -- Flash-level helpers --

    unsafe fn read_status1(&mut self) -> u8 {
        self.spi_enable();
        self.cs_assert();
        self.xfer(cmd::READ_STATUS1);
        let sr = self.xfer(0xFF);
        self.cs_deassert();
        self.spi_disable();
        sr
    }

    /// Poll until the flash WIP (write-in-progress) bit clears.
    unsafe fn wait_flash_ready(&mut self) {
        let mut n = 0usize;
        loop {
            if self.read_status1() & SR1_BUSY == 0 {
                break;
            }
            n += 1;
            if n > 10_000_000 {
                break;
            } // safety timeout
            core::hint::spin_loop();
        }
    }

    unsafe fn write_enable(&mut self) {
        self.spi_enable();
        self.cs_assert();
        self.xfer(cmd::WRITE_ENABLE);
        self.cs_deassert();
        self.spi_disable();
    }

    // -- Public API --

    /// Read the 3-byte JEDEC ID and return `true` for recognised 16 MB parts.
    pub fn probe(&mut self) -> bool {
        if !ENABLED || self.spi_base == 0 {
            return false;
        }
        unsafe {
            // Release from power-down before attempting JEDEC read.
            self.spi_enable();
            self.cs_assert();
            self.xfer(cmd::RELEASE_PD);
            self.cs_deassert();
            self.spi_disable();
            self.wait_not_busy();

            self.spi_enable();
            self.cs_assert();
            self.xfer(cmd::JEDEC_ID);
            let mfr = self.xfer(0xFF) as u32;
            let mtyp = self.xfer(0xFF) as u32;
            let cap = self.xfer(0xFF) as u32;
            self.cs_deassert();
            self.wait_not_busy();
            self.spi_disable();

            self.jedec_id = (mfr << 16) | (mtyp << 8) | cap;
        }
        matches!(
            self.jedec_id,
            JEDEC_WINBOND_W25Q128 | JEDEC_GIGADEVICE_Q128 | JEDEC_MACRONIX_MX25L128
        )
    }

    /// 3-byte JEDEC ID read during `probe()`.
    pub fn jedec_id(&self) -> u32 {
        self.jedec_id
    }

    /// Total capacity (always 16 MiB for the supported parts).
    pub fn capacity_bytes(&self) -> usize {
        FLASH_SIZE_BYTES
    }

    /// Read `buf.len()` bytes starting at byte address `addr`.
    pub fn read_bytes(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        if !ENABLED {
            return Err(());
        }
        if addr as usize + buf.len() > FLASH_SIZE_BYTES {
            return Err(());
        }
        unsafe {
            self.spi_enable();
            self.cs_assert();
            self.xfer(cmd::READ_DATA);
            self.xfer(((addr >> 16) & 0xFF) as u8); // A23:16
            self.xfer(((addr >> 8) & 0xFF) as u8); // A15:8
            self.xfer((addr & 0xFF) as u8); // A7:0
            for byte in buf.iter_mut() {
                *byte = self.xfer(0xFF);
            }
            self.cs_deassert();
            self.wait_not_busy();
            self.spi_disable();
        }
        Ok(())
    }

    /// Erase one 4 KiB sector at `addr` (must be 4 KiB-aligned).
    ///
    /// The sector is erased to all-ones (0xFF) before `write_page()` will
    /// have any effect.
    pub fn erase_sector(&mut self, addr: u32) -> Result<(), ()> {
        if !ENABLED {
            return Err(());
        }
        if addr & (ERASE_SECTOR_SIZE as u32 - 1) != 0 {
            return Err(());
        }
        if addr as usize >= FLASH_SIZE_BYTES {
            return Err(());
        }
        unsafe {
            self.write_enable();
            self.spi_enable();
            self.cs_assert();
            self.xfer(cmd::SECTOR_ERASE);
            self.xfer(((addr >> 16) & 0xFF) as u8);
            self.xfer(((addr >> 8) & 0xFF) as u8);
            self.xfer((addr & 0xFF) as u8);
            self.cs_deassert();
            self.spi_disable();
            self.wait_flash_ready();
        }
        Ok(())
    }

    /// Program one 256-byte page at `addr` (must be page-aligned).
    ///
    /// **Caller must erase the enclosing sector before programming.**
    pub fn write_page(&mut self, addr: u32, data: &[u8; PAGE_SIZE]) -> Result<(), ()> {
        if !ENABLED {
            return Err(());
        }
        if addr & (PAGE_SIZE as u32 - 1) != 0 {
            return Err(());
        }
        if addr as usize + PAGE_SIZE > FLASH_SIZE_BYTES {
            return Err(());
        }
        unsafe {
            self.write_enable();
            self.spi_enable();
            self.cs_assert();
            self.xfer(cmd::PAGE_PROGRAM);
            self.xfer(((addr >> 16) & 0xFF) as u8);
            self.xfer(((addr >> 8) & 0xFF) as u8);
            self.xfer((addr & 0xFF) as u8);
            for &byte in data.iter() {
                self.xfer(byte);
            }
            self.cs_deassert();
            self.spi_disable();
            self.wait_flash_ready();
        }
        Ok(())
    }

    /// Erase a 32 KiB block at `addr` (must be 32 KiB-aligned).
    pub fn erase_block_32k(&mut self, addr: u32) -> Result<(), ()> {
        if !ENABLED {
            return Err(());
        }
        if addr & (32 * 1024 - 1) != 0 {
            return Err(());
        }
        if addr as usize >= FLASH_SIZE_BYTES {
            return Err(());
        }
        unsafe {
            self.write_enable();
            self.spi_enable();
            self.cs_assert();
            self.xfer(cmd::BLOCK_ERASE32);
            self.xfer(((addr >> 16) & 0xFF) as u8);
            self.xfer(((addr >> 8) & 0xFF) as u8);
            self.xfer((addr & 0xFF) as u8);
            self.cs_deassert();
            self.spi_disable();
            self.wait_flash_ready();
        }
        Ok(())
    }

    /// Erase a 64 KiB block at `addr` (must be 64 KiB-aligned).
    pub fn erase_block_64k(&mut self, addr: u32) -> Result<(), ()> {
        if !ENABLED {
            return Err(());
        }
        if addr & (64 * 1024 - 1) != 0 {
            return Err(());
        }
        if addr as usize >= FLASH_SIZE_BYTES {
            return Err(());
        }
        unsafe {
            self.write_enable();
            self.spi_enable();
            self.cs_assert();
            self.xfer(cmd::BLOCK_ERASE64);
            self.xfer(((addr >> 16) & 0xFF) as u8);
            self.xfer(((addr >> 8) & 0xFF) as u8);
            self.xfer((addr & 0xFF) as u8);
            self.cs_deassert();
            self.spi_disable();
            self.wait_flash_ready();
        }
        Ok(())
    }

    /// Erase the entire chip (all 16 MiB → 0xFF).
    ///
    /// **WARNING**: This operation is irreversible and can take 40–200 seconds
    /// depending on the flash part.  Only use for firmware re-flashing.
    pub fn chip_erase(&mut self) -> Result<(), ()> {
        if !ENABLED {
            return Err(());
        }
        unsafe {
            self.write_enable();
            self.spi_enable();
            self.cs_assert();
            self.xfer(cmd::CHIP_ERASE);
            self.cs_deassert();
            self.spi_disable();
            self.wait_flash_ready();
        }
        Ok(())
    }

    /// Fast Read using command 0x0B (8 dummy clocks after address).
    ///
    /// Supports higher SPI clock frequencies than standard `read_bytes()`.
    pub fn fast_read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        if !ENABLED {
            return Err(());
        }
        if addr as usize + buf.len() > FLASH_SIZE_BYTES {
            return Err(());
        }
        unsafe {
            self.spi_enable();
            self.cs_assert();
            self.xfer(cmd::FAST_READ);
            self.xfer(((addr >> 16) & 0xFF) as u8);
            self.xfer(((addr >> 8) & 0xFF) as u8);
            self.xfer((addr & 0xFF) as u8);
            self.xfer(0xFF); // 8 dummy clocks
            for byte in buf.iter_mut() {
                *byte = self.xfer(0xFF);
            }
            self.cs_deassert();
            self.wait_not_busy();
            self.spi_disable();
        }
        Ok(())
    }

    /// Enable Quad SPI (QE bit) in Status Register 2.
    ///
    /// Once enabled, the flash IO2/IO3 pins become data lines instead of
    /// /WP and /HOLD.  Required before `quad_read()` will work.
    /// Returns `true` if the QE bit was successfully set.
    pub fn quad_enable(&mut self) -> bool {
        if !ENABLED {
            return false;
        }
        unsafe {
            // Read current SR2
            self.spi_enable();
            self.cs_assert();
            self.xfer(cmd::READ_STATUS2);
            let sr2 = self.xfer(0xFF);
            self.cs_deassert();
            self.spi_disable();

            if sr2 & SR2_QE != 0 {
                return true; // Already enabled
            }

            // Write SR2 with QE bit set
            self.write_enable();
            self.spi_enable();
            self.cs_assert();
            self.xfer(cmd::WRITE_STATUS2);
            self.xfer(sr2 | SR2_QE);
            self.cs_deassert();
            self.spi_disable();
            self.wait_flash_ready();

            // Verify
            self.spi_enable();
            self.cs_assert();
            self.xfer(cmd::READ_STATUS2);
            let sr2_check = self.xfer(0xFF);
            self.cs_deassert();
            self.spi_disable();

            sr2_check & SR2_QE != 0
        }
    }

    /// Quad Output Read (command 0x6B, 1-1-4 mode).
    ///
    /// Address is sent on a single SPI line; data comes back on 4 lines
    /// simultaneously, giving ~4× throughput.  `quad_enable()` must have
    /// been called first.
    pub fn quad_read(&mut self, addr: u32, buf: &mut [u8]) -> Result<(), ()> {
        if !ENABLED {
            return Err(());
        }
        if addr as usize + buf.len() > FLASH_SIZE_BYTES {
            return Err(());
        }
        unsafe {
            // Configure DW SPI controller for Quad mode receive
            self.spi_disable();
            let orig_ctrl0 = self.read32(spi_reg::CTRLR0);
            // Set quad frame format + receive-only + 8-bit frames
            self.write32(
                spi_reg::CTRLR0,
                CTRLR0_SPI_FRF_QUAD | CTRLR0_TMOD_RX | CTRLR0_DFS_8,
            );
            // Number of data frames to receive
            self.write32(spi_reg::CTRLR1, buf.len().saturating_sub(1) as u32);

            self.spi_enable();
            self.cs_assert();
            // Send command + address in standard mode (the DW IP handles the
            // transition to quad for the data phase).
            self.xfer(cmd::QUAD_READ);
            self.xfer(((addr >> 16) & 0xFF) as u8);
            self.xfer(((addr >> 8) & 0xFF) as u8);
            self.xfer((addr & 0xFF) as u8);
            self.xfer(0xFF); // 8 dummy clocks

            // Read data (arrives on 4 lines, aggregated by DW SPI IP).
            for byte in buf.iter_mut() {
                *byte = self.xfer(0xFF);
            }
            self.cs_deassert();
            self.wait_not_busy();
            self.spi_disable();

            // Restore original CTRLR0 for subsequent standard-mode operations
            self.write32(spi_reg::CTRLR0, orig_ctrl0);
        }
        Ok(())
    }

    /// Issue a software reset (Enable Reset + Reset Device).
    ///
    /// The flash returns to its power-on default state.  Any in-progress
    /// erase/program is aborted.
    pub fn reset(&mut self) {
        if !ENABLED {
            return;
        }
        unsafe {
            self.spi_enable();
            self.cs_assert();
            self.xfer(cmd::ENABLE_RESET);
            self.cs_deassert();
            // tRST requires a chip-select toggle between the two commands
            self.cs_assert();
            self.xfer(cmd::RESET_DEVICE);
            self.cs_deassert();
            self.spi_disable();
            // Wait for reset to complete (~30 µs typical)
            for _ in 0..100_000 {
                core::hint::spin_loop();
            }
        }
    }
}

/// Construct the default device handle using the RK3588S SPI0 base.
#[cfg(feature = "blk-spi-flash")]
pub fn default_device() -> SpiFlashDevice {
    SpiFlashDevice::new(memory::RK3588S_SPI0_BASE)
}
