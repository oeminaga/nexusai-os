/// MIPI DSI TX display output driver — Synopsys DW MIPI-DSI Host
///
/// Supports 4-Lane MIPI DSI output on the RK3588 for driving external
/// LCD panels, VR headsets, and high-resolution displays.
///
/// The RK3588 has two independent MIPI DSI controllers (DSI0 and DSI1)
/// that can be combined for dual-channel DSI (up to 8K output).  Each
/// controller uses the Synopsys DesignWare MIPI-DSI Host IP.
///
/// Display path:
///   VOP2 → DSI encoder → D-PHY TX → MIPI DSI panel
///
/// The D-PHY TX uses the combo PHY at RK3588_DPHY_TXRX2_BASE (0xFD84_0000)
/// which is shared with MIPI CSI RX (only one can be active at a time on
/// that PHY).
///
/// Source: Rockchip RK3588 TRM §16.2 — MIPI DSI Controller
///         Synopsys DW MIPI-DSI Host Programmer's Guide
use crate::kernel::memory;

pub const ENABLED: bool = memory::ENABLE_MIPI_DSI;

// ---------------------------------------------------------------------------
// Synopsys DW MIPI-DSI Host registers (offset from DSI controller base)
// Source: Synopsys DW MIPI-DSI Host Controller Programmer's Guide
// ---------------------------------------------------------------------------
mod dsi_reg {
    /// DSI Host Version register (read-only).
    pub const VERSION: usize = 0x000;
    /// DSI Host Power-Up register.
    pub const PWR_UP: usize = 0x004;
    /// Clock and lane configuration.
    pub const CLKMGR_CFG: usize = 0x008;
    /// DPI interface polarity and color mode.
    pub const DPI_VCID: usize = 0x00C;
    /// DPI color coding.
    pub const DPI_COLOR_CODING: usize = 0x010;
    /// DPI signal polarity.
    pub const DPI_CFG_POL: usize = 0x014;
    /// Low-power timing for transitions.
    pub const DPI_LP_CMD_TIM: usize = 0x018;
    /// Packet handler configuration.
    pub const PCKHDL_CFG: usize = 0x02C;
    /// Generic interface VCID.
    pub const GEN_VCID: usize = 0x030;
    /// Video mode configuration.
    pub const VID_MODE_CFG: usize = 0x038;
    /// Video packet size (pixels per line).
    pub const VID_PKT_SIZE: usize = 0x03C;
    /// Number of chunks per line.
    pub const VID_NUM_CHUNKS: usize = 0x040;
    /// NULL packet size between chunks.
    pub const VID_NULL_SIZE: usize = 0x044;
    /// Video HSA timing.
    pub const VID_HSA_TIME: usize = 0x048;
    /// Video HBP timing.
    pub const VID_HBP_TIME: usize = 0x04C;
    /// Video line (horizontal total).
    pub const VID_HLINE_TIME: usize = 0x050;
    /// Video VSA timing.
    pub const VID_VSA_LINES: usize = 0x054;
    /// Video VBP timing.
    pub const VID_VBP_LINES: usize = 0x058;
    /// Video VFP timing.
    pub const VID_VFP_LINES: usize = 0x05C;
    /// Video VACTIVE lines.
    pub const VID_VACTIVE_LINES: usize = 0x060;
    /// Command mode configuration.
    pub const CMD_MODE_CFG: usize = 0x068;
    /// Generic header config (for sending DSI commands).
    pub const GEN_HDR: usize = 0x06C;
    /// Generic payload (for sending DSI data).
    pub const GEN_PLD_DATA: usize = 0x070;
    /// Command packet status.
    pub const CMD_PKT_STATUS: usize = 0x074;
    /// Timeout counter.
    pub const TO_CNT_CFG: usize = 0x078;
    /// High-speed read timeout.
    pub const HS_RD_TO_CNT: usize = 0x07C;
    /// Low-power read timeout.
    pub const LP_RD_TO_CNT: usize = 0x080;
    /// High-speed write timeout.
    pub const HS_WR_TO_CNT: usize = 0x084;
    /// Low-power write timeout.
    pub const LP_WR_TO_CNT: usize = 0x088;
    /// PHY control register.
    pub const PHY_RSTZ: usize = 0x0A0;
    /// PHY interface configuration.
    pub const PHY_IF_CFG: usize = 0x0A4;
    /// PHY ULPS control.
    pub const PHY_ULPS_CTRL: usize = 0x0A8;
    /// PHY TX triggers.
    pub const PHY_TX_TRIGGERS: usize = 0x0AC;
    /// PHY status.
    pub const PHY_STATUS: usize = 0x0B0;
    /// PHY test interface control 0.
    pub const PHY_TST_CTRL0: usize = 0x0B4;
    /// PHY test interface control 1.
    pub const PHY_TST_CTRL1: usize = 0x0B8;
    /// Interrupt status 0.
    pub const INT_ST0: usize = 0x0BC;
    /// Interrupt status 1.
    pub const INT_ST1: usize = 0x0C0;
    /// Interrupt mask 0.
    pub const INT_MSK0: usize = 0x0C4;
    /// Interrupt mask 1.
    pub const INT_MSK1: usize = 0x0C8;
    /// Mode configuration (select video mode vs. command mode).
    pub const MODE_CFG: usize = 0x034;
}

// PWR_UP bits
const PWR_UP_SHUTDOWN: u32 = 0; // Power down
const PWR_UP_POWER_UP: u32 = 1; // Power up

// MODE_CFG bits
const MODE_VIDEO: u32 = 0;
const MODE_CMD: u32 = 1;

// VID_MODE_CFG bits
const VID_MODE_BURST: u32 = 0x02; // Burst mode (most efficient)
const VID_MODE_LP_CMD_EN: u32 = 1 << 8; // LP command transfer enable
const VID_MODE_FRAME_BTA_ACK: u32 = 1 << 14; // Frame BTA ack enable

// DPI_COLOR_CODING values
const DPI_16BIT_CFG1: u32 = 0; // RGB565
const DPI_18BIT_CFG1: u32 = 3; // RGB666
const DPI_24BIT: u32 = 5; // RGB888

// PHY_RSTZ bits
const PHY_ENABLECLK: u32 = 1 << 2;
const PHY_UNRSTZ: u32 = 1 << 1;
const PHY_UNSHUTDOWNZ: u32 = 1 << 0;

// PHY_STATUS bits
const PHY_LOCK: u32 = 1 << 0;
const PHY_STOPSTATE_CLK: u32 = 1 << 2;

// CMD_PKT_STATUS bits
const CMD_PKT_GEN_CMD_EMPTY: u32 = 1 << 0;
const CMD_PKT_GEN_PLD_W_EMPTY: u32 = 1 << 2;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Identifies one of the two DSI controllers.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DsiPort {
    Dsi0,
    Dsi1,
}

/// Color format for DSI output.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DsiColorFormat {
    Rgb565,
    Rgb666,
    Rgb888,
}

/// DSI timing configuration.
#[derive(Copy, Clone, Debug)]
pub struct DsiTiming {
    pub hactive: u16,
    pub vactive: u16,
    pub hsa: u16, // Horizontal Sync Active (lane byte clocks)
    pub hbp: u16, // Horizontal Back Porch
    pub hfp: u16, // Horizontal Front Porch
    pub vsa: u16, // Vertical Sync Active (lines)
    pub vbp: u16, // Vertical Back Porch
    pub vfp: u16, // Vertical Front Porch
}

impl DsiTiming {
    /// Common 1080×1920 (portrait, typical for phone displays).
    pub const fn panel_1080p_portrait() -> Self {
        Self {
            hactive: 1080,
            vactive: 1920,
            hsa: 20,
            hbp: 30,
            hfp: 20,
            vsa: 4,
            vbp: 12,
            vfp: 10,
        }
    }

    /// Common 1920×1080 (landscape).
    pub const fn panel_1080p_landscape() -> Self {
        Self {
            hactive: 1920,
            vactive: 1080,
            hsa: 44,
            hbp: 148,
            hfp: 88,
            vsa: 5,
            vbp: 36,
            vfp: 4,
        }
    }

    /// 4K 3840×2160 (dual DSI needed for this resolution at high refresh).
    pub const fn panel_4k() -> Self {
        Self {
            hactive: 3840,
            vactive: 2160,
            hsa: 44,
            hbp: 148,
            hfp: 88,
            vsa: 5,
            vbp: 36,
            vfp: 4,
        }
    }

    /// Total horizontal period in lane byte clocks.
    pub fn hline_total(&self) -> u32 {
        self.hactive as u32 + self.hsa as u32 + self.hbp as u32 + self.hfp as u32
    }
}

/// Full DSI configuration.
#[derive(Copy, Clone, Debug)]
pub struct DsiConfig {
    pub port: DsiPort,
    pub lanes: u8, // 1–4
    pub format: DsiColorFormat,
    pub timing: DsiTiming,
}

pub struct DsiController {
    base: usize,
    dphy_base: usize,
    active: bool,
    config: DsiConfig,
}

impl DsiController {
    pub const fn new() -> Self {
        Self {
            base: 0,
            dphy_base: 0,
            active: false,
            config: DsiConfig {
                port: DsiPort::Dsi0,
                lanes: 4,
                format: DsiColorFormat::Rgb888,
                timing: DsiTiming::panel_1080p_landscape(),
            },
        }
    }

    // -- MMIO helpers --

    unsafe fn read32(&self, off: usize) -> u32 {
        ((self.base + off) as *const u32).read_volatile()
    }

    unsafe fn write32(&self, off: usize, val: u32) {
        ((self.base + off) as *mut u32).write_volatile(val);
    }

    unsafe fn dphy_read32(&self, off: usize) -> u32 {
        ((self.dphy_base + off) as *const u32).read_volatile()
    }

    unsafe fn dphy_write32(&self, off: usize, val: u32) {
        ((self.dphy_base + off) as *mut u32).write_volatile(val);
    }

    // -- Public API --

    /// Probe whether the DSI controller is present.
    pub fn probe(port: DsiPort) -> bool {
        if !ENABLED {
            return false;
        }
        let base = match port {
            DsiPort::Dsi0 => memory::RK3588_MIPI_DSI0_BASE,
            DsiPort::Dsi1 => memory::RK3588_MIPI_DSI1_BASE,
        };
        let val = unsafe { (base as *const u32).read_volatile() };
        val != 0 && val != 0xFFFF_FFFF
    }

    /// Initialise the DSI controller and D-PHY for video-mode output.
    ///
    /// Sequence:
    ///   1. Power down DSI controller
    ///   2. Configure D-PHY TX (lane count, data rate)
    ///   3. Wait for PHY lock
    ///   4. Configure video timing
    ///   5. Set video mode
    ///   6. Power up DSI controller
    pub fn init(&mut self, cfg: DsiConfig) -> Result<(), ()> {
        if !ENABLED {
            return Err(());
        }
        self.config = cfg;
        self.base = match cfg.port {
            DsiPort::Dsi0 => memory::RK3588_MIPI_DSI0_BASE,
            DsiPort::Dsi1 => memory::RK3588_MIPI_DSI1_BASE,
        };
        self.dphy_base = memory::RK3588_DPHY_TXRX2_BASE;

        unsafe {
            // ── Step 1: Power down ──────────────────────────────────────
            self.write32(dsi_reg::PWR_UP, PWR_UP_SHUTDOWN);

            // ── Step 2: Configure D-PHY ─────────────────────────────────
            // Assert PHY reset
            self.write32(dsi_reg::PHY_RSTZ, 0);
            // Set number of lanes (0-based: 0=1 lane, 3=4 lanes)
            self.write32(dsi_reg::PHY_IF_CFG, (cfg.lanes as u32 - 1) & 0x3);
            // Release PHY from reset
            self.write32(
                dsi_reg::PHY_RSTZ,
                PHY_UNSHUTDOWNZ | PHY_UNRSTZ | PHY_ENABLECLK,
            );

            // ── Step 3: Wait for PHY lock ───────────────────────────────
            let mut locked = false;
            for _ in 0..100_000 {
                if self.read32(dsi_reg::PHY_STATUS) & PHY_LOCK != 0 {
                    locked = true;
                    break;
                }
                core::hint::spin_loop();
            }
            if !locked {
                return Err(());
            }

            // ── Step 4: Configure video timing ──────────────────────────
            let t = &cfg.timing;

            // Color coding
            let color_code = match cfg.format {
                DsiColorFormat::Rgb565 => DPI_16BIT_CFG1,
                DsiColorFormat::Rgb666 => DPI_18BIT_CFG1,
                DsiColorFormat::Rgb888 => DPI_24BIT,
            };
            self.write32(dsi_reg::DPI_COLOR_CODING, color_code);

            // Virtual channel ID = 0
            self.write32(dsi_reg::DPI_VCID, 0);

            // DPI signal polarity (all active low)
            self.write32(dsi_reg::DPI_CFG_POL, 0);

            // Video packet size = hactive pixels
            self.write32(dsi_reg::VID_PKT_SIZE, t.hactive as u32);
            self.write32(dsi_reg::VID_NUM_CHUNKS, 0);
            self.write32(dsi_reg::VID_NULL_SIZE, 0);

            // Horizontal timing (in lane byte clocks)
            self.write32(dsi_reg::VID_HSA_TIME, t.hsa as u32);
            self.write32(dsi_reg::VID_HBP_TIME, t.hbp as u32);
            self.write32(dsi_reg::VID_HLINE_TIME, t.hline_total());

            // Vertical timing (in lines)
            self.write32(dsi_reg::VID_VSA_LINES, t.vsa as u32);
            self.write32(dsi_reg::VID_VBP_LINES, t.vbp as u32);
            self.write32(dsi_reg::VID_VFP_LINES, t.vfp as u32);
            self.write32(dsi_reg::VID_VACTIVE_LINES, t.vactive as u32);

            // ── Step 5: Set video mode ──────────────────────────────────
            self.write32(
                dsi_reg::VID_MODE_CFG,
                VID_MODE_BURST | VID_MODE_LP_CMD_EN | VID_MODE_FRAME_BTA_ACK,
            );
            self.write32(dsi_reg::MODE_CFG, MODE_VIDEO);

            // ── Step 6: Power up ────────────────────────────────────────
            self.write32(dsi_reg::PWR_UP, PWR_UP_POWER_UP);
        }

        self.active = true;
        Ok(())
    }

    /// Send a DSI command in LP (Low Power) mode.
    ///
    /// Used for panel init sequences (e.g., DCS commands: sleep out, display on).
    pub fn send_dcs_cmd(&self, cmd: u8, data: &[u8]) -> Result<(), ()> {
        if !self.active {
            return Err(());
        }
        unsafe {
            // Wait for command FIFO to be empty
            let mut n = 0u32;
            while self.read32(dsi_reg::CMD_PKT_STATUS) & CMD_PKT_GEN_CMD_EMPTY == 0 {
                n += 1;
                if n > 100_000 {
                    return Err(());
                }
                core::hint::spin_loop();
            }

            if data.is_empty() {
                // Short write (DCS Short Write, no parameter)
                let hdr = (cmd as u32) | (0x05 << 8); // DT=0x05: DCS Short Write
                self.write32(dsi_reg::GEN_HDR, hdr);
            } else if data.len() == 1 {
                // Short write with 1 parameter
                let hdr = (cmd as u32) | ((data[0] as u32) << 8) | (0x15 << 16);
                self.write32(dsi_reg::GEN_HDR, hdr);
            } else {
                // Long write — push payload first
                // Pack bytes into 32-bit words
                let mut offset = 0;
                // First word includes the DCS command byte
                let first_word = cmd as u32
                    | if offset < data.len() {
                        (data[offset] as u32) << 8
                    } else {
                        0
                    }
                    | if offset + 1 < data.len() {
                        (data[offset + 1] as u32) << 16
                    } else {
                        0
                    }
                    | if offset + 2 < data.len() {
                        (data[offset + 2] as u32) << 24
                    } else {
                        0
                    };
                self.write32(dsi_reg::GEN_PLD_DATA, first_word);
                offset += 3;

                while offset < data.len() {
                    n = 0;
                    while self.read32(dsi_reg::CMD_PKT_STATUS) & CMD_PKT_GEN_PLD_W_EMPTY == 0 {
                        n += 1;
                        if n > 100_000 {
                            return Err(());
                        }
                        core::hint::spin_loop();
                    }
                    let word = (data[offset] as u32)
                        | if offset + 1 < data.len() {
                            (data[offset + 1] as u32) << 8
                        } else {
                            0
                        }
                        | if offset + 2 < data.len() {
                            (data[offset + 2] as u32) << 16
                        } else {
                            0
                        }
                        | if offset + 3 < data.len() {
                            (data[offset + 3] as u32) << 24
                        } else {
                            0
                        };
                    self.write32(dsi_reg::GEN_PLD_DATA, word);
                    offset += 4;
                }

                // Send long write header: DT=0x39 (DCS Long Write), WC = 1 + data.len()
                let wc = 1 + data.len() as u32;
                let hdr = 0x39 | ((wc & 0xFF) << 8) | (((wc >> 8) & 0xFF) << 16);
                self.write32(dsi_reg::GEN_HDR, hdr);
            }
        }
        Ok(())
    }

    /// Run a standard panel power-on init sequence.
    ///
    /// Sends DCS Sleep Out (0x11) + Display On (0x29) with appropriate delays.
    pub fn panel_power_on(&self) -> Result<(), ()> {
        // DCS Sleep Out
        self.send_dcs_cmd(0x11, &[])?;
        for _ in 0..500_000 {
            core::hint::spin_loop();
        } // ~120ms delay

        // DCS Display On
        self.send_dcs_cmd(0x29, &[])?;
        for _ in 0..100_000 {
            core::hint::spin_loop();
        }

        Ok(())
    }

    /// Power down the DSI controller and D-PHY.
    pub fn shutdown(&mut self) {
        if !self.active {
            return;
        }
        unsafe {
            self.write32(dsi_reg::PWR_UP, PWR_UP_SHUTDOWN);
            self.write32(dsi_reg::PHY_RSTZ, 0);
        }
        self.active = false;
    }

    /// Whether the controller is currently active.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Current configuration.
    pub fn config(&self) -> &DsiConfig {
        &self.config
    }
}

// ---------------------------------------------------------------------------
// Global state — two DSI controllers
// ---------------------------------------------------------------------------
static mut DSI_CONTROLLERS: [DsiController; 2] = [DsiController::new(), DsiController::new()];

/// Get a mutable reference to a DSI controller.
pub fn controller(port: DsiPort) -> &'static mut DsiController {
    let idx = match port {
        DsiPort::Dsi0 => 0,
        DsiPort::Dsi1 => 1,
    };
    unsafe { &mut DSI_CONTROLLERS[idx] }
}
