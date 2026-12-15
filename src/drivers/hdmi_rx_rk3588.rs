/// RK3588 HDMI RX (input) controller driver — Synopsys DW-HDMI-RX
///
/// The Orange Pi 5 Plus / 5 Ultra expose the RK3588's HDMI 2.0 input port
/// wired to the Synopsys DesignWare HDMI RX controller at 0xFDEE_0000
/// (mainline `synopsys-hdmirx`, `rockchip,rk3588-hdmirx-ctrler`).
///
/// 2026-09 rewrite: the original in-tree register map was fabricated and has
/// never worked on silicon (BOOT-UNVERIFIED). This rewrite targets the real
/// DW-HDMI-RX register layout, transcribed from the RK3588 TRM §32 with the
/// mainline driver (`drivers/media/platform/synopsys/hdmirx/snps_hdmirx.[ch]`)
/// as the cross-reference for bring-up order, PHY cr_para programming, EDID
/// and HPD. Everything is poll-based — no GIC wiring (mainline uses SPI
/// 177/178/179, but all completion conditions below are status-register
/// polls, so IRQs are simply never enabled).
///
/// STATUS: first silicon run 2026-10-25 (5 Plus): probe + GLOBAL_SWENABLE
/// readback OK (0x211F01), but the PHY cr_para port was DEAD — root-caused
/// to clk_cr_para never being ungated (the ungate went through the
/// secure-CRU window 0xFD7D0000 instead of the PMU1 CRU 0xFD7F0000; fixed
/// in `cru_rk3588::enable_hdmi_rx`). TMDS lock + capture still unverified;
/// README keeps the feature [unverified].
///
/// Silicon-verification items (first bring-up on a 5 Plus — see HANDBOOK):
///  - GLOBAL_SWENABLE is never written by mainline (post-reset defaults are
///    assumed); we write it explicitly. If capture stalls with everything
///    else locked, try removing that write.
///  - RB swap / byte order of the RGB888 and packed-32 store formats — if
///    colours come out swapped, flip `RB_SWAP_EN` in `dma_config6()`.
///  - `GLOBAL_TIMER_REF_BASE` is programmed with the mainline constant
///    (428571429); a wrong ref clock only skews the reported pixel clock.
///  - Pinmux: GPIO3_PD1..PD4 (cec/scl/sda/hpdin) set to mux 5 (hdmim1_rx).
///  - Audio capture is out of scope (video-only; mainline lacks it too).

// ── MMIO bases ──────────────────────────────────────────────────────────────

/// DW-HDMI-RX controller base (RK3588 TRM §32; mainline `hdmi_receiver`).
const HDMIRX_BASE: usize = 0xFDEE_0000;
/// SYS_GRF — PHY SRAM status/control (base already used by vop2_rk3588).
const SYS_GRF_BASE: usize = 0xFD58_C000;
/// VO1_GRF — routes the DDC (EDID) lines into the controller.
const VO1_GRF_BASE: usize = 0xFD5A_8000;
/// BUS_IOC — GPIO1..4 pinmux (4-bit per pin, one 32-bit reg per 8-pin group,
/// nibble i write-enable at bit 16+i). GPIO3D = bank3 group D.
/// Derived from the rockchip pinctrl driver (rk3588, IOMUX_WIDTH_4BIT):
/// reg = bank * 0x10 + group * 0x04 → GPIO3D = 0x2C.
const BUS_IOC_BASE: usize = 0xFD58_0000;
const GPIO3D_IOC: usize = 0x2C;

// ── Register offsets (mainline snps_hdmirx.h) ───────────────────────────────

mod reg {
    /// Global software reset request.
    pub const GLOBAL_SWRESET_REQUEST: usize = 0x0020;
    /// Global unit enables (main_enable, avpunit, pktfifo, datapath, tmds,
    /// cec, phyctrl). Mainline never writes it; we do (see header note).
    pub const GLOBAL_SWENABLE: usize = 0x0024;
    /// Iref-clock frequency in Hz for the CMU timer base.
    pub const GLOBAL_TIMER_REF_BASE: usize = 0x0028;
    /// CMU (clock measurement unit) config 0.
    pub const CMU_CONFIG0: usize = 0x0060;
    /// CMU status: TMDS qp-clock locked.
    pub const CMU_STATUS: usize = 0x007c;
    /// Measured TMDS qp-clock frequency (kHz-ish; see pixclk calc).
    pub const CMU_TMDSQPCLK_FREQ: usize = 0x0084;
    /// PHY control (reset, power-down, TMDS clock ratio, ref freq).
    pub const PHY_CONFIG: usize = 0x00c0;
    /// PHY status acks (PDDQ_ACK, HDMI_DISABLE_ACK).
    pub const PHY_STATUS: usize = 0x00c8;
    /// PHY cr_para port: interface select.
    pub const PHYCREG_CONFIG0: usize = 0x00e0;
    /// PHY cr_para port: PHY-internal register address.
    pub const PHYCREG_CONFIG1: usize = 0x00e4;
    /// PHY cr_para port: write data.
    pub const PHYCREG_CONFIG2: usize = 0x00e8;
    /// PHY cr_para port: read/write strobe.
    pub const PHYCREG_CONTROL: usize = 0x00f0;
    /// PHY cr_para port: read data + valid.
    pub const PHYCREG_STATUS: usize = 0x00f4;
    /// Main unit status: TMDS valid & stable.
    pub const MAINUNIT_STATUS: usize = 0x0150;
    /// I2C slave (DDC) timing config.
    pub const I2C_SLAVE_CONFIG1: usize = 0x0164;
    /// HDCP2 routing override ("errors if not configured").
    pub const HDCP2_CONFIG: usize = 0x02f0;
    /// Descrambler enable select (HDMI 2.0 scrambling).
    pub const DESCRAND_EN_CONTROL: usize = 0x0210;
    /// Character error detection config.
    pub const CED_CONFIG: usize = 0x0760;
    /// CED dynamic control (clear error counters).
    pub const CED_DYN_CONTROL: usize = 0x076c;
    /// Deframer config (vsync filter / polarity).
    pub const DEFRAMER_CONFIG0: usize = 0x0270;
    /// SCDC + HPD control. Bit1 HPDLOW (0 = HPD asserted to source),
    /// bit0 POWERPROVIDED.
    pub const SCDC_CONFIG: usize = 0x0580;
    /// SCDC TMDS bit-clock-ratio status (read from source over SCDC).
    pub const SCDC_REGBANK_STATUS1: usize = 0x058c;
    /// SCDC sink version.
    pub const SCDC_REGBANK_CONFIG0: usize = 0x05c0;
    /// DMA store format / bus widths / abandon.
    pub const DMA_CONFIG1: usize = 0x4400;
    /// DMA frame buffer base, Y/RGB plane (32-bit address).
    pub const DMA_CONFIG2: usize = 0x4404;
    /// DMA frame buffer base, CbCr plane (unused for RGB; mirror CONFIG2).
    pub const DMA_CONFIG3: usize = 0x4408;
    /// DMA interrupt enable.
    pub const DMA_CONFIG4: usize = 0x440c;
    /// DMA interrupt status clear (write 0xFFFF_FFFF).
    pub const DMA_CONFIG5: usize = 0x4410;
    /// DMA control: enable, RB swap, sync toggles.
    pub const DMA_CONFIG6: usize = 0x4414;
    /// DMA line-flag position + lock frame count.
    pub const DMA_CONFIG7: usize = 0x4418;
    /// EDID data port (one byte per write).
    pub const DMA_CONFIG10: usize = 0x4424;
    /// EDID read/write enable + DDC slave address.
    pub const DMA_CONFIG11: usize = 0x4428;
    /// DMA interrupt status (frame done = DMA idle, bit7).
    pub const DMA_STATUS1: usize = 0x4430;
    /// Detected timing: hactive (31:16), vactive (15:0).
    pub const DMA_STATUS2: usize = 0x4434;
    /// Detected timing: htotal (31:16), vtotal (15:0).
    pub const DMA_STATUS3: usize = 0x4438;
    /// Detected timing: hsync (31:16), vsync (15:0).
    pub const DMA_STATUS4: usize = 0x443c;
    /// Detected timing: hbackporch (31:16), vbackporch (15:0).
    pub const DMA_STATUS5: usize = 0x4440;
    /// DMA lock status (bit3 HDMIRX_LOCK).
    pub const DMA_STATUS10: usize = 0x4454;
    /// Input type (interlace), colour depth, colour space.
    pub const DMA_STATUS11: usize = 0x4458;
    /// Interrupt mask/unmask registers we force-mask at init.
    pub const MAINUNIT_0_INT_MASK_N: usize = 0x5014;
    pub const MAINUNIT_0_INT_STATUS: usize = 0x5010;
    pub const MAINUNIT_0_INT_CLEAR: usize = 0x5018;
    pub const MAINUNIT_1_INT_MASK_N: usize = 0x5024;
    pub const MAINUNIT_2_INT_MASK_N: usize = 0x5034;
    pub const MAINUNIT_2_INT_STATUS: usize = 0x5030;
    pub const MAINUNIT_2_INT_CLEAR: usize = 0x5038;
    pub const AVPUNIT_0_INT_MASK_N: usize = 0x5044;
    pub const AVPUNIT_1_INT_MASK_N: usize = 0x5054;
    pub const PKT_0_INT_MASK_N: usize = 0x5084;
    pub const PKT_1_INT_MASK_N: usize = 0x5094;
    pub const PKT_2_INT_MASK_N: usize = 0x50a4;
    pub const SCDC_INT_MASK_N: usize = 0x50c4;
    pub const CEC_INT_MASK_N: usize = 0x5104;
}

// GRF registers (hiword-masked writes).
const SYS_GRF_SOC_CON1: usize = 0x0304;
const SYS_GRF_SOC_STATUS1: usize = 0x0384;
const VO1_GRF_VO1_CON2: usize = 0x0008;

// ── Bit definitions ─────────────────────────────────────────────────────────

const SWENABLE_PHYCTRL: u32 = 1 << 21;
const SWENABLE_TMDS: u32 = 1 << 13;
const SWENABLE_DATAPATH: u32 = 1 << 12;
const SWENABLE_PKTFIFO: u32 = 1 << 11;
const SWENABLE_AVPUNIT: u32 = 1 << 8;
const SWENABLE_MAIN: u32 = 1 << 0;

const PHY_RESET: u32 = 1 << 0;
const PHY_PDDQ: u32 = 1 << 1;
const PHY_HDMI_DISABLE: u32 = 1 << 8;
const PHY_RXDATA_WIDTH: u32 = 1 << 15;
const PHY_TMDS_CLOCK_RATIO: u32 = 1 << 16;
const PHY_STATUS_PDDQ_ACK: u32 = 1 << 0;
const PHY_STATUS_HDMI_DISABLE_ACK: u32 = 1 << 1;

const SCDC_HPDLOW: u32 = 1 << 1;
const SCDC_POWERPROVIDED: u32 = 1 << 0;
const SCDC_TMDSBITCLKRATIO: u32 = 1 << 1;

const HDCP2_SWITCH_OVR_EN: u32 = 1 << 1;

const MU_STATUS_TMDSVALID_STABLE: u32 = 1 << 1;
const MU0_STATUS_TIMER_BASE_LOCKED: u32 = 1 << 26;
const MU2_STATUS_CR_WRITE_DONE: u32 = 1 << 10;
const MU2_STATUS_CR_READ_DONE: u32 = 1 << 11;

const CMU_STATUS_TMDSQPCLK_LOCKED: u32 = 1 << 4;

const DMA_CFG1_UV_WID: u32 = 1 << 28;
const DMA_CFG1_Y_WID: u32 = 2 << 24;
const DMA_CFG1_FMT_RGB888: u32 = 0 << 12;
const DMA_CFG1_FMT_RGBA_ARGB: u32 = 1 << 12;
const DMA_CFG1_ABANDON_EN: u32 = 1 << 0;

const DMA_CFG6_RB_SWAP: u32 = 1 << 9;
const DMA_CFG6_DMA_EN: u32 = 1 << 1;

const DMA_STATUS_IDLE: u32 = 1 << 7;
const DMA_STATUS_FIFO_OVERFLOW: u32 = 1 << 2;

const DMA_STATUS10_HDMIRX_LOCK: u32 = 1 << 3;

const EDID_WRITE_EN: u32 = 1 << 7;
const EDID_SLAVE_ADDR_50: u32 = 0x50;

const PHYCRG_CR_PARA_WRITE_P: u32 = 1 << 1;
const PHYCRG_CR_PARA_READ_P: u32 = 1 << 0;
const PHYCRG_CR_PARA_DATAVALID: u32 = 1 << 24;

/// GRF SOC_CON1 bit1: PHY SRAM external load done.
const GRF_HDMIRXPHY_SRAM_EXT_LD_DONE: u32 = 1 << 1;
/// GRF SOC_STATUS1 bit10: PHY SRAM init done (RO).
const GRF_HDMIRXPHY_SRAM_INIT_DONE: u32 = 1 << 10;
/// VO1_GRF VO1_CON2 bits 1/2: route DDC SCL/SDA into the controller.
const GRF_HDMIRX_DDC_ROUTE: u32 = (1 << 1) | (1 << 2);

/// Mainline `GLOBAL_TIMER_REF_BASE` value (Hz). Wrong value only skews the
/// pixel-clock readout (CMU_TMDSQPCLK_FREQ); capture is unaffected.
const TIMER_REF_BASE_HZ: u32 = 428_571_429;

/// Mirror of `kernel::memory::DMA_FLOOR_PA`. This file is `#[path]`-included
/// by the host test crates, where `crate::kernel::memory` does not resolve,
/// so the shared guard cannot be referenced. Keep the value in sync.
const DMA_FLOOR_PA: u64 = 0x20_0000;

// ── Low-level MMIO helpers ──────────────────────────────────────────────────

#[inline]
fn rx_read(offset: usize) -> u32 {
    unsafe { ((HDMIRX_BASE + offset) as *const u32).read_volatile() }
}

#[inline]
fn rx_write(offset: usize, val: u32) {
    unsafe { ((HDMIRX_BASE + offset) as *mut u32).write_volatile(val) }
}

/// Rockchip hiword-masked GRF write: upper 16 bits enable writes to the
/// corresponding low bits.
#[inline]
fn grf_hiword_write(base: usize, offset: usize, bits: u32) {
    unsafe {
        ((base + offset) as *mut u32).write_volatile((bits << 16) | bits);
    }
}

/// Latched when `phy_powerup` could not reach the PHY config port (2026-11-07).
/// A dead cr_para port is a clock/reset/SRAM fault that re-running `init()`
/// cannot cure, yet every attempt busy-spins through ~120k `spin_us(1)`
/// iterations; the console-context hotplug poller re-ran it at the first
/// prompt and every 20 s, starving UART RX ("can not type at all", board
/// 2026-11-07). The poller consults this; explicit `camera hdmi` verbs still
/// retry. Cleared by a successful power-up.
static PHY_DEAD: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// True once an `init()` found the PHY config port unreachable.
pub fn phy_dead() -> bool {
    PHY_DEAD.load(core::sync::atomic::Ordering::Acquire)
}

/// Busy-spin delay. CPU-clock dependent like every other delay in this tree
/// (boot CPU ≥ 1.4 GHz; calibrated ~2400 iterations/µs). Only used for the
/// 100 µs-class PHY reset pulses and poll pacing — exactness is non-critical.
fn spin_us(us: u64) {
    for _ in 0..(us * 2400) {
        core::hint::spin_loop();
    }
}

fn spin_ms(ms: u64) {
    spin_us(ms * 1000);
}

/// One-shot bring-up diagnostics (first `init()` only — later calls stay
/// silent so repeated `camera hdmi` attempts don't spam the console).
#[cfg(target_os = "none")]
mod diag {
    use core::sync::atomic::{AtomicBool, Ordering};
    static BEGUN: AtomicBool = AtomicBool::new(false);

    /// Returns true exactly once per boot; callers print their stage lines
    /// only when true.
    pub fn first() -> bool {
        !BEGUN.swap(true, Ordering::Relaxed)
    }
    pub fn line(msg: &str) {
        let mut u = crate::drivers::uart::Uart::new();
        u.write_line(msg);
    }
    pub fn hex(name: &str, v: u32) {
        let mut u = crate::drivers::uart::Uart::new();
        u.write(name.as_bytes());
        u.write(b"=0x");
        u.write_hex_u64(v as u64);
        u.write_line("");
    }
}

// ── Pure helpers (host-unit-tested in tests/kernel_unit_tests.rs) ───────────

/// Row pitch the DMA writer uses: the hardware has no stride register — it
/// derives pitch from the detected width and store format as
/// `ALIGN(width × bpp, 64)` (mainline `bytesperline = ALIGN(w * bpp, 64)`).
pub fn aligned_pitch(width: usize, bytes_per_pixel: usize) -> usize {
    (width * bytes_per_pixel + 63) & !63
}

/// Convert a CMU_TMDSQPCLK_FREQ readout + colour-depth code into a pixel
/// clock in kHz, per mainline: `tmds = freq × 4 kHz; pix = tmds × 24 / depth`.
/// Depth code (DMA_STATUS11 bits 6:3): 4→24, 5→30, 6→36, 7→48 bpp;
/// anything else → 24. `yuv420` doubles the TMDS-per-pixel ratio.
pub fn pixclk_khz_from_cmu(freq_reg: u32, depth_code: u32, yuv420: bool) -> u32 {
    if freq_reg == 0 {
        return 0;
    }
    let depth = match depth_code {
        5 => 30u64,
        6 => 36,
        7 => 48,
        _ => 24,
    };
    let mut tmds_hz = freq_reg as u64 * 4_000; // reg is in kHz × 4
    if yuv420 {
        tmds_hz *= 2;
    }
    ((tmds_hz * 24 / depth) / 1000) as u32
}

/// Sanity bounds for a detected timing, transcribed from mainline
/// `hdmirx_get_timings` (garbage-in/garbage-out guard before trusting the
/// DMA status registers after a fresh lock).
pub fn timing_sane(
    hactive: u32,
    vactive: u32,
    hsync: u32,
    vsync: u32,
    hbackporch: u32,
    vbackporch: u32,
) -> bool {
    (100..=5000).contains(&hactive)
        && (100..=5000).contains(&vactive)
        && hsync <= 200
        && vsync <= 100
        && hbackporch <= 3000
        && vbackporch <= 3000
        && hbackporch > 0
        && vbackporch > 0
}

/// Build a 128-byte base-block EDID advertising RGB888 input with
/// 1920x1080@60 as the preferred detailed timing (the capture path's cap).
/// Pure function so the host test suite can verify the checksum and DTD.
pub fn build_edid(out: &mut [u8; 128]) {
    *out = [0u8; 128];
    // Fixed header.
    out[0..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
    // Vendor/product: "NEX" (0x4E45 big-endian + ASCII 'X'), product 0xA15E.
    out[8] = 0x4E;
    out[9] = 0x45;
    out[10] = b'X';
    out[11] = 0xA1;
    out[12] = 0x5E;
    // Serial, week, year (2026), EDID version 1.4.
    out[16] = 1;
    out[17] = 4;
    // Video input: digital, 8 bpc, RGB444 only (no YUV), no audio.
    out[20] = 0xA0; // digital + 8bpc + RGB-only colour encodings
                    // Feature support: continuous timings, preferred mode is native.
    out[24] = 0x0A;
    // Chromaticity coordinates: unspecified (all zero).
    // Established timings: 640x480@60, 800x600@60, 1024x768@60.
    out[35] = 0x21;
    out[36] = 0x08;
    // Standard timings (bytes 38..53): byte0 = X/8 − 31, byte1 bits7:6 =
    // aspect (0=16:10, 1=4:3, 2=5:4, 3=16:9), bits5:0 = (refresh − 60)/6.
    out[38] = (1280u16 / 8 - 31) as u8; // 1280x1024@60 (5:4)
    out[39] = 2 << 6;
    out[40] = (1600u16 / 8 - 31) as u8; // 1600x900@60 (16:9)
    out[41] = 3 << 6;
    out[42] = (1680u16 / 8 - 31) as u8; // 1680x1050@60 (16:10)
    out[43] = 0 << 6;
    for i in (44..54).step_by(2) {
        out[i] = 0x01;
        out[i + 1] = 0x01;
    }
    // Detailed timing descriptor 1 (bytes 54..71): 1920x1080@60 (CEA-861),
    // 148.5 MHz (14850 in 10 kHz units), 2200x1120 totals, +/+ sync, digital
    // separate. Field layout per `struct detailed_pixel_timing`
    // (include/drm/drm_edid.h).
    let dtd: [u8; 18] = [
        0x02, 0x3A, // pixel clock 14850 (= 148.5 MHz)
        0x80, 0x18, 0x71, // hactive 1920, hblank 280
        0x38, 0x2D, 0x40, // vactive 1080, vblank 45
        0x58, 0x2C, // hsync offset 88, width 44
        0x45, 0x00, // vsync offset 4 (hi nibble), width 5; sync-high bits 0
        0xFD, 0x1E, 0x11, // 509 mm x 286 mm
        0x00, 0x00, // borders
        0x1E, // digital separate sync, +hsync +vsync
    ];
    out[54..72].copy_from_slice(&dtd);
    // Descriptor 2: monitor name "NexusAI HDMI-In" (0xFC tag).
    out[72] = 0x00;
    out[73] = 0x00;
    out[74] = 0x00;
    out[75] = 0xFC;
    out[76] = 0x00;
    let name = b"NexusAI HDMI-In";
    out[77..77 + name.len()].copy_from_slice(name);
    // Descriptors 3/4 unused.
    // Checksum: make the 128-byte sum zero.
    let sum: u8 = out.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    out[127] = 0u8.wrapping_sub(sum);
}

/// Validate an EDID base block checksum (self-check + host tests).
pub fn edid_checksum_ok(edid: &[u8; 128]) -> bool {
    edid.iter().fold(0u8, |a, &b| a.wrapping_add(b)) == 0
}

// ── Public types (API-compatible with the pre-rewrite driver) ───────────────

/// Detected HDMI input video format.
#[derive(Copy, Clone, PartialEq, Eq)]
pub struct HdmiInputFormat {
    pub width: u16,
    pub height: u16,
    pub pix_clk_khz: u32,
    pub interlaced: bool,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum HdmiRxState {
    NoSignal,
    Locked,
    Capturing,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum HdmiRxError {
    NoSignal,
    NotLocked,
    Timeout,
    FifoOverflow,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum HdmiRxPixelFormat {
    Rgb888,
    Argb8888,
}

/// HDMI RX controller handle.
pub struct HdmiRx {
    state: HdmiRxState,
    /// DMA buffer physical base address.
    dma_base: usize,
    /// Detected format.
    format: HdmiInputFormat,
    pixel_format: HdmiRxPixelFormat,
    /// Row pitch (bytes) the DMA writer uses for the detected format.
    pitch: usize,
    /// EDID programmed + HPD asserted (skip re-programming on re-init).
    sink_ready: bool,
}

impl HdmiRx {
    pub const fn new() -> Self {
        Self {
            state: HdmiRxState::NoSignal,
            dma_base: 0,
            format: HdmiInputFormat {
                width: 0,
                height: 0,
                pix_clk_khz: 0,
                interlaced: false,
            },
            pixel_format: HdmiRxPixelFormat::Argb8888,
            pitch: 0,
            sink_ready: false,
        }
    }

    /// Select DMA output pixel format.
    pub fn set_pixel_format(&mut self, fmt: HdmiRxPixelFormat) {
        self.pixel_format = fmt;
    }

    #[inline]
    fn bytes_per_pixel(&self) -> usize {
        match self.pixel_format {
            HdmiRxPixelFormat::Rgb888 => 3,
            HdmiRxPixelFormat::Argb8888 => 4,
        }
    }

    #[inline]
    fn store_format_bits(&self) -> u32 {
        match self.pixel_format {
            HdmiRxPixelFormat::Rgb888 => DMA_CFG1_FMT_RGB888,
            HdmiRxPixelFormat::Argb8888 => DMA_CFG1_FMT_RGBA_ARGB,
        }
    }

    /// Row pitch (bytes) the DMA writer uses for `width` in the current pixel
    /// format. Callers that need packed rows must compact when
    /// `pitch() != width × bpp`.
    pub fn pitch(&self) -> usize {
        self.pitch
    }

    /// Check if the HDMI RX block is present. Requires the CRU gates (done at
    /// boot by `cru_rk3588::enable_all_peripherals`). Post-reset
    /// GLOBAL_SWENABLE carries unit enables, so a readable non-trivial value
    /// means the block is there; 0/0xFFFF_FFFF means absent or dead.
    ///
    /// 2026-11-29 (5B board): the register read is NOT a usable RK3588S test.
    /// The S package carries the same die, so the controller answers there
    /// too (GLOBAL_SWENABLE read 0x211F01 on the 5B, the same value as the
    /// 5 Plus) — only the PHY and the pins are missing. The read therefore
    /// passed, `init()` went on to the CRU / GPIO3D pinmux / VO1_GRF writes
    /// this gate exists to prevent (the 2026-09-25 USB-port class) and ended
    /// in "PHY cr_para DEAD". hdmi-rx is a default feature, so the S-die
    /// board bundles refuse here at compile time; every caller gates its
    /// writes on this function.
    pub fn probe(&self) -> bool {
        #[cfg(any(feature = "display-native-rk3588s", feature = "camera-rk3588s"))]
        {
            return false;
        }
        #[allow(unreachable_code)]
        let v = rx_read(reg::GLOBAL_SWENABLE);
        v != 0 && v != 0xFFFF_FFFF
    }

    /// Route the DDC pins and program the HDMI-RX pinmux (GPIO3_PD1..PD4 →
    /// mux 5, `hdmim1_rx`: cec/scl/sda/hpdin — rk3588-base-pinctrl.dtsi).
    fn configure_pins(&self) {
        // Pinmux: GPIO3D_IOC nibble per pin, mux 5 on PD1..PD4.
        // Nibbles 1..4 = 0x5 each; write-enable mask bits 17..20.
        unsafe {
            ((BUS_IOC_BASE + GPIO3D_IOC) as *mut u32).write_volatile((0x00F0 << 16) | 0x0000_5550);
        }
        // Route DDC into the controller (SDAIN/SCLIN mask bits, hiword).
        grf_hiword_write(VO1_GRF_BASE, VO1_GRF_VO1_CON2, GRF_HDMIRX_DDC_ROUTE);
    }

    /// Program the internal EDID RAM and assert HPD. Must be done while the
    /// PHY is powered down; HPD is deasserted during the write (HDMI spec).
    fn setup_sink(&mut self) {
        // Deassert HPD while the EDID RAM is written.
        let scdc = rx_read(reg::SCDC_CONFIG);
        rx_write(reg::SCDC_CONFIG, scdc | SCDC_HPDLOW);

        // EDID write: enable the DDC write port at slave 0x50, stream the
        // 128 base-block bytes, then MANDATORILY disable the port again —
        // leaving EDID_*_EN set hijacks the register decode (mainline
        // `hdmirx_write_edid_data`).
        let mut edid = [0u8; 128];
        build_edid(&mut edid);
        rx_write(reg::DMA_CONFIG11, EDID_WRITE_EN | EDID_SLAVE_ADDR_50);
        for b in edid {
            rx_write(reg::DMA_CONFIG10, b as u32);
        }
        rx_write(reg::DMA_CONFIG11, 0);
        debug_assert!(edid_checksum_ok(&edid));

        // HDMI spec: ≥100 ms with HPD low before asserting + 50 ms settle.
        spin_ms(100);
        rx_write(reg::SCDC_CONFIG, (scdc & !SCDC_HPDLOW) | SCDC_POWERPROVIDED);
        spin_ms(50);
        self.sink_ready = true;
    }

    /// PHY-internal register write through the cr_para config port
    /// (polled — mainline uses the MU2 done IRQ; the status bit is the same).
    fn phy_reg_write(&self, addr: u16, val: u16) {
        rx_write(reg::PHYCREG_CONFIG0, 0x3);
        rx_write(reg::PHYCREG_CONFIG1, addr as u32);
        rx_write(reg::PHYCREG_CONFIG2, val as u32);
        rx_write(reg::PHYCREG_CONTROL, PHYCRG_CR_PARA_WRITE_P);
        let mut n = 0u32;
        while rx_read(reg::MAINUNIT_2_INT_STATUS) & MU2_STATUS_CR_WRITE_DONE == 0 {
            n += 1;
            if n > 100_000 {
                return; // 20 ms timeout — PHY unreachable; caller will fail lock
            }
            spin_us(1);
        }
        rx_write(reg::MAINUNIT_2_INT_CLEAR, MU2_STATUS_CR_WRITE_DONE);
    }

    /// PHY-internal register read (used as a PHY liveness probe).
    fn phy_reg_read(&self, addr: u16) -> Option<u16> {
        rx_write(reg::PHYCREG_CONFIG0, 0x3);
        rx_write(reg::PHYCREG_CONFIG1, addr as u32);
        rx_write(reg::PHYCREG_CONTROL, PHYCRG_CR_PARA_READ_P);
        let mut n = 0u32;
        while rx_read(reg::MAINUNIT_2_INT_STATUS) & MU2_STATUS_CR_READ_DONE == 0 {
            n += 1;
            if n > 100_000 {
                return None;
            }
            spin_us(1);
        }
        rx_write(reg::MAINUNIT_2_INT_CLEAR, MU2_STATUS_CR_READ_DONE);
        let st = rx_read(reg::PHYCREG_STATUS);
        if st & PHYCRG_CR_PARA_DATAVALID == 0 {
            return None;
        }
        Some((st & 0xFFFF) as u16)
    }

    /// Power up and configure the TMDS PHY (mainline `hdmirx_phy_config`).
    fn phy_powerup(&self) -> bool {
        // cr_para clock is 24 MHz → REFFREQ_SEL=0; 40-bit datapath.
        let mut cfg = rx_read(reg::PHY_CONFIG) | PHY_RXDATA_WIDTH;
        cfg &= !(0b111 << 9); // REFFREQ_SEL(11:9) = 0
        rx_write(reg::PHY_CONFIG, cfg | PHY_RESET);
        spin_us(100);
        rx_write(reg::PHY_CONFIG, cfg & !PHY_RESET);
        spin_us(100);

        // Wait for the PHY ROM/SRAM init and release it to the controller.
        let mut n = 0u32;
        while rx_read(SYS_GRF_BASE + SYS_GRF_SOC_STATUS1) & GRF_HDMIRXPHY_SRAM_INIT_DONE == 0 {
            n += 1;
            if n > 20_000 {
                break; // non-fatal in mainline
            }
            spin_us(1);
        }
        grf_hiword_write(
            SYS_GRF_BASE,
            SYS_GRF_SOC_CON1,
            GRF_HDMIRXPHY_SRAM_EXT_LD_DONE,
        );

        // Liveness probe, now that reset is released and SRAM handed over.
        if self.phy_reg_read(0x20c4).is_none() {
            return false;
        }

        // Analog LDO/AFE trim (vendor magic, 10 writes) + CDR boundaries.
        const SUP_ANA_NC_SEQ: [u16; 10] = [2, 3, 2, 2, 3, 2, 0, 1, 0, 0];
        for v in SUP_ANA_NC_SEQ {
            self.phy_reg_write(0x004f, v);
        }
        const CDR: [(u16, u16); 5] = [
            (0x20e9, 0x52da),
            (0x20ea, 0x43cd),
            (0x20eb, 0x35b3),
            (0x20fb, 0x2799),
            (0x20fc, 0x1b65),
        ];
        for (a, v) in CDR {
            self.phy_reg_write(a, v);
        }

        // Power up the PHY and bring the HDMI front-end out of disable,
        // waiting for the hardware acks.
        rx_write(reg::PHY_CONFIG, rx_read(reg::PHY_CONFIG) & !PHY_PDDQ);
        let mut n = 0u32;
        while rx_read(reg::PHY_STATUS) & PHY_STATUS_PDDQ_ACK != 0 {
            n += 1;
            if n > 20_000 {
                break; // 20 ms
            }
            spin_us(1);
        }
        rx_write(
            reg::PHY_CONFIG,
            rx_read(reg::PHY_CONFIG) & !PHY_HDMI_DISABLE,
        );
        let mut n = 0u32;
        while rx_read(reg::PHY_STATUS) & PHY_STATUS_HDMI_DISABLE_ACK != 0 {
            n += 1;
            if n > 100_000 {
                break; // 100 ms
            }
            spin_us(1);
        }

        // >3.4 Gbps/lane (HDMI 2.0 3/10 ratio) needs the doubled TMDS ratio.
        let ratio = rx_read(reg::SCDC_REGBANK_STATUS1) & SCDC_TMDSBITCLKRATIO != 0;
        let mut cfg = rx_read(reg::PHY_CONFIG);
        if ratio {
            cfg |= PHY_TMDS_CLOCK_RATIO;
        } else {
            cfg &= !PHY_TMDS_CLOCK_RATIO;
        }
        rx_write(reg::PHY_CONFIG, cfg);
        true
    }

    /// Initialise the HDMI RX controller and PHY.
    ///
    /// Brings up clocks/pinmux, programs the EDID sink + HPD, powers the PHY,
    /// waits for TMDS lock and reads back the detected timing. Poll-based;
    /// total time with a live source is a few hundred ms.
    pub fn init(&mut self) -> Result<HdmiInputFormat, HdmiRxError> {
        // 2026-09-25 (5B USB regression): probe BEFORE any CRU/pinmux/PHY
        // write. hdmi-rx became a default-on feature, so this init now runs
        // on RK3588S boards (5B / AI Station) where the HDMI-RX block is
        // fused off — there the CRU gate offsets and the GPIO3D / VO1_GRF
        // pinmux writes alias LIVE peripherals and killed USB host ports at
        // boot (partial port death: "not all USB accept mouse/keyboard").
        // The probe is a plain read that returns 0/0xFFFF_FFFF on the S die
        // (and display builds run enable_all_peripherals at boot, so the
        // block is clocked and readable on full RK3588), making it a safe
        // gate for every write below.
        if !self.probe() {
            #[cfg(target_os = "none")]
            if diag::first() {
                diag::hex(
                    "hdmirx: probe FAILED swenable",
                    rx_read(reg::GLOBAL_SWENABLE),
                );
            }
            self.state = HdmiRxState::NoSignal;
            return Err(HdmiRxError::NoSignal);
        }

        // Clocks (idempotent) + power domain + pins. On the 5 Plus boot path
        // enable_all_peripherals already did this; the camera CLI can call us
        // standalone. Host builds (unit tests) have no CRU — skip there.
        #[cfg(target_os = "none")]
        crate::drivers::cru_rk3588::enable_hdmi_rx();
        self.configure_pins();

        #[cfg(target_os = "none")]
        let dg = diag::first();
        #[cfg(not(target_os = "none"))]
        let dg = false;

        #[cfg(target_os = "none")]
        if dg {
            diag::hex("hdmirx: swenable", rx_read(reg::GLOBAL_SWENABLE));
        }

        // Hold the PHY in reset/power-down while the controller is set up.
        rx_write(
            reg::PHY_CONFIG,
            rx_read(reg::PHY_CONFIG) | PHY_RESET | PHY_PDDQ | PHY_HDMI_DISABLE,
        );

        // Mask every interrupt source (poll-based driver) and clear statuses.
        for m in [
            reg::MAINUNIT_0_INT_MASK_N,
            reg::MAINUNIT_1_INT_MASK_N,
            reg::MAINUNIT_2_INT_MASK_N,
            reg::AVPUNIT_0_INT_MASK_N,
            reg::AVPUNIT_1_INT_MASK_N,
            reg::PKT_0_INT_MASK_N,
            reg::PKT_1_INT_MASK_N,
            reg::PKT_2_INT_MASK_N,
            reg::SCDC_INT_MASK_N,
            reg::CEC_INT_MASK_N,
        ] {
            rx_write(m, 0);
        }
        rx_write(reg::MAINUNIT_0_INT_CLEAR, 0xFFFF_FFFF);
        rx_write(reg::MAINUNIT_2_INT_CLEAR, 0xFFFF_FFFF);

        // Explicit unit enables. Mainline relies on post-reset defaults and
        // never writes this register; we program it deliberately (silicon
        // verification item — see file header).
        rx_write(
            reg::GLOBAL_SWENABLE,
            SWENABLE_PHYCTRL
                | SWENABLE_TMDS
                | SWENABLE_DATAPATH
                | SWENABLE_PKTFIFO
                | SWENABLE_AVPUNIT
                | SWENABLE_MAIN,
        );

        // HDCP2 routing override (mainline: "errors if not configured").
        rx_write(
            reg::HDCP2_CONFIG,
            rx_read(reg::HDCP2_CONFIG) | HDCP2_SWITCH_OVR_EN,
        );
        // DDC/SCDC slave timing + sink version 1 (HDMI 2.0 SCDC present).
        rx_write(reg::I2C_SLAVE_CONFIG1, (0x80 << 8) | 0x15);
        rx_write(reg::SCDC_REGBANK_CONFIG0, 1);

        // CMU timer base (mainline programs the iref frequency, then waits
        // for the locked IRQ; we poll the status bit).
        rx_write(reg::GLOBAL_TIMER_REF_BASE, TIMER_REF_BASE_HZ);
        rx_write(
            reg::MAINUNIT_0_INT_MASK_N,
            rx_read(reg::MAINUNIT_0_INT_MASK_N) | MU0_STATUS_TIMER_BASE_LOCKED,
        );
        rx_write(reg::MAINUNIT_0_INT_CLEAR, MU0_STATUS_TIMER_BASE_LOCKED);
        let mut n = 0u32;
        while rx_read(reg::MAINUNIT_0_INT_STATUS) & MU0_STATUS_TIMER_BASE_LOCKED == 0 {
            n += 1;
            if n > 200_000 {
                // Non-fatal: frequency readout will be off; capture still works.
                break;
            }
            spin_us(1);
        }
        rx_write(reg::MAINUNIT_0_INT_CLEAR, MU0_STATUS_TIMER_BASE_LOCKED);
        rx_write(reg::MAINUNIT_0_INT_MASK_N, 0);

        // CMU stability margins, descrambler select, error detection,
        // deframer vsync filter — all per mainline `hdmirx_controller_init`.
        rx_write(reg::CMU_CONFIG0, (2 << 16) | (1 << 9));
        rx_write(reg::DESCRAND_EN_CONTROL, 1);
        rx_write(reg::CED_CONFIG, (1 << 27) | (1 << 25) | (1 << 24) | 0x10);
        rx_write(reg::DEFRAMER_CONFIG0, (1 << 8) | 3);

        if !self.sink_ready {
            self.setup_sink();
        }

        // PHY power-up sequence. The cr_para liveness probe lives inside it:
        // the port only answers once the PHY is out of reset and its SRAM is
        // released (2026-11-06: probing while PHY_RESET|PDDQ were still held
        // reported "cr_para DEAD" regardless of clocks; board-verify pending).
        if !self.phy_powerup() {
            PHY_DEAD.store(true, core::sync::atomic::Ordering::Release);
            #[cfg(target_os = "none")]
            if dg {
                diag::line("hdmirx: PHY cr_para DEAD (clock/reset/SRAM?)");
            }
            self.state = HdmiRxState::NoSignal;
            return Err(HdmiRxError::NoSignal);
        }
        PHY_DEAD.store(false, core::sync::atomic::Ordering::Release);
        #[cfg(target_os = "none")]
        if dg {
            diag::line("hdmirx: PHY cr_para alive");
        }
        #[cfg(target_os = "none")]
        if dg {
            diag::hex("hdmirx: phy_status (ack bits)", rx_read(reg::PHY_STATUS));
            diag::hex("hdmirx: scdc", rx_read(reg::SCDC_CONFIG));
        }

        // Wait for TMDS lock (mainline `hdmirx_wait_lock`, poll flavour):
        // TMDS valid+stable and the qp-clock locked. ~300 ms budget.
        let mut n = 0u32;
        loop {
            let mu = rx_read(reg::MAINUNIT_STATUS);
            let cmu = rx_read(reg::CMU_STATUS);
            if mu & MU_STATUS_TMDSVALID_STABLE != 0 && cmu & CMU_STATUS_TMDSQPCLK_LOCKED != 0 {
                break;
            }
            n += 1;
            if n > 300_000 {
                #[cfg(target_os = "none")]
                if dg {
                    diag::hex("hdmirx: NO TMDS LOCK mainunit_status", mu);
                    diag::hex("hdmirx: NO TMDS LOCK cmu_status", cmu);
                }
                self.state = HdmiRxState::NoSignal;
                return Err(HdmiRxError::NotLocked);
            }
            spin_us(1);
        }

        // Detected timing from the DMA status registers (mainline
        // `hdmirx_get_timings` — VMON is not used by mainline either).
        let s2 = rx_read(reg::DMA_STATUS2);
        let s4 = rx_read(reg::DMA_STATUS4);
        let s5 = rx_read(reg::DMA_STATUS5);
        let (w, h) = ((s2 >> 16) & 0xFFFF, s2 & 0xFFFF);
        let (hsync, vsync) = ((s4 >> 16) & 0xFFFF, s4 & 0xFFFF);
        let (hbp, vbp) = ((s5 >> 16) & 0xFFFF, s5 & 0xFFFF);
        #[cfg(target_os = "none")]
        if dg {
            diag::hex("hdmirx: TMDS LOCKED, dma_status2 (w/h)", s2);
            diag::hex("hdmirx: dma_status4 (sync)", s4);
            diag::hex("hdmirx: dma_status5 (porch)", s5);
        }
        if !timing_sane(w, h, hsync, vsync, hbp, vbp) {
            #[cfg(target_os = "none")]
            if dg {
                diag::line("hdmirx: timing insane");
            }
            self.state = HdmiRxState::NoSignal;
            return Err(HdmiRxError::NotLocked);
        }
        let s11 = rx_read(reg::DMA_STATUS11);
        let depth = (s11 >> 3) & 0xF;
        let field_type = (s11 >> 7) & 0x3;
        let interlaced = field_type % 2 == 1;
        self.format = HdmiInputFormat {
            width: w as u16,
            height: h as u16,
            pix_clk_khz: pixclk_khz_from_cmu(
                rx_read(reg::CMU_TMDSQPCLK_FREQ),
                depth,
                (s11 & 0b111) == 1, // YUV420 input doubles the ratio
            ),
            interlaced,
        };
        self.pitch = aligned_pitch(w as usize, self.bytes_per_pixel());
        // One-shot datapath reset once the AVI infoframe has settled
        // (mainline resets the datapath after lock, before DMA config).
        rx_write(reg::GLOBAL_SWRESET_REQUEST, 1 << 12);
        spin_ms(50);
        self.state = HdmiRxState::Locked;
        Ok(self.format)
    }

    /// Set the DMA capture buffer.
    ///
    /// `buf_phys` must point to a physically contiguous region of at least
    /// `pitch() × height` bytes (pitch = ALIGN(width × bpp, 64)).
    pub fn set_capture_buffer(&mut self, buf_phys: usize) {
        // The DMA_CONFIG2/3 base registers are 32-bit raw PAs and the DMA
        // writer bypasses the CPU MMU: a buffer below the floor lands in the
        // TF-A BL31 carve-out (board 2026-10-09), and a >=4 GiB pointer would
        // silently truncate there via the mask below. Caller bug — panic.
        let pa = buf_phys as u64;
        assert!(
            pa >= DMA_FLOOR_PA && pa <= u32::MAX as u64,
            "hdmirx: capture buffer PA {pa:#x} outside [0x{DMA_FLOOR_PA:#x}, 4GiB): would corrupt the BL31 carve-out"
        );
        self.dma_base = buf_phys;
        rx_write(reg::DMA_CONFIG2, (buf_phys & 0xFFFF_FFFF) as u32);
        // Single-plane RGB: CbCr base mirrors Y (mainline does the same).
        rx_write(reg::DMA_CONFIG3, (buf_phys & 0xFFFF_FFFF) as u32);
    }

    /// DMA control register value for the selected store format.
    fn dma_config6(&self, enable: bool) -> u32 {
        // RB swap is set for every RGB store format in mainline ("uv_swap, rb
        // can not swap" only applies to NV16). Flip DMA_CFG6_RB_SWAP here if
        // a bring-up shows swapped R/B on screen.
        let mut v = DMA_CFG6_RB_SWAP;
        if enable {
            v |= DMA_CFG6_DMA_EN;
        }
        v
    }

    /// Program the shared DMA capture configuration (mainline
    /// `hdmirx_dma_config`): store format, lock frame count, line flag.
    fn program_dma(&self) {
        let h = self.format.height as u32;
        rx_write(
            reg::DMA_CONFIG1,
            DMA_CFG1_UV_WID | DMA_CFG1_Y_WID | self.store_format_bits() | DMA_CFG1_ABANDON_EN,
        );
        rx_write(
            reg::DMA_CONFIG7,
            (2 << 0) | (((h / 2).max(1) & 0xFFFF) << 16), // LOCK_FRAME_NUM=2
        );
        // Poll-based: leave every DMA interrupt source disabled.
        rx_write(reg::DMA_CONFIG4, 0);
        rx_write(reg::DMA_CONFIG5, 0xFFFF_FFFF); // clear stale status
        rx_write(reg::CED_DYN_CONTROL, 1);
    }

    /// Wait until the DMA reports the input locked (LOCK_FRAME_NUM
    /// consecutive good frames), up to ~500 ms.
    fn wait_dma_lock(&self) -> bool {
        let mut n = 0u32;
        while rx_read(reg::DMA_STATUS10) & DMA_STATUS10_HDMIRX_LOCK == 0 {
            n += 1;
            if n > 500_000 {
                return false;
            }
            spin_us(1);
        }
        true
    }

    /// Capture a single frame from the HDMI input into the buffer set by
    /// `set_capture_buffer`. Blocks until the frame is complete.
    pub fn capture_frame(&mut self) -> Result<(), HdmiRxError> {
        if self.state == HdmiRxState::NoSignal {
            return Err(HdmiRxError::NoSignal);
        }
        if self.dma_base == 0 {
            return Err(HdmiRxError::Timeout);
        }

        self.program_dma();
        rx_write(reg::DMA_CONFIG6, self.dma_config6(true));
        if !self.wait_dma_lock() {
            rx_write(reg::DMA_CONFIG6, self.dma_config6(false));
            return Err(HdmiRxError::NotLocked);
        }

        // The DMA now writes frames continuously into our buffer; wait for
        // one DMA-idle (frame-done) event, then stop.
        rx_write(reg::DMA_CONFIG5, 0xFFFF_FFFF);
        let mut n = 0u32;
        loop {
            let sts = rx_read(reg::DMA_STATUS1);
            if sts & DMA_STATUS_FIFO_OVERFLOW != 0 {
                rx_write(reg::DMA_CONFIG6, self.dma_config6(false));
                return Err(HdmiRxError::FifoOverflow);
            }
            if sts & DMA_STATUS_IDLE != 0 {
                break;
            }
            n += 1;
            if n > 500_000 {
                rx_write(reg::DMA_CONFIG6, self.dma_config6(false));
                return Err(HdmiRxError::Timeout);
            }
            spin_us(1);
        }
        rx_write(reg::DMA_CONFIG5, 0xFFFF_FFFF);
        rx_write(reg::DMA_CONFIG6, self.dma_config6(false));
        self.state = HdmiRxState::Capturing;
        Ok(())
    }

    /// Start continuous DMA capture (frames written to the buffer in a loop).
    pub fn start_continuous(&mut self) -> Result<(), HdmiRxError> {
        if self.state == HdmiRxState::NoSignal {
            return Err(HdmiRxError::NoSignal);
        }
        if self.dma_base == 0 {
            return Err(HdmiRxError::Timeout);
        }
        self.program_dma();
        rx_write(reg::DMA_CONFIG6, self.dma_config6(true));
        if !self.wait_dma_lock() {
            rx_write(reg::DMA_CONFIG6, self.dma_config6(false));
            return Err(HdmiRxError::NotLocked);
        }
        rx_write(reg::DMA_CONFIG5, 0xFFFF_FFFF);
        self.state = HdmiRxState::Capturing;
        Ok(())
    }

    /// Stop DMA capture.
    pub fn stop(&mut self) {
        rx_write(reg::DMA_CONFIG6, self.dma_config6(false));
        if self.state == HdmiRxState::Capturing {
            self.state = HdmiRxState::Locked;
        }
    }

    /// Return the detected input format.
    pub fn format(&self) -> HdmiInputFormat {
        self.format
    }
    /// Return the current state.
    pub fn state(&self) -> HdmiRxState {
        self.state
    }

    /// Check if an HDMI source is actively driving TMDS (qp-clock locked).
    /// Cheaper than `init()` — safe to poll.
    pub fn is_connected(&self) -> bool {
        rx_read(reg::CMU_STATUS) & CMU_STATUS_TMDSQPCLK_LOCKED != 0
    }

    /// Poll for a new captured frame (non-blocking, continuous mode).
    ///
    /// Returns `true` if a frame was completed since the last poll.
    pub fn poll_frame_done(&self) -> bool {
        let sts = rx_read(reg::DMA_STATUS1);
        if sts & DMA_STATUS_IDLE != 0 {
            rx_write(reg::DMA_CONFIG5, DMA_STATUS_IDLE);
            true
        } else {
            false
        }
    }
}
