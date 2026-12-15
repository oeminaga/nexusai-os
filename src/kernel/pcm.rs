//! PCM primitives + `PcmSink` trait — leaf module, zero kernel dependencies,
//! host-testable via `tests/kernel_unit_tests.rs` `#[path]` mount.
//!
//! `PcmSink` is the seam between voice sources (tone, TTS) and audio outputs
//! (ES8316 jack now; A2DP in Milestone 3). Sinks take MONO i16 at a source
//! sample rate and own channel layout + pacing.

pub trait PcmSink {
    /// Prepare the sink for a stream at `sample_rate` Hz mono.
    fn start(&mut self, sample_rate: u32) -> Result<(), ()>;
    /// Blocking write: returns once every sample is accepted downstream.
    fn write(&mut self, samples: &[i16]) -> Result<(), ()>;
    fn stop(&mut self);
}

/// Amplitude ~= 0.5 full scale: audible, no clipping headroom risk.
const TONE_AMPLITUDE: i32 = 16000;

/// Quarter-wave sine table, Q15. 64 entries → <0.2% THD, plenty for a
/// bring-up tone.
const QSIN: [i16; 65] = {
    // sin(i/64 * pi/2) * 32767, precomputed (const fn trig unavailable).
    [
        0, 804, 1608, 2410, 3212, 4011, 4808, 5602, 6393, 7179, 7962, 8739, 9512, 10278, 11039,
        11793, 12539, 13279, 14010, 14732, 15446, 16151, 16846, 17530, 18204, 18868, 19519, 20159,
        20787, 21403, 22005, 22594, 23170, 23731, 24279, 24811, 25329, 25832, 26319, 26790, 27245,
        27683, 28105, 28510, 28898, 29268, 29621, 29956, 30273, 30571, 30852, 31113, 31356, 31580,
        31785, 31971, 32137, 32285, 32412, 32521, 32609, 32678, 32728, 32757, 32767,
    ]
};

fn sin_q15(phase: u32) -> i32 {
    // phase: full turn = 2^32. Fold into quadrant + 6-bit index + lerp.
    let quad = (phase >> 30) & 3;
    let idx_frac = (phase >> 8) & 0x003F_FFFF; // 22 bits within quadrant
    let (idx_frac, negate) = match quad {
        0 => (idx_frac, false),
        1 => (0x0040_0000 - idx_frac, false),
        2 => (idx_frac, true),
        _ => (0x0040_0000 - idx_frac, true),
    };
    let i = (idx_frac >> 16) as usize; // 0..=64
    let frac = (idx_frac & 0xFFFF) as i32;
    let a = i32::from(QSIN[i]);
    let b = i32::from(QSIN[(i + 1).min(64)]);
    let v = a + (((b - a) * frac) >> 16);
    if negate {
        -v
    } else {
        v
    }
}

/// Fill `out` with a sine at `freq_hz`; `phase` carries across calls.
pub fn sine_i16(freq_hz: u32, sample_rate: u32, out: &mut [i16], phase: &mut u32) {
    let step = (u64::from(freq_hz) << 32) / u64::from(sample_rate);
    for s in out.iter_mut() {
        *s = ((sin_q15(*phase) * TONE_AMPLITUDE) >> 15) as i16;
        *phase = phase.wrapping_add(step as u32);
    }
}

/// 22050 Hz → 48000 Hz step, 32.32 fixed point (input-sample units per
/// output sample): `22050 * 2^32 / 48000`.
const RESAMPLE_STEP_22K05_TO_48K: u64 = (22_050u64 << 32) / 48_000u64;

/// Resample mono i16 PCM from 22050 Hz to 48000 Hz via linear interpolation
/// with a 32.32 fixed-point phase accumulator. `out` is cleared and filled
/// with the resampled buffer (length ≈ `input.len() * 48000 / 22050`, exact
/// division when `input.len()` is a multiple of 441/48000's reduced ratio —
/// off by at most one sample otherwise from integer truncation).
///
/// This is a one-shot, whole-buffer transform: each call starts the phase
/// accumulator at zero, so it is meant to be called once per synthesized
/// utterance (buffered in full by the caller) rather than incrementally
/// across a stream of small chunks — the two-argument signature has nowhere
/// to carry phase state between calls, and Milestone 1's one-shot ~3 s TTS
/// cap keeps a whole-utterance buffer small (≤ ~66k i16 samples).
pub fn resample_22k05_to_48k(input: &[i16], out: &mut alloc::vec::Vec<i16>) {
    out.clear();
    if input.is_empty() {
        return;
    }
    let last_idx = input.len() - 1;
    if last_idx == 0 {
        // Single input sample: no interpolation possible; hold it for the
        // duration implied by the ratio.
        let n = ((input.len() as u64 * 48_000) / 22_050).max(1) as usize;
        out.resize(n, input[0]);
        return;
    }
    let out_len = ((input.len() as u64 * 48_000) / 22_050) as usize;
    out.reserve(out_len);
    let mut pos: u64 = 0; // 32.32 fixed-point index into `input`
    for _ in 0..out_len {
        let idx = (pos >> 32) as usize;
        if idx >= last_idx {
            out.push(input[last_idx]);
        } else {
            let frac = (pos & 0xFFFF_FFFF) as i64; // 0..2^32, Q32 fraction
            let a = i64::from(input[idx]);
            let b = i64::from(input[idx + 1]);
            let v = a + (((b - a) * frac) >> 32);
            out.push(v as i16);
        }
        pos += RESAMPLE_STEP_22K05_TO_48K;
    }
}

/// Interleave mono i16 → stereo (L=R) little-endian bytes.
/// Returns bytes written; `out` must hold `samples.len() * 4`.
pub fn mono_i16_to_stereo_le(samples: &[i16], out: &mut [u8]) -> usize {
    let mut n = 0;
    for &s in samples {
        let le = s.to_le_bytes();
        out[n] = le[0];
        out[n + 1] = le[1];
        out[n + 2] = le[0];
        out[n + 3] = le[1];
        n += 4;
    }
    n
}
