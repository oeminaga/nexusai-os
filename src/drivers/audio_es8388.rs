/// Audio driver — RK3588 I2S1 controller + ES8388 codec (Orange Pi 5B)
///
/// The Orange Pi 5B routes its 3.5 mm headphone jack through an **ES8388**
/// codec, not the ES8316 used on the Orange Pi 5 Ultra. The differences below
/// are all taken from the board device tree
/// (.state/tmp/rk3588s-orangepi-5b.dts) cross-checked against the mainline
/// rk3588-base.dtsi:
///
///   * Codec:   compatible "everest,es8388", I2C addr **0x10**  (dts 3611/3612)
///   * Bus:     i2c@fec80000 = **I2C6**                          (dts 3597)
///   * I2S:     i2s@fe480000 = I2S1 (base already correct)       (dts 2417)
///   * Clocking: the sound card's `bitclock-master`/`frame-master` point at
///     the CODEC node (dts 7164/7166) → the **ES8388 is the I2S master** and
///     our I2S1 controller must run as **slave**. MCLK 12.288 MHz is fed to
///     the codec from I2S1's MCLKOUT (codec `assigned-clock-rates = 0xbb8000`,
///     dts 3620). See `cru_audio_rk3588::enable_i2s1_mclkout`.
///   * Route:   `rockchip,i2s-tx-route = <3 2 1 0>` (dts 2432) — the codec is
///     wired to **SDO3**, so I2S1's TX path must be routed 3→2→1→0.
///
/// The audio path is:
///
///   CPU → I2S1 controller (`0xFE48_0000`, slave) → ES8388 (I2C6 @ 0x10) → jack
///                     └── MCLKOUT 12.288 MHz ──────────┘
///
/// Public surface mirrors `audio_es8316` so the `audio_out` facade can select
/// between the two at compile time.
///
/// Source: Rockchip RK3588 TRM §12 — I2S/TDM Controller
///         Everest Semiconductor ES8388 Datasheet
///         Linux sound/soc/codecs/es8328.c (ES8388 shares the ES8328 map)
use crate::kernel::memory;

pub const ENABLED: bool = memory::ENABLE_AUDIO;

/// Maximum sample rate (Hz).
pub const MAX_SAMPLE_RATE: u32 = 96_000;
/// Default sample rate (Hz).
pub const DEFAULT_SAMPLE_RATE: u32 = 48_000;
/// Maximum channels (stereo).
pub const MAX_CHANNELS: u8 = 2;

// ---------------------------------------------------------------------------
// I2S/TDM controller registers (offset from I2S base)
// Source: Rockchip RK3588 TRM §12.4 — I2S register map.
// ---------------------------------------------------------------------------
mod i2s_reg {
    pub const TXCR: usize = 0x0000;
    pub const RXCR: usize = 0x0004;
    pub const CKR: usize = 0x0008;
    pub const TXFIFOLR: usize = 0x000C;
    pub const INTCR: usize = 0x0010;
    pub const XFER: usize = 0x001C;
    pub const CLR: usize = 0x0020;
    pub const TXDR: usize = 0x0024;
    pub const RXDR: usize = 0x0028;
    pub const RXFIFOLR: usize = 0x002C;
    pub const CLKDIV: usize = 0x0038;
}

// XFER register bits
const XFER_TXS: u32 = 1 << 0; // TX start
const XFER_RXS: u32 = 1 << 1; // RX start

// CLR register bits
const CLR_TXC: u32 = 1 << 0; // Clear TX FIFO
const CLR_RXC: u32 = 1 << 1; // Clear RX FIFO

// TXCR / RXCR bits
const CR_VDW_16BIT: u32 = 0x0F; // Valid Data Width: 16-bit
const CR_VDW_24BIT: u32 = 0x17; // Valid Data Width: 24-bit
const CR_CSR_2CH: u32 = 0 << 15; // Channel Select: 2 channels

// CKR bits — the ES8388 is the bit/frame clock master, so I2S1 is SLAVE.
const CKR_MSS_SLAVE: u32 = 1 << 27; // Slave mode (external BCLK/LRCK)
const CKR_CKP_NORMAL: u32 = 0 << 26; // Clock polarity: normal
/// `rockchip,trcm-sync-tx-only` (DTS 2428): RX runs on the TX LRCK/BCLK.
/// rockchip_i2s_tdm.c: I2S_CKR_TRCM_TXONLY = 1 << 28.
const CKR_TRCM_TXONLY: u32 = 1 << 28;

/// RX path routing for `rockchip,i2s-rx-route = <1 3 2 0>` (DTS 2433).
/// rockchip_i2s_tdm.c: I2S_RXCR_PATH(x, v) = v << (17 + 2x).  Same
/// best-effort confidence as the TX route above; `audio rec-probe` style
/// board checks (RX FIFO level rising, non-zero RMS) falsify it.
const I2S_RXCR_PATH_SHIFT: u32 = 17;
const RXCR_RX_ROUTE: u32 = {
    let route = [1u32, 3, 2, 0];
    (route[0] << I2S_RXCR_PATH_SHIFT)
        | (route[1] << (I2S_RXCR_PATH_SHIFT + 2))
        | (route[2] << (I2S_RXCR_PATH_SHIFT + 4))
        | (route[3] << (I2S_RXCR_PATH_SHIFT + 6))
};

/// TX path routing for `rockchip,i2s-tx-route = <3 2 1 0>` (codec on SDO3).
///
/// CONFIDENCE: best-effort. No RK3588 TRM I2S/TDM excerpt exists in-repo
/// (grep of docs/ and .state/ for the TXCR PATH layout found only the DTS
/// requirement itself), so the field layout is taken from the mainline Linux
/// driver `sound/soc/rockchip/rockchip_i2s_tdm.c`:
///
///     #define I2S_TXCR_PATH(x, v)  ((v) << (I2S_TXCR_PATH_SHIFT + (x) * 2))
///     I2S_TXCR_PATH_SHIFT = 23      // PATH0=[24:23] PATH1=[26:25] …
///
/// The driver programs `for i in 0..4: val |= PATH(i, route[i])`, so for
/// route `<3 2 1 0>`:
///   PATH(0,3)=3<<23 | PATH(1,2)=2<<25 | PATH(2,1)=1<<27 | PATH(3,0)=0<<29.
/// If silicon shows audio on the wrong SDO / silence, verify this against the
/// RK3588 TRM I2S-TDM chapter — this constant and the SLAVE bit are the two
/// board-routing assumptions the diag path (`say probe`) exists to falsify.
const I2S_TXCR_PATH_SHIFT: u32 = 23;
const TXCR_TX_ROUTE: u32 = txcr_route([3, 2, 1, 0]);

/// Pure helper: build the TXCR path-route field from a 4-entry route table.
/// Kept as a `const fn` so the host tests can pin the exact bit pattern.
const fn txcr_route(route: [u8; 4]) -> u32 {
    let mut val = 0u32;
    let mut i = 0;
    while i < 4 {
        val |= (route[i] as u32) << (I2S_TXCR_PATH_SHIFT + (i as u32) * 2);
        i += 1;
    }
    val
}

// ---------------------------------------------------------------------------
// ES8388 codec registers (accessed via I2C). ES8388 shares the ES8328 map.
// Source: Everest Semiconductor ES8388 Datasheet / Linux es8328.c
// ---------------------------------------------------------------------------
#[allow(dead_code)]
mod es8388 {
    pub const CONTROL1: u8 = 0x00; // chip control / ref
    pub const CONTROL2: u8 = 0x01;
    pub const CHIPPOWER: u8 = 0x02; // ADC/DAC/analog power sequencing
    pub const ADCPOWER: u8 = 0x03;
    pub const DACPOWER: u8 = 0x04; // LOUT1/ROUT1 + DAC L/R enables
    pub const MASTERMODE: u8 = 0x08; // MSC (master) + BCLK divider
    pub const ADCCONTROL1: u8 = 0x09; // mic PGA gain, L[7:4] R[3:0] x 3 dB
    pub const ADCCONTROL2: u8 = 0x0A; // input select: LINSEL[7:6] RINSEL[5:4]
    pub const ADCCONTROL3: u8 = 0x0B; // differential / mono mix
    pub const ADCCONTROL4: u8 = 0x0C; // ADC serial format + word length
    pub const ADCCONTROL5: u8 = 0x0D; // ADC MCLK/LRCK ratio
    pub const ADCCONTROL8: u8 = 0x10; // left ADC digital volume
    pub const ADCCONTROL9: u8 = 0x11; // right ADC digital volume
    pub const DACCONTROL1: u8 = 0x17; // serial format + word length
    pub const DACCONTROL2: u8 = 0x18; // MCLK/LRCK ratio (fs)
    pub const DACCONTROL3: u8 = 0x19; // DAC (un)mute — written last
    pub const LDACVOL: u8 = 0x1A; // left DAC digital volume
    pub const RDACVOL: u8 = 0x1B; // right DAC digital volume
    pub const DACCONTROL16: u8 = 0x26; // mixer select (LIN/RIN passthrough)
    pub const DACCONTROL17: u8 = 0x27; // left mixer: DAC→LOUT1 enable/gain
    pub const DACCONTROL20: u8 = 0x2A; // right mixer: DAC→ROUT1 enable/gain
    pub const DACCONTROL21: u8 = 0x2B; // bit 7 SLRCK: ADC uses the DAC LRCK
    pub const LOUT1VOL: u8 = 0x2E; // headphone L analog volume
    pub const ROUT1VOL: u8 = 0x2F; // headphone R analog volume
    pub const LOUT2VOL: u8 = 0x30;
    pub const ROUT2VOL: u8 = 0x31;
}

// ---------------------------------------------------------------------------
// ES8388 playback bring-up sequence (fixed, 16-bit I2S, master codec).
//
// Ported from the canonical ES8388/ES8328 playback bring-up (Linux es8328.c
// power sequencing + esp-adf/U-Boot register recipes). Order matters:
//   1. Put the codec in master mode and power the chip DOWN.
//   2. Enable the internal reference and bias.
//   3. Power the ADC down (playback only), power the DAC + LOUT1/ROUT1 up.
//   4. Configure the serial port (16-bit I2S) and 256fs ratio.
//   5. Set digital + analog volumes and route DAC→OUT1 (LIN passthrough off).
//   6. Power the chip UP, then UN-MUTE the DAC last (avoids the power pop).
//
// Each step carries a stage label; on an I2C NACK `init()` records it in
// AUDIO_LAST_ERR so a single serial `say probe` pinpoints the failing write
// without reflashing extra diagnostics.
// ---------------------------------------------------------------------------
#[derive(Copy, Clone)]
pub struct InitStep {
    pub reg: u8,
    pub val: u8,
    pub stage: &'static str,
}

const fn step(reg: u8, val: u8, stage: &'static str) -> InitStep {
    InitStep { reg, val, stage }
}

pub const ES8388_INIT_SEQ: &[InitStep] = &[
    // -- master mode + power down for a clean bring-up --
    step(es8388::MASTERMODE, 0x80, "mastermode"), // MSC=1 (codec is I2S master)
    step(es8388::CHIPPOWER, 0xF3, "chippower-down"), // power all down first
    // -- reference / bias --
    step(es8388::CONTROL1, 0x05, "control1"), // enable ref, soft-start
    step(es8388::CONTROL2, 0x40, "control2"), // default analog bias
    // -- playback power: ADC off, DAC + LOUT1/ROUT1 on --
    step(es8388::ADCPOWER, 0xFF, "adcpower"), // ADC fully powered down
    step(es8388::DACPOWER, 0x3C, "dacpower"), // DACL/DACR + LOUT1/ROUT1 on
    // -- serial format: 16-bit I2S, 256fs --
    step(es8388::DACCONTROL1, 0x18, "fmt"), // I2S, 16-bit word length
    step(es8388::DACCONTROL2, 0x02, "ratio"), // MCLK/LRCK = 256fs
    // -- digital volume 0 dB --
    step(es8388::LDACVOL, 0x00, "ldacvol"),
    step(es8388::RDACVOL, 0x00, "rdacvol"),
    // -- mixer: route DAC→OUT1, disable LIN/RIN passthrough --
    step(es8388::DACCONTROL16, 0x00, "mixsel"), // no LIN/RIN into output mixer
    step(es8388::DACCONTROL17, 0xB8, "lmixer"), // LDAC→left mixer enable + gain
    step(es8388::DACCONTROL20, 0xB8, "rmixer"), // RDAC→right mixer enable + gain
    // -- analog output volumes (~ -3 dB headphone default) --
    step(es8388::LOUT1VOL, 0x1E, "lout1vol"),
    step(es8388::ROUT1VOL, 0x1E, "rout1vol"),
    step(es8388::LOUT2VOL, 0x1E, "lout2vol"),
    step(es8388::ROUT2VOL, 0x1E, "rout2vol"),
    // -- one LRCK for ADC and DAC: I2S1 runs trcm tx-only (DTS 2428) --
    step(es8388::DACCONTROL21, 0x80, "slrck"),
    // -- power the chip up, then unmute last --
    step(es8388::CHIPPOWER, 0x00, "chippower-up"),
    step(es8388::DACCONTROL3, 0x00, "unmute"), // DAC unmuted (normal operation)
];

/// Capture on (2026-12-02, BOARD-UNVERIFIED): the Orange Pi 5B's onboard
/// microphone sits on LINPUT2/RINPUT2 and the headset mic on
/// LINPUT1/RINPUT1 (DTS simple-audio-card routing, line 7169).  Values from
/// Linux es8328.c / the esp-adf ES8388 recipe.  The ADC stays powered down
/// outside recording (init powers it off), so playback never pays for it.
pub const ES8388_CAPTURE_ON: &[InitStep] = &[
    step(es8388::ADCCONTROL1, 0x88, "adc-pga"), // +24 dB mic PGA, L and R
    step(es8388::ADCCONTROL2, 0x50, "adc-insel"), // LINPUT2/RINPUT2 (onboard)
    step(es8388::ADCCONTROL3, 0x02, "adc-ctl3"), // stereo, no mono mix
    step(es8388::ADCCONTROL4, 0x0C, "adc-fmt"), // I2S, 16-bit
    step(es8388::ADCCONTROL5, 0x02, "adc-ratio"), // 256fs (= DAC, 48 kHz)
    step(es8388::ADCCONTROL8, 0x00, "adc-lvol"), // 0 dB digital
    step(es8388::ADCCONTROL9, 0x00, "adc-rvol"),
    step(es8388::ADCPOWER, 0x00, "adc-power-on"), // ADC L/R + mic bias on
];

/// Capture off: ADC and mic bias back down.
pub const ES8388_CAPTURE_OFF: &[InitStep] = &[step(es8388::ADCPOWER, 0xFF, "adc-power-off")];

/// One 16-bit stereo frame as the FIFO word (HWT = 0): left low, right high.
#[must_use]
pub const fn stereo_word(l: i16, r: i16) -> u32 {
    (l as u16 as u32) | ((r as u16 as u32) << 16)
}

/// The two samples of one received FIFO word (see [`stereo_word`]).
#[must_use]
pub const fn split_stereo_word(w: u32) -> (i16, i16) {
    (w as u16 as i16, (w >> 16) as u16 as i16)
}

/// One I2S frame (left, right) to `channels` interleaved 16-bit LE samples
/// in `out`; mono averages the two.  Returns bytes written.
fn pack_frame(l: i16, r: i16, channels: u8, out: &mut [u8]) -> usize {
    if channels == 1 {
        let m = ((i32::from(l) + i32::from(r)) / 2) as i16;
        out[..2].copy_from_slice(&m.to_le_bytes());
        2
    } else {
        out[..2].copy_from_slice(&l.to_le_bytes());
        out[2..4].copy_from_slice(&r.to_le_bytes());
        4
    }
}

// ---------------------------------------------------------------------------
// Last-error diagnostics (single-threaded cooperative kernel — same safety
// argument as `GlobalAudio` below).
// ---------------------------------------------------------------------------
use core::cell::UnsafeCell;

struct LastErr(UnsafeCell<&'static str>);
// Safety: single-threaded cooperative kernel; no concurrent access.
unsafe impl Sync for LastErr {}
static AUDIO_LAST_ERR: LastErr = LastErr(UnsafeCell::new("none"));

fn set_last_err(s: &'static str) {
    // Safety: single-threaded cooperative kernel; no concurrent access.
    unsafe { *AUDIO_LAST_ERR.0.get() = s }
}

/// Last recorded init failure stage (e.g. "i2c-open", "i2c-nack@fmt"),
/// "none" before any init, or "ok" after a successful bring-up.
pub fn audio_last_err() -> &'static str {
    // Safety: single-threaded cooperative kernel; no concurrent access.
    unsafe { *AUDIO_LAST_ERR.0.get() }
}

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AudioState {
    Uninitialised,
    Ready,
    Playing,
    /// Capture running, no playback (2026-12-02).
    Recording,
    Fault,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SampleBits {
    Bits16,
    Bits24,
}

#[derive(Copy, Clone, Debug)]
pub struct AudioConfig {
    pub sample_rate: u32,
    pub channels: u8,
    pub bits: SampleBits,
}

impl AudioConfig {
    pub const fn default_stereo() -> Self {
        Self {
            sample_rate: DEFAULT_SAMPLE_RATE,
            channels: 2,
            bits: SampleBits::Bits16,
        }
    }
}

pub struct AudioDevice {
    i2s_base: usize,
    i2c_bus: u8,
    codec_addr: u8,
    state: AudioState,
    config: AudioConfig,
    /// I2S RX running (independent of TX: `say` may play while recording).
    recording: bool,
}

impl AudioDevice {
    pub const fn new(i2s_base: usize, i2c_bus: u8) -> Self {
        Self {
            i2s_base,
            i2c_bus,
            codec_addr: memory::ES8388_I2C_ADDR,
            state: AudioState::Uninitialised,
            config: AudioConfig::default_stereo(),
            recording: false,
        }
    }

    // -- I2S MMIO helpers --

    unsafe fn read32(&self, off: usize) -> u32 {
        // Safety: i2s_base is the SoC's I2S controller MMIO window (board
        // device tree); off is a TRM register offset within it.
        unsafe { ((self.i2s_base + off) as *const u32).read_volatile() }
    }

    unsafe fn write32(&self, off: usize, val: u32) {
        // Safety: same I2S MMIO window contract as read32.
        unsafe { ((self.i2s_base + off) as *mut u32).write_volatile(val) };
    }

    // -- I2C helpers (delegate to the I2C driver) --

    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "board-orangepi-5-ultra",
        feature = "audio-rk3588"
    ))]
    fn codec_write(&self, reg: u8, val: u8) -> Result<(), ()> {
        // One locked transaction per register (2026-11-04 hw-bus): no
        // nesting, the lock is released before the next codec access.
        match crate::drivers::i2c_rk3588::with_bus(self.i2c_bus, |i2c| {
            i2c.write_reg(self.codec_addr, reg, &[val])
        }) {
            Ok(Ok(())) => Ok(()),
            _ => Err(()),
        }
    }

    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "board-orangepi-5-ultra",
        feature = "audio-rk3588"
    ))]
    fn codec_read(&self, reg: u8) -> Result<u8, ()> {
        let mut buf = [0u8; 1];
        match crate::drivers::i2c_rk3588::with_bus(self.i2c_bus, |i2c| {
            i2c.read_reg(self.codec_addr, reg, &mut buf)
        }) {
            Ok(Ok(())) => Ok(buf[0]),
            _ => Err(()),
        }
    }

    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "board-orangepi-5-ultra",
        feature = "audio-rk3588"
    )))]
    // 2026-10-29 (IEC 62304 §5.5.2): cfg-stub method mirrors the feature-enabled I2C codec implementation's signature; the stub has no instance state.
    #[allow(clippy::unused_self)]
    fn codec_write(&self, _reg: u8, _val: u8) -> Result<(), ()> {
        Err(())
    }

    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "board-orangepi-5-ultra",
        feature = "audio-rk3588"
    )))]
    // 2026-10-29 (IEC 62304 §5.5.2): cfg-stub method mirrors the feature-enabled I2C codec implementation's signature; the stub has no instance state.
    #[allow(clippy::unused_self)]
    fn codec_read(&self, _reg: u8) -> Result<u8, ()> {
        Err(())
    }

    // -- Public API --

    /// Route the I2C6 controller to the codec pins and un-gate its clocks.
    ///
    /// DigiCyst's skeleton+BL31 boot chain muxes NO pins and leaves peripheral
    /// clock gates at reset defaults (board-proven pattern: 9917f2a had to mux
    /// i2c0m2 for the A76 rail boost). First silicon test of this driver
    /// confirmed the same failure here: `say probe` → no-ACK with the correct
    /// I2C6 base/addr, because the i2c6m3 pins (GPIO4_B0/B1, DTS
    /// rk3588s-orangepi-5b.dts:5045-5048) were never routed and the I2C6
    /// pclk/clk gates never opened. Mirrors how `cpub_rail_set_uv` calls
    /// `enable_i2c0` + `enable_i2c0m2_pins`. Idempotent; called before the
    /// first I2C transaction in both `probe()` and `init()`.
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    fn bus_bringup(&self) {
        use crate::drivers::{cru_rk3588, i2c_rk3588};
        cru_rk3588::enable_i2c(self.i2c_bus); // pclk+clk gates (CON10/CON11)
        cru_rk3588::enable_i2c6m3_pins(); // GPIO4_B0/B1 → i2c6 func 9

        // Legacy CLKDIV (~50 kHz real; needs the gates open first), under the
        // i2c6 lock.
        let _ = i2c_rk3588::with_bus(self.i2c_bus, i2c_rk3588::I2cBus::init);
    }

    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )))]
    // 2026-10-29 (IEC 62304 §5.5.2): cfg-stub method mirrors the feature-enabled I2C codec implementation's signature; the stub has no instance state.
    #[allow(clippy::unused_self)]
    fn bus_bringup(&self) {}

    /// Probe the ES8388 codec on I2C.
    ///
    /// The ES8388 has **no chip-ID register**, so we write a benign register
    /// (LDACVOL) and read it back: a matching value proves both the I2C6 base
    /// and the 0x10 address are correct and the codec is `ACKing`.
    pub fn probe(&self) -> bool {
        if !ENABLED {
            return false;
        }
        self.bus_bringup();
        let ok = probe_with(
            |reg, val| self.codec_write(reg, val),
            |reg| self.codec_read(reg),
        );
        // Surface the mux+gate state through `say probe`'s last-err line
        // without touching the CLI: a no-ACK *after* this bring-up means the
        // failure is past the pin/gate stage (address, wiring, codec power).
        if !ok {
            set_last_err("probe-nack-after-mux+gate");
        }
        ok
    }

    /// Initialise the I2S1 controller (slave) and the ES8388 codec (master).
    pub fn init(&mut self, cfg: AudioConfig) -> Result<(), ()> {
        if !ENABLED {
            set_last_err("disabled");
            return Err(());
        }
        self.config = cfg;

        // I2C6 pin-mux + clock gates first — the skeleton boot chain routes
        // nothing (see `bus_bringup`).
        self.bus_bringup();

        // I2S1 pin mux (mclk/sclk/lrck/sdo3 → func 3) and the PMU-CRU MCLK
        // chain (CPLL/2 * 256/15625 = 12.288 MHz → MCLKOUT). Round-3 silicon
        // evidence: probe ACKed but the TX FIFO never drained — the codec had
        // no MCLK, so it generated no BCLK for our slave-mode I2S1.
        #[cfg(any(
            feature = "display-native-rk3588",
            feature = "display-native-rk3588s",
            feature = "board-orangepi-ai-station"
        ))]
        crate::drivers::cru_rk3588::enable_i2s1m0_pins();
        #[cfg(any(
            feature = "board-orangepi-ai-station",
            feature = "board-orangepi-5-ultra",
            feature = "audio-rk3588"
        ))]
        crate::drivers::cru_audio_rk3588::enable_i2s1_mclkout();

        // Safety: I2S register writes/reads via write32/read32 — i2s_base is the SoC's I2S controller MMIO window, offsets per the RK3588 TRM I2S chapter.
        unsafe {
            // ── I2S1 controller setup (SLAVE) ───────────────────────────
            self.write32(i2s_reg::XFER, 0);
            self.write32(i2s_reg::CLR, CLR_TXC | CLR_RXC);
            for _ in 0..10_000 {
                core::hint::spin_loop();
            }

            let vdw = match cfg.bits {
                SampleBits::Bits16 => CR_VDW_16BIT,
                SampleBits::Bits24 => CR_VDW_24BIT,
            };
            // TX: data width + 2ch + SDO3 route (codec wired to SDO3).
            self.write32(i2s_reg::TXCR, vdw | CR_CSR_2CH | TXCR_TX_ROUTE);
            // RX: same width + 2ch + the DTS rx-route (capture, 2026-12-02).
            self.write32(i2s_reg::RXCR, vdw | CR_CSR_2CH | RXCR_RX_ROUTE);

            // Slave mode: BCLK/LRCK are driven by the ES8388 master; RX runs
            // on the TX clocks (trcm tx-only, as Linux programs this board).
            self.write32(
                i2s_reg::CKR,
                CKR_MSS_SLAVE | CKR_CKP_NORMAL | CKR_TRCM_TXONLY,
            );

            // Divider is nominal only — in slave mode the codec supplies the
            // frame/bit clocks; MCLKOUT itself is fixed 12.288 MHz by the CRU.
            let mclk = 12_288_000u32;
            let div = mclk / (cfg.sample_rate * 256);
            self.write32(i2s_reg::CLKDIV, div.max(1));
        }

        // ── ES8388 codec setup ──────────────────────────────────────
        for st in ES8388_INIT_SEQ {
            // 24-bit override for the serial-format register only.
            let val = if st.reg == es8388::DACCONTROL1 && cfg.bits == SampleBits::Bits24 {
                0x00 // I2S, 24-bit word length
            } else {
                st.val
            };
            if self.codec_write(st.reg, val).is_err() {
                // Stage strings match the DTS-evidence task spec: "i2c-nack@<stage>".
                match st.stage {
                    "mastermode" => set_last_err("i2c-nack@mastermode"),
                    "chippower-down" => set_last_err("i2c-nack@reset"),
                    "fmt" => set_last_err("i2c-nack@fmt"),
                    "dacpower" => set_last_err("i2c-nack@dacpower"),
                    "unmute" => set_last_err("i2c-nack@unmute"),
                    _ => set_last_err("i2c-nack@init"),
                }
                self.state = AudioState::Fault;
                return Err(());
            }
        }

        // Success marker doubles as the MCLK-plan diag for `say probe`
        // (static string keeps the CLI untouched): CPLL/2 * 256/15625.
        set_last_err("ok (mclk=cpll/2*256/15625=12.288MHz, pmu-cru)");
        self.state = AudioState::Ready;
        self.recording = false;
        Ok(())
    }

    /// Start playback. Call `write_samples()` to feed data.
    pub fn play_start(&mut self) -> Result<(), ()> {
        if !matches!(
            self.state,
            AudioState::Ready | AudioState::Playing | AudioState::Recording
        ) {
            return Err(());
        }
        // Safety: I2S register writes/reads via write32/read32 — i2s_base is the SoC's I2S controller MMIO window, offsets per the RK3588 TRM I2S chapter.
        unsafe {
            // Keep a running capture (this used to clear RXS).
            let xfer = self.read32(i2s_reg::XFER);
            self.write32(i2s_reg::XFER, xfer | XFER_TXS);
        }
        self.state = AudioState::Playing;
        Ok(())
    }

    /// Stop playback.
    pub fn play_stop(&mut self) -> Result<(), ()> {
        if self.state != AudioState::Playing {
            return Err(());
        }
        // Safety: I2S register writes/reads via write32/read32 — i2s_base is the SoC's I2S controller MMIO window, offsets per the RK3588 TRM I2S chapter.
        unsafe {
            // While a capture runs, TX must keep running (it clocks RX).
            if !self.recording {
                let xfer = self.read32(i2s_reg::XFER);
                self.write32(i2s_reg::XFER, xfer & !XFER_TXS);
                self.write32(i2s_reg::CLR, CLR_TXC);
            }
        }
        self.state = if self.recording {
            AudioState::Recording
        } else {
            AudioState::Ready
        };
        Ok(())
    }

    /// Write PCM samples to the I2S TX FIFO. Returns frames written.
    pub fn write_samples(&self, samples: &[u8]) -> usize {
        if self.state != AudioState::Playing {
            return 0;
        }
        let bytes_per_sample = match self.config.bits {
            SampleBits::Bits16 => 2,
            SampleBits::Bits24 => 3,
        };
        let frame_bytes = bytes_per_sample * self.config.channels as usize;
        let mut written = 0;
        let mut offset = 0;
        // Safety: I2S register writes/reads via write32/read32 — i2s_base is the SoC's I2S controller MMIO window, offsets per the RK3588 TRM I2S chapter.
        unsafe {
            while offset + frame_bytes <= samples.len() {
                let fifo_lvl = self.read32(i2s_reg::TXFIFOLR) & 0x3F;
                if fifo_lvl >= 32 {
                    break;
                }
                let word = match bytes_per_sample {
                    // 16-bit, HWT = 0 (our TXCR): ONE word is a whole frame,
                    // left in [15:0] and right in [31:16].  Writing only the
                    // low half (as before 2026-12-13) left the right ear
                    // silent.  Mono input goes to both ears.
                    2 => {
                        let l = u16::from_le_bytes([samples[offset], samples[offset + 1]]);
                        let r = if frame_bytes >= 4 {
                            u16::from_le_bytes([samples[offset + 2], samples[offset + 3]])
                        } else {
                            l
                        };
                        u32::from(l) | (u32::from(r) << 16)
                    }
                    3 => {
                        u32::from(samples[offset])
                            | (u32::from(samples[offset + 1]) << 8)
                            | (u32::from(samples[offset + 2]) << 16)
                    }
                    _ => 0,
                };
                self.write32(i2s_reg::TXDR, word);
                offset += frame_bytes;
                written += 1;
            }
        }
        written
    }

    /// Start capture: power the ADC/mic path and start the I2S RX side.
    /// Works alongside playback (the TX start bit is preserved).
    pub fn record_start(&mut self) -> Result<(), ()> {
        if !matches!(
            self.state,
            AudioState::Ready | AudioState::Playing | AudioState::Recording
        ) {
            return Err(());
        }
        for st in ES8388_CAPTURE_ON {
            if self.codec_write(st.reg, st.val).is_err() {
                set_last_err(st.stage);
                return Err(());
            }
        }
        // Safety: I2S MMIO as in `init` (TRM I2S chapter offsets).
        unsafe {
            let xfer = self.read32(i2s_reg::XFER);
            // The FIFOs may only be cleared while nothing runs
            // (rockchip_i2s_tdm.c clears before the start, never during).
            if xfer & (XFER_TXS | XFER_RXS) == 0 {
                self.write32(i2s_reg::CLR, CLR_TXC | CLR_RXC);
            }
            // trcm tx-only: RX is clocked by the TX frame logic, so Linux
            // starts BOTH directions for either stream
            // (rockchip_i2s_tdm_trcm xfer start = TXS | RXS).  RXS alone
            // never filled the RX FIFO: board 2026-12-13, `listen mic`
            // captured 0 samples.  An idle TX side sends silence.
            self.write32(i2s_reg::XFER, xfer | XFER_TXS | XFER_RXS);
        }
        self.recording = true;
        if self.state == AudioState::Ready {
            self.state = AudioState::Recording;
        }
        Ok(())
    }

    /// Stop capture and power the ADC back down.
    pub fn record_stop(&mut self) -> Result<(), ()> {
        if !self.recording {
            return Err(());
        }
        // Safety: I2S MMIO as in `init`.
        unsafe {
            let xfer = self.read32(i2s_reg::XFER);
            if self.state == AudioState::Playing {
                // Playback goes on: only the RX side stops.
                self.write32(i2s_reg::XFER, xfer & !XFER_RXS);
            } else {
                // Capture started TX with it (trcm); stop both, then clear.
                self.write32(i2s_reg::XFER, xfer & !(XFER_TXS | XFER_RXS));
                self.write32(i2s_reg::CLR, CLR_TXC | CLR_RXC);
            }
        }
        for st in ES8388_CAPTURE_OFF {
            let _ = self.codec_write(st.reg, st.val);
        }
        self.recording = false;
        if self.state == AudioState::Recording {
            self.state = AudioState::Ready;
        }
        Ok(())
    }

    /// Drain captured frames from the RX FIFO into `buf` as 16-bit LE PCM
    /// with `config.channels` channels (mono = L/R average).  Returns bytes
    /// written (0 when the FIFO is empty).  The I2S link always carries two
    /// slots; 24-bit capture is not offered.
    pub fn read_samples(&self, buf: &mut [u8]) -> usize {
        if !self.recording {
            return 0;
        }
        let out_frame = if self.config.channels == 1 { 2 } else { 4 };
        let mut n = 0;
        // Safety: I2S MMIO as in `init`.
        unsafe {
            while n + out_frame <= buf.len() {
                // 16-bit, HWT = 0 (our RXCR): ONE word is a whole frame,
                // left in [15:0], right in [31:16] (the same packing Linux
                // relies on: 4-byte DMA width for an S16 stereo frame).
                // Reading two words per frame (before 2026-12-13) took two
                // consecutive frames as left/right, so speech came out at
                // twice the speed.  BOARD-UNVERIFIED.
                if self.read32(i2s_reg::RXFIFOLR) & 0x3F == 0 {
                    break;
                }
                let (l, r) = split_stereo_word(self.read32(i2s_reg::RXDR));
                n += pack_frame(l, r, self.config.channels, &mut buf[n..]);
            }
        }
        n
    }

    /// I2S state for the capture board check: (XFER, CKR, RX FIFO level,
    /// TX FIFO level).  Read-only.
    pub fn rx_diag(&self) -> (u32, u32, u32, u32) {
        // Safety: I2S MMIO reads as in `init`.
        unsafe {
            (
                self.read32(i2s_reg::XFER),
                self.read32(i2s_reg::CKR),
                self.read32(i2s_reg::RXFIFOLR),
                self.read32(i2s_reg::TXFIFOLR),
            )
        }
    }

    /// Set the DAC (playback) volume. 0 = 0 dB (max), 192 = mute.
    pub fn set_volume(&self, level: u8) -> Result<(), ()> {
        self.codec_write(es8388::LDACVOL, level)?;
        self.codec_write(es8388::RDACVOL, level)?;
        Ok(())
    }

    pub fn state(&self) -> AudioState {
        self.state
    }
}

/// Pure readback predicate for `probe()` — extracted so host tests can pin it.
fn probe_readback_ok(written: u8, read: u8) -> bool {
    written == read
}

/// Generic probe over write/read closures. Writes a benign LDACVOL value and
/// verifies the readback. Structured this way so the host tests can drive it
/// with mock closures (no MMIO/I2C).
fn probe_with<W, R>(mut w: W, mut r: R) -> bool
where
    W: FnMut(u8, u8) -> Result<(), ()>,
    R: FnMut(u8) -> Result<u8, ()>,
{
    const REG: u8 = es8388::LDACVOL;
    const VAL: u8 = 0x1E;
    if w(REG, VAL).is_err() {
        return false;
    }
    match r(REG) {
        Ok(v) => probe_readback_ok(VAL, v),
        Err(()) => false,
    }
}

// ─── Global audio device (single instance, cooperatively scheduled) ──────────
// Same single-threaded-cooperative-kernel safety argument as camera.rs/vga.rs.

struct GlobalAudio {
    dev: UnsafeCell<AudioDevice>,
}

// Safety: single-threaded cooperative kernel; no concurrent access.
unsafe impl Sync for GlobalAudio {}

impl GlobalAudio {
    const fn new() -> Self {
        Self {
            dev: UnsafeCell::new(AudioDevice::new(
                memory::RK3588_I2S1_BASE,
                memory::ES8388_I2C_BUS,
            )),
        }
    }
    // Safety: single-threaded cooperative kernel; no concurrent access.
    // Declared `unsafe fn` so the invariant is part of the call contract
    // (and so clippy's mut_from_ref sees an explicit opt-in, not a lint
    // to suppress — nothing is allow-ed here).
    unsafe fn dev_mut(&self) -> &'static mut AudioDevice {
        // Safety: fn-level contract above (single-threaded cooperative kernel; exclusive by construction).
        unsafe { &mut *self.dev.get() }
    }
    fn dev_ref(&self) -> &AudioDevice {
        // Safety: fn-level contract above (single-threaded cooperative kernel).
        unsafe { &*self.dev.get() }
    }
}

static AUDIO: GlobalAudio = GlobalAudio::new();

/// Probe the codec on I2C and return true if the ES8388 is present.
pub fn audio_probe() -> bool {
    AUDIO.dev_ref().probe()
}

/// Initialise the audio device. Returns true on success.
pub fn audio_init(sample_rate: u32, channels: u8, bits: u8) -> bool {
    if !ENABLED {
        return false;
    }
    if sample_rate == 0 || sample_rate > MAX_SAMPLE_RATE {
        return false;
    }
    if channels == 0 || channels > MAX_CHANNELS {
        return false;
    }
    let sb = match bits {
        16 => SampleBits::Bits16,
        24 => SampleBits::Bits24,
        _ => return false,
    };
    let cfg = AudioConfig {
        sample_rate,
        channels,
        bits: sb,
    };
    // Safety: single-threaded cooperative kernel; the UnsafeCell access is
    // exclusive by construction (see GlobalAudio::dev_mut).
    unsafe { AUDIO.dev_mut() }.init(cfg).is_ok()
}

pub fn audio_play_start() -> bool {
    // Safety: GlobalAudio accessor contract (single-threaded cooperative kernel — see dev_mut).
    unsafe { AUDIO.dev_mut() }.play_start().is_ok()
}
pub fn audio_play_stop() -> bool {
    // Safety: GlobalAudio accessor contract (single-threaded cooperative kernel — see dev_mut).
    unsafe { AUDIO.dev_mut() }.play_stop().is_ok()
}
pub fn audio_write_samples(buf: &[u8]) -> usize {
    AUDIO.dev_ref().write_samples(buf)
}
pub fn audio_set_volume(level: u8) -> bool {
    AUDIO.dev_ref().set_volume(level).is_ok()
}
/// Capture (2026-12-02, board-unverified): onboard mic, 48 kHz codec clock.
pub fn audio_record_start() -> bool {
    // Safety: GlobalAudio accessor contract (single-threaded cooperative kernel — see dev_mut).
    unsafe { AUDIO.dev_mut() }.record_start().is_ok()
}
pub fn audio_record_stop() -> bool {
    // Safety: GlobalAudio accessor contract (single-threaded cooperative kernel — see dev_mut).
    unsafe { AUDIO.dev_mut() }.record_stop().is_ok()
}
/// Bytes of 16-bit LE PCM written to `buf` (not frames: the caller's frame
/// size depends on the channel count it asked `audio_init` for).
pub fn audio_read_samples(buf: &mut [u8]) -> usize {
    AUDIO.dev_ref().read_samples(buf)
}
/// See [`AudioDevice::rx_diag`].
pub fn audio_rx_diag() -> (u32, u32, u32, u32) {
    AUDIO.dev_ref().rx_diag()
}

// ---------------------------------------------------------------------------
// Host tests — pure logic only (const table invariants + probe readback).
// MMIO/I2C paths are silicon-verified and not exercised here.
// ---------------------------------------------------------------------------
// Live (interrupt-fed) playback lives in a child file: the host test crates
// mount this driver without the GIC or `kernel::pcm_ring`.
#[cfg(not(test))]
#[path = "audio_es8388_live.rs"]
mod live;
#[cfg(not(test))]
pub use live::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_seq_regs_in_range_and_terminated_by_unmute() {
        assert!(!ES8388_INIT_SEQ.is_empty());
        // First step must put the codec in master mode.
        assert_eq!(ES8388_INIT_SEQ[0].reg, es8388::MASTERMODE);
        assert_eq!(ES8388_INIT_SEQ[0].val & 0x80, 0x80, "MSC master bit set");
        // Last step must unmute the DAC (DACCONTROL3) — pop-free bring-up.
        let last = ES8388_INIT_SEQ[ES8388_INIT_SEQ.len() - 1];
        assert_eq!(last.reg, es8388::DACCONTROL3);
        assert_eq!(last.stage, "unmute");
        // Every register address is a valid ES8388 register (<= 0x53).
        for st in ES8388_INIT_SEQ {
            assert!(st.reg <= 0x53, "reg {:#x} out of range", st.reg);
            assert!(!st.stage.is_empty());
        }
    }

    #[test]
    fn init_seq_powers_dac_and_outputs() {
        // DACPOWER must enable DACL/DACR + LOUT1/ROUT1 (0x3C).
        let dp = ES8388_INIT_SEQ
            .iter()
            .find(|s| s.reg == es8388::DACPOWER)
            .expect("DACPOWER present");
        assert_eq!(dp.val, 0x3C);
        // ADC must be fully powered down for the playback path.
        let ap = ES8388_INIT_SEQ
            .iter()
            .find(|s| s.reg == es8388::ADCPOWER)
            .expect("ADCPOWER present");
        assert_eq!(ap.val, 0xFF);
    }

    #[test]
    fn init_seq_chippower_down_then_up() {
        let idxs: std::vec::Vec<(usize, u8)> = ES8388_INIT_SEQ
            .iter()
            .enumerate()
            .filter(|(_, s)| s.reg == es8388::CHIPPOWER)
            .map(|(i, s)| (i, s.val))
            .collect();
        assert_eq!(idxs.len(), 2, "power down then power up");
        assert_eq!(idxs[0].1, 0xF3, "first CHIPPOWER powers down");
        assert_eq!(idxs[1].1, 0x00, "second CHIPPOWER powers up");
        assert!(idxs[0].0 < idxs[1].0, "down precedes up");
    }

    #[test]
    fn txcr_route_matches_sdo3_wiring() {
        // route <3 2 1 0> per rockchip_i2s_tdm.c PATH(x,v)=v<<(23+2x).
        let expected = (3u32 << 23) | (2u32 << 25) | (1u32 << 27) | (0u32 << 29);
        assert_eq!(TXCR_TX_ROUTE, expected);
        assert_eq!(txcr_route([3, 2, 1, 0]), expected);
        // A single non-zero SDO0 route occupies only the low PATH field.
        assert_eq!(txcr_route([1, 0, 0, 0]), 1u32 << 23);
    }

    #[test]
    fn probe_readback_logic() {
        assert!(probe_readback_ok(0x1E, 0x1E));
        assert!(!probe_readback_ok(0x1E, 0x00));
        // Mock a healthy codec: write stores, read returns the last write.
        let cell = core::cell::Cell::new(0u8);
        let ok = probe_with(
            |_reg, val| {
                cell.set(val);
                Ok(())
            },
            |_reg| Ok(cell.get()),
        );
        assert!(ok);
        // Mock a NACKing codec: writes fail.
        let nack = probe_with(|_r, _v| Err(()), |_r| Ok(0));
        assert!(!nack);
        // Mock a codec that ACKs writes but returns garbage on read.
        let garbage = probe_with(|_r, _v| Ok(()), |_r| Ok(0xA5));
        assert!(!garbage);
    }

    // ── Capture (2026-12-02, board-unverified) ────────────────────────────

    #[test]
    fn rxcr_route_matches_dts_rx_route() {
        // rockchip,i2s-rx-route = <1 3 2 0>; PATH(x,v) = v << (17 + 2x).
        let expected = (1u32 << 17) | (3u32 << 19) | (2u32 << 21);
        assert_eq!(RXCR_RX_ROUTE, expected);
    }

    #[test]
    fn capture_seq_powers_adc_and_selects_onboard_mic() {
        let get = |reg| {
            ES8388_CAPTURE_ON
                .iter()
                .find(|s| s.reg == reg)
                .map(|s| s.val)
        };
        assert_eq!(get(es8388::ADCPOWER), Some(0x00), "ADC + mic bias on");
        assert_eq!(
            get(es8388::ADCCONTROL2),
            Some(0x50),
            "LINPUT2/RINPUT2 = onboard mic"
        );
        assert_eq!(get(es8388::ADCCONTROL4), Some(0x0C), "I2S, 16-bit");
        assert_eq!(
            get(es8388::ADCCONTROL5),
            Some(0x02),
            "256fs, same as the DAC"
        );
        // Off powers the ADC back down.
        assert_eq!(
            ES8388_CAPTURE_OFF.last().map(|s| (s.reg, s.val)),
            Some((es8388::ADCPOWER, 0xFF))
        );
        // Playback init shares one LRCK between ADC and DAC (trcm tx-only).
        assert!(ES8388_INIT_SEQ
            .iter()
            .any(|s| s.reg == es8388::DACCONTROL21 && s.val & 0x80 != 0));
    }

    #[test]
    fn stereo_words_pack_to_requested_channels() {
        let mut out = [0u8; 8];
        // mono: (L + R) / 2, little endian
        assert_eq!(pack_frame(1000, 3000, 1, &mut out), 2);
        assert_eq!(&out[..2], &2000i16.to_le_bytes());
        assert_eq!(pack_frame(-32768, -32768, 1, &mut out), 2);
        assert_eq!(&out[..2], &(-32768i16).to_le_bytes());
        // stereo keeps both
        assert_eq!(pack_frame(1, -1, 2, &mut out), 4);
        assert_eq!(&out[..4], &[1, 0, 0xFF, 0xFF]);
    }
}
