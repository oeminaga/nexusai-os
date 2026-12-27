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
///  - GLOBAL_SWENABLE is never written whole by mainline or the BSP (only
///    AUDIO/CEC update-bits); until 2026-12-16 we wrote it whole, which set
///    TMDS (bit 13) and cleared CEC (16), HDCP (10) and AUDIO (9) against
///    the reset value 0x211F01. Since 2026-12-16 it is left at reset (the
///    first lock prints it; expect 0x00211F01). BOARD-UNVERIFIED.
///  - Byte order (board 2026-12-17, 5 Plus: a Golden Gate wallpaper over
///    DVI 1080p, a menu bar over HDMI 4K60): the RGB888 store holds B,G,R
///    in memory - mainline's BGR24 - and DMA_CONFIG6 RB_SWAP does NOT
///    change it (the same icon read ff7c6d with the bit set and clear).
///    Readers convert (`RGB888_STORE_IS_BGR`). RB_SWAP stays set as
///    mainline sets it; `camera hdmi rbswap on|off|reset` remains as a
///    RAM-only A/B. ARGB8888 order not yet seen on a board.
///  - `GLOBAL_TIMER_REF_BASE` is programmed with the mainline constant
///    (428571429); a wrong ref clock only skews the reported pixel clock.
///  - Pinmux: GPIO3_PD1..PD4 (cec/scl/sda/hpdin) set to mux 5 (hdmim1_rx).
///  - Audio capture is out of scope (video-only; mainline lacks it too).
///  - ALL-ZERO FRAMES (board 2026-12-16, image 154ed1ec, 5 Plus): 720p RGB
///    locked, 600 whole frames written by the DMA, every byte zero. Not
///    settled. Changes since, each mainline/BSP behaviour, none run on a
///    board: GLOBAL_SWENABLE left at reset, the EDID's DDC address kept
///    (63b2b056); four DT resets pulsed before the first programming, the
///    AXI reset pulsed after every lock, masked controller-init writes, the
///    three missing DT clocks ungated, the timer-base result printed
///    (2026-12-16). Board tools: `camera hdmi regs` (read-only dump + every
///    byte of the last frame) and the RAM-only switches `camera hdmi
///    mute|hdcp|tmds|grf|hpd|edid` (A/B section at the end of this file).
///    Run order: `camera hdmi`, `camera capture`, `camera hdmi regs`; a
///    black frame then `camera hdmi mute FF00FF` + capture: magenta = the
///    receiver mutes (try `hdcp off`, `grf bsp`), still black = no data
///    reaches the video stage or the source sends black (check the char
///    error counters, `camera hdmi edid`, the source's own output).

// ── MMIO bases ──────────────────────────────────────────────────────────────

/// DW-HDMI-RX controller base (RK3588 TRM §32; mainline `hdmi_receiver`).
const HDMIRX_BASE: usize = 0xFDEE_0000;
/// SYS_GRF — PHY SRAM status/control (base already used by vop2_rk3588).
const SYS_GRF_BASE: usize = 0xFD58_C000;
/// VO1_GRF — routes the DDC (EDID) lines into the controller.
const VO1_GRF_BASE: usize = 0xFD5A_8000;

// ── Register offsets (mainline snps_hdmirx.h) ───────────────────────────────

mod reg {
    /// Global software reset request.
    pub const GLOBAL_SWRESET_REQUEST: usize = 0x0020;
    /// Global unit enables (main_enable, avpunit, pktfifo, datapath, tmds,
    /// cec, phyctrl). Read only (probe + diagnostics) since 2026-12-16;
    /// see the header note.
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
    /// Video processor sync-polarity overrides (mainline `VIDEO_CONFIG2`).
    pub const VIDEO_CONFIG2: usize = 0x042c;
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
    // 2026-12-17 (4K60 path), mainline snps_hdmirx.h / BSP rk_hdmirx.h:
    /// SCDC status 3: bit 0 clock detected, bits 1-3 channel 0-2 locked
    /// (BSP rk_hdmirx.c:4688-4708).
    pub const SCDC_REGBANK_STATUS3: usize = 0x0594;
    /// Character error counts ch0 [14:0] valid b15, ch1 [30:16] valid b31;
    /// ch2 in the next word. No name in either header: the BSP reads them
    /// by raw offset (rk_hdmirx.c:4710-4717) [U].
    pub const SCDC_CED_CH01: usize = 0x0598;
    pub const SCDC_CED_CH2: usize = 0x059c;
    /// Deframer status: OPMODE [6:4] (0 = DVI).
    pub const DEFRAMER_STATUS: usize = 0x027c;
    /// AVI infoframe words; PH2_1 is read first (the snapshot latch,
    /// rk_hdmirx.c:910-913).
    pub const PKTDEC_AVIIF_PH2_1: usize = 0x1200;
    pub const PKTDEC_AVIIF_PB3_0: usize = 0x1204;
    pub const PKTDEC_AVIIF_PB7_4: usize = 0x1208;
    /// VMON IRQ threshold controls (BSP rk_hdmirx.h:297-305).
    pub const VMON_CONTROL: usize = 0x1560;
    pub const VMON_CONTROL2: usize = 0x1564;
    /// Packet decoder interrupt status / clear (bit 11 AVI received).
    pub const PKT_2_INT_STATUS: usize = 0x50a0;
    pub const PKT_2_INT_CLEAR: usize = 0x50a8;
}

// GRF registers (hiword-masked writes).
const SYS_GRF_SOC_CON1: usize = 0x0304;
const SYS_GRF_SOC_STATUS1: usize = 0x0384;
const VO1_GRF_VO1_CON2: usize = 0x0008;

// ── Bit definitions ─────────────────────────────────────────────────────────

const PHY_RESET: u32 = 1 << 0;
const PHY_PDDQ: u32 = 1 << 1;
const PHY_HDMI_DISABLE: u32 = 1 << 8;
const PHY_RXDATA_WIDTH: u32 = 1 << 15;
const PHY_TMDS_CLOCK_RATIO: u32 = 1 << 16;
const PHY_STATUS_PDDQ_ACK: u32 = 1 << 0;
const PHY_STATUS_HDMI_DISABLE_ACK: u32 = 1 << 1;

const SCDC_HPDLOW: u32 = 1 << 1;
/// CORE_CONFIG: HPD output level to the source (mainline `CORE_CONFIG` 0x50).
const CORE_CONFIG: usize = 0x0050;
const SCDC_POWERPROVIDED: u32 = 1 << 0;
const SCDC_TMDSBITCLKRATIO: u32 = 1 << 1;

const HDCP2_SWITCH_OVR_VALUE: u32 = 1 << 2;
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

/// DMA_CONFIG1 fields this driver owns (mainline updates only these and
/// keeps the rest at their reset values): UV_WID [31:28], Y_WID [27:24],
/// DDR_STORE_FORMAT [15:12], ABANDON_EN [0].
const DMA_CFG1_OWNED: u32 = (0xF << 28) | (0xF << 24) | (0xF << 12) | 1;

const DMA_CFG6_RB_SWAP: u32 = 1 << 9;
const DMA_CFG6_HSYNC_TOGGLE: u32 = 1 << 5;
const DMA_CFG6_VSYNC_TOGGLE: u32 = 1 << 4;
const DMA_CFG6_DMA_EN: u32 = 1 << 1;

/// DMA_CONFIG7: LOCK_FRAME_NUM [11:0], LINE_FLAG_NUM [31:16].
const DMA_CFG7_LOCK_FRAME_MASK: u32 = 0xFFF;
const DMA_CFG7_LINE_FLAG_MASK: u32 = 0xFFFF << 16;

/// VIDEO_CONFIG2 sync-polarity override bits (mainline `hdmirx_toggle_polarity`).
const VPROC_POL_OVR_ALL: u32 = 0xF << 16;
const VPROC_POL_OVR_EN: u32 = (1 << 18) | (1 << 16);

/// DMA_CONFIG4 interrupt enables / DMA_STATUS1 bits (mainline
/// `hdmirx_start_streaming`). The GIC line is never enabled, so nothing is
/// delivered; they are set because the status bits are what we poll.
const DMA_INT_LINE_FLAG: u32 = 1 << 8;
const DMA_STATUS_IDLE: u32 = 1 << 7;
const DMA_INT_LOCK_DISABLE: u32 = 1 << 6;
const DMA_INT_LAST_FRAME_AXI_UNFINISH: u32 = 1 << 5;
const DMA_STATUS_FIFO_OVERFLOW: u32 = 1 << 2;
const DMA_INT_FIFO_UNDERFLOW: u32 = 1 << 1;
const DMA_INT_AXI_ERROR: u32 = 1 << 0;
const DMA_INT_ALL: u32 = DMA_INT_LINE_FLAG
    | DMA_STATUS_IDLE
    | DMA_INT_LOCK_DISABLE
    | DMA_INT_LAST_FRAME_AXI_UNFINISH
    | DMA_STATUS_FIFO_OVERFLOW
    | DMA_INT_FIFO_UNDERFLOW
    | DMA_INT_AXI_ERROR;

/// Frames that come out zeroed after the DMA is first enabled (mainline
/// `FILTER_FRAME_CNT`): skipped before the first frame is handed out.
const FILTER_FRAME_CNT: u32 = 6;

/// What one `stream_poll` status read saw since the previous one (pure input
/// of `StreamRing`). `end`/`line` are latched events, so a poll cannot tell
/// their order or how many of each happened; `odd` = the frame-end size read
/// at this poll differed from the lock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RingEvents {
    pub line: bool,
    pub end: bool,
    pub damage: bool,
    pub odd: bool,
}

/// What `stream_poll` does after a status read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingStep {
    Nothing,
    /// Write buffer `n`'s address now, then clear the frame-end status bit
    /// (a frame end between the status read and the write must not count as
    /// one after it).
    Program(usize),
    /// Buffer `i` holds one whole frame that no DMA write touches until a
    /// later poll programs `i` again.
    HandOut(usize),
}

/// Two-buffer stream bookkeeping, pure so the host tests can drive it at any
/// poll rate (2026-12-16 review). The first version handed a frame out only
/// after a poll saw a line flag alone and the next one a frame end alone, so
/// a caller polling less than twice a frame (`det_svc` at one poll per 15 ms
/// tick, a 60 Hz source) got no frame at all. This one needs no event order
/// within a poll:
///
/// * an address written at a poll is latched by every frame that starts
///   after that write; so the first frame end seen at a LATER poll ends the
///   last frame on the current buffer, and the frame after it writes the new
///   one (`cur` moves on);
/// * the new buffer is only written again (`Program`) after a line flag seen
///   at a poll AFTER the one that moved `cur`: that line flag belongs to a
///   frame that started after the frame end, i.e. one that latched `cur`.
///   Without it a quick poll could re-point the DMA before any frame used
///   `cur`, and `cur` would later be handed out holding an OLD frame;
/// * the buffer handed out is programmed again at the next poll at the
///   earliest, so the caller copies it before polling again.
///
/// The frame handed out is the one in flight when the next buffer was
/// programmed (or the one that had just ended): it started at most one frame
/// period before that `Program` poll (`take_armed`). At most one frame per
/// two polls is handed out when polls are a frame or more apart; at a fast
/// poll every frame is.
#[derive(Clone, Copy, Debug)]
pub struct StreamRing {
    cur: usize,
    pending: Option<usize>,
    /// A line flag was seen at a poll after the one that moved `cur`.
    started: bool,
    /// Polls that saw a frame end since DMA_EN (<= the real count).
    pub frames: u32,
    /// A FIFO/AXI error or a size difference was seen while the frame on
    /// `cur` may have been written.
    damaged: bool,
    /// A `Program` happened since the last `take_armed`.
    armed: bool,
}

impl StreamRing {
    /// Buffer 0 was programmed before DMA_EN.
    pub const fn new() -> Self {
        Self {
            cur: 0,
            pending: None,
            started: false,
            frames: 0,
            damaged: false,
            armed: false,
        }
    }

    pub fn step(&mut self, ev: RingEvents) -> RingStep {
        let bad = ev.damage || (ev.end && ev.odd);
        // Frame ends seen at earlier polls only: the frame handed out now
        // ended no earlier than the last of them, so this bounds its index
        // from below (the first FILTER_FRAME_CNT come out zeroed).
        let seen_before = self.frames;
        if ev.end {
            self.frames = self.frames.saturating_add(1);
        }
        if let Some(n) = self.pending {
            if ev.end {
                let out =
                    (seen_before > FILTER_FRAME_CNT && !self.damaged && !bad).then_some(self.cur);
                self.cur = n;
                self.pending = None;
                self.started = false;
                // Errors seen now may lie in a frame on the new buffer.
                self.damaged = bad;
                return out.map_or(RingStep::Nothing, RingStep::HandOut);
            }
            self.damaged |= bad;
            return RingStep::Nothing;
        }
        self.damaged |= bad;
        if ev.line {
            self.started = true;
        }
        if self.started {
            let n = 1 - self.cur;
            self.pending = Some(n);
            self.armed = true;
            return RingStep::Program(n);
        }
        RingStep::Nothing
    }

    /// True once after a poll that returned `Program`: the frame handed out
    /// next started at most one frame period before that poll.
    pub fn take_armed(&mut self) -> bool {
        core::mem::replace(&mut self.armed, false)
    }
}

impl Default for StreamRing {
    fn default() -> Self {
        Self::new()
    }
}

const DMA_STATUS10_HDMIRX_LOCK: u32 = 1 << 3;

/// DEFRAMER_CONFIG0 fields set by the BSP only (rk_hdmirx.h:137-146):
/// VS_CNT_THR_QST [27:20], HS_FILTER_ORDER_QST [3:2].
const DEFRAMER_VS_CNT_THR_MASK: u32 = 0xFF << 20;
const DEFRAMER_HS_FILTER_ORDER_MASK: u32 = 0x3 << 2;
/// VMON_CONTROL bit 24 VMON_IRQ_THR (BSP rk_hdmirx.h:300).
const VMON_IRQ_THR: u32 = 1 << 24;
/// PKT_2_INT_* bit 11: AVI infoframe received (mainline snps_hdmirx.h:392).
const PKTDEC_AVIIF_RCV: u32 = 1 << 11;

/// DMA_CONFIG11 (mainline snps_hdmirx.h): EDID_READ_EN [8], EDID_WRITE_EN
/// [7], EDID_SLAVE_ADDR [6:0] = the DDC address the EDID RAM answers at.
const EDID_READ_EN: u32 = 1 << 8;
const EDID_WRITE_EN: u32 = 1 << 7;
const EDID_SLAVE_ADDR_MASK: u32 = 0x7F;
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

/// Read-modify-write of the bits in `mask` (mainline `hdmirx_update_bits`).
/// The DMA registers carry fields this driver does not own; writing them
/// whole (as before 2026-12-16) zeroed those fields.
#[inline]
fn rx_update(offset: usize, mask: u32, val: u32) {
    rx_write(offset, (rx_read(offset) & !mask) | (val & mask));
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

/// EDID programmed + HPD asserted, once per boot for the whole receiver
/// (2026-12-16). Until then this was a field of each `HdmiRx`: the camera,
/// the hotplug poller, `video_source` (one handle per call) and `det_svc`
/// (one per `detect on`) each pulled HPD low for 100 ms and rewrote the
/// EDID, so the source re-trained after every new handle - which fits the
/// boot probe's NO LOCK with a source connected (board 2026-12-16).
/// Mainline asserts HPD once at probe and again only when the EDID changes.
/// Nothing clears it: no path here resets the controller (GLOBAL_SWRESET
/// only resets the datapath, bit 12). BOARD-UNVERIFIED.
static SINK_READY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The EDID profile the receiver should present (`EdidProfile as u8`),
/// RAM only (2026-12-17). Boots as UHD60 (owner decision); set to UHD30 by
/// the failure ladder (`LinkLadder`, two failed scrambled locks) or by
/// `camera hdmi edid uhd30`; back to UHD60 only by `camera hdmi edid uhd60`
/// or a reboot. BOARD-UNVERIFIED.
static EDID_PROFILE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// The profile whose bytes are in the EDID RAM: 0 = none yet, else
/// `profile + 1` (2026-12-17). The EDID is written once per boot and again
/// only when `EDID_PROFILE` differs: every write needs an HPD-low window,
/// and each one makes the source re-read the EDID and retrain (seconds at
/// 4K60). Kept apart from `SINK_READY` (HPD asserted once) so a profile
/// change rewrites the EDID without the first-init reset pulse.
static EDID_WRITTEN: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Result of the read back after the last EDID write (2026-12-17): bytes
/// that differed from what was written, `u32::MAX` = never read back. The
/// read pointer restarting at 0 on EDID_READ_EN is assumed from mainline's
/// debug dump (snps_hdmirx.c:575-585) [U]; if this reads non-zero on the
/// board with a source that shows our EDID correctly, the assumption is the
/// thing that is wrong, not the RAM.
static EDID_READBACK_BAD: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(u32::MAX);

/// Failed scrambled lock waits on UHD60 since the last lock (`LinkLadder`,
/// 2026-12-17), across `init` calls.
static SCRAMBLED_FAILS: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// The failure ladder pulsed HPD (or rewrote the EDID in an HPD window)
/// since the source's +5 V was last seen absent or the last lock (review
/// 2026-12-17): one pulse per plug-in, not one per `init`. Before, the
/// hotplug poller's 20 s retry pulsed HPD each time - the source re-read
/// the EDID every 20 s and the console stalled ~6.4 s per retry. With no
/// detect pad only a lock clears it.
static HPD_PULSED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Times a stream or frame wait found the source's SCDC ratio different
/// from the PHY's and re-locked (`ratio_mismatch_bits`, 2026-12-17).
static RATIO_RELOCKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Times the failure ladder switched the EDID to UHD30 this boot.
static DOWNGRADES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// (scrambled-lock failures counted, ratio re-locks, automatic downgrades).
pub fn link_counters() -> (u8, u32, u32) {
    use core::sync::atomic::Ordering;
    (
        SCRAMBLED_FAILS.load(Ordering::Acquire),
        RATIO_RELOCKS.load(Ordering::Acquire),
        DOWNGRADES.load(Ordering::Acquire),
    )
}

/// The profile the receiver should present.
pub fn edid_profile() -> EdidProfile {
    EdidProfile::from_u8(EDID_PROFILE.load(core::sync::atomic::Ordering::Acquire))
}

/// The profile a source may have read: the one in the EDID RAM, else the
/// one about to be written (`phy_ratio_1_40`).
fn presented_profile() -> EdidProfile {
    edid_written().0.unwrap_or_else(edid_profile)
}

/// The profile in the EDID RAM (None before the first write) and the bytes
/// the last read back found different (None = not read back).
pub fn edid_written() -> (Option<EdidProfile>, Option<u32>) {
    use core::sync::atomic::Ordering;
    let w = EDID_WRITTEN.load(Ordering::Acquire);
    let bad = EDID_READBACK_BAD.load(Ordering::Acquire);
    (
        (w != 0).then(|| EdidProfile::from_u8(w - 1)),
        (bad != u32::MAX).then_some(bad),
    )
}

/// Generation of the receiver's register state (2026-12-16). Every `init()`
/// bumps it on entry (it stops the DMA, resets the PHY and the datapath and
/// reprograms the DMA format) and a handle keeps the value its own
/// successful `init` saw. A handle whose value is stale was superseded by
/// another handle's `init`: it reports `NoSignal` and never touches DMA_EN,
/// the buffer address or the format again, so it cannot restart a DMA
/// another handle programmed (e.g. a hotplug ARGB8888 4K init followed by
/// the camera's stream restart would have written a 35.4 MB frame into a
/// 25.3 MiB ring). BOARD-UNVERIFIED.
static INIT_GEN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Who drives the receiver's DMA (2026-12-16 single-owner token). There is
/// one receiver and four handle owners (camera, detection, hotplug poller,
/// boot `video_source`); before this the hotplug poller could re-`init`
/// under a running camera stream or detection session. The camera stream
/// and `detect on` take the token; while it is held the hotplug poller and
/// `camera hdmi hotplug show` skip init/attach/retry, `video_source`
/// refuses, and the camera and detection refuse each other. Taking it is a
/// non-blocking compare-and-swap: a refusal is reported at once, never
/// waited on (the console must stay live). BOARD-UNVERIFIED.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RxOwner {
    Camera = 1,
    Detect = 2,
}

static OWNER: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

impl RxOwner {
    fn from_u8(v: u8) -> Option<RxOwner> {
        match v {
            1 => Some(RxOwner::Camera),
            2 => Some(RxOwner::Detect),
            _ => None,
        }
    }

    /// Console name of the owner ("in use by the camera").
    pub fn name(self) -> &'static str {
        match self {
            RxOwner::Camera => "the camera (camera close)",
            RxOwner::Detect => "detection (detect off)",
        }
    }
}

/// Take the receiver for `who`. `Ok` when it was free or `who` already
/// holds it; `Err(holder)` otherwise. Never waits.
pub fn owner_take(who: RxOwner) -> Result<(), RxOwner> {
    use core::sync::atomic::Ordering;
    match OWNER.compare_exchange(0, who as u8, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => Ok(()),
        Err(v) if v == who as u8 => Ok(()),
        Err(v) => Err(RxOwner::from_u8(v).unwrap_or(who)),
    }
}

/// Give the receiver back, if `who` holds it (a no-op otherwise).
pub fn owner_release(who: RxOwner) {
    use core::sync::atomic::Ordering;
    let _ = OWNER.compare_exchange(who as u8, 0, Ordering::AcqRel, Ordering::Acquire);
}

/// The current holder, None when the receiver is free.
pub fn owner() -> Option<RxOwner> {
    RxOwner::from_u8(OWNER.load(core::sync::atomic::Ordering::Acquire))
}

/// Microseconds from the ARM generic counter.
#[cfg(target_os = "none")]
fn now_us() -> u64 {
    let f = crate::arch::aarch64::counter_frequency_hz().max(1);
    let v = crate::arch::aarch64::counter_value();
    (v / f) * 1_000_000 + (v % f) * 1_000_000 / f
}

/// Host builds have no counter: a call counter keeps deadline loops finite.
#[cfg(not(target_os = "none"))]
fn now_us() -> u64 {
    use core::sync::atomic::{AtomicU64, Ordering};
    static T: AtomicU64 = AtomicU64::new(0);
    T.fetch_add(1, Ordering::Relaxed)
}

/// Delay by the generic counter. Until 2026-12-16 this was a loop of 2400
/// spin hints per µs "calibrated" for a fast boot CPU; on the 5 Plus it ran
/// about 27x slow, so a "500 ms" DMA wait in `camera stream` took 13.6 s.
fn spin_us(us: u64) {
    let end = now_us().saturating_add(us);
    while now_us() < end {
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
    static TIMING: AtomicBool = AtomicBool::new(false);
    static CAPTURE: AtomicBool = AtomicBool::new(false);
    static LOCKED: AtomicBool = AtomicBool::new(false);
    static FRAME: AtomicBool = AtomicBool::new(false);
    static NONRGB: AtomicBool = AtomicBool::new(false);
    static INTERLACED: AtomicBool = AtomicBool::new(false);
    /// Once per boot: an input refused because it is not RGB (2026-12-16).
    pub fn once_nonrgb() -> bool {
        !NONRGB.swap(true, Ordering::Relaxed)
    }
    /// Once per boot: an input refused because it is interlaced.
    pub fn once_interlaced() -> bool {
        !INTERLACED.swap(true, Ordering::Relaxed)
    }
    /// Once per boot: the first successful lock (format + input colour).
    pub fn once_locked() -> bool {
        !LOCKED.swap(true, Ordering::Relaxed)
    }
    /// Once per boot: the content check of the first streamed frame.
    pub fn once_frame() -> bool {
        !FRAME.swap(true, Ordering::Relaxed)
    }
    /// Once per boot: a locked source whose timing never became valid.
    pub fn once_timing() -> bool {
        !TIMING.swap(true, Ordering::Relaxed)
    }
    /// Once per boot: a capture that saw no complete frame.
    pub fn once_capture() -> bool {
        !CAPTURE.swap(true, Ordering::Relaxed)
    }
    static AXI_EDID: AtomicBool = AtomicBool::new(false);
    /// Once per boot: the post-lock DMA reset changed DMA_CONFIG11.
    pub fn once_axi_edid() -> bool {
        !AXI_EDID.swap(true, Ordering::Relaxed)
    }
    static AXI_RELOCK: AtomicBool = AtomicBool::new(false);
    /// Once per boot: no lock within 500 ms of the post-lock DMA reset.
    pub fn once_axi_relock() -> bool {
        !AXI_RELOCK.swap(true, Ordering::Relaxed)
    }
    static RATIO: AtomicBool = AtomicBool::new(false);
    /// Once per boot: a post-lock TMDS ratio change (2026-12-17).
    pub fn once_ratio() -> bool {
        !RATIO.swap(true, Ordering::Relaxed)
    }
    static DOWNGRADE: AtomicBool = AtomicBool::new(false);
    /// Once per boot: the ladder's switch to the UHD30 EDID (2026-12-17).
    pub fn once_downgrade() -> bool {
        !DOWNGRADE.swap(true, Ordering::Relaxed)
    }
    static NOLOCK: AtomicBool = AtomicBool::new(false);
    /// Once per boot: the wide NO LOCK dump (2026-12-17).
    pub fn once_nolock() -> bool {
        !NOLOCK.swap(true, Ordering::Relaxed)
    }
    static AVI: AtomicBool = AtomicBool::new(false);
    /// Once per boot: no AVI infoframe within 300 ms of a lock.
    pub fn once_avi() -> bool {
        !AVI.swap(true, Ordering::Relaxed)
    }
    static SIZE: AtomicBool = AtomicBool::new(false);
    /// Once per boot: a frame end whose DMA size differed from the lock.
    pub fn once_size() -> bool {
        !SIZE.swap(true, Ordering::Relaxed)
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
/// `hdmirx_check_timing_valid` (garbage-in/garbage-out guard before trusting
/// the DMA status registers after a fresh lock). 2026-12-16: hsync and vsync
/// must be non-zero as in mainline (`!bt->hsync || ...`); a zero sync width
/// is what the registers read before the hardware has measured them.
/// Front porches (mainline checks them too) are not read here.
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
        && (1..=200).contains(&hsync)
        && (1..=100).contains(&vsync)
        && hbackporch <= 3000
        && vbackporch <= 3000
        && hbackporch > 0
        && vbackporch > 0
}

/// The source's SCDC TMDS_Bit_Clock_Ratio (SCDC_REGBANK_STATUS1 bit 1)
/// differs from the PHY's TMDS_CLOCK_RATIO (PHY_CONFIG bit 16)
/// (2026-12-17, pure). The PHY copy is made at every lock-wait round
/// (`tmds_clk_ratio_config`); after the lock nothing copied it, so a
/// source that changed mode on the fly (4K60 <-> 1080p: ratio 1/40 <->
/// 1/10) kept a PHY at the wrong ratio. The stream / frame waits now check
/// this and re-lock (the polled form of mainline's SCDCTMDSCCFG_CHG
/// handler, snps_hdmirx.c:1911-1922). BOARD-UNVERIFIED.
///
/// Review 2026-12-17: compares against `phy_ratio_1_40`, not the raw SCDC
/// bit, so a stale 1/40 under the UHD30 EDID is never "followed".
pub fn ratio_mismatch_bits(scdc_status1: u32, phy_config: u32, presented: EdidProfile) -> bool {
    phy_ratio_1_40(scdc_status1, presented) != (phy_config & PHY_TMDS_CLOCK_RATIO != 0)
}

/// The TMDS clock ratio the PHY must run at (true = 1/40) from the source's
/// SCDC TMDS_Bit_Clock_Ratio and the EDID the source was shown (review
/// 2026-12-17, pure). The UHD30 EDID has no HF-VSDB, so SCDC_Present = 0
/// and the TMDS character rate is capped at 340 MHz: a source may then
/// neither scramble nor use 1/40, and must leave SCDC alone - so a 1/40
/// still set there under UHD30 is the stale state of a failed 4K60 attempt
/// (nothing tells the IP to clear TMDS_Config unless POWERPROVIDED drops,
/// which is inferred, not documented [U]). Copying it would hold the PHY's
/// clock recovery at 1/40 while the source sends 297 MHz at 1/10, and the
/// automatic UHD30 fallback could never lock. Mainline / BSP copy the bit
/// unconditionally (their EDID is fixed). BOARD-UNVERIFIED.
pub fn phy_ratio_1_40(scdc_status1: u32, presented: EdidProfile) -> bool {
    presented == EdidProfile::Uhd60 && scdc_status1 & SCDC_TMDSBITCLKRATIO != 0
}

/// Refresh rate in milli-Hz from a pixel clock in kHz and the totals
/// (2026-12-17, pure). 0 when a total is 0.
pub fn refresh_mhz(pix_khz: u32, htotal: u32, vtotal: u32) -> u32 {
    let t = u64::from(htotal) * u64::from(vtotal);
    if t == 0 {
        return 0;
    }
    ((u64::from(pix_khz) * 1_000_000 + t / 2) / t) as u32
}

/// Lock stability as the BSP waits for it (2026-12-17, pure): a lock is
/// believed after more than `LOCK_STABLE` consecutive good samples
/// (`j > WAIT_LOCK_STABLE_TIME` = 20, rk_hdmirx.c:84, 1782-1790). Our wait
/// took the FIRST good sample until 2026-12-17; at 1 ms per sample this
/// adds ~21 ms. BOARD-UNVERIFIED.
#[derive(Clone, Copy, Debug, Default)]
pub struct LockStable {
    run: u32,
}

/// BSP `WAIT_LOCK_STABLE_TIME`.
pub const LOCK_STABLE: u32 = 20;

impl LockStable {
    pub const fn new() -> Self {
        Self { run: 0 }
    }
    /// Feed one sample; true once the run of good samples exceeds 20.
    pub fn feed(&mut self, ok: bool) -> bool {
        self.run = if ok { self.run.saturating_add(1) } else { 0 };
        self.run > LOCK_STABLE
    }
}

/// What `init` does after one lock wait (`LinkLadder`, 2026-12-17).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LadderStep {
    /// Locked: go on (and the scrambled-failure count is reset).
    Locked,
    /// Pulse HPD (the source re-reads the EDID and rewrites SCDC), then
    /// wait for the lock once more.
    PulseHpd,
    /// Switch the EDID to UHD30 (rewrite, HPD pulse included), then wait
    /// for the lock once more.
    Downgrade,
    /// Report NotLocked.
    GiveUp,
}

/// The failure ladder of one `init` (2026-12-17, pure). Owner decision of
/// the same day: 4K60 is the boot default AND the receiver falls back to
/// the UHD30 EDID by itself after two failed scrambled locks.
///
/// * a wait that saw no sign of a source (no +5 V, no TMDS clock, no SCDC
///   ratio) gives up at once - nothing to retrain (the hotplug poller's
///   20 s retry with nothing plugged must stay a single 3 s wait);
/// * a wait that ended with the +5 V gone (pulled out, or never there)
///   gives up at once and counts nothing (review 2026-12-17: a re-seated
///   cable during a 4K60 attempt counted as a failed scrambled lock and
///   could drop the EDID to UHD30; BSP "HDMI pull out, return!",
///   rk_hdmirx.c:1793-1796, never retries);
/// * a failed wait with the SCDC ratio 1/40 seen during it, on UHD60,
///   counts as a failed scrambled lock (`scrambled_fails`, kept across
///   `init` calls by the caller); at 2 the EDID goes to UHD30. At most ONE
///   counts per `init` (review 2026-12-17): the second wait of an init
///   starts at an HPD edge this receiver just made, and a source that needs
///   more than 3 s to retrain (macOS often takes 2-5 s) would otherwise
///   burn both counts inside one init and downgrade a link that works. So
///   the two failures come from two separate inits, the second one long
///   after the pulse (a later `camera hdmi`, or the poller's 20 s retry);
/// * otherwise the first failure pulses HPD (BSP plug-out then plug-in,
///   rk_hdmirx.c:3442-3475) - once per plug-in, not once per init (review
///   2026-12-17: `pulsed` comes from the caller's `HPD_PULSED`, cleared
///   when the +5 V goes away or a lock is made; before, every failed init
///   pulsed, the poller's 20 s retry included);
/// * a lock resets the count.
///
/// `init` does at most two lock waits (~6 s, failure case only; one in
/// `init_quick`); an action the ladder asks for after the last wait is
/// still done (pulse / rewrite), the wait is left to the next `init` or to
/// the poller's lock-bit tracking. UHD30
/// never downgrades and never returns to UHD60 by itself (`camera hdmi
/// edid uhd60` or a reboot). BOARD-UNVERIFIED.
#[derive(Clone, Copy, Debug, Default)]
pub struct LinkLadder {
    pulsed: bool,
    downgraded: bool,
    /// A scrambled failure was counted in this `init` already.
    counted: bool,
    pub scrambled_fails: u8,
}

impl LinkLadder {
    /// One `init`'s ladder, carrying the count from earlier ones and
    /// whether HPD was already pulsed since the last plug-in / lock.
    pub const fn new(scrambled_fails: u8, pulsed: bool) -> Self {
        Self {
            pulsed,
            downgraded: false,
            counted: false,
            scrambled_fails,
        }
    }

    /// `v5_gone` = the wait ended with the +5 V sampled absent.
    pub fn step(
        &mut self,
        locked: bool,
        ratio_seen: bool,
        source_seen: bool,
        v5_gone: bool,
        profile: EdidProfile,
    ) -> LadderStep {
        if locked {
            self.scrambled_fails = 0;
            return LadderStep::Locked;
        }
        if v5_gone || !source_seen {
            return LadderStep::GiveUp;
        }
        if profile == EdidProfile::Uhd60 && ratio_seen && !self.counted {
            self.counted = true;
            self.scrambled_fails = self.scrambled_fails.saturating_add(1);
            if self.scrambled_fails >= 2 && !self.downgraded {
                self.scrambled_fails = 0;
                self.downgraded = true;
                return LadderStep::Downgrade;
            }
        }
        if !self.pulsed && !self.downgraded {
            self.pulsed = true;
            return LadderStep::PulseHpd;
        }
        LadderStep::GiveUp
    }
}

/// Timing stability after the lock as the BSP reads it (2026-12-17, pure;
/// `hdmirx_try_to_get_timings`, rk_hdmirx.c:1120-1163): the same sane
/// value (width/height + input format) `TIMING_STABLE` times in a row.
/// Until 2026-12-17 the first sane read was taken. BOARD-UNVERIFIED.
#[derive(Clone, Copy, Debug, Default)]
pub struct TimingStable {
    last: Option<(u32, u32)>,
    run: u32,
}

/// Identical sane reads needed (BSP `cnt >= 8`).
pub const TIMING_STABLE: u32 = 8;

impl TimingStable {
    pub const fn new() -> Self {
        Self { last: None, run: 0 }
    }
    /// Feed one read (`None` = not sane); true when `key` was read
    /// `TIMING_STABLE` times in a row.
    pub fn feed(&mut self, key: Option<(u32, u32)>) -> bool {
        match key {
            Some(k) if self.last == Some(k) => self.run += 1,
            Some(k) => {
                self.last = Some(k);
                self.run = 1;
            }
            None => {
                self.last = None;
                self.run = 0;
            }
        }
        self.run >= TIMING_STABLE
    }
}

/// Input size watch for the idle hotplug poller (2026-12-18, pure; owner
/// request: the screen follows the input "from boot and when the source
/// changes"). A source that changes its mode may never drop the TMDS lock
/// for the poller's two 200 ms samples, so the lock edge alone misses it.
/// Fed the DMA_STATUS2 word (width << 16 | height) once per poll: a sane
/// size that differs from the baseline `SIZE_WATCH_SAMPLES` times in a row
/// is reported ONCE and becomes the baseline, so a word that reads wrong
/// but steady costs one re-init, never a loop. `rebase` takes the word
/// read right after an init (the raw word, not the format: an interlaced
/// source reports one field's height there). Whether the word stays live
/// with the DMA off is BOARD-UNVERIFIED.
#[derive(Clone, Copy, Debug, Default)]
pub struct SizeWatch {
    base: u32,
    cand: u32,
    run: u8,
}

/// Identical differing reads needed (600 ms at the poller's 5 Hz).
pub const SIZE_WATCH_SAMPLES: u8 = 3;

impl SizeWatch {
    pub const fn new() -> Self {
        Self {
            base: 0,
            cand: 0,
            run: 0,
        }
    }
    /// The size the receiver was just initialised for.
    pub fn rebase(&mut self, word: u32) {
        self.base = word;
        self.cand = 0;
        self.run = 0;
    }
    /// Feed one read; `Some((width, height))` once per new stable size.
    pub fn feed(&mut self, word: u32) -> Option<(u32, u32)> {
        let (w, h) = ((word >> 16) & 0xFFFF, word & 0xFFFF);
        if word == self.base || !(100..=5000).contains(&w) || !(100..=5000).contains(&h) {
            self.cand = 0;
            self.run = 0;
            return None;
        }
        if word == self.cand {
            self.run = self.run.saturating_add(1);
        } else {
            self.cand = word;
            self.run = 1;
        }
        if self.run < SIZE_WATCH_SAMPLES {
            return None;
        }
        self.rebase(word);
        Some((w, h))
    }
}

/// The receiver's current frame size word (DMA_STATUS2: width << 16 |
/// height), for [`SizeWatch`]. One MMIO read.
pub fn live_size_word() -> u32 {
    rx_read(reg::DMA_STATUS2)
}

/// Index of the read at which `reads` first became stable (`TimingStable`).
pub fn stable_timing(reads: &[Option<(u32, u32)>]) -> Option<usize> {
    let mut t = TimingStable::new();
    reads.iter().position(|&r| t.feed(r))
}

/// What the post-lock timing loop does after one read (`TimingWait`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimingStep {
    /// `TIMING_STABLE` identical sane reads: take this one.
    Stable,
    /// Flip the sync polarity, then read again.
    Toggle,
    /// Read again (10 ms later).
    Again,
    /// Report NotLocked.
    GiveUp,
}

/// Reads allowed before the first sane one; the polarity is flipped at
/// half of it (mainline `hdmirx_get_detected_timings`: 20 tries, flip at
/// the 10th, snps_hdmirx.c:478-488).
pub const TIMING_FIRST_TRIES: u32 = 20;
/// Reads allowed after the first sane one for `TIMING_STABLE` identical
/// ones.
pub const TIMING_SETTLE_TRIES: u32 = 20;

/// The post-lock timing read budget (review 2026-12-17, pure). The
/// 8-identical-reads rule (`TimingStable`) had been fitted into mainline's
/// 20-read budget for ONE sane read: after a polarity flip at the 10th the
/// first sane read had to come by the 13th, 30 ms after the flip - too
/// soon at 24/25/30 Hz (33-42 ms frames), which is the UHD30 fallback's
/// main mode. Now mainline's budget applies to the FIRST sane read (flip
/// at the 10th, only while no sane read was seen - a stable run in
/// progress already has the right polarity, and one bad read inside it no
/// longer flips it to the wrong one), and `TIMING_SETTLE_TRIES` more reads
/// are allowed for the 8 identical ones. Costs time only when the timing
/// fails (<= 39 reads, ~390 ms). BOARD-UNVERIFIED.
#[derive(Clone, Copy, Debug, Default)]
pub struct TimingWait {
    stable: TimingStable,
    tries: u32,
    first_sane: Option<u32>,
}

impl TimingWait {
    pub const fn new() -> Self {
        Self {
            stable: TimingStable::new(),
            tries: 0,
            first_sane: None,
        }
    }

    /// Feed one read (`None` = not sane).
    pub fn feed(&mut self, key: Option<(u32, u32)>) -> TimingStep {
        if self.stable.feed(key) {
            return TimingStep::Stable;
        }
        self.tries += 1;
        if key.is_some() && self.first_sane.is_none() {
            self.first_sane = Some(self.tries);
        }
        match self.first_sane {
            None if self.tries >= TIMING_FIRST_TRIES => TimingStep::GiveUp,
            None if self.tries == TIMING_FIRST_TRIES / 2 => TimingStep::Toggle,
            Some(f) if self.tries >= f + TIMING_SETTLE_TRIES => TimingStep::GiveUp,
            _ => TimingStep::Again,
        }
    }
}

/// RGB quantization range from the AVI infoframe (2026-12-17, pure): Q
/// (PB3 bits 3:2) 2 = full, 1 = limited; Q 0 (default) = limited for CE
/// formats (any VIC but 1, which covers every 4K, 1080p and 720p VIC),
/// full for VIC 1 / IT formats (VIC 0) - and full for IT content with CN
/// = graphics. Deviation from the BSP (rk_hdmirx.c:112, 937): it tests CN
/// without the ITC bit, so every Q 0 source with CN 0 (the common "no
/// data") comes out full; CTA-861 makes CN valid only with ITC = 1, so
/// ITC is required here. Printed only (`range=`); no consumer expands
/// 16-235 yet. BOARD-UNVERIFIED.
pub fn rgb_full_range(q: u8, vic: u8, itc: bool, cn: u8) -> bool {
    match q {
        2 => true,
        1 => false,
        _ => {
            if itc && cn == 0 {
                return true;
            }
            vic <= 1
        }
    }
}

/// DEFRAMER_CONFIG0 / VMON_CONTROL / VMON_CONTROL2 for the input rate
/// (2026-12-17, pure; BSP `hdmirx_interrupts_setup`, rk_hdmirx.c:3362-3388):
/// above 590 MHz TMDS (non-YUV420): VS remap filter on, VS filter order 3,
/// HS filter order 0, VMON_IRQ_THR (bit 24) set, VMON vertical [12:8] and
/// horizontal [4:0] selects 0x1f; otherwise HS order 3, VMON_IRQ_THR 0,
/// vertical 0x1f, horizontal 0. Every other bit kept (VS_CNT_THR [27:20]
/// included). The VMON fields are IRQ thresholds a polled driver may not
/// need [U]; set as the BSP does. BOARD-UNVERIFIED.
pub fn rate_tune_values(deframer: u32, vmon: u32, vmon2: u32, high_rate: bool) -> (u32, u32, u32) {
    let d = (deframer & !(DEFRAMER_HS_FILTER_ORDER_MASK | 0x3 | (1 << 8)))
        | (1 << 8)
        | 0x3
        | if high_rate { 0 } else { 3 << 2 };
    let v = (vmon & !VMON_IRQ_THR) | if high_rate { VMON_IRQ_THR } else { 0 };
    let v2 = (vmon2 & !((0x1F << 8) | 0x1F)) | (0x1F << 8) | if high_rate { 0x1F } else { 0 };
    (d, v, v2)
}

/// TMDS character rate above which the BSP uses its high-rate settings.
pub const HIGH_RATE_KHZ: u32 = 590_000;

// ── EDID (2026-12-17: two 256-byte profiles, 4K60 by default) ───────────────
//
// Until 2026-12-17 the sink advertised one 128-byte base block (1080p60
// preferred, no extension). With no CTA-861 extension a source treats the
// sink as DVI: no HDMI mode, no VICs, at most 165 MHz - and a Mac (board
// 2026-12-16, 5 Plus) locked 1280x720 and later stopped listing the
// display at all. Now two complete EDIDs (base block + CTA-861 rev 3
// extension), RGB only (no YCbCr bit, no 4:2:0 block: the DMA stores what
// arrives, there is no colour conversion, and the capture path is packed
// RGB888), written once per boot (`EDID_WRITTEN`):
//
//  * UHD60 (boot default, owner decision 2026-12-17): DTD1 3840x2160@60 at
//    594 MHz (CTA VIC 97 timing), the HDMI Forum VSDB with
//    Max_TMDS_Character_Rate 600 MHz and SCDC_Present, VICs 97/96/95/94/93
//    (4K 60/50/30/25/24), 16/31/34/33/32 (1080p 60/50/30/25/24), 4/19 (720p
//    60/50), 3/2 (480p), 18/17 (576p), 1 (VGA); range limits 24-75 Hz,
//    15-136 kHz, 600 MHz. 4K60 RGB is the 5.94 Gb/s scrambled path (TMDS bit
//    clock ratio 1/40, SCDC).
//  * UHD30 (fallback): the same minus 4K50/60 and minus the HF-VSDB (max
//    340 MHz, never scrambled, no SCDC needed); 15-70 kHz, 300 MHz. Chosen
//    automatically after two failed scrambled locks (`LinkLadder`) or by
//    `camera hdmi edid uhd30` (RAM only).
//
// Both are EDID 1.3 (the version the BSP's own EDIDs use; 1.3 with a CTA
// extension is what most TVs ship). Base block byte 24 = 0x0A means, in
// 1.3, "RGB colour display + preferred timing in DTD1" (in 1.4 the same
// bits would read RGB + YCbCr 4:4:4, which is why the 1.4 block of
// 2026-12-16 used 0x02). Bytes generated and checked by an independent
// decoder (`tools/hdmirx_edid_check.py`, reads the literals below);
// `edid-decode --check` has not been run on them [U]. BOARD-UNVERIFIED:
// no source has read either EDID yet.

/// The EDID manufacturer (PNP) ID, bytes 8-9: three 5-bit letters, A = 1,
/// big-endian. "NXA" = (14 << 10) | (24 << 5) | 1 = 0x3B01.
///
/// OWNER ACTION BEFORE SHIPPING: "NXA" is a PLACEHOLDER. It was not in the
/// UEFI PNP ID registry on 2026-12-16, which means nobody may hold it today
/// and somebody may be given it tomorrow. Register an ID for the project
/// (UEFI forum, PNP ID application) and put it here; never use another
/// vendor's ID ("NEX" is Nexgen Mediatech, "NXS" Technology Nexus, "RKP"
/// Rockchip, "IFP" is in the BSP's EDID, "LNX"/"RHT" Linux Foundation /
/// Red Hat). This constant is the only place to change: `edid_finish`
/// writes it into both profiles and recomputes both checksums at compile
/// time, and the host test `edid_profiles_header_identity` checks it.
pub const EDID_PNP_ID: [u8; 2] = [0x3B, 0x01];

/// Monitor name (descriptor 0xFC, bytes 113-125 of both profiles): the
/// device name from branding.yaml, "DigiCyst" since 2026-12-21 (was
/// "NexusAI HDMI"; a source lists the capture input by it).
///
/// Raw UHD60 profile (2026-12-17). Bytes 8-9 and the two checksums are
/// overwritten by `edid_finish` (they hold "NXA" and its checksums here, so
/// the checker can decode this text as it stands).
pub const EDID_UHD60_RAW: [u8; 256] = [
    0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x3B, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x24, 0x01, 0x03, 0x80, 0x50, 0x2D, 0x78, 0x0A, 0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26,
    0x0F, 0x50, 0x54, 0x21, 0x08, 0x00, 0x81, 0x80, 0x81, 0x00, 0x95, 0x00, 0xA9, 0xC0, 0xB3, 0x00,
    0xD1, 0xC0, 0x01, 0x01, 0x01, 0x01, 0x08, 0xE8, 0x00, 0x30, 0xF2, 0x70, 0x5A, 0x80, 0xB0, 0x58,
    0x8A, 0x00, 0x20, 0xC2, 0x31, 0x00, 0x00, 0x1E, 0x02, 0x3A, 0x80, 0x18, 0x71, 0x38, 0x2D, 0x40,
    0x58, 0x2C, 0x45, 0x00, 0x20, 0xC2, 0x31, 0x00, 0x00, 0x1E, 0x00, 0x00, 0x00, 0xFD, 0x00, 0x18,
    0x4B, 0x0F, 0x88, 0x3C, 0x00, 0x0A, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x00, 0x00, 0x00, 0xFC,
    0x00, 0x44, 0x69, 0x67, 0x69, 0x43, 0x79, 0x73, 0x74, 0x0A, 0x20, 0x20, 0x20, 0x20, 0x01, 0x17,
    0x02, 0x03, 0x37, 0x40, 0x51, 0x61, 0x60, 0x5F, 0x5E, 0x5D, 0x10, 0x1F, 0x22, 0x21, 0x20, 0x04,
    0x13, 0x03, 0x02, 0x12, 0x11, 0x01, 0x23, 0x09, 0x07, 0x07, 0x83, 0x01, 0x00, 0x00, 0x6D, 0x03,
    0x0C, 0x00, 0x10, 0x00, 0x00, 0x44, 0x20, 0x00, 0x60, 0x01, 0x02, 0x03, 0x67, 0xD8, 0x5D, 0xC4,
    0x01, 0x78, 0x80, 0x00, 0xE2, 0x00, 0x4B, 0x04, 0x74, 0x00, 0x30, 0xF2, 0x70, 0x5A, 0x80, 0xB0,
    0x58, 0x8A, 0x00, 0x20, 0xC2, 0x31, 0x00, 0x00, 0x1E, 0x01, 0x1D, 0x00, 0x72, 0x51, 0xD0, 0x1E,
    0x20, 0x6E, 0x28, 0x55, 0x00, 0x20, 0xC2, 0x31, 0x00, 0x00, 0x1E, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3A,
];

/// Raw UHD30 profile (2026-12-17): UHD60 without 4K50/60 and without the
/// HF-VSDB. Same `edid_finish` treatment.
pub const EDID_UHD30_RAW: [u8; 256] = [
    0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x3B, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x24, 0x01, 0x03, 0x80, 0x50, 0x2D, 0x78, 0x0A, 0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26,
    0x0F, 0x50, 0x54, 0x21, 0x08, 0x00, 0x81, 0x80, 0x81, 0x00, 0x95, 0x00, 0xA9, 0xC0, 0xB3, 0x00,
    0xD1, 0xC0, 0x01, 0x01, 0x01, 0x01, 0x04, 0x74, 0x00, 0x30, 0xF2, 0x70, 0x5A, 0x80, 0xB0, 0x58,
    0x8A, 0x00, 0x20, 0xC2, 0x31, 0x00, 0x00, 0x1E, 0x02, 0x3A, 0x80, 0x18, 0x71, 0x38, 0x2D, 0x40,
    0x58, 0x2C, 0x45, 0x00, 0x20, 0xC2, 0x31, 0x00, 0x00, 0x1E, 0x00, 0x00, 0x00, 0xFD, 0x00, 0x18,
    0x4B, 0x0F, 0x46, 0x1E, 0x00, 0x0A, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x00, 0x00, 0x00, 0xFC,
    0x00, 0x44, 0x69, 0x67, 0x69, 0x43, 0x79, 0x73, 0x74, 0x0A, 0x20, 0x20, 0x20, 0x20, 0x01, 0xEF,
    0x02, 0x03, 0x2D, 0x40, 0x4F, 0x5F, 0x5E, 0x5D, 0x10, 0x1F, 0x22, 0x21, 0x20, 0x04, 0x13, 0x03,
    0x02, 0x12, 0x11, 0x01, 0x23, 0x09, 0x07, 0x07, 0x83, 0x01, 0x00, 0x00, 0x6D, 0x03, 0x0C, 0x00,
    0x10, 0x00, 0x00, 0x44, 0x20, 0x00, 0x60, 0x01, 0x02, 0x03, 0xE2, 0x00, 0x4B, 0x01, 0x1D, 0x00,
    0x72, 0x51, 0xD0, 0x1E, 0x20, 0x6E, 0x28, 0x55, 0x00, 0x20, 0xC2, 0x31, 0x00, 0x00, 0x1E, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07,
];

/// Put `EDID_PNP_ID` into bytes 8-9 and make each 128-byte block sum to 0.
const fn edid_finish(mut e: [u8; 256]) -> [u8; 256] {
    e[8] = EDID_PNP_ID[0];
    e[9] = EDID_PNP_ID[1];
    let mut blk = 0;
    while blk < 2 {
        let base = blk * 128;
        let mut sum: u8 = 0;
        let mut i = 0;
        while i < 127 {
            sum = sum.wrapping_add(e[base + i]);
            i += 1;
        }
        e[base + 127] = 0u8.wrapping_sub(sum);
        blk += 1;
    }
    e
}

/// The EDID the receiver presents with profile UHD60.
pub const EDID_UHD60: [u8; 256] = edid_finish(EDID_UHD60_RAW);
/// The EDID the receiver presents with profile UHD30.
pub const EDID_UHD30: [u8; 256] = edid_finish(EDID_UHD30_RAW);

/// Which EDID the receiver presents (2026-12-17).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum EdidProfile {
    /// 3840x2160@60 RGB (HF-VSDB 600 MHz + SCDC) and everything below.
    Uhd60 = 0,
    /// At most 3840x2160@30 (340 MHz, no scrambling).
    Uhd30 = 1,
}

impl EdidProfile {
    pub fn from_u8(v: u8) -> EdidProfile {
        if v == 1 {
            EdidProfile::Uhd30
        } else {
            EdidProfile::Uhd60
        }
    }

    /// Console name (`camera hdmi edid uhd60|uhd30`).
    pub fn name(self) -> &'static str {
        match self {
            EdidProfile::Uhd60 => "uhd60",
            EdidProfile::Uhd30 => "uhd30",
        }
    }

    pub fn parse(s: &[u8]) -> Option<EdidProfile> {
        match s {
            b"uhd60" => Some(EdidProfile::Uhd60),
            b"uhd30" => Some(EdidProfile::Uhd30),
            _ => None,
        }
    }
}

/// The 256 bytes of a profile.
pub fn edid_bytes(p: EdidProfile) -> &'static [u8; 256] {
    match p {
        EdidProfile::Uhd60 => &EDID_UHD60,
        EdidProfile::Uhd30 => &EDID_UHD30,
    }
}

/// One 128-byte EDID block sums to 0 (mod 256).
pub fn edid_block_ok(b: &[u8]) -> bool {
    b.len() == 128 && b.iter().fold(0u8, |a, &x| a.wrapping_add(x)) == 0
}

/// A decoded 18-byte detailed timing descriptor (field layout per
/// `struct detailed_pixel_timing`, include/drm/drm_edid.h).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdidDtd {
    pub width: u32,
    pub height: u32,
    /// Pixel clock in 10 kHz units.
    pub pclk_10khz: u32,
    pub htotal: u32,
    pub vtotal: u32,
    /// Byte 17 (bit 7 interlaced, bits 4:3 sync type).
    pub flags: u8,
}

/// Decode a detailed timing descriptor; None for a display descriptor
/// (pixel clock 0) or a short slice.
pub fn edid_dtd(d: &[u8]) -> Option<EdidDtd> {
    if d.len() < 18 {
        return None;
    }
    let pclk = u32::from(d[0]) | (u32::from(d[1]) << 8);
    if pclk == 0 {
        return None;
    }
    let ha = u32::from(d[2]) | (u32::from(d[4] >> 4) << 8);
    let hb = u32::from(d[3]) | (u32::from(d[4] & 0x0F) << 8);
    let va = u32::from(d[5]) | (u32::from(d[7] >> 4) << 8);
    let vb = u32::from(d[6]) | (u32::from(d[7] & 0x0F) << 8);
    Some(EdidDtd {
        width: ha,
        height: va,
        pclk_10khz: pclk,
        htotal: ha + hb,
        vtotal: va + vb,
        flags: d[17],
    })
}

/// Walk the data block collection of a CTA-861 extension (`ext` = its 128
/// bytes), calling `f(tag, payload)` per block. False when the collection
/// does not end exactly at the DTD offset `ext[2]` (malformed).
pub fn cta_blocks(ext: &[u8], mut f: impl FnMut(u8, &[u8])) -> bool {
    if ext.len() < 4 || ext[0] != 0x02 {
        return false;
    }
    let end = usize::from(ext[2]).min(ext.len());
    let mut i = 4;
    while i < end {
        let tag = ext[i] >> 5;
        let len = usize::from(ext[i] & 0x1F);
        if i + 1 + len > end {
            return false;
        }
        f(tag, &ext[i + 1..i + 1 + len]);
        i += 1 + len;
    }
    i == end
}

/// The sink's maximum TMDS character rate in MHz from a CTA extension: the
/// HDMI Forum VSDB's (OUI C4-5D-D8, payload byte 4) when present, else the
/// HDMI 1.4 VSDB's (OUI 00-0C-03, payload byte 6), else 0.
pub fn cta_max_tmds_mhz(ext: &[u8]) -> u32 {
    let (mut hdmi, mut hf) = (0u32, 0u32);
    cta_blocks(ext, |tag, p| {
        if tag != 3 || p.len() < 3 {
            return;
        }
        let oui = u32::from(p[0]) | (u32::from(p[1]) << 8) | (u32::from(p[2]) << 16);
        if oui == 0x00_0C03 && p.len() > 6 {
            hdmi = u32::from(p[6]) * 5;
        } else if oui == 0xC4_5DD8 && p.len() > 4 {
            hf = u32::from(p[4]) * 5;
        }
    });
    if hf != 0 {
        hf
    } else {
        hdmi
    }
}

/// The short video descriptors' VICs (native bit masked) of a CTA
/// extension, in order: (buffer, count).
pub fn cta_vics(ext: &[u8]) -> ([u8; 32], usize) {
    let mut out = [0u8; 32];
    let mut n = 0;
    cta_blocks(ext, |tag, p| {
        if tag == 2 {
            for &v in p {
                if n < out.len() {
                    out[n] = v & 0x7F;
                    n += 1;
                }
            }
        }
    });
    (out, n)
}

// ── Public types (API-compatible with the pre-rewrite driver) ───────────────

/// What one `HdmiRx::wait_lock` saw (2026-12-17).
#[derive(Clone, Copy, Debug)]
struct LockWait {
    locked: bool,
    ratio_seen: bool,
    source_seen: bool,
    /// The +5 V as last sampled.
    v5: Option<bool>,
    /// MAINUNIT_STATUS, DMA_STATUS10, CMU_STATUS at the last sample.
    mu: u32,
    d10: u32,
    cmu: u32,
}

/// Detected HDMI input video format.
#[derive(Copy, Clone, PartialEq, Eq)]
pub struct HdmiInputFormat {
    pub width: u16,
    pub height: u16,
    pub pix_clk_khz: u32,
    pub interlaced: bool,
    /// 2026-12-17: refresh in milli-Hz (pixel clock / DMA_STATUS3 totals,
    /// `refresh_mhz`; 0 = unknown).
    pub refresh_mhz: u32,
    /// The AVI infoframe arrived within 300 ms of the lock (false = DVI
    /// source or none sent; `vic`/`rgb_full` are then defaults).
    pub avi: bool,
    /// AVI VIC (PB7_4 [6:0]), 0 = none / IT format.
    pub vic: u8,
    /// RGB quantization range is full (`rgb_full_range`).
    pub rgb_full: bool,
    /// The SCDC TMDS bit clock ratio was 1/40 at the lock (scrambled
    /// > 340 MHz link, i.e. 4K50/60).
    pub ratio_40: bool,
}

impl HdmiInputFormat {
    const NONE: HdmiInputFormat = HdmiInputFormat {
        width: 0,
        height: 0,
        pix_clk_khz: 0,
        interlaced: false,
        refresh_mhz: 0,
        avi: false,
        vic: 0,
        rgb_full: false,
        ratio_40: false,
    };
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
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
    /// Locked, but the input is one the capture path cannot store
    /// (interlaced; 2026-12-16 - not RGB too until 2026-12-17).
    Unsupported,
    /// Locked, but the source sends YCbCr (4:2:2, 4:4:4 or 4:2:0) although
    /// the EDID says RGB only (2026-12-17). The DMA stores what arrives and
    /// nothing here converts YCbCr; the 4:2:0 4K60 path (NV12 store + a
    /// conversion) is out of scope by owner decision of the same day.
    UnsupportedFormat,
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
    /// `INIT_GEN` as this handle's last successful `init` left it; another
    /// handle's `init` since then makes this one superseded (2026-12-16).
    gen: u32,
    /// Frames the DMA completed since it was last enabled (DMA idle events).
    frames: u32,
    /// Frames to drop after the last enable before one is handed out.
    skip: u32,
    /// The DMA ran at least once since the last lock (`init`).
    enabled_since_lock: bool,
    /// Bytes behind `dma_base` (`set_capture_buffer`); the DMA is never
    /// enabled for a frame that would not fit.
    dma_cap: usize,
    /// Two-buffer stream (`stream_start` / `stream_poll`, 2026-12-16): the
    /// buffers' PAs and the pure bookkeeping of which one the DMA writes
    /// (`StreamRing`).
    ring: [usize; 2],
    ring_state: StreamRing,
    /// Bytes of each ring buffer (`stream_start`).
    ring_len: usize,
    /// Frame ends in a row whose DMA_STATUS2 size differed from the locked
    /// format (`stream_poll`), and all of them since the stream started.
    ring_size_odd_run: u32,
    ring_size_odd: u32,
    /// Last DMA_STATUS2 that differed (diagnostics).
    ring_size_odd_last: u32,
    /// Stream polls that saw the DMA FIFO overflow bit since the stream
    /// started (2026-12-17: 4K60 RGB writes ~1.49 GB/s with no DMC/QoS
    /// hints of the BSP's [U]; the frame is withheld either way).
    ring_overflows: u32,
}

impl HdmiRx {
    pub const fn new() -> Self {
        Self {
            state: HdmiRxState::NoSignal,
            dma_base: 0,
            format: HdmiInputFormat::NONE,
            pixel_format: HdmiRxPixelFormat::Argb8888,
            pitch: 0,
            gen: 0,
            frames: 0,
            skip: FILTER_FRAME_CNT,
            enabled_since_lock: false,
            dma_cap: 0,
            ring: [0; 2],
            ring_state: StreamRing::new(),
            ring_len: 0,
            ring_size_odd_run: 0,
            ring_size_odd: 0,
            ring_size_odd_last: 0,
            ring_overflows: 0,
        }
    }

    /// The source's +5 V (board table `det_5v`, mainline
    /// `tx_5v_power_present`). None = the board names no detect pad.
    #[cfg(target_os = "none")]
    fn source_5v() -> Option<bool> {
        use crate::drivers::gpio_rk3588::{read_pin, GpioPin};
        let g = crate::boards::current().hdmi_rx?.det_5v?;
        // Mainline samples 10 times 1 ms apart and wants 7 hits.
        let mut hits = 0;
        for _ in 0..10 {
            if read_pin(GpioPin::new(g.bank, g.pin)) == g.physical(true) {
                hits += 1;
            }
            spin_us(1000);
        }
        Some(hits >= 7)
    }
    #[cfg(not(target_os = "none"))]
    fn source_5v() -> Option<bool> {
        None
    }

    /// Mainline `hdmirx_tmds_clk_ratio_config`: the PHY's TMDS clock ratio
    /// follows the source's SCDC TMDS_Bit_Clock_Ratio (> 3.4 Gbps) - never
    /// to 1/40 under the UHD30 EDID (`phy_ratio_1_40`, review 2026-12-17).
    fn tmds_clk_ratio_config(&self) {
        let ratio = phy_ratio_1_40(rx_read(reg::SCDC_REGBANK_STATUS1), presented_profile());
        rx_update(
            reg::PHY_CONFIG,
            PHY_TMDS_CLOCK_RATIO,
            if ratio { PHY_TMDS_CLOCK_RATIO } else { 0 },
        );
    }

    /// Post-lock ratio watch (2026-12-17, `ratio_mismatch_bits`): when the
    /// source's SCDC ratio and the PHY's differ, copy it, stop the DMA and
    /// drop to `NoSignal` so the next read re-runs `init`. True = it did.
    /// BOARD-UNVERIFIED.
    fn ratio_watch(&mut self) -> bool {
        if !ratio_mismatch_bits(
            rx_read(reg::SCDC_REGBANK_STATUS1),
            rx_read(reg::PHY_CONFIG),
            presented_profile(),
        ) {
            return false;
        }
        self.tmds_clk_ratio_config();
        self.dma_disable();
        self.state = HdmiRxState::NoSignal;
        RATIO_RELOCKS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        #[cfg(target_os = "none")]
        if diag::once_ratio() {
            diag::hex(
                "hdmirx: source changed its TMDS bit clock ratio after the lock, re-locking; scdc_regbank_status1",
                rx_read(reg::SCDC_REGBANK_STATUS1),
            );
        }
        true
    }

    /// Mainline `hdmirx_toggle_polarity`: the DMA timing measurement stays
    /// invalid while the sync polarity it assumes does not match the source.
    fn toggle_polarity(&self) {
        let toggles = DMA_CFG6_VSYNC_TOGGLE | DMA_CFG6_HSYNC_TOGGLE;
        if rx_read(reg::DMA_CONFIG6) & toggles == 0 {
            rx_update(reg::DMA_CONFIG6, toggles, toggles);
            rx_update(reg::VIDEO_CONFIG2, VPROC_POL_OVR_ALL, VPROC_POL_OVR_EN);
        } else {
            rx_update(reg::DMA_CONFIG6, toggles, 0);
            rx_update(reg::VIDEO_CONFIG2, VPROC_POL_OVR_ALL, 0);
        }
    }

    /// Mainline `signal_not_lock` inverted: TMDS valid+stable, the DMA input
    /// lock and the qp-clock lock. Returns the three status words too.
    fn signal_locked() -> (bool, u32, u32, u32) {
        let mu = rx_read(reg::MAINUNIT_STATUS);
        let d10 = rx_read(reg::DMA_STATUS10);
        let cmu = rx_read(reg::CMU_STATUS);
        let ok = mu & MU_STATUS_TMDSVALID_STABLE != 0
            && d10 & DMA_STATUS10_HDMIRX_LOCK != 0
            && cmu & CMU_STATUS_TMDSQPCLK_LOCKED != 0;
        (ok, mu, d10, cmu)
    }

    /// One lock wait of `init` (2026-12-17), as the BSP's
    /// `hdmirx_wait_lock_and_get_timing` (rk_hdmirx.c:1775-1810):
    /// * the lock is believed after 21 good samples in a row (`LockStable`);
    /// * the source's SCDC ratio is copied to the PHY every round;
    /// * 1.5 s in with no lock the PHY is configured again, once (the BSP
    ///   re-configures every 300 rounds of ~7 ms);
    /// * the +5 V is sampled every 100 ms (each sample is 10 ms of 1 ms
    ///   reads, so not every round); POWERPROVIDED follows it; a source
    ///   that goes away ends the wait at once, one that appears during a
    ///   short no-+5V wait extends it to the full 3 s;
    /// * `ratio_seen` = the SCDC ratio 1/40 was set at some sample (a
    ///   scrambled attempt), `source_seen` = +5 V present, a TMDS clock
    ///   (CMU qp-clock locked or SCDC status3 clock detected) or the ratio
    ///   was seen - the `LinkLadder`'s inputs.
    /// BOARD-UNVERIFIED.
    fn wait_lock(&self, v5_start: Option<bool>) -> LockWait {
        let t0 = now_us();
        let short = v5_start == Some(false);
        let mut deadline = t0.saturating_add(if short { 300_000 } else { 3_000_000 });
        let mut stable = LockStable::new();
        let (mut ratio_seen, mut clock_seen) = (false, false);
        let mut v5 = v5_start;
        let mut next_5v = t0.saturating_add(100_000);
        let mut phy_redone = false;
        loop {
            let (ok, mu, d10, cmu) = Self::signal_locked();
            // `phy_ratio_1_40`: a stale 1/40 under UHD30 is no sign of a
            // source (review 2026-12-17).
            if phy_ratio_1_40(rx_read(reg::SCDC_REGBANK_STATUS1), presented_profile()) {
                ratio_seen = true;
            }
            if cmu & CMU_STATUS_TMDSQPCLK_LOCKED != 0 || rx_read(reg::SCDC_REGBANK_STATUS3) & 1 != 0
            {
                clock_seen = true;
            }
            let done = |locked: bool, v5: Option<bool>| LockWait {
                locked,
                ratio_seen,
                source_seen: v5 == Some(true) || clock_seen || ratio_seen,
                v5,
                mu,
                d10,
                cmu,
            };
            if stable.feed(ok) {
                return done(true, v5);
            }
            self.tmds_clk_ratio_config();
            let now = now_us();
            if now >= deadline {
                return done(false, v5);
            }
            if !phy_redone && now >= t0.saturating_add(1_500_000) {
                phy_redone = true;
                let _ = self.phy_powerup();
            }
            if v5.is_some() && now >= next_5v {
                next_5v = now.saturating_add(100_000);
                let s = Self::source_5v();
                if s != v5 {
                    set_power_provided(s);
                }
                if s == Some(false) && v5 != Some(false) {
                    // Pulled out during the wait (BSP: "HDMI pull out").
                    return done(false, s);
                }
                if s == Some(true) && short {
                    deadline = t0.saturating_add(3_000_000);
                }
                v5 = s;
            }
            spin_us(1000);
        }
    }

    /// Another handle ran `init` after this one's last successful `init`
    /// (`INIT_GEN`): the registers no longer describe this handle's format
    /// or buffers, so it must not touch the DMA (2026-12-16).
    fn superseded(&self) -> bool {
        self.gen != INIT_GEN.load(core::sync::atomic::Ordering::Acquire)
    }

    /// Select DMA output pixel format. Takes effect at the next DMA enable,
    /// which programs the store format (2026-12-16); the pitch follows now.
    pub fn set_pixel_format(&mut self, fmt: HdmiRxPixelFormat) {
        self.pixel_format = fmt;
        self.pitch = aligned_pitch(usize::from(self.format.width), self.bytes_per_pixel());
    }

    #[inline]
    fn bytes_per_pixel(&self) -> usize {
        match self.pixel_format {
            HdmiRxPixelFormat::Rgb888 => 3,
            HdmiRxPixelFormat::Argb8888 => 4,
        }
    }

    /// DMA_CONFIG6 RB_SWAP: set, as mainline sets it for every RGB store
    /// format. On the board it does not change the RGB888 byte order
    /// (2026-12-17, `RGB888_STORE_IS_BGR`); `camera hdmi rbswap off`
    /// clears it until reboot.
    fn rb_swap_bits(&self) -> u32 {
        match RBSWAP_OVR.load(core::sync::atomic::Ordering::Acquire) {
            2 => 0,
            _ => DMA_CFG6_RB_SWAP,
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
    ///
    /// 2026-12-16 (board tables): the refusal now comes from the board's DT
    /// instead of the S-die feature list: no enabled `hdmi_receiver` node in
    /// the board table (`crate::boards`) = no receiver.  Same answer on the
    /// 5B and AI Station (refused) and the 5 Plus (probed); the 5 Ultra DT
    /// leaves the receiver disabled, so it is refused there now too.
    pub fn probe(&self) -> bool {
        if crate::boards::current().hdmi_rx.is_none() {
            return false;
        }
        let v = rx_read(reg::GLOBAL_SWENABLE);
        v != 0 && v != 0xFFFF_FFFF
    }

    /// Route the DDC pins and program the HDMI-RX pinmux (GPIO3_PD1..PD4 →
    /// mux 5, `hdmim1_rx`: cec/scl/sda/hpdin — rk3588-base-pinctrl.dtsi).
    fn configure_pins(&self) {
        // Pinmux: GPIO3D_IOC nibble per pin, mux 5 on PD1..PD4.
        // Nibbles 1..4 = 0x5 each; write-enable mask bits 17..20.
        // 2026-12-16 (5 Plus: a plugged source was never recognised): this
        // wrote 0xFD58_002C with mask 0x00F0 - wrong block AND only PD1. The
        // RK3588 BUS_IOC is 0xFD5F_8000 with 4 pins per register (mainline
        // rk3588_set_mux: 0x20 + (bank-1)*0x20 + (pin/4)*4): GPIO3D_L = 0x8078
        // holds PD0..PD3, GPIO3D_H = 0x807C holds PD4..PD7. cec PD1, scl PD2,
        // sda PD3 -> func5 in _L; hpdin PD4 -> func5 in _H.
        // 2026-12-16 (board tables): the pads now come from the board DT's
        // `&hdmi_receiver` pinctrl-0 (5 Plus: hdmim1_rx_{cec,hpdin,scl,sda}
        // GPIO3_D1/D4/D2/D3 func 5 - the same nibbles as above - plus the
        // `hdmirx-5v-detection` pad GPIO1_C6 muxed to GPIO).  Host builds
        // (unit tests) have no CRU/IOC - skip there, as for enable_hdmi_rx.
        #[cfg(target_os = "none")]
        if let Some(rx) = crate::boards::current().hdmi_rx {
            let _ = crate::drivers::cru_rk3588::apply_pads(rx.pads);
        }
        // Route DDC into the controller (SDAIN/SCLIN mask bits, hiword).
        grf_hiword_write(VO1_GRF_BASE, VO1_GRF_VO1_CON2, GRF_HDMIRX_DDC_ROUTE);
    }

    /// Program the internal EDID RAM and assert HPD. Must be done while the
    /// PHY is powered down; HPD is deasserted during the write (HDMI spec).
    /// Once per boot (`SINK_READY`, 2026-12-16), and again only when the
    /// EDID profile changed (`EDID_WRITTEN`, 2026-12-17).
    fn setup_sink(&self) {
        // Deassert HPD while the EDID RAM is written.
        hpd_low();

        // EDID write: enable the DDC write port at slave 0x50, stream the
        // 256 bytes, read them back, then MANDATORILY disable the port
        // again — leaving EDID_*_EN set hijacks the register decode
        // (mainline `hdmirx_write_edid_data`). Moved into `load_edid`
        // 2026-12-16 so `camera hdmi edid` can rewrite + read it back (see
        // its note on the DMA_CONFIG11 slave-address fix of the same day).
        let p = edid_profile();
        let bad = load_edid(p, None);

        // HDMI spec: ≥100 ms with HPD low before asserting + 50 ms settle.
        spin_ms(100);
        // POWERPROVIDED follows the source's +5 V (2026-12-17, `hpd_high`).
        // HPD pad level toward the source: mainline snps_hdmirx.c
        // hdmirx_hpd_ctrl() writes CORE_CONFIG (0x50) = en when the HPD
        // trigger level is high (no `hpd-is-active-low` in the 5 Plus DT).
        // Never written before 2026-12-16: SCDC said "asserted" while the pad
        // stayed low, so a connected source saw no sink (no TMDS lock).
        // BOARD-UNVERIFIED.
        hpd_high(power_provided(Self::source_5v()));
        spin_ms(50);
        SINK_READY.store(true, core::sync::atomic::Ordering::Release);
        // Once per write: the low 7 bits must read back 0x50 (the EDID's
        // DDC address), bits 8:7 zero; the read back must match.
        #[cfg(target_os = "none")]
        {
            use alloc::format;
            diag::line(&format!(
                "hdmirx: EDID {} loaded (256 bytes), readback mismatches={bad}, dma_config11=0x{:x} (want 0x50)",
                p.name(),
                rx_read(reg::DMA_CONFIG11),
            ));
        }
        let _ = bad;
    }

    /// PHY-internal register write through the cr_para config port
    /// (polled — mainline uses the MU2 done IRQ; the status bit is the same).
    fn phy_reg_write(&self, addr: u16, val: u16) {
        // INT_STATUS is the MASKED status on this IP (the same unmask-then-poll
        // the CMU timer-base wait above uses; mainline enables PHYCREG_CR_*_DONE
        // in MAINUNIT_2_INT_MASK_N before every access). init() masks every
        // source, so the done bit never rose and the port read as "cr_para
        // DEAD" on the 5 Plus (board 2026-12-16). BOARD-UNVERIFIED.
        rx_write(reg::MAINUNIT_2_INT_CLEAR, 0xFFFF_FFFF);
        rx_write(reg::MAINUNIT_2_INT_MASK_N, MU2_STATUS_CR_WRITE_DONE);
        rx_write(reg::PHYCREG_CONFIG0, 0x3);
        rx_write(reg::PHYCREG_CONFIG1, addr as u32);
        rx_write(reg::PHYCREG_CONFIG2, val as u32);
        rx_write(reg::PHYCREG_CONTROL, PHYCRG_CR_PARA_WRITE_P);
        let mut n = 0u32;
        while rx_read(reg::MAINUNIT_2_INT_STATUS) & MU2_STATUS_CR_WRITE_DONE == 0 {
            n += 1;
            if n > 100_000 {
                rx_write(reg::MAINUNIT_2_INT_MASK_N, 0);
                return; // 20 ms timeout — PHY unreachable; caller will fail lock
            }
            spin_us(1);
        }
        rx_write(reg::MAINUNIT_2_INT_CLEAR, MU2_STATUS_CR_WRITE_DONE);
        rx_write(reg::MAINUNIT_2_INT_MASK_N, 0);
    }

    /// `phy_reg_write` that reports whether the write-done status rose.
    fn phy_reg_write_ok(&self, addr: u16, val: u16) -> bool {
        // phy_reg_write clears the done bit on success, so time it instead: a
        // timed-out write spins the full 100 000 x 1 us.
        let t0 = crate::arch::aarch64::counter_value();
        self.phy_reg_write(addr, val);
        let dt = crate::arch::aarch64::counter_value().wrapping_sub(t0);
        dt < crate::arch::aarch64::counter_frequency_hz() / 100 // < 10 ms
    }

    /// PHY-internal register read (used as a PHY liveness probe).
    fn phy_reg_read(&self, addr: u16) -> Option<u16> {
        rx_write(reg::MAINUNIT_2_INT_CLEAR, 0xFFFF_FFFF);
        rx_write(reg::MAINUNIT_2_INT_MASK_N, MU2_STATUS_CR_READ_DONE);
        rx_write(reg::PHYCREG_CONFIG0, 0x3);
        rx_write(reg::PHYCREG_CONFIG1, addr as u32);
        rx_write(reg::PHYCREG_CONTROL, PHYCRG_CR_PARA_READ_P);
        let mut n = 0u32;
        while rx_read(reg::MAINUNIT_2_INT_STATUS) & MU2_STATUS_CR_READ_DONE == 0 {
            n += 1;
            if n > 100_000 {
                rx_write(reg::MAINUNIT_2_INT_MASK_N, 0);
                return None;
            }
            spin_us(1);
        }
        rx_write(reg::MAINUNIT_2_INT_CLEAR, MU2_STATUS_CR_READ_DONE);
        rx_write(reg::MAINUNIT_2_INT_MASK_N, 0);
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
        // Absolute GRF read, NOT rx_read: rx_read adds HDMIRX_BASE, which
        // turned this into 0x1_FB46_C384 (unmapped) - translation fault in
        // HdmiRx::init on the Orange Pi 5 Plus' first boot, 2026-12-16.
        while unsafe { ((SYS_GRF_BASE + SYS_GRF_SOC_STATUS1) as *const u32).read_volatile() }
            & GRF_HDMIRXPHY_SRAM_INIT_DONE
            == 0
        {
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
        // Mainline never READS the PHY (writes only, completion-polled), so a
        // read that goes unanswered is not proof of a dead port (board
        // 2026-12-16: still "DEAD" after the done-bit unmask). Probe with a
        // write of the first LDO trim value instead; only a write that never
        // completes marks the port dead.
        let _ = self.phy_reg_read(0x20c4);
        if !self.phy_reg_write_ok(0x004f, 2) {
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
        self.tmds_clk_ratio_config();
        true
    }

    /// Initialise the HDMI RX controller and PHY.
    ///
    /// Brings up clocks/pinmux, programs the EDID sink + HPD, powers the PHY,
    /// waits for TMDS lock and reads back the detected timing. Poll-based;
    /// total time with a live source is a few hundred ms.
    pub fn init(&mut self) -> Result<HdmiInputFormat, HdmiRxError> {
        self.init_waits(2)
    }

    /// `init` with ONE lock wait (review 2026-12-17), for the hotplug
    /// poller's arming and 20 s retry, which run on the core-0 console
    /// tick: a failed wait still goes up the `LinkLadder` (the HPD pulse
    /// or the UHD30 rewrite is done, and the scrambled-failure count is
    /// kept, so the automatic fallback still happens across retries), but
    /// no second wait follows - the poller's lock-bit tracking sees the
    /// retrained source instead. Bounds a retry to one wait (<= 3 s) plus
    /// at most one 350 ms HPD window.
    pub fn init_quick(&mut self) -> Result<HdmiInputFormat, HdmiRxError> {
        self.init_waits(1)
    }

    fn init_waits(&mut self, max_waits: u32) -> Result<HdmiInputFormat, HdmiRxError> {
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

        // From here on the registers are this handle's: every other handle
        // is superseded (2026-12-16, `INIT_GEN`). `gen` is only taken on
        // success, so a failed init leaves this handle superseded too.
        let gen = INIT_GEN
            .fetch_add(1, core::sync::atomic::Ordering::AcqRel)
            .wrapping_add(1);

        // Clocks (idempotent) + power domain + pins. On the 5 Plus boot path
        // enable_all_peripherals already did this; the camera CLI can call us
        // standalone. Host builds (unit tests) have no CRU — skip there.
        #[cfg(target_os = "none")]
        crate::drivers::cru_rk3588::enable_hdmi_rx();
        // Reset pulse before the controller is first programmed (2026-12-16,
        // all-zero frames on the 5 Plus): mainline `hdmirx_enable` asserts
        // the four DT resets (axi/apb/ref/biu) for 150 us after the clocks
        // are on and before anything else (snps_hdmirx.c:2505-2510), and the
        // BSP does the same (rk_hdmirx.c `hdmirx_reset_all`); we only ever
        // released them, so the controller ran on whatever state the boot
        // chain left. Only while the sink is not set up yet (`SINK_READY`
        // false): the pulse resets the EDID RAM and the HPD state, which
        // `setup_sink` writes once per boot below. BOARD-UNVERIFIED.
        #[cfg(target_os = "none")]
        if !SINK_READY.load(core::sync::atomic::Ordering::Acquire) {
            crate::drivers::cru_rk3588::hdmi_rx_resets(true);
            spin_us(150);
            crate::drivers::cru_rk3588::hdmi_rx_resets(false);
            spin_us(150);
        }
        self.configure_pins();
        // Another handle (camera, detection, hotplug) may have left the DMA
        // writing into its buffer: stop it before the PHY and the datapath
        // are reset under it.
        rx_update(reg::DMA_CONFIG6, DMA_CFG6_DMA_EN, 0);
        self.enabled_since_lock = false;

        #[cfg(target_os = "none")]
        let dg = diag::first();
        #[cfg(not(target_os = "none"))]
        let dg = false;
        let _ = dg;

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

        // GLOBAL_SWENABLE is left at its reset value (0x211F01) since
        // 2026-12-16. The explicit whole-register write that stood here set
        // TMDS (bit 13) and cleared CEC (16), HDCP (10) and AUDIO (9);
        // mainline and the BSP only ever update-bit AUDIO/CEC. The first
        // lock prints the value. BOARD-UNVERIFIED.

        // HDCP2 routing override (mainline `hdmirx_submodule_init`: "errors
        // if not configured"): OVR_EN set AND OVR_VALUE cleared - the OR
        // used until 2026-12-16 left OVR_VALUE as it was. BOARD-UNVERIFIED.
        rx_update(
            reg::HDCP2_CONFIG,
            HDCP2_SWITCH_OVR_VALUE | HDCP2_SWITCH_OVR_EN,
            HDCP2_SWITCH_OVR_EN,
        );
        // DDC/SCDC slave timing + sink version 1 (HDMI 2.0 SCDC present).
        // 2026-12-16: update-bits with mainline's masks (`hdmirx_scdc_init`,
        // snps_hdmirx.c:803-813: SDA out/in hold [15:8]/[7:0], sink version
        // [7:0]); these were whole-register writes that zeroed the other
        // fields. BOARD-UNVERIFIED.
        rx_update(reg::I2C_SLAVE_CONFIG1, 0xFFFF, (0x80 << 8) | 0x15);
        rx_update(reg::SCDC_REGBANK_CONFIG0, 0xFF, 1);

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
        // The timer-base result was silent until 2026-12-16; once per boot
        // now (a timeout only skews the measured pixel clock, but it also
        // says the ref clock is not the rate GLOBAL_TIMER_REF_BASE claims).
        #[cfg(target_os = "none")]
        if dg {
            diag::hex(
                "hdmirx: timer base locked (1 yes, 0 timed out)",
                u32::from(n <= 200_000),
            );
        }
        rx_write(reg::MAINUNIT_0_INT_CLEAR, MU0_STATUS_TIMER_BASE_LOCKED);
        rx_write(reg::MAINUNIT_0_INT_MASK_N, 0);

        // CMU stability margins, descrambler select, error detection,
        // deframer vsync filter — all per mainline `hdmirx_controller_init`.
        // 2026-12-16: update-bits with mainline's masks (snps_hdmirx.c:
        // 1010-1029) instead of whole-register writes, which zeroed every
        // other field - in DEFRAMER_CONFIG0 the VS count threshold [27:20],
        // the sync polarity fields [19:16] and HS_FILTER_ORDER [3:2] (BSP
        // rk_hdmirx.h:137-148). BOARD-UNVERIFIED.
        rx_update(
            reg::CMU_CONFIG0,
            (0x7FFF << 16) | (0x7 << 9),
            (2 << 16) | (1 << 9),
        );
        rx_update(reg::DESCRAND_EN_CONTROL, 0x3, 1);
        rx_update(
            reg::CED_CONFIG,
            (1 << 27) | (1 << 26) | (1 << 25) | (1 << 24) | 0x7FFF,
            (1 << 27) | (1 << 25) | (1 << 24) | 0x10,
        );
        rx_update(reg::DEFRAMER_CONFIG0, (1 << 8) | 0x3, (1 << 8) | 3);
        // BSP-only deframer settings (2026-12-16; its own commit so it can
        // be reverted alone): HS_FILTER_ORDER [3:2] = 3, as BSP
        // `hdmirx_interrupts_setup` sets it before every lock and for any
        // pixel clock <= 590 MHz (rk_hdmirx.c:3378-3390), and the VSYNC
        // count threshold VS_CNT_THR [27:20] = 3 (rk_hdmirx.c:3703). Mainline
        // writes neither; the whole-register write used until 2026-12-16
        // zeroed both. Above 590 MHz the BSP sets HS_FILTER_ORDER 0 (see
        // the lock path below). BOARD-UNVERIFIED.
        rx_update(
            reg::DEFRAMER_CONFIG0,
            DEFRAMER_VS_CNT_THR_MASK | DEFRAMER_HS_FILTER_ORDER_MASK,
            (3 << 20) | (3 << 2),
        );

        // Operator A/B switches of `camera hdmi mute|hdcp|tmds|grf`
        // (RAM-only, 2026-12-16): re-applied at every init, so they survive
        // the reset pulse above and every re-lock.
        apply_overrides();

        // EDID + HPD once per boot, and again only when the EDID profile
        // changed since the last write (2026-12-17, `EDID_WRITTEN`).
        if !SINK_READY.load(core::sync::atomic::Ordering::Acquire)
            || EDID_WRITTEN.load(core::sync::atomic::Ordering::Acquire) != edid_profile() as u8 + 1
        {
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

        // Signal lock as mainline `hdmirx_wait_signal_lock`: TMDS valid +
        // stable, the DMA input lock (DMA_STATUS10 HDMIRX_LOCK) and the
        // qp-clock, re-reading the source's TMDS clock ratio every round.
        // Board 2026-12-16 (5 Plus): without the DMA-lock term the timing was
        // read microseconds after the TMDS lock, while only hsync had been
        // measured ("timing insane", DMA_STATUS2 = 0, DMA_STATUS4 = 0x280000).
        // How long: mainline polls 300 rounds of >= 7 ms (the 5 V sampling)
        // = 2-3 s, and gives up at once without the source's +5 V. Board
        // 2026-12-16: the boot probe asserted HPD and gave up after 1.5 s
        // with a source connected (NO LOCK, mainunit_status 0); the later
        // `camera hdmi` locked at once. The pre-2026-12-16 "500 ms" wait
        // really lasted ~13 s, which hid this.
        //
        // 2026-12-17 (4K60): one wait is `wait_lock` (21 good samples in a
        // row, a PHY re-config 1.5 s in, +5 V sampled every 100 ms with
        // POWERPROVIDED following it); a failed wait goes up the
        // `LinkLadder`: one HPD pulse per plug-in, and after two failed
        // scrambled locks on UHD60 (from two inits) the EDID drops to UHD30
        // (owner decision of the same day). `max_waits` 1 (`init_quick`)
        // does the ladder's action but no second wait. BOARD-UNVERIFIED.
        let mut ladder = LinkLadder::new(
            SCRAMBLED_FAILS.load(core::sync::atomic::Ordering::Acquire),
            HPD_PULSED.load(core::sync::atomic::Ordering::Acquire),
        );
        let mut v5 = Self::source_5v();
        let mut waits = 0u32;
        loop {
            set_power_provided(v5);
            let w = self.wait_lock(v5);
            waits += 1;
            v5 = w.v5;
            let v5_gone = v5 == Some(false);
            if v5_gone || w.locked {
                // A new plug-in (or a working link) may be pulsed again.
                HPD_PULSED.store(false, core::sync::atomic::Ordering::Release);
            }
            let step = ladder.step(
                w.locked,
                w.ratio_seen,
                w.source_seen,
                v5_gone,
                edid_profile(),
            );
            SCRAMBLED_FAILS.store(
                ladder.scrambled_fails,
                core::sync::atomic::Ordering::Release,
            );
            match step {
                LadderStep::Locked => break,
                LadderStep::PulseHpd => {
                    // BSP plug-out / plug-in (rk_hdmirx.c:3442-3475,
                    // POWERPROVIDED 0 with HPD low, 1 with HPD high -
                    // `hpd_low` / `hpd_high`): the source re-reads the EDID
                    // and rewrites SCDC. 300 ms low as `camera hdmi hpd`
                    // (HDMI: >= 100 ms).
                    #[cfg(target_os = "none")]
                    if dg {
                        diag::line(
                            "hdmirx: no lock, pulsing HPD once (the source re-reads the EDID)",
                        );
                    }
                    HPD_PULSED.store(true, core::sync::atomic::Ordering::Release);
                    hpd_low();
                    spin_ms(300);
                    hpd_high(power_provided(v5));
                    spin_ms(50);
                }
                LadderStep::Downgrade => {
                    EDID_PROFILE.store(
                        EdidProfile::Uhd30 as u8,
                        core::sync::atomic::Ordering::Release,
                    );
                    DOWNGRADES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    #[cfg(target_os = "none")]
                    if diag::once_downgrade() {
                        diag::line(
                            "hdmirx: 4K60 link failed twice; EDID now 4K30 (camera hdmi edid uhd60 to retry)",
                        );
                    }
                    // HPD low, the UHD30 bytes, HPD high (`setup_sink`).
                    HPD_PULSED.store(true, core::sync::atomic::Ordering::Release);
                    self.setup_sink();
                }
                LadderStep::GiveUp => {
                    #[cfg(target_os = "none")]
                    if dg || diag::once_nolock() {
                        use alloc::format;
                        diag::line(&format!(
                            "hdmirx: NO LOCK mainunit_status=0x{:x} cmu_status=0x{:x} dma_status10=0x{:x} source+5V={} edid={} scdc_status1=0x{:x} scdc_status3=0x{:x} (b0 clk, b1-3 ch0-2 locked) ced=0x{:x},0x{:x} phy_config=0x{:x} cmu_tmdsqpclk_freq={} ratio_seen={} source_seen={}",
                            w.mu,
                            w.cmu,
                            w.d10,
                            match v5 {
                                Some(true) => "yes",
                                Some(false) => "no",
                                None => "no-detect-pad",
                            },
                            edid_profile().name(),
                            rx_read(reg::SCDC_REGBANK_STATUS1),
                            rx_read(reg::SCDC_REGBANK_STATUS3),
                            rx_read(reg::SCDC_CED_CH01),
                            rx_read(reg::SCDC_CED_CH2),
                            rx_read(reg::PHY_CONFIG),
                            rx_read(reg::CMU_TMDSQPCLK_FREQ),
                            w.ratio_seen,
                            w.source_seen,
                        ));
                    }
                    self.state = HdmiRxState::NoSignal;
                    return Err(HdmiRxError::NotLocked);
                }
            }
            if waits >= max_waits {
                // `init_quick`: the pulse / rewrite is done, the source
                // retrains while the caller polls the lock bit.
                self.state = HdmiRxState::NoSignal;
                return Err(HdmiRxError::NotLocked);
            }
        }
        let ratio_40 = rx_read(reg::SCDC_REGBANK_STATUS1) & SCDC_TMDSBITCLKRATIO != 0;

        // Mainline: datapath reset right after the lock, then the AVI
        // infoframe (<= 300 ms) and 50 ms before the format is read.
        rx_write(reg::GLOBAL_SWRESET_REQUEST, 1 << 12);
        // AVI infoframe wait (2026-12-17; mainline snps_hdmirx.c:2183-2197,
        // BSP rk_hdmirx.c:1815-1833): clear, unmask PKTDEC_AVIIF_RCV (the
        // status reads through the mask on this IP - assumed for PKT_2 as
        // seen for MAINUNIT_2 [U]), poll 1 ms x 300, mask again. Until this
        // date the AVI fields were never read. The GIC line stays off.
        rx_write(reg::PKT_2_INT_CLEAR, 0xFFFF_FFFF);
        rx_update(reg::PKT_2_INT_MASK_N, PKTDEC_AVIIF_RCV, PKTDEC_AVIIF_RCV);
        let mut avi = false;
        for _ in 0..300 {
            if rx_read(reg::PKT_2_INT_STATUS) & PKTDEC_AVIIF_RCV != 0 {
                avi = true;
                break;
            }
            spin_us(1000);
        }
        rx_update(reg::PKT_2_INT_MASK_N, PKTDEC_AVIIF_RCV, 0);
        rx_write(reg::PKT_2_INT_CLEAR, PKTDEC_AVIIF_RCV);
        #[cfg(target_os = "none")]
        if !avi && diag::once_avi() {
            diag::hex(
                "hdmirx: no AVI infoframe within 300 ms of the lock (DVI source?), deframer_status",
                rx_read(reg::DEFRAMER_STATUS),
            );
        }
        // DMA (AXI) reset after the lock, before the timing reads and the
        // DMA settings (2026-12-16): the BSP asserts + releases SRST_A_HDMIRX
        // right after the lock and the AVI wait, then sleeps 500 ms before
        // reading the format (rk_hdmirx.c:555-563, 1834-1835); we never
        // did, so no capture of ours started from a DMA reset that followed
        // the lock. NOT a mainline step: mainline's `hdmirx_reset_dma`
        // (snps_hdmirx.c:201-206, called at :675 and :1797) uses
        // `reset_control_reset`, and the Rockchip CRU reset ops have no
        // `.reset` (drivers/clk/rockchip/softrst.c `rockchip_softrst_ops` =
        // assert/deassert only), so it returns -ENOTSUPP and resets nothing
        // on RK3588 (review 2026-12-16). DMA_EN is already
        // off (top of `init`); every DMA_CONFIG field this driver uses is
        // written after this point (here, `set_capture_buffer`,
        // `dma_enable`). DMA_CONFIG11 holds the EDID's DDC address: if the
        // pulse cleared it, it is put back and that is printed once (the
        // EDID RAM contents cannot be checked without HPD low; `camera hdmi
        // edid` does that). BOARD-UNVERIFIED.
        //
        // Re-lock wait after the pulse (review 2026-12-16): DMA_STATUS10
        // HDMIRX_LOCK and the DMA_STATUS2..5 timing words are DMA state, so
        // the pulse may drop them until LOCK_FRAME_NUM frames have passed
        // again. The timing loop below would then read zeros and flip the
        // sync polarity at its 10th try (150 ms after the pulse) on a
        // correct polarity - a lock this init got could end as NotLocked.
        // The BSP covers this with its fixed 500 ms; here the same lock
        // test as above is polled for up to 500 ms (returns at once if the
        // lock survived). No lock by then: printed once and the timing loop
        // decides as before, so this is never worse than no wait.
        #[cfg(target_os = "none")]
        {
            let c11 = rx_read(reg::DMA_CONFIG11);
            crate::drivers::cru_rk3588::hdmi_rx_axi_reset(true);
            spin_us(10);
            crate::drivers::cru_rk3588::hdmi_rx_axi_reset(false);
            let relock_deadline = now_us().saturating_add(500_000);
            let mut relocked = false;
            let mut d10_last = 0;
            while now_us() < relock_deadline {
                let (ok, _, d10, _) = Self::signal_locked();
                d10_last = d10;
                if ok {
                    relocked = true;
                    break;
                }
                spin_us(1000);
            }
            if !relocked && diag::once_axi_relock() {
                diag::hex(
                    "hdmirx: no lock within 500 ms of the DMA reset, dma_status10",
                    d10_last,
                );
            }
            let c11_after = rx_read(reg::DMA_CONFIG11);
            if c11_after & EDID_SLAVE_ADDR_MASK != c11 & EDID_SLAVE_ADDR_MASK {
                rx_update(
                    reg::DMA_CONFIG11,
                    EDID_READ_EN | EDID_WRITE_EN | EDID_SLAVE_ADDR_MASK,
                    c11 & EDID_SLAVE_ADDR_MASK,
                );
                if diag::once_axi_edid() {
                    diag::hex(
                        "hdmirx: DMA reset changed dma_config11 (EDID DDC address restored), was",
                        c11,
                    );
                    diag::hex("hdmirx: dma_config11 right after the DMA reset", c11_after);
                }
            }
        }
        spin_ms(50);

        // Rate-dependent deframer / VMON settings (2026-12-17; BSP
        // `hdmirx_interrupts_setup`, `rate_tune_values`), applied before the
        // timing reads so they measure with them. The decision uses the TMDS
        // character rate (CMU_TMDSQPCLK_FREQ x 4 kHz) as the BSP's
        // `bt->pixelclock` (= tmds_clk, rk_hdmirx.c:1097-1102) does; 1/40
        // is not in that reading [U]. Replaces the HS-only update after the
        // format read of 2026-12-16. Our rate comes from
        // GLOBAL_TIMER_REF_BASE, which may not match the real ref rate.
        // BOARD-UNVERIFIED.
        let tmds_khz = rx_read(reg::CMU_TMDSQPCLK_FREQ).saturating_mul(4);
        let high_rate = tmds_khz > HIGH_RATE_KHZ && rx_read(reg::DMA_STATUS11) & 0b111 != 3;
        let (dv, vv, vv2) = rate_tune_values(
            rx_read(reg::DEFRAMER_CONFIG0),
            rx_read(reg::VMON_CONTROL),
            rx_read(reg::VMON_CONTROL2),
            high_rate,
        );
        rx_write(reg::DEFRAMER_CONFIG0, dv);
        rx_write(reg::VMON_CONTROL, vv);
        rx_write(reg::VMON_CONTROL2, vv2);

        // Detected timing from the DMA status registers (mainline
        // `hdmirx_get_timings`; VMON is not used by mainline either). The
        // values stay invalid until the hardware latches them or while the
        // sync polarity does not match: 20 tries 10 ms apart, polarity
        // flipped at the 10th (mainline `hdmirx_get_detected_timings`).
        // 2026-12-17: a timing is taken only after `TIMING_STABLE` (8)
        // identical sane reads of size + input format in a row (BSP
        // `hdmirx_try_to_get_timings`), and the polarity is flipped at the
        // 10th only when that read is not sane (a stable run in progress
        // already has the right polarity). Review 2026-12-17: the budget is
        // `TimingWait` (20 reads for the first sane one, 20 more for the 8
        // identical ones; the flip only while no sane read was seen).
        // BOARD-UNVERIFIED.
        let mut timing = TimingWait::new();
        let (s2, s4, s5) = loop {
            let s2 = rx_read(reg::DMA_STATUS2);
            let s4 = rx_read(reg::DMA_STATUS4);
            let s5 = rx_read(reg::DMA_STATUS5);
            let sane = timing_sane(
                (s2 >> 16) & 0xFFFF,
                s2 & 0xFFFF,
                (s4 >> 16) & 0xFFFF,
                s4 & 0xFFFF,
                (s5 >> 16) & 0xFFFF,
                s5 & 0xFFFF,
            );
            let key = sane.then(|| (s2, rx_read(reg::DMA_STATUS11) & 0b111));
            let step = timing.feed(key);
            if step == TimingStep::Stable {
                break (s2, s4, s5);
            }
            if step == TimingStep::Toggle {
                self.toggle_polarity();
            }
            if step == TimingStep::GiveUp {
                #[cfg(target_os = "none")]
                if diag::once_timing() {
                    diag::hex(
                        "hdmirx: timing invalid or not stable after lock, dma_status2 (w/h)",
                        s2,
                    );
                    diag::hex("hdmirx: dma_status3 (total)", rx_read(reg::DMA_STATUS3));
                    diag::hex("hdmirx: dma_status4 (sync)", s4);
                    diag::hex("hdmirx: dma_status5 (porch)", s5);
                    diag::hex("hdmirx: dma_status10", rx_read(reg::DMA_STATUS10));
                }
                self.state = HdmiRxState::NoSignal;
                return Err(HdmiRxError::NotLocked);
            }
            spin_ms(10);
        };
        let (w, h) = ((s2 >> 16) & 0xFFFF, s2 & 0xFFFF);
        let _ = (s4, s5);
        #[cfg(target_os = "none")]
        if dg {
            diag::hex("hdmirx: locked, dma_status2 (w/h)", s2);
            diag::hex("hdmirx: dma_status4 (sync)", s4);
            diag::hex("hdmirx: dma_status5 (porch)", s5);
        }
        let s11 = rx_read(reg::DMA_STATUS11);
        let s3 = rx_read(reg::DMA_STATUS3);
        // The DMA stores what arrives (mainline sets DDR_STORE_FORMAT from
        // this input format; there is no colour conversion): bits 2:0 =
        // 0 RGB, 1 YUV422, 2 YUV444, 3 YUV420 (mainline `hdmirx_pix_fmt`).
        // Our EDID is RGB-only, so a
        // non-zero value means the source ignored it.
        #[cfg(target_os = "none")]
        if diag::once_locked() {
            diag::hex("hdmirx: locked w/h", s2);
            diag::hex("hdmirx: dma_status11 (input fmt 2:0, depth 6:3)", s11);
            diag::hex("hdmirx: dma_status3 (total)", s3);
            // Left at reset since 2026-12-16; expect 0x00211F01.
            diag::hex("hdmirx: swenable", rx_read(reg::GLOBAL_SWENABLE));
        }
        // Refused input (2026-12-16), before the format or any DMA_CONFIG
        // write. Not RGB: the store format is RGB only (no colour
        // conversion in the DMA; mainline would store YUV planes, which no
        // reader here understands). Our EDID says RGB-only (no YCbCr bit in
        // the CTA extension, no 4:2:0 block), so this is a source that
        // ignored it. 2026-12-17: its own error, `UnsupportedFormat` (the
        // 4:2:0 4K60 path is out of scope by owner decision).
        // BOARD-UNVERIFIED.
        if s11 & 0b111 != 0 {
            #[cfg(target_os = "none")]
            if diag::once_nonrgb() {
                diag::line(&alloc::format!(
                    "hdmirx: source sends YCbCr (fmt={} = {}) although the EDID says RGB only",
                    s11 & 0b111,
                    match s11 & 0b111 {
                        1 => "4:2:2",
                        2 => "4:4:4",
                        3 => "4:2:0",
                        _ => "?",
                    }
                ));
            }
            self.state = HdmiRxState::NoSignal;
            return Err(HdmiRxError::UnsupportedFormat);
        }
        let depth = (s11 >> 3) & 0xF;
        let field_type = (s11 >> 7) & 0x3;
        let interlaced = field_type % 2 == 1;
        // Interlaced: DMA_STATUS2 reports the height of ONE field, so every
        // size check and buffer would be half the woven frame the DMA
        // writes (2026-12-16 review). Refused until weaving is designed.
        // BOARD-UNVERIFIED.
        if interlaced {
            #[cfg(target_os = "none")]
            if diag::once_interlaced() {
                diag::hex("hdmirx: input refused, interlaced (w/h of one field)", s2);
            }
            self.state = HdmiRxState::NoSignal;
            return Err(HdmiRxError::Unsupported);
        }
        // AVI fields (2026-12-17; BSP rk_hdmirx.c:910-923, rk_hdmirx.h:
        // 263-268): PH2_1 first (latches the snapshot), Q = PB3_0 [27:26],
        // ITC = PB3_0 bit 31 (PB3 bit 7 at [31:24], inferred from Q's
        // position [U]), VIC = PB7_4 [6:0], CN = PB7_4 [13:12]. Without an
        // AVI infoframe (DVI) the defaults are VIC 0 and full range.
        let (vic, rgb_full) = if avi {
            let _ = rx_read(reg::PKTDEC_AVIIF_PH2_1);
            let pb3 = rx_read(reg::PKTDEC_AVIIF_PB3_0);
            let pb7 = rx_read(reg::PKTDEC_AVIIF_PB7_4);
            let vic = (pb7 & 0x7F) as u8;
            (
                vic,
                rgb_full_range(
                    ((pb3 >> 26) & 0x3) as u8,
                    vic,
                    pb3 & (1 << 31) != 0,
                    ((pb7 >> 12) & 0x3) as u8,
                ),
            )
        } else {
            (0, rgb_full_range(0, 0, false, 0))
        };
        let pix_clk_khz = pixclk_khz_from_cmu(
            rx_read(reg::CMU_TMDSQPCLK_FREQ),
            depth,
            // YUV420 (code 3, mainline `HDMIRX_YUV420`; this said 1 =
            // YUV422 until 2026-12-16) doubles the ratio. Refused above
            // since 2026-12-17, kept for when 4:2:0 lands.
            (s11 & 0b111) == 3,
        );
        self.format = HdmiInputFormat {
            width: w as u16,
            height: h as u16,
            pix_clk_khz,
            interlaced,
            refresh_mhz: refresh_mhz(pix_clk_khz, (s3 >> 16) & 0xFFFF, s3 & 0xFFFF),
            avi,
            vic,
            rgb_full,
            ratio_40,
        };
        #[cfg(target_os = "none")]
        {
            let f = self.format;
            diag::line(&alloc::format!(
                "hdmirx: locked {}x{} {}.{:02} Hz pixclk {} kHz vic={} range={} ratio={} edid={}{}",
                f.width,
                f.height,
                f.refresh_mhz / 1000,
                (f.refresh_mhz % 1000) / 10,
                f.pix_clk_khz,
                f.vic,
                if f.rgb_full { "full" } else { "limited" },
                if f.ratio_40 { "1/40" } else { "1/10" },
                edid_profile().name(),
                if f.avi { "" } else { " (no AVI)" },
            ));
        }
        self.pitch = aligned_pitch(w as usize, self.bytes_per_pixel());
        // Mainline `hdmirx_dma_config`, as read-modify-writes (the former
        // whole-register writes zeroed fields this driver does not own): RB
        // swap for every RGB store format, LOCK_FRAME_NUM 2, bus widths and
        // the store format.
        rx_update(reg::DMA_CONFIG6, DMA_CFG6_RB_SWAP, self.rb_swap_bits());
        rx_update(reg::DMA_CONFIG7, DMA_CFG7_LOCK_FRAME_MASK, 2);
        rx_update(
            reg::DMA_CONFIG1,
            DMA_CFG1_OWNED,
            DMA_CFG1_UV_WID | DMA_CFG1_Y_WID | self.store_format_bits() | DMA_CFG1_ABANDON_EN,
        );
        self.enabled_since_lock = false;
        self.gen = gen;
        self.state = HdmiRxState::Locked;
        Ok(self.format)
    }

    /// Set the DMA capture buffer.
    ///
    /// `buf_phys` must point to a physically contiguous region of `len`
    /// bytes; frames need `pitch() × height` (pitch = ALIGN(width × bpp, 64))
    /// and the DMA is refused for a format that does not fit.
    pub fn set_capture_buffer(&mut self, buf_phys: usize, len: usize) {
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
        self.dma_cap = len;
        // A superseded handle must not retarget the DMA another handle runs
        // (2026-12-16, `INIT_GEN`).
        if self.superseded() {
            return;
        }
        rx_write(reg::DMA_CONFIG2, (buf_phys & 0xFFFF_FFFF) as u32);
        // Single-plane RGB: CbCr base mirrors Y (mainline does the same).
        rx_write(reg::DMA_CONFIG3, (buf_phys & 0xFFFF_FFFF) as u32);
    }

    /// Enable the DMA as mainline `hdmirx_start_streaming` does: line flag at
    /// mid-frame, status cleared, CED, the interrupt sources (polled, never
    /// routed), DMA_EN. The input is already locked (`init`), so there is no
    /// lock wait here: the former per-frame wait for DMA_STATUS10 after
    /// rewriting the DMA registers whole never completed on the 5 Plus
    /// (board 2026-12-16: every `camera stream` read timed out into the test
    /// pattern). The first `skip` frames are dropped by `wait_frame`.
    /// Refused (false) when a frame of the locked format would not fit the
    /// registered buffer: the DMA has no length register and would write on.
    ///
    /// 2026-12-16: refused for a superseded handle (`INIT_GEN`) and for
    /// interlaced input, and the store format, RB swap and lock-frame count
    /// are programmed here at every enable as well as in `init` (mainline
    /// runs `hdmirx_dma_config` once after each lock, but mainline has one
    /// handle; here several share the receiver): a handle restarting its
    /// stream must not run with the format another handle's `init` left
    /// (e.g. a 4K ARGB8888 frame into the camera's 25.3 MiB ring).
    /// BOARD-UNVERIFIED.
    fn dma_enable(&mut self) -> bool {
        if self.superseded() {
            self.state = HdmiRxState::NoSignal;
            return false;
        }
        if self.format.interlaced {
            return false;
        }
        // The pitch the store format below produces.
        self.pitch = aligned_pitch(usize::from(self.format.width), self.bytes_per_pixel());
        if self.pitch.saturating_mul(usize::from(self.format.height)) > self.dma_cap {
            return false;
        }
        rx_update(
            reg::DMA_CONFIG1,
            DMA_CFG1_OWNED,
            DMA_CFG1_UV_WID | DMA_CFG1_Y_WID | self.store_format_bits() | DMA_CFG1_ABANDON_EN,
        );
        rx_update(reg::DMA_CONFIG6, DMA_CFG6_RB_SWAP, self.rb_swap_bits());
        rx_update(reg::DMA_CONFIG7, DMA_CFG7_LOCK_FRAME_MASK, 2);
        let h = u32::from(self.format.height);
        let line_flag = (if self.format.interlaced { h / 4 } else { h / 2 }).max(1);
        rx_update(
            reg::DMA_CONFIG7,
            DMA_CFG7_LINE_FLAG_MASK,
            (line_flag & 0xFFFF) << 16,
        );
        rx_write(reg::DMA_CONFIG5, 0xFFFF_FFFF);
        rx_write(reg::CED_DYN_CONTROL, 1);
        rx_update(reg::DMA_CONFIG4, DMA_INT_ALL, DMA_INT_ALL);
        rx_update(reg::DMA_CONFIG6, DMA_CFG6_DMA_EN, DMA_CFG6_DMA_EN);
        self.frames = 0;
        // Mainline drops FILTER_FRAME_CNT frames after the first enable
        // ("expected to come out zeroed"); a later re-enable drops the one
        // frame that may have started before DMA_EN.
        self.skip = if self.enabled_since_lock {
            1
        } else {
            FILTER_FRAME_CNT
        };
        self.enabled_since_lock = true;
        self.state = HdmiRxState::Capturing;
        true
    }

    fn dma_disable(&mut self) {
        // Superseded (2026-12-16): the DMA, if running, is another handle's;
        // the `init` that superseded this one already stopped ours.
        if self.superseded() {
            self.state = HdmiRxState::NoSignal;
            return;
        }
        rx_update(reg::DMA_CONFIG6, DMA_CFG6_DMA_EN, 0);
        rx_update(reg::DMA_CONFIG4, DMA_INT_ALL, 0);
        rx_write(reg::DMA_CONFIG5, 0xFFFF_FFFF);
        if self.state == HdmiRxState::Capturing {
            self.state = HdmiRxState::Locked;
        }
    }

    /// Wait up to `timeout_ms` for the DMA to finish writing a frame that is
    /// past the skip count (DMA idle = end of a frame, mainline
    /// `dma_idle_int_handler`). A frame during which the FIFO overflowed is
    /// not handed out. On timeout the DMA is stopped and the lock is
    /// re-checked: a lost signal drops to `NoSignal`, so the next read runs
    /// `init` again.
    pub fn wait_frame(&mut self, timeout_ms: u32) -> Result<(), HdmiRxError> {
        if self.superseded() {
            self.state = HdmiRxState::NoSignal;
            return Err(HdmiRxError::NoSignal);
        }
        let deadline = now_us().saturating_add(u64::from(timeout_ms) * 1000);
        let mut damaged = false;
        loop {
            // Post-lock ratio watch (2026-12-17).
            if self.ratio_watch() {
                return Err(HdmiRxError::NotLocked);
            }
            let st = rx_read(reg::DMA_STATUS1);
            if st != 0 {
                rx_write(reg::DMA_CONFIG5, st);
            }
            if st & DMA_STATUS_FIFO_OVERFLOW != 0 {
                damaged = true;
            }
            if st & DMA_STATUS_IDLE != 0 {
                // A source that changed mode writes frames of another size:
                // stop at once (the buffer was sized for the locked format)
                // and make the next read lock again.
                let s2 = rx_read(reg::DMA_STATUS2);
                if (s2 >> 16) & 0xFFFF != u32::from(self.format.width)
                    || s2 & 0xFFFF != u32::from(self.format.height)
                {
                    self.dma_disable();
                    self.state = HdmiRxState::NoSignal;
                    return Err(HdmiRxError::NotLocked);
                }
                self.frames = self.frames.saturating_add(1);
                if self.frames > self.skip && !damaged {
                    return Ok(());
                }
                damaged = st & DMA_STATUS_FIFO_OVERFLOW != 0;
            }
            if now_us() >= deadline {
                let (ok, mu, d10, cmu) = Self::signal_locked();
                #[cfg(target_os = "none")]
                if diag::once_capture() {
                    diag::hex("hdmirx: capture timeout dma_status1", st);
                    diag::hex("hdmirx: frames seen", self.frames);
                    diag::hex("hdmirx: dma_config1", rx_read(reg::DMA_CONFIG1));
                    diag::hex("hdmirx: dma_config4", rx_read(reg::DMA_CONFIG4));
                    diag::hex("hdmirx: dma_config6", rx_read(reg::DMA_CONFIG6));
                    diag::hex("hdmirx: dma_config7", rx_read(reg::DMA_CONFIG7));
                    diag::hex("hdmirx: dma_status10", d10);
                    diag::hex("hdmirx: mainunit_status", mu);
                    diag::hex("hdmirx: cmu_status", cmu);
                }
                let _ = (mu, d10, cmu);
                self.dma_disable();
                if !ok {
                    self.state = HdmiRxState::NoSignal;
                    return Err(HdmiRxError::NotLocked);
                }
                return Err(HdmiRxError::Timeout);
            }
            spin_us(100);
        }
    }

    /// Continuous capture: start the DMA if it is not running, then wait
    /// for the next complete frame. The DMA keeps writing the following
    /// frame into the same buffer; a reader that needs a still frame (or
    /// rewrites the buffer) calls `stop` first.
    pub fn next_frame(&mut self, timeout_ms: u32) -> Result<(), HdmiRxError> {
        if self.state() == HdmiRxState::NoSignal {
            self.state = HdmiRxState::NoSignal;
            return Err(HdmiRxError::NoSignal);
        }
        if self.dma_base == 0 {
            return Err(HdmiRxError::Timeout);
        }
        let first = self.state != HdmiRxState::Capturing;
        if first && !self.dma_enable() {
            return Err(HdmiRxError::Timeout);
        }
        // The skip frames (up to 7 at 24 Hz = 292 ms) come on top of one.
        let t = if first {
            timeout_ms.max(1000)
        } else {
            timeout_ms
        };
        self.wait_frame(t)
    }

    /// Capture a single frame from the HDMI input into the buffer set by
    /// `set_capture_buffer`, then stop the DMA. Blocks until the frame is
    /// complete, at most ~1 s (the first frame after a lock, skips included)
    /// or 250 ms.
    pub fn capture_frame(&mut self) -> Result<(), HdmiRxError> {
        let r = self.next_frame(250);
        if self.state == HdmiRxState::Capturing {
            self.dma_disable();
        }
        r
    }

    /// Start continuous DMA capture (frames written to the buffer in a loop);
    /// `poll_frame_done` reports each completed frame.
    pub fn start_continuous(&mut self) -> Result<(), HdmiRxError> {
        if self.state() == HdmiRxState::NoSignal {
            self.state = HdmiRxState::NoSignal;
            return Err(HdmiRxError::NoSignal);
        }
        if self.dma_base == 0 || !self.dma_enable() {
            return Err(HdmiRxError::Timeout);
        }
        Ok(())
    }

    /// Stop DMA capture.
    pub fn stop(&mut self) {
        self.dma_disable();
    }

    /// Continuous two-buffer capture as mainline / the Rockchip BSP stream
    /// (2026-12-16). Board, same day: one frame per DMA enable (enable,
    /// wait two frame ends, disable) gave 16.7 fps of BLACK frames - the
    /// frames right after DMA_EN come out zeroed (mainline and BSP drop the
    /// first `FILTER_FRAME_CNT` = 6 of a stream), and the BSP says a frame
    /// whose address was not written at the previous line flag is dropped
    /// ("next_buf NULL, drop the frame!"). So the DMA now runs for the
    /// whole stream, the other buffer's address is written after a line
    /// flag of a frame on the current one (latched at the next frame
    /// start), and a buffer is handed out once a frame end shows its last
    /// frame is done, past the first six and with no FIFO/AXI error seen
    /// (`StreamRing`, which since the review of the same day needs no
    /// event order within a poll, so any poll rate works).
    ///
    /// `a` and `b` must each hold `len` bytes; the caller keeps them for as
    /// long as the DMA may run (they are never written by the CPU while it
    /// does) and stops the stream before reusing them.
    pub fn stream_start(&mut self, a: usize, b: usize, len: usize) -> Result<(), HdmiRxError> {
        if self.state() == HdmiRxState::NoSignal {
            self.state = HdmiRxState::NoSignal;
            return Err(HdmiRxError::NoSignal);
        }
        if self.state == HdmiRxState::Capturing {
            self.dma_disable();
        }
        // Range checks (panic on a caller bug, as set_capture_buffer).
        self.set_capture_buffer(b, len);
        self.set_capture_buffer(a, len);
        self.ring = [a, b];
        self.ring_state = StreamRing::new(); // buffer 0 programmed before DMA_EN
        self.ring_len = len;
        self.ring_size_odd_run = 0;
        self.ring_size_odd = 0;
        self.ring_overflows = 0;
        if !self.dma_enable() {
            return Err(HdmiRxError::Timeout);
        }
        Ok(())
    }

    fn ring_program(&mut self, i: usize) {
        let pa = (self.ring[i] & 0xFFFF_FFFF) as u32;
        rx_write(reg::DMA_CONFIG2, pa);
        rx_write(reg::DMA_CONFIG3, pa);
        self.dma_base = self.ring[i];
    }

    /// One status read of the stream (never waits). `Ok(Some(i))`: buffer
    /// `i` holds a complete frame that no DMA write touches until a later
    /// `stream_poll` programs it again (`StreamRing`: the poll after this
    /// one at the earliest). Works at any poll rate (2026-12-16 review: the
    /// first version handed nothing out to a caller polling less than twice
    /// a frame). A source whose frame size changed stops the stream
    /// (`NotLocked`): the buffers were sized for the locked format.
    pub fn stream_poll(&mut self) -> Result<Option<usize>, HdmiRxError> {
        // Superseded (2026-12-16): another handle's `init` stopped this
        // stream and owns the registers now; touch nothing.
        if self.superseded() {
            self.state = HdmiRxState::NoSignal;
        }
        if self.state != HdmiRxState::Capturing {
            return Err(if self.state == HdmiRxState::NoSignal {
                HdmiRxError::NoSignal
            } else {
                HdmiRxError::Timeout
            });
        }
        // Post-lock ratio watch (2026-12-17): a source that switched between
        // a scrambled (1/40) and a plain mode needs the PHY ratio copied and
        // a new lock; the stream stops and the next read re-inits.
        if self.ratio_watch() {
            return Err(HdmiRxError::NotLocked);
        }
        let st = rx_read(reg::DMA_STATUS1);
        if st != 0 {
            // Clears only the bits read: an event latched after the read
            // stays for the next poll.
            rx_write(reg::DMA_CONFIG5, st);
        }
        if st & DMA_STATUS_FIFO_OVERFLOW != 0 {
            self.ring_overflows = self.ring_overflows.saturating_add(1);
        }
        let end = st & DMA_STATUS_IDLE != 0;
        let mut odd = false;
        if end {
            // Size check of the frame that ended (2026-12-16, board: the
            // stream handed out NO frame while `camera stream` ran at one
            // frame time per read - the former check stopped the stream at
            // the first frame end whose DMA_STATUS2 differed from the
            // locked size, silently). Now: a differing read only withholds
            // that frame; the stream stops for a mode change only when the
            // DMA's frame no longer fits the buffers, or after 8 differing
            // frame ends in a row. Every case is printed once.
            let s2 = rx_read(reg::DMA_STATUS2);
            let (dw, dh) = ((s2 >> 16) & 0xFFFF, s2 & 0xFFFF);
            let same = dw == u32::from(self.format.width) && dh == u32::from(self.format.height);
            if !same {
                self.ring_size_odd = self.ring_size_odd.saturating_add(1);
                self.ring_size_odd_run = self.ring_size_odd_run.saturating_add(1);
                self.ring_size_odd_last = s2;
                let need = aligned_pitch(dw as usize, self.bytes_per_pixel()) * dh as usize;
                #[cfg(target_os = "none")]
                if diag::once_size() {
                    diag::hex("hdmirx: frame end size differs, dma_status2 (w/h)", s2);
                    diag::hex(
                        "hdmirx: locked w/h",
                        (u32::from(self.format.width) << 16) | u32::from(self.format.height),
                    );
                }
                if need > self.ring_len || self.ring_size_odd_run >= 8 {
                    #[cfg(target_os = "none")]
                    diag::line("hdmirx: stream stopped: the source changed its frame size");
                    self.dma_disable();
                    self.state = HdmiRxState::NoSignal;
                    return Err(HdmiRxError::NotLocked);
                }
                odd = true;
            } else {
                self.ring_size_odd_run = 0;
            }
        }
        let ev = RingEvents {
            line: st & DMA_INT_LINE_FLAG != 0,
            end,
            damage: st
                & (DMA_STATUS_FIFO_OVERFLOW
                    | DMA_INT_FIFO_UNDERFLOW
                    | DMA_INT_AXI_ERROR
                    | DMA_INT_LAST_FRAME_AXI_UNFINISH)
                != 0,
            odd,
        };
        match self.ring_state.step(ev) {
            RingStep::HandOut(i) => Ok(Some(i)),
            RingStep::Program(n) => {
                self.ring_program(n);
                // A frame end latched between the status read and the
                // address write must not count as one after the write
                // (`StreamRing`); one right after it is lost too, which
                // only delays the next hand-out by a frame.
                rx_write(reg::DMA_CONFIG5, DMA_STATUS_IDLE);
                Ok(None)
            }
            RingStep::Nothing => Ok(None),
        }
    }

    /// True once after a `stream_poll` that pointed the DMA at the other
    /// buffer: the frame the next hand-out returns started at most one
    /// frame period before that poll (`det_svc` stamps it from there).
    pub fn stream_take_armed(&mut self) -> bool {
        self.ring_state.take_armed()
    }

    /// `stream_poll` until a frame is handed out or `timeout_ms` passes. On
    /// a timeout the stream is stopped (`NotLocked` if the signal is gone,
    /// else `Timeout`), so the caller restarts it.
    pub fn stream_wait(&mut self, timeout_ms: u32) -> Result<usize, HdmiRxError> {
        let deadline = now_us().saturating_add(u64::from(timeout_ms) * 1000);
        loop {
            if let Some(i) = self.stream_poll()? {
                return Ok(i);
            }
            if now_us() >= deadline {
                let (ok, mu, d10, cmu) = Self::signal_locked();
                #[cfg(target_os = "none")]
                if diag::once_capture() {
                    diag::hex(
                        "hdmirx: stream timeout, frames since enable",
                        self.ring_state.frames,
                    );
                    diag::hex("hdmirx: dma_config1", rx_read(reg::DMA_CONFIG1));
                    diag::hex("hdmirx: dma_config4", rx_read(reg::DMA_CONFIG4));
                    diag::hex("hdmirx: dma_config6", rx_read(reg::DMA_CONFIG6));
                    diag::hex("hdmirx: dma_config7", rx_read(reg::DMA_CONFIG7));
                    diag::hex("hdmirx: dma_status10", d10);
                    diag::hex("hdmirx: mainunit_status", mu);
                    diag::hex("hdmirx: cmu_status", cmu);
                }
                let _ = (mu, d10, cmu);
                self.dma_disable();
                if !ok {
                    self.state = HdmiRxState::NoSignal;
                    return Err(HdmiRxError::NotLocked);
                }
                return Err(HdmiRxError::Timeout);
            }
            spin_us(20);
        }
    }

    /// Polls that saw a frame end since DMA_EN (diagnostics; at most the
    /// number of frame ends, equal to it when polled faster than a frame).
    pub fn stream_frames(&self) -> u32 {
        self.ring_state.frames
    }

    /// Frame ends since DMA_EN whose DMA_STATUS2 size differed from the
    /// lock, and the last such DMA_STATUS2 (diagnostics).
    pub fn stream_size_odd(&self) -> (u32, u32) {
        (self.ring_size_odd, self.ring_size_odd_last)
    }

    /// Stream polls since the stream started that saw a DMA FIFO overflow
    /// (2026-12-17; the frame is withheld either way).
    pub fn stream_overflows(&self) -> u32 {
        self.ring_overflows
    }

    /// The receiver is locked to a source now (three register reads, never
    /// waits, changes nothing). `det_svc` asks it when its stream ended no
    /// frame for a while: an unplugged source just stops ending frames
    /// (2026-12-16 review).
    pub fn signal_present() -> bool {
        Self::signal_locked().0
    }

    /// Return the detected input format.
    pub fn format(&self) -> HdmiInputFormat {
        self.format
    }
    /// Return the current state. `NoSignal` for a handle another handle's
    /// `init` superseded (2026-12-16, `INIT_GEN`): its lock and format are
    /// no longer what the registers hold, so its next use re-runs `init`.
    pub fn state(&self) -> HdmiRxState {
        if self.superseded() {
            return HdmiRxState::NoSignal;
        }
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
    /// A frame of another size than the locked format (the source changed
    /// mode) stops the DMA and reports no frame: the buffers were sized for
    /// the locked format (2026-12-16 review).
    ///
    /// 2026-12-16: false for a superseded handle (touches nothing), and the
    /// first `skip` frames after an enable are consumed here as in
    /// `wait_frame` (they come out zeroed). `det_svc` moved to the stream
    /// API the same day; no in-tree caller is left.
    pub fn poll_frame_done(&mut self) -> bool {
        if self.superseded() {
            self.state = HdmiRxState::NoSignal;
            return false;
        }
        let sts = rx_read(reg::DMA_STATUS1);
        if sts & DMA_STATUS_IDLE != 0 {
            rx_write(reg::DMA_CONFIG5, DMA_STATUS_IDLE);
            let s2 = rx_read(reg::DMA_STATUS2);
            if (s2 >> 16) & 0xFFFF != u32::from(self.format.width)
                || s2 & 0xFFFF != u32::from(self.format.height)
            {
                self.dma_disable();
                self.state = HdmiRxState::NoSignal;
                return false;
            }
            self.frames = self.frames.saturating_add(1);
            self.frames > self.skip
        } else {
            false
        }
    }
}

// ── EDID load, HPD, board diagnostics and RAM-only A/B switches ─────────────
//
// 2026-12-16 (board, image 154ed1ec, 5 Plus): a 1280x720 RGB source locked,
// the DMA wrote 600 whole frames with no FIFO/AXI error, and every frame was
// ALL ZERO (the 0xA5 ring fill overwritten). Either the source sent black
// or the receiver blanked the data before the DMA (the BSP's RGB mute colour
// is exactly 0x000000, rk_hdmirx.c:821-837). These pieces let one board run
// tell the cases apart: `camera hdmi regs` (read-only dump) and `camera hdmi
// mute|hdcp|tmds|hpd|edid|grf` (RAM-only switches, local console only,
// refused for agent origin; cli.rs). BOARD-UNVERIFIED.

/// DMA_STATUS14: EDID RAM read port (one byte per read while EDID_READ_EN;
/// mainline `hdmirx_write_edid_data` debug path, snps_hdmirx.c:574-585).
const DMA_STATUS14: usize = 0x4464;
/// GLOBAL_SWENABLE bits (BSP rk_hdmirx.h:82-91).
const SWEN_TMDS: u32 = 1 << 13;
const SWEN_HDCP: u32 = 1 << 10;
/// VIDEO_MUTE_VALUE_H / _L (BSP rk_hdmirx.h:191-192).
const VIDEO_MUTE_VALUE_H: usize = 0x0430;
const VIDEO_MUTE_VALUE_L: usize = 0x0434;
/// VO1_GRF_VO1_CON1 bit 8 HDCP1_P0_GPIO_IN_SEL, VO1_CON2 bit 10
/// HDCP1_GATING_EN: set by the BSP only (rk_hdmirx.c:4165-4169; bits in
/// rk_hdmirx.h:25-31), never by mainline.
const VO1_GRF_VO1_CON1: usize = 0x0004;
const GRF_HDCP1_P0_GPIO_IN_SEL: u32 = 1 << 8;
const GRF_HDCP1_GATING_EN: u32 = 1 << 10;

/// Write the EDID RAM (mainline `hdmirx_write_edid_data`); with `readback`
/// the RAM is read back through DMA_STATUS14 right after the write, as the
/// mainline debug path does. HPD must be low (the DDC port is the source's
/// otherwise).
///
/// 2026-12-16: both DMA_CONFIG11 writes are mainline's update-bits. The
/// port-off write used to be `rx_write(DMA_CONFIG11, 0)`, which also cleared
/// EDID_SLAVE_ADDR [6:0]: the EDID RAM then no longer answered at DDC 0x50,
/// the source could not read our EDID and fell back to a default mode -
/// fits the board detecting 1280x720 while our preferred mode is 1920x1080
/// (board 2026-12-16). Mainline clears only READ_EN/WRITE_EN.
/// BOARD-UNVERIFIED.
///
/// 2026-12-17: 256 bytes (base block + CTA extension) of profile `p`, as
/// mainline writes `blocks * 128` bytes once (snps_hdmirx.c:572-573; the BSP
/// writes the same 256 a second time, rk_hdmirx.c:1327-1329 - the RAM size
/// and the pointer wrap are undocumented [U]; if the read back comes out
/// shifted on the board, the BSP double write is the next thing to try).
/// The RAM is now ALWAYS read back after the write (mainline's debug path)
/// and the bytes that differ are kept in `EDID_READBACK_BAD`; `readback`
/// gets the bytes read. Records `EDID_WRITTEN`. Returns the mismatch count.
fn load_edid(p: EdidProfile, readback: Option<&mut [u8; 256]>) -> u32 {
    use core::sync::atomic::Ordering;
    let edid = edid_bytes(p);
    rx_write(
        reg::DMA_CONFIG11,
        dma_cfg11(rx_read(reg::DMA_CONFIG11), false, true),
    );
    for &b in edid.iter() {
        rx_write(reg::DMA_CONFIG10, u32::from(b));
    }
    rx_write(
        reg::DMA_CONFIG11,
        dma_cfg11(rx_read(reg::DMA_CONFIG11), true, false),
    );
    let mut got = [0u8; 256];
    for b in got.iter_mut() {
        *b = (rx_read(DMA_STATUS14) & 0xFF) as u8;
    }
    // MANDATORY: leaving EDID_*_EN set hijacks the register decode. The
    // slave address stays 0x50 (`dma_cfg11`, 2026-12-16 fix).
    rx_write(
        reg::DMA_CONFIG11,
        dma_cfg11(rx_read(reg::DMA_CONFIG11), false, false),
    );
    let bad = got.iter().zip(edid.iter()).filter(|(a, b)| a != b).count() as u32;
    EDID_READBACK_BAD.store(bad, Ordering::Release);
    EDID_WRITTEN.store(p as u8 + 1, Ordering::Release);
    if let Some(out) = readback {
        *out = got;
    }
    bad
}

/// DMA_CONFIG11 value for an EDID RAM access (2026-12-17, pure): READ_EN
/// [8] / WRITE_EN [7] as asked, EDID_SLAVE_ADDR [6:0] = 0x50 always (the
/// DDC address the EDID RAM answers at; clearing it was the 2026-12-16
/// broken-EDID defect), every bit above 8 kept from `rd`.
pub fn dma_cfg11(rd: u32, read: bool, write: bool) -> u32 {
    let mut v = (rd & !(EDID_READ_EN | EDID_WRITE_EN | EDID_SLAVE_ADDR_MASK)) | EDID_SLAVE_ADDR_50;
    if read {
        v |= EDID_READ_EN;
    }
    if write {
        v |= EDID_WRITE_EN;
    }
    v
}

/// HPD low toward the source (mainline `hdmirx_hpd_ctrl(false)`,
/// snps_hdmirx.c:539-553; no `hpd-is-active-low` in the 5 Plus DT).
///
/// Review 2026-12-17: POWERPROVIDED is cleared first, in the same write as
/// HPDLOW, as the BSP's plug-out does (POWERPROVIDED 0, then HPD low,
/// rk_hdmirx.c:3459-3461; mainline `hdmirx_plugout`, snps_hdmirx.c:664);
/// `hpd_high(pp)` sets it again (BSP plug-in, rk_hdmirx.c:3434-3438).
/// Until then every HPD window here kept it at 1, so a 4K60 attempt's
/// SCDC TMDS_Config (1/40, scrambling) could outlive the UHD60 -> UHD30
/// rewrite: the UHD30 EDID declares no SCDC, so the source never clears
/// it. That POWERPROVIDED 0 resets TMDS_Config is inferred
/// (`power_provided`) [U]; `phy_ratio_1_40` guards the PHY either way.
/// BOARD-UNVERIFIED.
fn hpd_low() {
    rx_update(
        reg::SCDC_CONFIG,
        SCDC_HPDLOW | SCDC_POWERPROVIDED,
        SCDC_HPDLOW,
    );
    rx_write(CORE_CONFIG, 0);
}

/// HPD high, with SCDC POWERPROVIDED set to `pp` (`power_provided`).
fn hpd_high(pp: bool) {
    rx_update(
        reg::SCDC_CONFIG,
        SCDC_HPDLOW | SCDC_POWERPROVIDED,
        if pp { SCDC_POWERPROVIDED } else { 0 },
    );
    rx_write(CORE_CONFIG, 1);
}

/// SCDC_CONFIG POWERPROVIDED from the source's +5 V (2026-12-17, pure):
/// set when the +5 V is present or the board names no detect pad, clear
/// when it is gone. The BSP sets it at plug-in and clears it at plug-out
/// (rk_hdmirx.c:3434-3435, 3459; mainline sets it at plug-in,
/// snps_hdmirx.c:2209). HDMI 2.0 resets the SCDC TMDS_Config (scrambling,
/// bit clock ratio) when +5 V goes away; the inference is that this bit
/// is how the IP learns of it, so a stale ratio 1/40 left by a 4K60 source
/// cannot survive a replug of a 1080p one [U: inferred from the name and
/// the BSP's use, not documented]. Until 2026-12-17 it was set once and
/// never cleared. BOARD-UNVERIFIED.
pub fn power_provided(v5: Option<bool>) -> bool {
    v5 != Some(false)
}

/// Write POWERPROVIDED alone (`power_provided`).
fn set_power_provided(v5: Option<bool>) {
    rx_update(
        reg::SCDC_CONFIG,
        SCDC_POWERPROVIDED,
        if power_provided(v5) {
            SCDC_POWERPROVIDED
        } else {
            0
        },
    );
}

#[inline]
fn grf_read(base: usize, offset: usize) -> u32 {
    unsafe { ((base + offset) as *const u32).read_volatile() }
}

/// Hiword-masked clear of `bits` (counterpart of `grf_hiword_write`).
#[inline]
fn grf_hiword_clear(base: usize, offset: usize, bits: u32) {
    unsafe {
        ((base + offset) as *mut u32).write_volatile(bits << 16);
    }
}

/// VIDEO_MUTE_VALUE_H / _L for an RGB mute colour 0xRRGGBB. Layout from
/// the BSP's comment (rk_hdmirx.c:821-827): RGB R = bits [47:40] (H 15:8),
/// G = [31:24] (L 31:24), B = [15:8] (L 15:8). Unverified on our IP.
pub fn mute_regs_from_rgb(rgb: u32) -> (u32, u32) {
    let (r, g, b) = ((rgb >> 16) & 0xFF, (rgb >> 8) & 0xFF, rgb & 0xFF);
    (r << 8, (g << 24) | (b << 8))
}

/// Inverse of `mute_regs_from_rgb` (display of the registers).
pub fn mute_rgb_from_regs(h: u32, l: u32) -> u32 {
    (((h >> 8) & 0xFF) << 16) | (((l >> 24) & 0xFF) << 8) | ((l >> 8) & 0xFF)
}

/// `RRGGBB`, `#RRGGBB` or `0xRRGGBB` (exactly six hex digits) -> 0xRRGGBB.
pub fn parse_rgb_hex(s: &[u8]) -> Option<u32> {
    let s = s
        .strip_prefix(b"#")
        .or_else(|| s.strip_prefix(b"0x"))
        .or_else(|| s.strip_prefix(b"0X"))
        .unwrap_or(s);
    if s.len() != 6 {
        return None;
    }
    let mut v = 0u32;
    for &c in s {
        let d = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => return None,
        };
        v = (v << 4) | u32::from(d);
    }
    Some(v)
}

/// DEFRAMER_STATUS OPMODE [6:4]: 0 = DVI, anything else HDMI (mainline
/// snps_hdmirx.h:145-146, BSP `is_dvi_mode` rk_hdmirx.c:1095-1096).
pub fn deframer_is_dvi(deframer_status: u32) -> bool {
    (deframer_status >> 4) & 0x7 == 0
}

/// What a whole captured frame holds (`camera hdmi regs`). Only the active
/// bytes of each row are looked at (`w * bpp` of every `pitch`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameScan {
    /// Active bytes looked at.
    pub bytes: u64,
    /// Bytes that are not zero.
    pub nonzero: u64,
    /// Bytes equal to the ring fill (never written by the DMA).
    pub mark: u64,
    /// Largest byte.
    pub max: u8,
    /// Offset (in the buffer, pitch included) of the first non-zero byte.
    pub first_nonzero: Option<usize>,
    /// Largest byte per channel (byte index within the pixel, store order).
    pub ch_max: [u8; 4],
}

/// Scan every active byte of a frame. `bpp` 1..=4; a frame shorter than
/// `pitch * h` is scanned as far as it goes.
pub fn scan_frame(
    frame: &[u8],
    pitch: usize,
    w: usize,
    h: usize,
    bpp: usize,
    mark: u8,
) -> FrameScan {
    let mut s = FrameScan::default();
    let bpp = bpp.clamp(1, 4);
    let row_bytes = (w * bpp).min(pitch);
    for y in 0..h {
        let start = y * pitch;
        if start >= frame.len() {
            break;
        }
        let row = &frame[start..(start + row_bytes).min(frame.len())];
        for (i, &b) in row.iter().enumerate() {
            s.bytes += 1;
            if b == mark {
                s.mark += 1;
            }
            if b != 0 {
                s.nonzero += 1;
                if s.first_nonzero.is_none() {
                    s.first_nonzero = Some(start + i);
                }
                s.max = s.max.max(b);
                let c = &mut s.ch_max[i % bpp];
                *c = (*c).max(b);
            }
        }
    }
    s
}

/// RAM-only A/B overrides (2026-12-16), re-applied by every `init`
/// (`apply_overrides`). Never saved: a reboot clears them all.
/// MUTE: bit 63 = active, bits 47:32 = VIDEO_MUTE_VALUE_H, 31:0 = _L.
static MUTE_OVR: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// The mute registers as they were before the first `mute` (bit 63 = saved).
static MUTE_ORIG: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// 0 = leave at reset, 1 = on, 2 = off.
static HDCP_OVR: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
static TMDS_OVR: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
/// 0 = leave (mainline), 1 = BSP bits set, 2 = BSP bits cleared.
static GRF_OVR: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
/// The RGB888 store holds B,G,R in memory (mainline V4L2_PIX_FMT_BGR24).
/// Board 2026-12-17: a 96x54 thumbnail of a Golden Gate wallpaper looked
/// right only read as B,G,R, and RB_SWAP set or clear left the bytes
/// unchanged. Every reader of the ring converts: the camera copy swaps to
/// R,G,B (`camera::read_rk3588_hdmi_frame`), detection copies B,G,R into
/// its B,G,R,X slots (`det_svc`). Board-verified the same day (e1b148ec on
/// the 5 Plus, 4K60 source: colours correct on screen via `camera stream`).
pub const RGB888_STORE_IS_BGR: bool = true;

/// DMA_CONFIG6 RB_SWAP: 0 = mainline (set), 1 = set, 2 = clear.
static RBSWAP_OVR: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

fn apply_overrides() {
    use core::sync::atomic::Ordering;
    let m = MUTE_OVR.load(Ordering::Acquire);
    if m & (1 << 63) != 0 {
        rx_write(VIDEO_MUTE_VALUE_H, ((m >> 32) & 0xFFFF) as u32);
        rx_write(VIDEO_MUTE_VALUE_L, m as u32);
    }
    match HDCP_OVR.load(Ordering::Acquire) {
        1 => rx_update(reg::GLOBAL_SWENABLE, SWEN_HDCP, SWEN_HDCP),
        2 => rx_update(reg::GLOBAL_SWENABLE, SWEN_HDCP, 0),
        _ => {}
    }
    match TMDS_OVR.load(Ordering::Acquire) {
        1 => rx_update(reg::GLOBAL_SWENABLE, SWEN_TMDS, SWEN_TMDS),
        2 => rx_update(reg::GLOBAL_SWENABLE, SWEN_TMDS, 0),
        _ => {}
    }
    apply_grf_override();
}

/// The `grf` part of `apply_overrides` alone (`ab_grf`).
fn apply_grf_override() {
    use core::sync::atomic::Ordering;
    match GRF_OVR.load(Ordering::Acquire) {
        1 => {
            grf_hiword_write(VO1_GRF_BASE, VO1_GRF_VO1_CON2, GRF_HDCP1_GATING_EN);
            grf_hiword_write(VO1_GRF_BASE, VO1_GRF_VO1_CON1, GRF_HDCP1_P0_GPIO_IN_SEL);
        }
        2 => {
            grf_hiword_clear(VO1_GRF_BASE, VO1_GRF_VO1_CON2, GRF_HDCP1_GATING_EN);
            grf_hiword_clear(VO1_GRF_BASE, VO1_GRF_VO1_CON1, GRF_HDCP1_P0_GPIO_IN_SEL);
        }
        _ => {}
    }
}

/// Stop the DMA and supersede every handle (`INIT_GEN`), so the next user
/// (camera read, detection, hotplug) runs `init` again from the new state.
fn force_reinit() {
    rx_update(reg::DMA_CONFIG6, DMA_CFG6_DMA_EN, 0);
    INIT_GEN.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
}

/// Outcome of one A/B switch: the register word(s) before and after, and
/// whether it acted on the registers now (false = no sink yet: stored, the
/// first `init` applies it).
#[derive(Clone, Copy, Debug)]
pub struct AbResult {
    pub before: (u32, u32),
    pub after: (u32, u32),
    pub now: bool,
}

/// Why a switch did nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbRefusal {
    /// No receiver on this board / the block does not answer.
    NoReceiver,
    /// The sink (EDID + HPD) was never set up: run `camera hdmi` first.
    NoSink,
}

/// `Ok(sink set up)`; refused without a receiver (the S-die boards: every
/// write below is gated on the same probe as `init`).
fn ab_ready() -> Result<bool, AbRefusal> {
    if !HdmiRx::new().probe() {
        return Err(AbRefusal::NoReceiver);
    }
    Ok(SINK_READY.load(core::sync::atomic::Ordering::Acquire))
}

/// `camera hdmi mute <RRGGBB>|reset`: the colour the receiver outputs while
/// it mutes video. With FF00FF: magenta frames = the receiver mutes (class
/// B); still 000000 = zero data reaches the video stage or the source sends
/// black. `None` = back to the value before the first override. Before =
/// after = (VIDEO_MUTE_VALUE_H, _L).
///
/// Before the sink exists (`now` false) only the override is stored, as
/// `hdcp`/`tmds` do (review 2026-12-16): the controller has not had its
/// first-init reset pulse yet, so a write here would be lost anyway, and
/// the "original" value is taken only from a set-up receiver.
pub fn ab_mute(rgb: Option<u32>) -> Result<AbResult, AbRefusal> {
    use core::sync::atomic::Ordering;
    let now = ab_ready()?;
    let before = (rx_read(VIDEO_MUTE_VALUE_H), rx_read(VIDEO_MUTE_VALUE_L));
    if now && MUTE_ORIG.load(Ordering::Acquire) & (1 << 63) == 0 {
        MUTE_ORIG.store(
            (1 << 63) | (u64::from(before.0 & 0xFFFF) << 32) | u64::from(before.1),
            Ordering::Release,
        );
    }
    let v = match rgb {
        Some(c) => {
            let (h, l) = mute_regs_from_rgb(c);
            let v = (1u64 << 63) | (u64::from(h) << 32) | u64::from(l);
            MUTE_OVR.store(v, Ordering::Release);
            v
        }
        None => {
            MUTE_OVR.store(0, Ordering::Release);
            MUTE_ORIG.load(Ordering::Acquire)
        }
    };
    // `v` bit 63 clear = `reset` with no value ever saved: nothing to put
    // back (the registers still hold what the receiver set itself).
    if now && v & (1 << 63) != 0 {
        rx_write(VIDEO_MUTE_VALUE_H, ((v >> 32) & 0xFFFF) as u32);
        rx_write(VIDEO_MUTE_VALUE_L, v as u32);
        force_reinit();
    }
    Ok(AbResult {
        before,
        after: (rx_read(VIDEO_MUTE_VALUE_H), rx_read(VIDEO_MUTE_VALUE_L)),
        now,
    })
}

/// `camera hdmi hdcp on|off`: GLOBAL_SWENABLE bit 10 in the BSP's order
/// (`enable_store`, rk_hdmirx_hdcp.c:225-243): DMA off, HPD low, the bit,
/// 300 ms, HPD high, re-init. Off = the source sees no HDCP receiver and
/// cannot encrypt; on = the reset value (with no keys loaded here, an
/// HDCP-mandatory source shows black). Before the sink exists only the
/// override is stored. Before/after = (GLOBAL_SWENABLE, 0).
pub fn ab_hdcp(on: bool) -> Result<AbResult, AbRefusal> {
    use core::sync::atomic::Ordering;
    let now = ab_ready()?;
    HDCP_OVR.store(if on { 1 } else { 2 }, Ordering::Release);
    let b = rx_read(reg::GLOBAL_SWENABLE);
    if now {
        rx_update(reg::DMA_CONFIG6, DMA_CFG6_DMA_EN, 0);
        hpd_low();
        rx_update(
            reg::GLOBAL_SWENABLE,
            SWEN_HDCP,
            if on { SWEN_HDCP } else { 0 },
        );
        spin_ms(300);
        hpd_high(power_provided(HdmiRx::source_5v()));
        force_reinit();
    }
    Ok(AbResult {
        before: (b, 0),
        after: (rx_read(reg::GLOBAL_SWENABLE), 0),
        now,
    })
}

/// `camera hdmi rbswap on|off|reset`: DMA_CONFIG6 RB_SWAP (red/blue byte
/// order of the stored frames). The DMA is stopped and every handle
/// superseded, so the next camera read re-inits and programs it; `after`
/// therefore still shows the old word. Before/after = (DMA_CONFIG6, 0).
pub fn ab_rbswap(on: Option<bool>) -> Result<AbResult, AbRefusal> {
    use core::sync::atomic::Ordering;
    let now = ab_ready()?;
    RBSWAP_OVR.store(
        match on {
            Some(true) => 1,
            Some(false) => 2,
            None => 0,
        },
        Ordering::Release,
    );
    let b = rx_read(reg::DMA_CONFIG6);
    if now {
        force_reinit();
    }
    Ok(AbResult {
        before: (b, 0),
        after: (rx_read(reg::DMA_CONFIG6), 0),
        now,
    })
}

/// `camera hdmi tmds on|off`: GLOBAL_SWENABLE bit 13, which only the
/// 154ed1ec whole-register write ever set (neither mainline nor the BSP
/// writes it). Diagnostic: `on` recreates that image's state.
pub fn ab_tmds(on: bool) -> Result<AbResult, AbRefusal> {
    use core::sync::atomic::Ordering;
    let now = ab_ready()?;
    TMDS_OVR.store(if on { 1 } else { 2 }, Ordering::Release);
    let b = rx_read(reg::GLOBAL_SWENABLE);
    if now {
        rx_update(
            reg::GLOBAL_SWENABLE,
            SWEN_TMDS,
            if on { SWEN_TMDS } else { 0 },
        );
        force_reinit();
    }
    Ok(AbResult {
        before: (b, 0),
        after: (rx_read(reg::GLOBAL_SWENABLE), 0),
        now,
    })
}

/// `camera hdmi grf bsp|ml`: the two BSP-only VO1_GRF bits (CON2 bit 10,
/// CON1 bit 8). `ml` clears them (mainline never sets them).
/// Before/after = (VO1_CON1, VO1_CON2).
pub fn ab_grf(bsp: bool) -> Result<AbResult, AbRefusal> {
    use core::sync::atomic::Ordering;
    let now = ab_ready()?;
    GRF_OVR.store(if bsp { 1 } else { 2 }, Ordering::Release);
    let before = (
        grf_read(VO1_GRF_BASE, VO1_GRF_VO1_CON1),
        grf_read(VO1_GRF_BASE, VO1_GRF_VO1_CON2),
    );
    // Before the sink exists only the override is stored (review
    // 2026-12-16): the first `init` applies it after its reset pulse, and
    // `apply_overrides` here would also have written the stored mute /
    // GLOBAL_SWENABLE overrides into a receiver nobody has set up. Once set
    // up, only the GRF bits are written (the others are already applied).
    if now {
        apply_grf_override();
        force_reinit();
    }
    Ok(AbResult {
        before,
        after: (
            grf_read(VO1_GRF_BASE, VO1_GRF_VO1_CON1),
            grf_read(VO1_GRF_BASE, VO1_GRF_VO1_CON2),
        ),
        now,
    })
}

/// `camera hdmi hpd` (no readback) / `camera hdmi edid` (readback): a
/// 300 ms HPD-low window so the source reads the EDID again (the sink is
/// set up once per boot, `SINK_READY`, so there was no way to present it
/// again without a reboot); `edid` also rewrites the EDID RAM inside the
/// window and reads it back (mainline debug path). An all-zero readback of
/// our non-zero EDID = the EDID RAM does not hold data. Before/after =
/// (SCDC_CONFIG, DMA_CONFIG11).
///
/// 2026-12-17: the EDID is 256 bytes of the active profile (`edid_profile`)
/// and `edid` takes an optional profile (`ab_edid`).
pub fn ab_hpd(readback: Option<&mut [u8; 256]>) -> Result<AbResult, AbRefusal> {
    if !ab_ready()? {
        return Err(AbRefusal::NoSink);
    }
    let before = (rx_read(reg::SCDC_CONFIG), rx_read(reg::DMA_CONFIG11));
    rx_update(reg::DMA_CONFIG6, DMA_CFG6_DMA_EN, 0);
    hpd_low();
    if let Some(buf) = readback {
        load_edid(edid_profile(), Some(buf));
    }
    spin_ms(300);
    hpd_high(power_provided(HdmiRx::source_5v()));
    spin_ms(50);
    force_reinit();
    Ok(AbResult {
        before,
        after: (rx_read(reg::SCDC_CONFIG), rx_read(reg::DMA_CONFIG11)),
        now: true,
    })
}

/// `camera hdmi edid [uhd60|uhd30]` (2026-12-17): with a profile, make it
/// the one the receiver presents (RAM only; the failure ladder's count is
/// reset, so `uhd60` after an automatic fallback tries 4K60 again), then -
/// once the sink exists - rewrite the EDID RAM in an HPD-low window and
/// read it back (`ab_hpd`). Before the sink exists the profile is only
/// stored (`now` false): the first `camera hdmi` writes it. Without a
/// profile: rewrite + read back the current one, as before.
pub fn ab_edid(
    profile: Option<EdidProfile>,
    readback: &mut [u8; 256],
) -> Result<AbResult, AbRefusal> {
    use core::sync::atomic::Ordering;
    let ready = ab_ready()?;
    if let Some(p) = profile {
        EDID_PROFILE.store(p as u8, Ordering::Release);
        SCRAMBLED_FAILS.store(0, Ordering::Release);
        if !ready {
            let v = (rx_read(reg::SCDC_CONFIG), rx_read(reg::DMA_CONFIG11));
            return Ok(AbResult {
                before: v,
                after: v,
                now: false,
            });
        }
    }
    ab_hpd(Some(readback))
}

/// Hotplug poller, while nobody holds the receiver (2026-12-17): copy the
/// source's SCDC TMDS bit clock ratio to the PHY when they differ, so a
/// 4K60 source plugged in after boot finds the PHY's CDR at the 1/40 ratio
/// and the poller's lock bit can rise (mainline does this copy from the
/// SCDC change IRQ, snps_hdmirx.c:1911-1922; nothing did it between inits
/// here). Two reads per call, a write only on a difference. Only after the
/// sink was set up (the PHY is powered then). True = copied.
/// BOARD-UNVERIFIED.
pub fn ratio_follow() -> bool {
    if !SINK_READY.load(core::sync::atomic::Ordering::Acquire) {
        return false;
    }
    if !ratio_mismatch_bits(
        rx_read(reg::SCDC_REGBANK_STATUS1),
        rx_read(reg::PHY_CONFIG),
        presented_profile(),
    ) {
        return false;
    }
    HdmiRx::new().tmds_clk_ratio_config();
    true
}

/// One read of the source's +5 V detect pad (review 2026-12-17), for the
/// hotplug poller, which debounces it over its own ticks instead of the
/// 10 ms `source_5v` sample. None = the board names no detect pad.
#[cfg(target_os = "none")]
pub fn source_5v_now() -> Option<bool> {
    use crate::drivers::gpio_rk3588::{read_pin, GpioPin};
    let g = crate::boards::current().hdmi_rx?.det_5v?;
    Some(read_pin(GpioPin::new(g.bank, g.pin)) == g.physical(true))
}

/// Boot only (2026-12-27, owner: "it should move fast"): the board has a
/// +5 V detect pad and it says no source is plugged in. Then the boot
/// preview is skipped: a full `init` (EDID + HPD window, PHY, 300 ms lock
/// wait) can only end in NO LOCK. The hotplug poller arms the receiver at
/// the idle prompt (`arm_once`), so a later plug-in is still found, as is a
/// source this pad misses. Muxes the pads first: `configure_pins` has not
/// run yet. BOARD-UNVERIFIED.
#[cfg(target_os = "none")]
pub fn boot_source_absent() -> bool {
    let Some(rx) = crate::boards::current().hdmi_rx else {
        return false;
    };
    let _ = crate::drivers::cru_rk3588::apply_pads(rx.pads);
    HdmiRx::source_5v() == Some(false)
}
#[cfg(not(target_os = "none"))]
pub fn boot_source_absent() -> bool {
    false
}

/// The poller's debounced +5 V edge (review 2026-12-17): POWERPROVIDED
/// follows it between inits, as mainline's 5 V IRQ -> plug-in / plug-out
/// does (snps_hdmirx.c:2209, 2217-2235, 664). Before, only `init` and the
/// HPD windows wrote it, so a source plugged in after boot found it at 0
/// (left so by the boot `init` with nothing plugged) until the next 20 s
/// retry - and by the inference in `power_provided`, its SCDC ratio write
/// was lost meanwhile. A +5 V that went away also re-allows the ladder's
/// one HPD pulse (`HPD_PULSED`). Only once the sink is set up. Call only
/// with a receiver (`HdmiRx::probe`) and nobody holding it.
/// BOARD-UNVERIFIED.
pub fn follow_5v(present: bool) {
    use core::sync::atomic::Ordering;
    if !SINK_READY.load(Ordering::Acquire) {
        return;
    }
    set_power_provided(Some(present));
    if !present {
        HPD_PULSED.store(false, Ordering::Release);
    }
}

/// One status line about the EDID and the TMDS link (2026-12-17):
/// `camera hdmi regs`, `camera hdmi edid status` and the capture status.
/// Reads registers: call only with a receiver (`HdmiRx::probe`).
#[cfg(target_os = "none")]
pub fn link_status_line() -> alloc::string::String {
    let p = edid_profile();
    let e = edid_bytes(p);
    let dtd1 = edid_dtd(&e[54..72]);
    let (written, bad) = edid_written();
    let (fails, relocks, downgrades) = link_counters();
    let s1 = rx_read(reg::SCDC_REGBANK_STATUS1);
    alloc::format!(
        "hdmi-rx edid={} (preferred {}x{} {} MHz, max tmds {} MHz) written={} readback_mismatch={} | ratio scdc={} phy={} scramble(b0?)={} scdc_st3=0x{:x} ced=0x{:x},0x{:x} | scrambled_fails={} ratio_relocks={} auto_downgrades={} (RAM only)",
        p.name(),
        dtd1.map_or(0, |d| d.width),
        dtd1.map_or(0, |d| d.height),
        dtd1.map_or(0, |d| d.pclk_10khz / 100),
        cta_max_tmds_mhz(&e[128..]),
        written.map_or("none", |w| w.name()),
        bad.map_or(alloc::string::String::from("-"), |b| alloc::format!("{b}")),
        u32::from(s1 & SCDC_TMDSBITCLKRATIO != 0),
        u32::from(rx_read(reg::PHY_CONFIG) & PHY_TMDS_CLOCK_RATIO != 0),
        s1 & 1,
        rx_read(reg::SCDC_REGBANK_STATUS3),
        rx_read(reg::SCDC_CED_CH01),
        rx_read(reg::SCDC_CED_CH2),
        fails,
        relocks,
        downgrades,
    )
}

/// The overrides in force: (mute colour, hdcp, tmds, grf) with 0 = reset,
/// 1 = on/bsp, 2 = off/ml.
pub fn ab_state() -> (Option<u32>, u8, u8, u8) {
    use core::sync::atomic::Ordering;
    let m = MUTE_OVR.load(Ordering::Acquire);
    let mute =
        (m & (1 << 63) != 0).then(|| mute_rgb_from_regs(((m >> 32) & 0xFFFF) as u32, m as u32));
    (
        mute,
        HDCP_OVR.load(Ordering::Acquire),
        TMDS_OVR.load(Ordering::Acquire),
        GRF_OVR.load(Ordering::Acquire),
    )
}

/// Read `*_INT_STATUS` registers that read through their mask (this IP, see
/// `phy_reg_write`): mask all-ones, clear, wait 100 ms, read, restore the
/// mask. `init` masks everything, so a plain read means nothing. The GIC
/// lines are never enabled, so unmasking delivers nothing. `statuses` =
/// STATUS offsets; MASK_N = +4, CLEAR = +8 (BSP rk_hdmirx.h:450-471).
#[cfg(target_os = "none")]
fn int_status_unmasked(statuses: &[usize; 3]) -> [u32; 3] {
    let mut saved = [0u32; 3];
    for (i, &s) in statuses.iter().enumerate() {
        saved[i] = rx_read(s + 4);
        rx_write(s + 4, 0xFFFF_FFFF);
        rx_write(s + 8, 0xFFFF_FFFF);
    }
    spin_ms(100);
    let mut out = [0u32; 3];
    for (i, &s) in statuses.iter().enumerate() {
        out[i] = rx_read(s);
        rx_write(s + 4, saved[i]);
        rx_write(s + 8, 0xFFFF_FFFF);
    }
    out
}

/// `camera hdmi regs` (2026-12-16): one read-only dump of everything that
/// can tell a muted receiver from a black source, plus clocks/resets/GRF.
/// Reads only, apart from the interrupt-mask dance of
/// `int_status_unmasked` (mask registers, restored; ~100 ms). Safe while
/// streaming. DMA_STATUS14 (the EDID read port) is NOT read here.
/// Returns false (one line printed) when there is no receiver.
#[cfg(target_os = "none")]
pub fn dump_regs(uart: &mut crate::drivers::uart::Uart) -> bool {
    use alloc::format;
    if !HdmiRx::new().probe() {
        uart.write_line("hdmirx regs: no receiver on this board (or it does not answer)");
        return false;
    }
    fn line(uart: &mut crate::drivers::uart::Uart, name: &str, v: u32) {
        uart.write_line(&format!("  {name} = 0x{v:08x}"));
    }
    uart.write_line(
        "hdmirx regs (controller 0xFDEE0000; mainline snps_hdmirx.h / BSP rk_hdmirx.h):",
    );
    const CTRL: [(&str, usize); 30] = [
        (
            "0x024 global_swenable (reset 0x00211f01; b13 tmds b10 hdcp b9 audio)",
            0x024,
        ),
        ("0x028 global_timer_ref_base", 0x028),
        ("0x050 core_config (hpd pad)", 0x050),
        ("0x060 cmu_config0", 0x060),
        ("0x07c cmu_status (b4 qpclk locked)", 0x07c),
        (
            "0x084 cmu_tmdsqpclk_freq (720p60 ~18562 if ref = 428.57 MHz)",
            0x084,
        ),
        ("0x0c0 phy_config", 0x0c0),
        ("0x0c8 phy_status", 0x0c8),
        ("0x0e0 phycreg_config0", 0x0e0),
        ("0x150 mainunit_status", 0x150),
        ("0x164 i2c_slave_config1", 0x164),
        ("0x210 descrand_en_control", 0x210),
        ("0x234 descrand_sync_seq_status", 0x234),
        ("0x270 deframer_config0", 0x270),
        ("0x27c deframer_status (6:4 opmode, 0 = DVI)", 0x27c),
        ("0x290 hdcp14_config", 0x290),
        (
            "0x2b8 hdcp14_status (1:0 auth state, b8 authenticated)",
            0x2b8,
        ),
        (
            "0x2f0 hdcp2_config (b12 connected b2 ovr_value b1 ovr_en)",
            0x2f0,
        ),
        ("0x2f4 hdcp2_status (b0 decrypting)", 0x2f4),
        ("0x304 hdcp2_esm_p0_gpio_out (b2 auth)", 0x304),
        ("0x420 video_config0", 0x420),
        ("0x424 video_config1", 0x424),
        ("0x42c video_config2 (19:16 pol ovr, 6:4/0 fmt ovr)", 0x42c),
        ("0x430 video_mute_value_h (R 15:8)", 0x430),
        ("0x434 video_mute_value_l (G 31:24, B 15:8)", 0x434),
        ("0x488 audio_proc_config2", 0x488),
        ("0x580 scdc_config (b1 hpdlow b0 powerprovided)", 0x580),
        ("0x58c scdc_regbank_status1", 0x58c),
        (
            "0x594 scdc_regbank_status3 (b0 clk b1-3 ch0-2 locked)",
            0x594,
        ),
        ("0x5c0 scdc_regbank_config0", 0x5c0),
    ];
    for (n, o) in CTRL {
        line(uart, n, rx_read(o));
    }
    // Character error counters (BSP rk_hdmirx.c:4710-4717): a count is
    // valid only with its bit 15 / 31 set.
    let e0 = rx_read(0x598);
    let e1 = rx_read(0x59c);
    let err = |v: u32, valid: u32, sh: u32| {
        if v & valid != 0 {
            format!("{}", (v >> sh) & 0x7FFF)
        } else {
            alloc::string::String::from("-")
        }
    };
    uart.write_line(&format!(
        "  0x598/0x59c char errors: ch0={} ch1={} ch2={} (raw 0x{e0:08x} 0x{e1:08x})",
        err(e0, 0x8000, 0),
        err(e0, 0x8000_0000, 16),
        err(e1, 0x8000, 0)
    ));
    uart.write_line(if deframer_is_dvi(rx_read(0x27c)) {
        "  mode: DVI (no packets: no AVI infoframe, no GCP/AVMUTE)"
    } else {
        "  mode: HDMI"
    });
    for (n, o) in [
        ("0x760 ced_config", 0x760usize),
        ("0x764 ced_status", 0x764),
        ("0x1560 vmon_control", 0x1560),
        ("0x1564 vmon_control2", 0x1564),
    ] {
        line(uart, n, rx_read(o));
    }
    for i in 0..7usize {
        let o = 0x1580 + i * 4;
        line(uart, &format!("0x{o:04x} vmon_status{}", i + 1), rx_read(o));
    }
    // AVI infoframe: PH2_1 first, the read latches the snapshot (BSP
    // rk_hdmirx.c:848-854). Meaningful in HDMI mode only.
    let ph = rx_read(0x1200);
    let pb0 = rx_read(0x1204);
    let pb4 = rx_read(0x1208);
    uart.write_line(&format!(
        "  avi infoframe: ph2_1=0x{ph:08x} pb3_0=0x{pb0:08x} pb7_4=0x{pb4:08x}"
    ));
    for i in 0..11usize {
        let o = 0x4400 + i * 4;
        line(uart, &format!("0x{o:04x} dma_config{}", i + 1), rx_read(o));
    }
    // DMA_STATUS1..13 (14 = EDID read port, not read).
    for i in 0..13usize {
        let o = 0x4430 + i * 4;
        line(uart, &format!("0x{o:04x} dma_status{}", i + 1), rx_read(o));
    }
    let st = int_status_unmasked(&[0x50d0, 0x50e0, 0x50a0]);
    uart.write_line(&format!(
        "  over 100 ms, unmasked: hdcp_int=0x{:08x} (b6 = BSP 'hdcp active') hdcp_1_int=0x{:08x} pkt_2_int=0x{:08x} (b11 avi received)",
        st[0], st[1], st[2]
    ));
    uart.write_line("hdmirx regs (outside the controller):");
    line(
        uart,
        "vo1_grf con1 0xfd5a8004 (b8 bsp hdcp1_p0_gpio_in_sel)",
        grf_read(VO1_GRF_BASE, VO1_GRF_VO1_CON1),
    );
    line(
        uart,
        "vo1_grf con2 0xfd5a8008 (b10 bsp hdcp1_gating, b2/b1 ddc route)",
        grf_read(VO1_GRF_BASE, VO1_GRF_VO1_CON2),
    );
    line(
        uart,
        "sys_grf soc_status1 0xfd58c384 (b10 phy sram init done)",
        grf_read(SYS_GRF_BASE, SYS_GRF_SOC_STATUS1),
    );
    for (n, v) in crate::drivers::cru_rk3588::hdmi_rx_clock_regs() {
        line(uart, n, v);
    }
    // PD_VO1 LOGIC as `power_on_pd_vo1` reads it; the domain MEMORY status
    // is not read (its PMU offsets are unverified here).
    line(
        uart,
        "pmu 0x290 (b18 = pd_vo1 on, as power_on_pd_vo1 reads it)",
        crate::drivers::cru_rk3588::pd_vo1_repair_status(),
    );
    let (mute, hdcp, tmds, grf) = ab_state();
    let rbswap = RBSWAP_OVR.load(core::sync::atomic::Ordering::Acquire);
    let tri = |v: u8, on: &'static str, off: &'static str| match v {
        1 => on,
        2 => off,
        _ => "reset",
    };
    uart.write_line(&format!(
        "hdmirx a/b (RAM only): mute={} hdcp={} tmds={} grf={} rbswap={} sink_ready={} init_gen={}",
        mute.map_or(alloc::string::String::from("reset"), |c| format!("{c:06x}")),
        tri(hdcp, "on", "off"),
        tri(tmds, "on", "off"),
        tri(grf, "bsp", "ml"),
        tri(rbswap, "on", "off"),
        SINK_READY.load(core::sync::atomic::Ordering::Acquire),
        INIT_GEN.load(core::sync::atomic::Ordering::Acquire),
    ));
    // EDID profile + TMDS link (2026-12-17).
    uart.write_line(&link_status_line());
    true
}
