// RK3588 MIPI CSI-2 + D-PHY driver
//
// Implements dual 4-lane MIPI CSI-2 camera input with D-PHY receiver
// configuration for the Rockchip RK3588 SoC.
//
// Hardware overview (from the spec sheet):
//   - 2× MIPI CSI 4-Lane (CSI-2 Host 0 and Host 1)
//   - 1× MIPI D-PHY RX 4-Lane (combo PHY shared with DSI TX)
//   - Each CSI port has its own D-PHY RX and feeds into RKISP
//   - Supports up to 48MP ISP with HDR & 3DNR
//
// Register sources:
//   Rockchip RK3588 TRM §16 — MIPI CSI-2 Host
//   Rockchip RK3588 TRM §15 — MIPI D-PHY
//   Rockchip RK3588 TRM §17 — RKISP (Image Signal Processor)
//
// D-PHY lane configuration:
//   Each D-PHY RX block has 1 clock lane + up to 4 data lanes.
//   Data rate per lane: 80 Mbps – 2.5 Gbps (D-PHY 1.2).
//   Total bandwidth (4-lane): up to 10 Gbps → sufficient for 4K@60 RAW10.

use crate::kernel::memory;

// ---------------------------------------------------------------------------
// MIPI CSI-2 Host controller registers (per-port)
// ---------------------------------------------------------------------------

/// CSI-2 Host register offsets (relative to CSI2_HOST base).
///
/// Source: Synopsys DWC MIPI CSI-2 Host Controller — register map.
/// The RK3588 uses a Synopsys DesignWare CSI-2 Host IP core.
mod csi2_regs {
    /// Version register — reads IP core version (e.g. 0x3133_302A).
    pub const VERSION: usize = 0x00;
    /// Number of active data lanes (0-based: 0=1 lane, 3=4 lanes).
    pub const N_LANES: usize = 0x04;
    /// CSI-2 host controller reset (write 0 to assert, 1 to deassert).
    pub const CSI2_RESETN: usize = 0x08;
    /// Interrupt status register.
    pub const INT_ST_MAIN: usize = 0x0C;
    /// PHY shutdown control (bit 0: 0=power-down, 1=power-up).
    pub const PHY_SHUTDOWNZ: usize = 0x40;
    /// PHY reset control (bit 0: 0=reset, 1=release).
    pub const PHY_RSTZ: usize = 0x44;
    /// PHY RX status (bit 0: clock lane in HS mode, [4:1] data lane HS).
    pub const PHY_RX: usize = 0x48;
    /// PHY stop state status (bit 0: clock stopped, [4:1] data stopped).
    pub const PHY_STOPSTATE: usize = 0x4C;
    /// PHY test control 0 (test interface clock + clear).
    pub const PHY_TST_CTRL0: usize = 0x50;
    /// PHY test control 1 (test interface data in/out + enable).
    pub const PHY_TST_CTRL1: usize = 0x54;
    /// Virtual channel extension (CSI-2 v2).
    pub const VC_EXTENSION: usize = 0x80;
    /// Image Data Type / Virtual Channel ID settings.
    pub const DATA_IDS_1: usize = 0x18;
    /// Data type for received packets.
    pub const DATA_IDS_2: usize = 0x1C;
}

// ---------------------------------------------------------------------------
// MIPI D-PHY RX registers (per-PHY block)
// ---------------------------------------------------------------------------

/// D-PHY register offsets (relative to DPHY_RX base).
///
/// Source: Rockchip RK3588 TRM §15.4 — MIPI D-PHY register map.
mod dphy_regs {
    /// D-PHY power-up control.
    pub const CTRL: usize = 0x00;
    /// Clock lane configuration (HS settle time, term-enable).
    pub const CLK_LANE_CFG: usize = 0x04;
    /// Data lane 0 configuration.
    pub const DATA0_CFG: usize = 0x08;
    /// Data lane 1 configuration.
    pub const DATA1_CFG: usize = 0x0C;
    /// Data lane 2 configuration.
    pub const DATA2_CFG: usize = 0x10;
    /// Data lane 3 configuration.
    pub const DATA3_CFG: usize = 0x14;
    /// PHY global status (calibration / lock / error flags).
    pub const PHY_STATUS: usize = 0x18;
    /// Error and stop-state indicators for all lanes.
    pub const LANE_STATUS: usize = 0x1C;
    /// HS settle time programming for data lanes.
    pub const HS_SETTLE: usize = 0x20;
}

/// D-PHY CTRL register bits.
const DPHY_CTRL_ENABLE: u32 = 1 << 0;
const DPHY_CTRL_CLK_CONT: u32 = 1 << 1; // Continuous clock mode
const DPHY_CTRL_LANES_MASK: u32 = 0x3 << 4; // [5:4] lane count: 0=1,1=2,2=3,3=4

/// PHY_STATUS bits.
const DPHY_STATUS_LOCKED: u32 = 1 << 0;
const DPHY_STATUS_CLK_HS: u32 = 1 << 1;
const DPHY_STATUS_CALIBRATED: u32 = 1 << 4;

// ---------------------------------------------------------------------------
// RKISP registers (per-ISP)
// ---------------------------------------------------------------------------

/// RKISP register offsets (relative to ISP base).
///
/// Source: Rockchip RK3588 TRM §17 — RKISP register map.
mod isp_regs {
    /// ISP identification / version register.
    pub const ID: usize = 0x0000;
    /// ISP global control register.
    pub const CTRL: usize = 0x0004;
    /// ISP status register (frame ready, error flags).
    pub const STATUS: usize = 0x0008;
    /// ISP input acquisition mode and format.
    pub const ACQ_PROP: usize = 0x0010;
    /// Horizontal offset of active image area (start column).
    pub const ACQ_H_OFFS: usize = 0x0014;
    /// Vertical offset of active image area (start row).
    pub const ACQ_V_OFFS: usize = 0x0018;
    /// Horizontal size of active image area (columns).
    pub const ACQ_H_SIZE: usize = 0x001C;
    /// Vertical size of active image area (rows).
    pub const ACQ_V_SIZE: usize = 0x0020;
    /// Output format selection (RGB888, YUV422, RAW, etc.)
    pub const OUT_FORMAT: usize = 0x0024;
    /// Main-path DMA output base address.
    pub const DMA_BASE: usize = 0x0100;
    /// Main-path DMA output stride (bytes per line).
    pub const DMA_STRIDE: usize = 0x0104;
    /// ISP interrupt status register.
    pub const IRQ_STATUS: usize = 0x0200;
    /// ISP interrupt mask register.
    pub const IRQ_MASK: usize = 0x0204;
    /// ISP interrupt clear register (write 1 to clear).
    pub const IRQ_CLEAR: usize = 0x0208;
}

/// ISP CTRL bits.
const ISP_CTRL_ENABLE: u32 = 1 << 0;
const ISP_CTRL_INPUT_CSI: u32 = 0 << 2; // Input from MIPI CSI-2
const ISP_CTRL_CFG_UPDATE: u32 = 1 << 4; // Commit configuration

/// ISP STATUS bits.
const ISP_STATUS_FRAME_READY: u32 = 1 << 0;
const ISP_STATUS_BUSY: u32 = 1 << 1;
const ISP_STATUS_ERROR: u32 = 1 << 8;

/// ISP ACQ_PROP — input format codes.
const ACQ_PROP_BAYER_RGGB: u32 = 0x00;
const ACQ_PROP_YUV422_8BIT: u32 = 0x02;
const ACQ_PROP_RGB888: u32 = 0x04;

/// ISP OUT_FORMAT codes.
const OUT_FMT_RGB888: u32 = 0x00;
const OUT_FMT_YUV422: u32 = 0x01;

// ---------------------------------------------------------------------------
// CSI port descriptor
// ---------------------------------------------------------------------------

/// Identifies one of the two hardware CSI-2 ports.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CsiPort {
    /// CSI-2 Host 0 + D-PHY RX 0 → ISP 0
    Csi0,
    /// CSI-2 Host 1 + D-PHY RX 1 → ISP 1
    Csi1,
}

/// Number of active MIPI data lanes (1–4).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum LaneCount {
    One = 1,
    Two = 2,
    Three = 3,
    Four = 4,
}

/// Pixel format coming from the sensor over MIPI CSI-2.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SensorFormat {
    BayerRggb10,
    BayerRggb12,
    Yuv422_8bit,
    Rgb888,
}

/// Configuration for opening a CSI port.
#[derive(Copy, Clone, Debug)]
pub struct CsiConfig {
    pub port: CsiPort,
    pub width: u32,
    pub height: u32,
    pub lanes: LaneCount,
    pub format: SensorFormat,
    /// HS settle time in D-PHY clock cycles (sensor-dependent, typical 10–30).
    pub hs_settle: u8,
}

impl CsiConfig {
    /// Default 4-lane, 1920×1080, RAW10 Bayer.
    pub const fn default_1080p(port: CsiPort) -> Self {
        Self {
            port,
            width: 1920,
            height: 1080,
            lanes: LaneCount::Four,
            format: SensorFormat::BayerRggb10,
            hs_settle: 14,
        }
    }

    /// 4-lane 3840×2160 (4K) RAW10 Bayer.
    pub const fn default_4k(port: CsiPort) -> Self {
        Self {
            port,
            width: 3840,
            height: 2160,
            lanes: LaneCount::Four,
            format: SensorFormat::BayerRggb10,
            hs_settle: 20,
        }
    }
}

/// Runtime state for one CSI port.
pub struct CsiPortState {
    csi_base: usize,
    dphy_base: usize,
    isp_base: usize,
    config: CsiConfig,
    active: bool,
}

impl CsiPortState {
    const fn inactive() -> Self {
        Self {
            csi_base: 0,
            dphy_base: 0,
            isp_base: 0,
            config: CsiConfig {
                port: CsiPort::Csi0,
                width: 0,
                height: 0,
                lanes: LaneCount::Four,
                format: SensorFormat::BayerRggb10,
                hs_settle: 14,
            },
            active: false,
        }
    }

    fn reg32(&self, base: usize, offset: usize) -> *mut u32 {
        (base + offset) as *mut u32
    }

    fn read_reg(&self, base: usize, offset: usize) -> u32 {
        unsafe { self.reg32(base, offset).read_volatile() }
    }

    fn write_reg(&self, base: usize, offset: usize, value: u32) {
        unsafe {
            self.reg32(base, offset).write_volatile(value);
        }
    }
}

// ---------------------------------------------------------------------------
// Global state — two ports
// ---------------------------------------------------------------------------

static mut CSI_PORTS: [CsiPortState; 2] = [CsiPortState::inactive(), CsiPortState::inactive()];

fn port_index(port: CsiPort) -> usize {
    match port {
        CsiPort::Csi0 => 0,
        CsiPort::Csi1 => 1,
    }
}

#[inline]
fn ports() -> &'static mut [CsiPortState; 2] {
    unsafe { &mut CSI_PORTS }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Probe whether a MIPI CSI-2 port is physically present.
///
/// Reads the CSI-2 Host VERSION register; returns `true` if it contains a
/// non-zero, non-all-ones value (meaning the IP core is mapped and clocked).
pub fn probe(port: CsiPort) -> bool {
    let csi_base = match port {
        CsiPort::Csi0 => memory::RK3588_MIPI_CSI2_HOST0_BASE,
        CsiPort::Csi1 => memory::RK3588_MIPI_CSI2_HOST1_BASE,
    };
    // Guard: only probe on RK3588 / RK3588S builds.
    if !memory::ENABLE_RK3588_MIPI_CSI && !memory::ENABLE_RK3588S_MIPI_CSI {
        return false;
    }
    // High SoC addresses (>= 0x8000_0000) aren't available on QEMU virt;
    // only probe when a real device might be present.
    if csi_base >= 0x8000_0000 {
        return false;
    }
    let val = unsafe { (csi_base as *const u32).read_volatile() };
    val != 0 && val != 0xFFFF_FFFF
}

/// Initialise and start a CSI port with the given configuration.
///
/// Sequence:
///   1. Configure D-PHY RX (lane count, HS settle time)
///   2. Release D-PHY from reset, wait for clock-lane lock
///   3. Configure CSI-2 Host (lane count, virtual channel)
///   4. Release CSI-2 Host from reset
///   5. Configure ISP (image size, output format, DMA address)
///   6. Enable ISP frame capture
pub fn open(cfg: CsiConfig) -> bool {
    let idx = port_index(cfg.port);
    let p = &mut ports()[idx];

    if p.active {
        return false;
    } // Already open

    p.csi_base = match cfg.port {
        CsiPort::Csi0 => memory::RK3588_MIPI_CSI2_HOST0_BASE,
        CsiPort::Csi1 => memory::RK3588_MIPI_CSI2_HOST1_BASE,
    };
    p.dphy_base = match cfg.port {
        CsiPort::Csi0 => memory::RK3588_DPHY_RX0_BASE,
        CsiPort::Csi1 => memory::RK3588_DPHY_RX1_BASE,
    };
    p.isp_base = match cfg.port {
        CsiPort::Csi0 => memory::RK3588_ISP0_BASE,
        CsiPort::Csi1 => memory::RK3588_ISP1_BASE,
    };
    p.config = cfg;

    // ── Step 1: Configure D-PHY RX ──────────────────────────────────────
    let lane_bits = match cfg.lanes {
        LaneCount::One => 0u32,
        LaneCount::Two => 1u32,
        LaneCount::Three => 2u32,
        LaneCount::Four => 3u32,
    };
    // Set lane count + continuous clock + enable
    p.write_reg(
        p.dphy_base,
        dphy_regs::CTRL,
        DPHY_CTRL_ENABLE | DPHY_CTRL_CLK_CONT | (lane_bits << 4),
    );

    // Program HS settle time on all active data lanes
    let settle = cfg.hs_settle as u32;
    p.write_reg(p.dphy_base, dphy_regs::HS_SETTLE, settle);
    p.write_reg(p.dphy_base, dphy_regs::CLK_LANE_CFG, settle);
    p.write_reg(p.dphy_base, dphy_regs::DATA0_CFG, settle);
    if cfg.lanes as u8 >= 2 {
        p.write_reg(p.dphy_base, dphy_regs::DATA1_CFG, settle);
    }
    if cfg.lanes as u8 >= 3 {
        p.write_reg(p.dphy_base, dphy_regs::DATA2_CFG, settle);
    }
    if cfg.lanes as u8 >= 4 {
        p.write_reg(p.dphy_base, dphy_regs::DATA3_CFG, settle);
    }

    // ── Step 2: Release D-PHY from reset, verify lock ───────────────────
    // Wait for PHY lock (poll up to 1000 iterations, cooperative kernel)
    let mut locked = false;
    for _ in 0..1000 {
        let status = p.read_reg(p.dphy_base, dphy_regs::PHY_STATUS);
        if status & DPHY_STATUS_LOCKED != 0 {
            locked = true;
            break;
        }
    }
    if !locked {
        // PHY did not lock — hardware not present or not clocked
        return false;
    }

    // ── Step 3: Configure CSI-2 Host ────────────────────────────────────
    // Assert reset
    p.write_reg(p.csi_base, csi2_regs::CSI2_RESETN, 0);
    // Set number of data lanes (0-based)
    p.write_reg(p.csi_base, csi2_regs::N_LANES, (cfg.lanes as u32) - 1);

    // ── Step 4: Release CSI-2 Host from reset ───────────────────────────
    p.write_reg(p.csi_base, csi2_regs::PHY_SHUTDOWNZ, 1);
    p.write_reg(p.csi_base, csi2_regs::PHY_RSTZ, 1);
    p.write_reg(p.csi_base, csi2_regs::CSI2_RESETN, 1);

    // ── Step 5: Configure ISP ───────────────────────────────────────────
    let acq_prop = match cfg.format {
        SensorFormat::BayerRggb10 | SensorFormat::BayerRggb12 => ACQ_PROP_BAYER_RGGB,
        SensorFormat::Yuv422_8bit => ACQ_PROP_YUV422_8BIT,
        SensorFormat::Rgb888 => ACQ_PROP_RGB888,
    };
    p.write_reg(p.isp_base, isp_regs::ACQ_PROP, acq_prop);
    p.write_reg(p.isp_base, isp_regs::ACQ_H_OFFS, 0);
    p.write_reg(p.isp_base, isp_regs::ACQ_V_OFFS, 0);
    p.write_reg(p.isp_base, isp_regs::ACQ_H_SIZE, cfg.width);
    p.write_reg(p.isp_base, isp_regs::ACQ_V_SIZE, cfg.height);
    p.write_reg(p.isp_base, isp_regs::OUT_FORMAT, OUT_FMT_RGB888);

    // DMA output address — point to the ISP DMA region mapped by the camera
    // driver.  The actual buffer address is set by the camera layer.
    let stride = cfg.width * 3; // RGB888 = 3 bytes per pixel
    p.write_reg(p.isp_base, isp_regs::DMA_STRIDE, stride);

    // ── Step 6: Enable ISP capture ──────────────────────────────────────
    p.write_reg(
        p.isp_base,
        isp_regs::CTRL,
        ISP_CTRL_ENABLE | ISP_CTRL_INPUT_CSI | ISP_CTRL_CFG_UPDATE,
    );

    p.active = true;
    true
}

/// Set the ISP DMA output base address for a port.
///
/// The camera driver calls this to point the ISP at its frame buffer.
pub fn set_dma_address(port: CsiPort, addr: usize) {
    let p = &ports()[port_index(port)];
    if !p.active {
        return;
    }
    // The ISP DMA base register is a raw 32-bit PA and the engine bypasses
    // the CPU MMU — validate against the BL31 carve-out floor and the u32
    // window before truncating (board 2026-10-09 incident class).
    memory::dma_pa_assert(addr as u64);
    p.write_reg(p.isp_base, isp_regs::DMA_BASE, addr as u32);
    // Commit the new address
    let ctrl = p.read_reg(p.isp_base, isp_regs::CTRL);
    p.write_reg(p.isp_base, isp_regs::CTRL, ctrl | ISP_CTRL_CFG_UPDATE);
}

/// Check if a new frame is ready on the given port.
pub fn frame_ready(port: CsiPort) -> bool {
    let p = &ports()[port_index(port)];
    if !p.active {
        return false;
    }
    let status = p.read_reg(p.isp_base, isp_regs::STATUS);
    status & ISP_STATUS_FRAME_READY != 0
}

/// Acknowledge a captured frame (clear the frame-ready flag).
pub fn frame_ack(port: CsiPort) {
    let p = &ports()[port_index(port)];
    if !p.active {
        return;
    }
    p.write_reg(p.isp_base, isp_regs::IRQ_CLEAR, ISP_STATUS_FRAME_READY);
}

/// Return D-PHY link status for the given port.
pub fn dphy_status(port: CsiPort) -> DphyLinkStatus {
    let p = &ports()[port_index(port)];
    if !p.active {
        return DphyLinkStatus {
            locked: false,
            clock_hs: false,
            calibrated: false,
            data_hs: 0,
        };
    }
    let phy_st = p.read_reg(p.dphy_base, dphy_regs::PHY_STATUS);
    let csi_rx = p.read_reg(p.csi_base, csi2_regs::PHY_RX);
    DphyLinkStatus {
        locked: phy_st & DPHY_STATUS_LOCKED != 0,
        clock_hs: phy_st & DPHY_STATUS_CLK_HS != 0,
        calibrated: phy_st & DPHY_STATUS_CALIBRATED != 0,
        data_hs: ((csi_rx >> 1) & 0xF) as u8, // Bits [4:1] = data lane HS state
    }
}

/// Stop capture and power-down the D-PHY on the given port.
pub fn close(port: CsiPort) {
    let p = &mut ports()[port_index(port)];
    if !p.active {
        return;
    }

    // Disable ISP
    p.write_reg(p.isp_base, isp_regs::CTRL, 0);
    // Assert CSI-2 Host reset
    p.write_reg(p.csi_base, csi2_regs::CSI2_RESETN, 0);
    // Power-down D-PHY
    p.write_reg(p.csi_base, csi2_regs::PHY_SHUTDOWNZ, 0);
    p.write_reg(p.csi_base, csi2_regs::PHY_RSTZ, 0);
    p.write_reg(p.dphy_base, dphy_regs::CTRL, 0);

    p.active = false;
}

/// Return the active configuration for a port, or `None` if not open.
pub fn port_info(port: CsiPort) -> Option<&'static CsiConfig> {
    let p = &ports()[port_index(port)];
    if p.active {
        Some(&p.config)
    } else {
        None
    }
}

/// Check whether a port is currently active.
pub fn is_active(port: CsiPort) -> bool {
    ports()[port_index(port)].active
}

// ---------------------------------------------------------------------------
// D-PHY link status (returned to callers)
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug)]
pub struct DphyLinkStatus {
    /// D-PHY PLL has locked to the incoming clock.
    pub locked: bool,
    /// Clock lane is in high-speed mode.
    pub clock_hs: bool,
    /// PHY calibration completed successfully.
    pub calibrated: bool,
    /// Bitmask of data lanes currently in HS mode (bits 0–3).
    pub data_hs: u8,
}
