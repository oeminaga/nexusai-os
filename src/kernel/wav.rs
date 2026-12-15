//! RIFF/WAVE parsing for speech-to-text input (2026-12-01) — pure leaf, no
//! kernel dependencies, host-tested in `tests/stt_tests.rs`.
//!
//! Accepts 16-bit integer PCM only (format tag 1, or WAVE_FORMAT_EXTENSIBLE
//! whose subformat GUID starts with tag 1). Float, 8-bit and compressed
//! formats are refused with `UnsupportedFormat` rather than decoded wrongly:
//! a mis-read sample format feeds noise to Whisper, which then hallucinates
//! fluent text — worse than a clear refusal on a medical device.

use alloc::vec::Vec;
use core::ops::Range;

/// Whisper's fixed input rate.
pub const TARGET_RATE: u32 = 16_000;
pub const MIN_RATE: u32 = 8_000;
pub const MAX_RATE: u32 = 192_000;
pub const MAX_CHANNELS: u16 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WavError {
    TooShort,
    NotRiff,
    UnsupportedFormat,
    BadChunk,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavInfo {
    pub sample_rate: u32,
    pub channels: u16,
    /// Byte range of the PCM payload inside the file (clamped to the file
    /// end when the data chunk header over-states its length — recorders
    /// cut off by power loss leave exactly that).
    pub data: Range<usize>,
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// Parse the RIFF header and locate `fmt ` + `data`.
pub fn parse(b: &[u8]) -> Result<WavInfo, WavError> {
    if b.len() < 12 {
        return Err(WavError::TooShort);
    }
    if &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err(WavError::NotRiff);
    }
    let mut pos = 12usize;
    let mut fmt: Option<(u32, u16)> = None;
    while pos + 8 <= b.len() {
        let id = &b[pos..pos + 4];
        let len = u32_at(b, pos + 4) as usize;
        let body = pos + 8;
        if id == b"fmt " {
            if len < 16 || body + len > b.len() {
                return Err(WavError::BadChunk);
            }
            let mut tag = u16_at(b, body);
            let channels = u16_at(b, body + 2);
            let rate = u32_at(b, body + 4);
            let bits = u16_at(b, body + 14);
            if tag == 0xFFFE {
                // cbSize(2) validBits(2) mask(4) then the subformat GUID,
                // whose first two bytes are the classic format tag.
                if len < 40 {
                    return Err(WavError::BadChunk);
                }
                tag = u16_at(b, body + 24);
            }
            // Rate and channel bounds (security review 2026-12-01): the
            // resample loop costs output samples x channels, and a forged
            // header (1 Hz, 65535 channels) stalled the console core until
            // the watchdog fired. Real recorders sit well inside these.
            if tag != 1
                || bits != 16
                || !(1..=MAX_CHANNELS).contains(&channels)
                || !(MIN_RATE..=MAX_RATE).contains(&rate)
            {
                return Err(WavError::UnsupportedFormat);
            }
            fmt = Some((rate, channels));
        } else if id == b"data" {
            let (sample_rate, channels) = fmt.ok_or(WavError::BadChunk)?;
            let end = body.saturating_add(len).min(b.len());
            // Whole frames only.
            let frame = usize::from(channels) * 2;
            let end = body + (end - body) / frame * frame;
            return Ok(WavInfo {
                sample_rate,
                channels,
                data: body..end,
            });
        }
        // Chunks are padded to even length.
        pos = body.saturating_add(len).saturating_add(len & 1);
    }
    Err(WavError::BadChunk)
}

/// Mix to mono, scale to [-1, 1) and linearly resample to 16 kHz, appending
/// to `out` (cleared first). Stops after `max_samples` output samples and
/// returns `true` when input was dropped (the 30 s Whisper window).
pub fn to_mono_16k_f32(b: &[u8], info: &WavInfo, out: &mut Vec<f32>, max_samples: usize) -> bool {
    out.clear();
    let ch = usize::from(info.channels);
    let pcm = &b[info.data.clone()];
    let frames = pcm.len() / (2 * ch);
    let mono = |i: usize| -> f32 {
        let mut acc = 0i32;
        for c in 0..ch {
            let o = (i * ch + c) * 2;
            acc += i32::from(i16::from_le_bytes([pcm[o], pcm[o + 1]]));
        }
        acc as f32 / (32768.0 * ch as f32)
    };
    if frames == 0 {
        return false;
    }
    let rate = u64::from(info.sample_rate);
    let out_len = (frames as u64 * u64::from(TARGET_RATE) / rate) as usize;
    let n = out_len.min(max_samples);
    out.reserve(n);
    for k in 0..n {
        // Source position k * rate / 16000 in 32.32 fixed point.
        let num = k as u64 * rate;
        let i = (num / u64::from(TARGET_RATE)) as usize;
        let frac = (num % u64::from(TARGET_RATE)) as f32 / TARGET_RATE as f32;
        let a = mono(i);
        let v = if frac > 0.0 && i + 1 < frames {
            a + (mono(i + 1) - a) * frac
        } else {
            a
        };
        out.push(v);
    }
    out_len > max_samples
}

/// Describe raw interleaved 16-bit LE PCM held in memory (live capture,
/// 2026-12-02) with the same bounds a WAV header must meet, so in-memory
/// audio cannot bypass the rate/channel limits.
pub fn raw_info(len: usize, sample_rate: u32, channels: u16) -> Result<WavInfo, WavError> {
    if !(1..=MAX_CHANNELS).contains(&channels) || !(MIN_RATE..=MAX_RATE).contains(&sample_rate) {
        return Err(WavError::UnsupportedFormat);
    }
    let frame = usize::from(channels) * 2;
    let end = len / frame * frame;
    if end == 0 {
        return Err(WavError::TooShort);
    }
    Ok(WavInfo {
        sample_rate,
        channels,
        data: 0..end,
    })
}
