/// Audio driver — RK3588 I2S controller + ES8316 codec
///
/// Implements audio playback and capture through the headphone jack on the
/// Orange Pi 5 Ultra board.  The audio path is:
///
///   CPU → I2S1 controller (`0xFE48_0000`) → ES8316 codec (I2C @ 0x11) → 3.5mm jack
///
/// The ES8316 is a low-power stereo audio codec with integrated headphone
/// amplifier, commonly found on RK3588 boards.  It communicates over I2C
/// for register configuration and receives/sends PCM data via I2S.
///
/// Supported formats: 16-bit / 24-bit PCM, 8 kHz – 96 kHz sample rate.
///
/// Source: Rockchip RK3588 TRM §12 — I2S/TDM Controller
///         Everest Semiconductor ES8316 Datasheet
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
    /// Transmit/Receive control.
    pub const TXCR: usize = 0x0000;
    /// Receive control.
    pub const RXCR: usize = 0x0004;
    /// Clock generation control.
    pub const CKR: usize = 0x0008;
    /// FIFO threshold for TX.
    pub const TXFIFOLR: usize = 0x000C;
    /// DMA control.
    pub const DMACR: usize = 0x0010;
    /// Interrupt control.
    pub const INTCR: usize = 0x0014;
    /// Interrupt status.
    pub const INTSR: usize = 0x0018;
    /// Transfer start.
    pub const XFER: usize = 0x001C;
    /// Clear logic.
    pub const CLR: usize = 0x0020;
    /// TX data register (FIFO write port).
    pub const TXDR: usize = 0x0024;
    /// RX data register (FIFO read port).
    pub const RXDR: usize = 0x0028;
    /// FIFO threshold for RX.
    pub const RXFIFOLR: usize = 0x002C;
    /// TDM control.
    pub const TDM_CTRL: usize = 0x0030;
    /// Clock divider.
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

// CKR bits
const CKR_MSS_MASTER: u32 = 0 << 27; // Master mode
const CKR_CKP_NORMAL: u32 = 0 << 26; // Clock polarity: normal

// DMACR bits
const DMACR_TDE: u32 = 1 << 0; // TX DMA enable
const DMACR_RDE: u32 = 1 << 1; // RX DMA enable

// ---------------------------------------------------------------------------
// ES8316 codec registers (accessed via I2C)
// Source: Everest Semiconductor ES8316 Datasheet
// ---------------------------------------------------------------------------
mod es8316 {
    /// Software reset register.
    pub const RESET: u8 = 0x00;
    /// Clock manager registers.
    pub const CLK_CTRL1: u8 = 0x01;
    pub const CLK_CTRL2: u8 = 0x02;
    pub const CLK_CTRL3: u8 = 0x03;
    /// ADC control.
    pub const ADC_CTRL1: u8 = 0x17;
    pub const ADC_CTRL2: u8 = 0x18;
    pub const ADC_VOLUME: u8 = 0x19;
    /// DAC control.
    pub const DAC_CTRL1: u8 = 0x11;
    pub const DAC_CTRL2: u8 = 0x12;
    pub const DAC_CTRL3: u8 = 0x13;
    pub const DAC_VOLUME: u8 = 0x14;
    /// Headphone output control.
    pub const HP_CTRL: u8 = 0x15;
    pub const HP_VOLUME: u8 = 0x16;
    /// Power management.
    pub const SYS_CTRL: u8 = 0x0D;
    pub const SYS_PWR: u8 = 0x0E;
    /// Serial audio interface.
    pub const SDP_CTRL: u8 = 0x0A;
    /// GPIO / jack detect.
    pub const GPIO_FLAG: u8 = 0x4C;
    /// Chip ID (reads 0x83, 0x16 for ES8316).
    pub const CHIP_ID1: u8 = 0xFD;
    pub const CHIP_ID2: u8 = 0xFE;
}

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AudioState {
    Uninitialised,
    Ready,
    Playing,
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
}

impl AudioDevice {
    pub const fn new(i2s_base: usize, i2c_bus: u8) -> Self {
        Self {
            i2s_base,
            i2c_bus,
            codec_addr: memory::ES8316_I2C_ADDR,
            state: AudioState::Uninitialised,
            config: AudioConfig::default_stereo(),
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

    /// Probe the ES8316 codec on I2C.
    pub fn probe(&self) -> bool {
        if !ENABLED {
            return false;
        }
        let id1 = self.codec_read(es8316::CHIP_ID1).unwrap_or(0);
        let id2 = self.codec_read(es8316::CHIP_ID2).unwrap_or(0);
        id1 == 0x83 && id2 == 0x16
    }

    /// Initialise the I2S controller and ES8316 codec.
    ///
    /// After init, the device is in `Ready` state and can play or record.
    pub fn init(&mut self, cfg: AudioConfig) -> Result<(), ()> {
        if !ENABLED {
            return Err(());
        }
        self.config = cfg;

        // Safety: I2S register writes/reads via write32/read32 — i2s_base is the SoC's I2S controller MMIO window, offsets per the RK3588 TRM I2S chapter.
        unsafe {
            // ── I2S controller setup ────────────────────────────────────
            // Stop transfer, clear FIFOs
            self.write32(i2s_reg::XFER, 0);
            self.write32(i2s_reg::CLR, CLR_TXC | CLR_RXC);
            for _ in 0..10_000 {
                core::hint::spin_loop();
            }

            // Configure data width
            let vdw = match cfg.bits {
                SampleBits::Bits16 => CR_VDW_16BIT,
                SampleBits::Bits24 => CR_VDW_24BIT,
            };
            self.write32(i2s_reg::TXCR, vdw | CR_CSR_2CH);
            self.write32(i2s_reg::RXCR, vdw | CR_CSR_2CH);

            // Master mode, normal clock polarity
            self.write32(i2s_reg::CKR, CKR_MSS_MASTER | CKR_CKP_NORMAL);

            // Compute MCLK divider (assume PLL provides 12.288 MHz reference)
            // MCLK / (sample_rate * 256) gives the divider
            let mclk = 12_288_000u32;
            let div = mclk / (cfg.sample_rate * 256);
            self.write32(i2s_reg::CLKDIV, div.max(1));
        }

        // ── ES8316 codec setup ──────────────────────────────────────
        // Software reset
        self.codec_write(es8316::RESET, 0x3F)?;
        for _ in 0..50_000 {
            core::hint::spin_loop();
        }
        self.codec_write(es8316::RESET, 0x00)?;

        // Configure clock source
        self.codec_write(es8316::CLK_CTRL1, 0x00)?; // Use MCLK from I2S
        self.codec_write(es8316::CLK_CTRL2, 0x08)?; // MCLK / LRCK ratio

        // Configure serial data port for I2S format
        let sdp_val = match cfg.bits {
            SampleBits::Bits16 => 0x0C, // 16-bit I2S
            SampleBits::Bits24 => 0x00, // 24-bit I2S
        };
        self.codec_write(es8316::SDP_CTRL, sdp_val)?;

        // Power up DAC + headphone
        self.codec_write(es8316::SYS_CTRL, 0x00)?; // Normal operation
        self.codec_write(es8316::SYS_PWR, 0x00)?; // All power on

        // DAC configuration
        self.codec_write(es8316::DAC_CTRL1, 0x00)?; // Normal operation
        self.codec_write(es8316::DAC_CTRL2, 0x00)?;
        self.codec_write(es8316::DAC_CTRL3, 0x00)?;

        // Set default volume (0dB)
        self.codec_write(es8316::DAC_VOLUME, 0x00)?; // 0dB
        self.codec_write(es8316::HP_VOLUME, 0x00)?; // 0dB

        // Enable headphone output
        self.codec_write(es8316::HP_CTRL, 0x08)?; // HP driver enable

        // ADC setup (for microphone in / line in)
        self.codec_write(es8316::ADC_CTRL1, 0x00)?;
        self.codec_write(es8316::ADC_CTRL2, 0x00)?;
        self.codec_write(es8316::ADC_VOLUME, 0x00)?;

        self.state = AudioState::Ready;
        Ok(())
    }

    /// Start playback.  Call `write_samples()` to feed data.
    pub fn play_start(&mut self) -> Result<(), ()> {
        if self.state != AudioState::Ready && self.state != AudioState::Playing {
            return Err(());
        }
        // Safety: I2S register writes/reads via write32/read32 — i2s_base is the SoC's I2S controller MMIO window, offsets per the RK3588 TRM I2S chapter.
        unsafe {
            self.write32(i2s_reg::XFER, XFER_TXS);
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
            let xfer = self.read32(i2s_reg::XFER);
            self.write32(i2s_reg::XFER, xfer & !XFER_TXS);
            self.write32(i2s_reg::CLR, CLR_TXC);
        }
        self.state = AudioState::Ready;
        Ok(())
    }

    /// Write PCM samples to the I2S TX FIFO.
    ///
    /// `samples` is raw PCM data in the configured bit depth.  For 16-bit
    /// stereo this is interleaved L/R 16-bit little-endian values.
    /// Returns the number of samples actually written (may be less than
    /// `samples.len()` if the FIFO is full).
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
                // Check TX FIFO level (don't overflow)
                let fifo_lvl = self.read32(i2s_reg::TXFIFOLR) & 0x3F;
                if fifo_lvl >= 32 {
                    break;
                } // FIFO has 32 entries

                let word = match bytes_per_sample {
                    2 => u32::from(samples[offset]) | (u32::from(samples[offset + 1]) << 8),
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

    /// Start recording.  Call `read_samples()` to drain the RX FIFO.
    pub fn record_start(&mut self) -> Result<(), ()> {
        if self.state != AudioState::Ready && self.state != AudioState::Recording {
            return Err(());
        }
        // Safety: I2S register writes/reads via write32/read32 — i2s_base is the SoC's I2S controller MMIO window, offsets per the RK3588 TRM I2S chapter.
        unsafe {
            self.write32(i2s_reg::XFER, XFER_RXS);
        }
        self.state = AudioState::Recording;
        Ok(())
    }

    /// Stop recording.
    pub fn record_stop(&mut self) -> Result<(), ()> {
        if self.state != AudioState::Recording {
            return Err(());
        }
        // Safety: I2S register writes/reads via write32/read32 — i2s_base is the SoC's I2S controller MMIO window, offsets per the RK3588 TRM I2S chapter.
        unsafe {
            let xfer = self.read32(i2s_reg::XFER);
            self.write32(i2s_reg::XFER, xfer & !XFER_RXS);
            self.write32(i2s_reg::CLR, CLR_RXC);
        }
        self.state = AudioState::Ready;
        Ok(())
    }

    /// Read captured PCM samples from the I2S RX FIFO.
    /// Returns the number of frames read.
    pub fn read_samples(&self, buf: &mut [u8]) -> usize {
        if self.state != AudioState::Recording {
            return 0;
        }
        let bytes_per_sample = match self.config.bits {
            SampleBits::Bits16 => 2,
            SampleBits::Bits24 => 3,
        };
        let frame_bytes = bytes_per_sample * self.config.channels as usize;
        let mut read_count = 0;
        let mut offset = 0;
        // Safety: I2S register writes/reads via write32/read32 — i2s_base is the SoC's I2S controller MMIO window, offsets per the RK3588 TRM I2S chapter.
        unsafe {
            while offset + frame_bytes <= buf.len() {
                let fifo_lvl = self.read32(i2s_reg::RXFIFOLR) & 0x3F;
                if fifo_lvl == 0 {
                    break;
                }

                let word = self.read32(i2s_reg::RXDR);
                buf[offset] = (word & 0xFF) as u8;
                buf[offset + 1] = ((word >> 8) & 0xFF) as u8;
                if bytes_per_sample == 3 {
                    buf[offset + 2] = ((word >> 16) & 0xFF) as u8;
                }
                offset += frame_bytes;
                read_count += 1;
            }
        }
        read_count
    }

    /// Set the DAC (playback) volume.  0 = 0 dB (max), 192 = -96 dB (min).
    pub fn set_volume(&self, level: u8) -> Result<(), ()> {
        self.codec_write(es8316::DAC_VOLUME, level)?;
        self.codec_write(es8316::HP_VOLUME, level)?;
        Ok(())
    }

    /// Check headphone jack insertion state via ES8316 GPIO/flag register.
    pub fn headphone_detected(&self) -> bool {
        self.codec_read(es8316::GPIO_FLAG)
            .is_ok_and(|f| f & 0x04 != 0)
    }

    pub fn state(&self) -> AudioState {
        self.state
    }
}

/// Construct the default audio device (I2S1 → ES8316 on I2C bus 1).
pub fn default_device() -> AudioDevice {
    AudioDevice::new(memory::RK3588_I2S1_BASE, 1)
}

// ─── Global audio device (single instance, cooperatively scheduled) ──────────
//
// The MicroPython FFI needs a persistent handle whose `AudioState` survives
// between calls. We follow the same single-threaded-cooperative-kernel safety
// argument used by `src/drivers/camera.rs` and `src/drivers/vga.rs`: no two
// kernel threads access these statics concurrently.

use core::cell::UnsafeCell;

struct GlobalAudio {
    dev: UnsafeCell<AudioDevice>,
}

// Safety: single-threaded cooperative kernel; no concurrent access to this static.
unsafe impl Sync for GlobalAudio {}

impl GlobalAudio {
    const fn new() -> Self {
        Self {
            dev: UnsafeCell::new(AudioDevice::new(memory::RK3588_I2S1_BASE, 1)),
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

/// Encoded audio state for the FFI layer:
/// 0 = Uninitialised, 1 = Ready, 2 = Playing, 3 = Recording, 4 = Error.
pub fn audio_state_code() -> u32 {
    match AUDIO.dev_ref().state() {
        AudioState::Uninitialised => 0,
        AudioState::Ready => 1,
        AudioState::Playing => 2,
        AudioState::Recording => 3,
        AudioState::Fault => 4,
    }
}
pub fn audio_recording() -> bool {
    AUDIO.dev_ref().state() == AudioState::Recording
}

/// Probe the codec on I2C and return true if the ES8316 is present.
pub fn audio_probe() -> bool {
    AUDIO.dev_ref().probe()
}

/// Initialise the audio device with `sample_rate`, `channels` (1 or 2),
/// and `bits` (16 or 24). Returns true on success.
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
pub fn audio_record_start() -> bool {
    // Safety: GlobalAudio accessor contract (single-threaded cooperative kernel — see dev_mut).
    unsafe { AUDIO.dev_mut() }.record_start().is_ok()
}
pub fn audio_record_stop() -> bool {
    // Safety: GlobalAudio accessor contract (single-threaded cooperative kernel — see dev_mut).
    unsafe { AUDIO.dev_mut() }.record_stop().is_ok()
}
pub fn audio_read_samples(buf: &mut [u8]) -> usize {
    AUDIO.dev_ref().read_samples(buf)
}

/// Byte-returning capture entry point for the `MicroPython` buffer protocol.
/// The driver reports whole frames; converting here uses the configured
/// channel count and sample width instead of assuming stereo 16-bit audio.
pub fn audio_read_sample_bytes(buf: &mut [u8]) -> usize {
    let dev = AUDIO.dev_ref();
    let frames = dev.read_samples(buf);
    let bytes_per_sample = match dev.config.bits {
        SampleBits::Bits16 => 2,
        SampleBits::Bits24 => 3,
    };
    frames * bytes_per_sample * dev.config.channels as usize
}

/// Bytes per captured frame for the configured format (2026-12-02: the
/// Python FFI reports bytes, and only the driver knows channels/width).
pub fn audio_frame_bytes() -> usize {
    let c = AUDIO.dev_ref().config;
    let bps = match c.bits {
        SampleBits::Bits16 => 2,
        SampleBits::Bits24 => 3,
    };
    bps * usize::from(c.channels)
}
pub fn audio_set_volume(level: u8) -> bool {
    AUDIO.dev_ref().set_volume(level).is_ok()
}
pub fn audio_headphone_detected() -> bool {
    AUDIO.dev_ref().headphone_detected()
}
