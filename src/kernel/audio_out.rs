//! Board-selected headphone-jack audio facade.
//!
//! Two RK3588 codecs are in play across the supported boards:
//!   * Orange Pi 5B / 5 Plus / 5 Ultra → **ES8388** (`audio_es8388`; bus,
//!     address and I2S controller from the board table)
//!   * AI Station (and QEMU builds, inert) → **ES8316** on I2C1 @ 0x11
//!     (`audio_es8316`)
//!
//! This facade re-exports the selected driver's free-function surface so
//! `jack_sink` (and the `say` CLI diagnostics) never has to `cfg`-branch. The
//! selection is compile-time on the CODEC feature `codec-es8388`
//! (2026-12-16; it was `board-orangepi-5b`, which left the 5 Plus and
//! 5 Ultra - also ES8388 boards per their DTs - on the ES8316 driver).

#[cfg(not(feature = "codec-es8388"))]
use crate::drivers::audio_es8316 as codec;
#[cfg(feature = "codec-es8388")]
use crate::drivers::audio_es8388 as codec;

/// Whether the audio hardware path is compiled in (mirrors `ENABLE_AUDIO`).
pub const ENABLED: bool = codec::ENABLED;

// -- playback surface (identical on both drivers) --

pub fn audio_init(sample_rate: u32, channels: u8, bits: u8) -> bool {
    codec::audio_init(sample_rate, channels, bits)
}
pub fn audio_play_start() -> bool {
    codec::audio_play_start()
}
pub fn audio_play_stop() -> bool {
    codec::audio_play_stop()
}
pub fn audio_write_samples(buf: &[u8]) -> usize {
    codec::audio_write_samples(buf)
}
pub fn audio_set_volume(level: u8) -> bool {
    codec::audio_set_volume(level)
}

// -- capture surface (2026-12-02; ES8388 path board-unverified) --

pub fn audio_record_start() -> bool {
    codec::audio_record_start()
}
pub fn audio_record_stop() -> bool {
    codec::audio_record_stop()
}
/// Is the microphone open?
pub fn audio_recording() -> bool {
    codec::audio_recording()
}
/// Bytes of 16-bit LE PCM read into `buf` (channel count as initialised).
pub fn audio_read_bytes(buf: &mut [u8]) -> usize {
    #[cfg(feature = "codec-es8388")]
    {
        codec::audio_read_samples(buf)
    }
    #[cfg(not(feature = "codec-es8388"))]
    {
        codec::audio_read_samples(buf) * codec::audio_frame_bytes()
    }
}
pub fn audio_probe() -> bool {
    codec::audio_probe()
}

// -- diagnostics metadata (for `say probe` / `say status`) --

#[cfg(feature = "codec-es8388")]
pub fn codec_model() -> &'static str {
    "ES8388"
}
// 2026-12-16: from the board table (the board DT's es8388 node: 5B I2C6 @
// 0x10, 5 Plus / 5 Ultra I2C7 @ 0x11).
#[cfg(feature = "codec-es8388")]
pub fn i2c_bus() -> u8 {
    codec::codec_bus()
}
#[cfg(feature = "codec-es8388")]
pub fn i2c_addr() -> u8 {
    codec::codec_addr()
}
#[cfg(feature = "codec-es8388")]
pub fn last_init_err() -> &'static str {
    codec::audio_last_err()
}

#[cfg(not(feature = "codec-es8388"))]
pub fn codec_model() -> &'static str {
    "ES8316"
}
#[cfg(not(feature = "codec-es8388"))]
pub fn i2c_bus() -> u8 {
    1
}
#[cfg(not(feature = "codec-es8388"))]
pub fn i2c_addr() -> u8 {
    crate::kernel::memory::ES8316_I2C_ADDR
}
#[cfg(not(feature = "codec-es8388"))]
pub fn last_init_err() -> &'static str {
    // The ES8316 driver does not record a staged last-error.
    "n/a"
}
