//! Whisper log-mel spectrogram (2026-12-01) — pure leaf, host-tested against
//! the Hugging Face `WhisperFeatureExtractor` in `tests/stt_tests.rs`.
//!
//! Matches the reference exactly in shape: input zero-padded to 30 s, periodic
//! Hann window of 400, hop 160, centre framing with reflect padding, power
//! spectrum, 80 Slaney mel bins, last frame dropped, `log10(max(x, 1e-10))`,
//! clamp to `max - 8`, then `(x + 4) / 4`. The filter bank is passed in (it
//! lives in the `.nxstt` pack) — no numeric table is authored in Rust.

use alloc::vec;

pub const SAMPLE_RATE: usize = 16_000;
pub const N_FFT: usize = 400;
pub const HOP: usize = 160;
pub const N_BINS: usize = N_FFT / 2 + 1; // 201
pub const N_MELS: usize = 80;
pub const N_SAMPLES: usize = 30 * SAMPLE_RATE; // 480000
pub const N_FRAMES: usize = N_SAMPLES / HOP; // 3000

/// `samples`: 16 kHz mono in [-1, 1), at most `N_SAMPLES` used.
/// `filters`: `N_MELS x N_BINS` row-major. `out`: `N_MELS x N_FRAMES`,
/// mel-major (row `m` holds all frames of bin `m`, Whisper's layout).
pub fn log_mel(samples: &[f32], filters: &[f32], out: &mut [f32]) {
    assert!(filters.len() >= N_MELS * N_BINS && out.len() >= N_MELS * N_FRAMES);
    let n = samples.len().min(N_SAMPLES);
    let at = |i: isize| -> f32 {
        // Reflect padding of the zero-padded 30 s signal.
        let len = N_SAMPLES as isize;
        let j = if i < 0 {
            -i
        } else if i >= len {
            2 * (len - 1) - i
        } else {
            i
        };
        let j = j as usize;
        if j < n {
            samples[j]
        } else {
            0.0
        }
    };
    let mut window = [0f32; N_FFT];
    let mut cos_t = [0f32; N_FFT];
    let mut sin_t = [0f32; N_FFT];
    for i in 0..N_FFT {
        let ph = 2.0 * core::f64::consts::PI * i as f64 / N_FFT as f64;
        window[i] = (0.5 - 0.5 * libm::cos(ph)) as f32;
        cos_t[i] = libm::cos(ph) as f32;
        sin_t[i] = libm::sin(ph) as f32;
    }
    let mut frame = [0f32; N_FFT];
    let mut power = vec![0f32; N_BINS];
    let mut max = f32::NEG_INFINITY;
    for t in 0..N_FRAMES {
        let start = (t * HOP) as isize - (N_FFT / 2) as isize;
        if start + (N_FFT as isize) < 0 || (start - N_FFT as isize) >= n as isize {
            // Entire frame (incl. reflections near the end) is zero padding.
            frame.fill(0.0);
        } else {
            for i in 0..N_FFT {
                frame[i] = at(start + i as isize) * window[i];
            }
        }
        let silent = frame.iter().all(|&v| v == 0.0);
        for (k, p) in power.iter_mut().enumerate() {
            if silent {
                *p = 0.0;
                continue;
            }
            let (mut re, mut im) = (0f32, 0f32);
            let mut idx = 0usize;
            for &x in &frame {
                re += x * cos_t[idx];
                im -= x * sin_t[idx];
                idx += k;
                if idx >= N_FFT {
                    idx -= N_FFT;
                }
            }
            *p = re * re + im * im;
        }
        for m in 0..N_MELS {
            let row = &filters[m * N_BINS..(m + 1) * N_BINS];
            let mut acc = 0f32;
            for (f, p) in row.iter().zip(power.iter()) {
                acc += f * p;
            }
            let v = libm::log10f(acc.max(1e-10));
            max = max.max(v);
            out[m * N_FRAMES + t] = v;
        }
    }
    let floor = max - 8.0;
    for v in &mut out[..N_MELS * N_FRAMES] {
        *v = (v.max(floor) + 4.0) / 4.0;
    }
}
