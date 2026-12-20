//! `PcmSink` implementation for the headphone jack (codec selected per board
//! by `audio_out`: ES8388 on the Orange Pi 5B, ES8316 elsewhere).
//!
//! `audio_write_samples` is PIO into the I2S1 TX FIFO (32 entries) and
//! returns a short count when full — this sink loops until drained, which
//! paces playback at the hardware sample clock.

use super::pcm::{mono_i16_to_stereo_le, PcmSink};
use crate::kernel::audio_out;

const CHUNK_FRAMES: usize = 256;
/// Stereo 16-bit frame: 2 bytes/sample x 2 channels. `audio_write_samples`
/// returns FRAMES written, while our buffer offset is in bytes.
const FRAME_BYTES: usize = 2 * 2;
/// Give up if the TX FIFO never drains (clock dead / xfer not started);
/// prevents a wedged codec from hanging the CLI forever.
const FIFO_FULL_SPIN_LIMIT: u32 = 100_000_000;

pub struct JackSink {
    started: bool,
}

impl JackSink {
    pub const fn new() -> Self {
        Self { started: false }
    }
}

impl PcmSink for JackSink {
    fn start(&mut self, sample_rate: u32) -> Result<(), ()> {
        if !audio_out::ENABLED {
            return Err(());
        }
        // The codec path is configured stereo 16-bit; mono sources are
        // duplicated in write().
        if !audio_out::audio_init(sample_rate, 2, 16) {
            return Err(());
        }
        let _ = audio_out::audio_set_volume(24); // ~-12 dB, safe default
        if !audio_out::audio_play_start() {
            return Err(());
        }
        self.started = true;
        Ok(())
    }

    fn write(&mut self, samples: &[i16]) -> Result<(), ()> {
        if !self.started {
            return Err(());
        }
        let mut bytes = [0u8; CHUNK_FRAMES * FRAME_BYTES];
        for chunk in samples.chunks(CHUNK_FRAMES) {
            let n = mono_i16_to_stereo_le(chunk, &mut bytes);
            let mut off = 0;
            let mut spins = 0u32;
            while off < n {
                // Returns FRAMES accepted; advance the byte offset accordingly.
                let wrote = audio_out::audio_write_samples(&bytes[off..n]);
                if wrote == 0 {
                    spins += 1;
                    if spins >= FIFO_FULL_SPIN_LIMIT {
                        return Err(()); // FIFO never drained: clock/xfer wedged
                    }
                    core::hint::spin_loop(); // FIFO full: wait for drain
                } else {
                    spins = 0;
                    off += wrote * FRAME_BYTES;
                }
            }
        }
        Ok(())
    }

    fn stop(&mut self) {
        self.started = false;
        let _ = audio_out::audio_play_stop();
    }
}

/// Interrupt-fed jack sink (2026-12-13, Orange Pi 5B; every ES8388 board
/// since 2026-12-16; BOARD-UNVERIFIED): `write` only queues the samples and
/// returns; the codec's I2S transmit interrupt plays them
/// (`audio_es8388::live_*`).  `start` keeps a running stream
/// (no codec re-init between phrases) and `stop` leaves it playing - the
/// owner ends the stream with `speech_turn::live_finish`.
#[cfg(feature = "codec-es8388")]
pub struct LiveSink;

#[cfg(feature = "codec-es8388")]
impl PcmSink for LiveSink {
    fn start(&mut self, sample_rate: u32) -> Result<(), ()> {
        if sample_rate != 48_000 || !crate::drivers::audio_es8388::live_start() {
            return Err(());
        }
        Ok(())
    }

    fn write(&mut self, samples: &[i16]) -> Result<(), ()> {
        use crate::drivers::audio_es8388 as codec;
        let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
        let mut off = 0;
        let mut last_progress = crate::arch::aarch64::counter_value();
        let mut last_queued = codec::live_queued();
        while off < samples.len() {
            let n = codec::live_push(&samples[off..]);
            off += n;
            let now = crate::arch::aarch64::counter_value();
            let queued = codec::live_queued();
            if n > 0 || queued < last_queued {
                last_progress = now;
            } else if now.wrapping_sub(last_progress) > freq {
                // A full ring that did not move for a second: the interrupt
                // is not playing.  Give up on live playback for this boot.
                codec::live_latch_off();
                return Err(());
            }
            last_queued = queued;
            if n == 0 {
                crate::kernel::fault::pet_tick();
                core::hint::spin_loop();
            }
        }
        Ok(())
    }

    fn stop(&mut self) {}
}
