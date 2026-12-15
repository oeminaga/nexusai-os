# TTS Wired Voice (Milestone 1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `say "<text>"` on the serial console renders neural TTS speech through the Orange Pi 5B headphone jack (ES8316), establishing the voice path that Milestone 3 later redirects to AirPods.

**Architecture:** A Piper/VITS voice is converted on the host into a custom `.nxtts` pack (f16 weights, blob-at-LBA delivery, mirroring `.nxllm`). In-kernel, a new `tts_engine` runs the VITS graph on CPU using new NEON-friendly ops (`tts_ops`: LayerNorm, conv1d, transposed conv1d, matmul) plus existing `llm_numerics` primitives. Text becomes phoneme IDs via a host-precomputed lexicon. PCM flows through a new `PcmSink` trait whose first implementation (`JackSink`) paces the ES8316 PIO FIFO.

**Tech Stack:** Rust `no_std` (aarch64-unknown-none), NEON intrinsics with scalar fallback, host tests via `cargo test-host` (`tests/kernel_unit_tests.rs` `#[path]`-mount pattern), Python tools (`onnx`, `onnxruntime`, `piper-phonemize`) in `tools/`.

## Global Constraints

- Spec: `docs/superpowers/specs/2026-07-11-airpods-a2dp-voice-design.md` (Milestone 1 only).
- All new kernel-side numeric/parsing modules MUST be leaf modules (zero kernel imports) so they can be `#[path]`-mounted into `tests/kernel_unit_tests.rs`. Header comment must say so (match `src/kernel/llm_model_arch.rs:1-12` style).
- Driver-layer errors: `Result<(), ()>`. Engine-layer errors: a typed enum with `.as_str()` (match `EngineErrorCode` style).
- No heap in hot audio loops beyond pre-allocated buffers; no `std`.
- Every task: run `cargo test-host --quiet <filter>` AND `cargo build --target aarch64-unknown-none` before committing (pre-commit runs `cargo fmt --check` + aarch64 `cargo check`; run `cargo fmt` first).
- Voice model: Piper `en_US-lessac-medium` (22.05 kHz mono, hidden dim 192). All fixture tolerances: max abs error ≤ 1e-3 vs float32 reference unless stated.
- CLI verb `say` must be added to `KNOWN_COMMANDS` (`src/kernel/cli.rs:1604`) or console-synthesis routing swallows it as LLM chat.

---

### Task 1: Tone generator, `PcmSink` trait, `JackSink`, `say tone`

Proves the entire audio output path on silicon before any TTS exists.

**Files:**
- Create: `src/kernel/pcm.rs` (leaf: PcmSink trait + sine generator + i16 packing)
- Create: `src/kernel/jack_sink.rs` (JackSink over `drivers::audio_es8316` free functions)
- Modify: `src/kernel/mod.rs` (add `pub mod pcm;` and `pub mod jack_sink;` in the flat list)
- Modify: `src/kernel/cli.rs` (add `say` arm + `KNOWN_COMMANDS` entry + help line)
- Test: `tests/kernel_unit_tests.rs` (mount `pcm` via `#[path]`)

**Interfaces:**
- Consumes: `drivers::audio_es8316::{audio_init, audio_play_start, audio_write_samples, audio_set_volume}` (`src/drivers/audio_es8316.rs:531-572`).
- Produces: `trait PcmSink { fn start(&mut self, sample_rate: u32) -> Result<(), ()>; fn write(&mut self, samples: &[i16]) -> Result<(), ()>; fn stop(&mut self); }` — mono i16; sinks handle channel duplication. `pub fn sine_i16(freq_hz: u32, sample_rate: u32, out: &mut [i16], phase: &mut u32)`. `pub struct JackSink; impl PcmSink for JackSink`. Task 8 consumes both.

- [ ] **Step 1: Write the failing test**

Append to `tests/kernel_unit_tests.rs` (near the other `#[path]` mounts, ~line 107):

```rust
#[path = "../src/kernel/pcm.rs"]
mod pcm;

mod pcm_tests {
    use super::pcm;

    #[test]
    fn sine_440_at_48k_has_expected_period_and_amplitude() {
        let mut buf = [0i16; 48_000];
        let mut phase = 0u32;
        pcm::sine_i16(440, 48_000, &mut buf, &mut phase);
        // Peak near i16::MAX * 0.5 (headroom), zero crossings ~880/sec.
        let peak = buf.iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!((15000..=17000).contains(&peak), "peak {peak}");
        let crossings = buf.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
        assert!((870..=890).contains(&crossings), "crossings {crossings}");
    }

    #[test]
    fn sine_phase_continues_across_calls() {
        let mut a = [0i16; 100];
        let mut b = [0i16; 100];
        let mut whole = [0i16; 200];
        let (mut p1, mut p2) = (0u32, 0u32);
        pcm::sine_i16(1000, 22_050, &mut a, &mut p1);
        pcm::sine_i16(1000, 22_050, &mut b, &mut p1);
        pcm::sine_i16(1000, 22_050, &mut whole, &mut p2);
        assert_eq!(&whole[..100], &a);
        assert_eq!(&whole[100..], &b);
    }

    #[test]
    fn mono_to_stereo_interleave_le_bytes() {
        let mono = [1000i16, -2000];
        let mut out = [0u8; 8];
        let n = pcm::mono_i16_to_stereo_le(&mono, &mut out);
        assert_eq!(n, 8);
        assert_eq!(out, [0xE8, 0x03, 0xE8, 0x03, 0x30, 0xF8, 0x30, 0xF8]);
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host --quiet pcm_tests 2>&1 | tail -5`
Expected: compile FAIL, `file not found for module pcm`.

- [ ] **Step 3: Write minimal implementation**

Create `src/kernel/pcm.rs`:

```rust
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
        0, 804, 1608, 2410, 3212, 4011, 4808, 5602, 6393, 7179, 7962, 8739,
        9512, 10278, 11039, 11793, 12539, 13279, 14010, 14732, 15446, 16151,
        16846, 17530, 18204, 18868, 19519, 20159, 20787, 21403, 22005, 22594,
        23170, 23731, 24279, 24811, 25329, 25832, 26319, 26790, 27245, 27683,
        28105, 28510, 28898, 29268, 29621, 29956, 30273, 30571, 30852, 31113,
        31356, 31580, 31785, 31971, 32137, 32285, 32412, 32521, 32609, 32678,
        32728, 32757, 32767,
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
    let a = QSIN[i] as i32;
    let b = QSIN[(i + 1).min(64)] as i32;
    let v = a + (((b - a) * frac) >> 16);
    if negate { -v } else { v }
}

/// Fill `out` with a sine at `freq_hz`; `phase` carries across calls.
pub fn sine_i16(freq_hz: u32, sample_rate: u32, out: &mut [i16], phase: &mut u32) {
    let step = ((freq_hz as u64) << 32) / sample_rate as u64;
    for s in out.iter_mut() {
        *s = ((sin_q15(*phase) * TONE_AMPLITUDE) >> 15) as i16;
        *phase = phase.wrapping_add(step as u32);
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
```

Add `pub mod pcm;` to `src/kernel/mod.rs` (alphabetical position in the flat list).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test-host --quiet pcm_tests 2>&1 | tail -5`
Expected: `test result: ok. 3 passed`

- [ ] **Step 5: JackSink (no host test — MMIO; verified on target in Step 7)**

Create `src/kernel/jack_sink.rs`:

```rust
//! `PcmSink` implementation for the ES8316 headphone jack.
//!
//! `audio_write_samples` is PIO into the I2S1 TX FIFO (32 entries) and
//! returns a short count when full — this sink loops until drained, which
//! paces playback at the hardware sample clock.

use super::pcm::{mono_i16_to_stereo_le, PcmSink};
use crate::drivers::audio_es8316;

const CHUNK_FRAMES: usize = 256;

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
        if !audio_es8316::ENABLED {
            return Err(());
        }
        // ES8316 path is configured stereo 16-bit; mono sources are
        // duplicated in write().
        if !audio_es8316::audio_init(sample_rate, 2, 16) {
            return Err(());
        }
        let _ = audio_es8316::audio_set_volume(24); // ~-12 dB, safe default
        if !audio_es8316::audio_play_start() {
            return Err(());
        }
        self.started = true;
        Ok(())
    }

    fn write(&mut self, samples: &[i16]) -> Result<(), ()> {
        if !self.started {
            return Err(());
        }
        let mut bytes = [0u8; CHUNK_FRAMES * 4];
        for chunk in samples.chunks(CHUNK_FRAMES) {
            let n = mono_i16_to_stereo_le(chunk, &mut bytes);
            let mut off = 0;
            while off < n {
                let wrote = audio_es8316::audio_write_samples(&bytes[off..n]);
                if wrote == 0 {
                    core::hint::spin_loop(); // FIFO full: wait for drain
                }
                off += wrote;
            }
        }
        Ok(())
    }

    fn stop(&mut self) {
        self.started = false;
        // play_stop via singleton wrapper if present; otherwise leave DAC
        // running (idle FIFO outputs silence).
    }
}
```

Check `src/drivers/audio_es8316.rs:554-572` for an `audio_play_stop` wrapper; if one exists, call it in `stop()`. Add `pub mod jack_sink;` to `src/kernel/mod.rs`.

- [ ] **Step 6: CLI verb `say` with `tone` subcommand**

In `src/kernel/cli.rs`:

1. Add `b"say"` to the `KNOWN_COMMANDS` array (starts line 1604).
2. In `execute_command_impl` (line 33515), add an arm following the `npu` pattern at 33556:

```rust
} else if name == b"say" {
    let (sub, _rest) = crate::kernel::console_predicates::split_once_space(args);
    if sub == b"tone" {
        write_say_tone(uart);
    } else if sub.is_empty() {
        uart.write_line("usage: say tone   (TTS arrives in a later task)");
    } else {
        uart.write_line("say: TTS not yet implemented; try: say tone");
    }
```

3. Add the handler near the other `write_*` helpers:

```rust
fn write_say_tone(uart: &mut drivers::uart::Uart) {
    use crate::kernel::jack_sink::JackSink;
    use crate::kernel::pcm::{sine_i16, PcmSink};
    let mut sink = JackSink::new();
    if sink.start(48_000).is_err() {
        uart.write_line("say: audio unavailable (ES8316 disabled or init failed)");
        return;
    }
    uart.write_line("say: 440 Hz for 2s...");
    let mut buf = [0i16; 480];
    let mut phase = 0u32;
    for _ in 0..200 {
        sine_i16(440, 48_000, &mut buf, &mut phase);
        if sink.write(&buf).is_err() {
            uart.write_line("say: write failed");
            break;
        }
    }
    sink.stop();
    uart.write_line("say: done");
}
```

4. Add `say` to `write_help` output.

- [ ] **Step 7: Build for target and verify**

Run: `cargo fmt && cargo test-host --quiet pcm_tests && cargo build --target aarch64-unknown-none 2>&1 | tail -3`
Expected: tests pass, build succeeds.
On hardware (when available): flash per `make image-orangepi-5b-uboot` flow, run `say tone` on the serial console (see memory note: `picocom -b 1500000 /dev/tty.usbserial-*`), expect a 2-second 440 Hz tone from the jack. QEMU: `say tone` must print `audio unavailable` (ES8316 not present) — not crash.

- [ ] **Step 8: Commit**

```bash
git add src/kernel/pcm.rs src/kernel/jack_sink.rs src/kernel/mod.rs src/kernel/cli.rs tests/kernel_unit_tests.rs
git commit -m "feat(audio): PcmSink trait, JackSink, and 'say tone' bring-up verb"
```

---

### Task 2: `.nxtts` pack format — header leaf module + host converter

**Files:**
- Create: `src/kernel/tts_pack_header.rs` (leaf)
- Create: `tools/vits_to_nxtts.py`
- Modify: `src/kernel/mod.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: Piper voice files `en_US-lessac-medium.onnx` + `.onnx.json` (downloaded by the tool, HuggingFace `rhasspy/piper-voices`).
- Produces: `pub const TTS_PACK_MAGIC: &[u8; 8] = b"NXTTSPK1"`, `pub struct TtsPackHeader { pub sample_rate: u32, pub phoneme_count: u32, pub hidden_dim: u32, pub tensor_count: u32, pub dir_offset: u32, pub data_offset: u32 }`, `pub fn parse_tts_header(bytes: &[u8]) -> Result<TtsPackHeader, TtsPackError>`, and `pub struct TensorEntry { pub name_hash: u32, pub rank: u8, pub dims: [u32; 4], pub offset: u64, pub byte_len: u64 }` with `pub fn parse_tensor_entry(bytes: &[u8]) -> Result<TensorEntry, TtsPackError>` and `pub fn fnv1a(name: &[u8]) -> u32`. All weights stored f16 LE; directory entries fixed 40 bytes each at `dir_offset`. Tasks 5–7 look tensors up by `fnv1a(b"enc_p.encoder.attn_layers.0.emb_rel_k")`-style hashes.

- [ ] **Step 1: Write the failing test**

Append to `tests/kernel_unit_tests.rs`:

```rust
#[path = "../src/kernel/tts_pack_header.rs"]
mod tts_pack_header;

mod tts_pack_tests {
    use super::tts_pack_header as tp;

    fn header_bytes() -> [u8; 32] {
        let mut b = [0u8; 32];
        b[..8].copy_from_slice(b"NXTTSPK1");
        b[8..12].copy_from_slice(&22050u32.to_le_bytes());
        b[12..16].copy_from_slice(&256u32.to_le_bytes()); // phonemes
        b[16..20].copy_from_slice(&192u32.to_le_bytes()); // hidden
        b[20..24].copy_from_slice(&300u32.to_le_bytes()); // tensors
        b[24..28].copy_from_slice(&32u32.to_le_bytes()); // dir_offset
        b[28..32].copy_from_slice(&12032u32.to_le_bytes()); // data_offset
        b
    }

    #[test]
    fn parses_valid_header() {
        let h = tp::parse_tts_header(&header_bytes()).unwrap();
        assert_eq!(h.sample_rate, 22050);
        assert_eq!(h.hidden_dim, 192);
        assert_eq!(h.tensor_count, 300);
    }

    #[test]
    fn rejects_bad_magic_and_short_input() {
        let mut b = header_bytes();
        b[0] = b'X';
        assert!(tp::parse_tts_header(&b).is_err());
        assert!(tp::parse_tts_header(&b[..16]).is_err());
    }

    #[test]
    fn tensor_entry_roundtrip_and_hash() {
        let mut e = [0u8; 40];
        e[..4].copy_from_slice(&tp::fnv1a(b"dec.conv_pre.weight").to_le_bytes());
        e[4] = 3;
        e[8..12].copy_from_slice(&512u32.to_le_bytes());
        e[12..16].copy_from_slice(&192u32.to_le_bytes());
        e[16..20].copy_from_slice(&7u32.to_le_bytes());
        e[24..32].copy_from_slice(&4096u64.to_le_bytes());
        e[32..40].copy_from_slice(&(512u64 * 192 * 7 * 2).to_le_bytes());
        let t = tp::parse_tensor_entry(&e).unwrap();
        assert_eq!(t.rank, 3);
        assert_eq!(t.dims[..3], [512, 192, 7]);
        assert_eq!(t.offset, 4096);
        assert_ne!(tp::fnv1a(b"a"), tp::fnv1a(b"b"));
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test-host --quiet tts_pack_tests 2>&1 | tail -5`
Expected: compile FAIL, module not found.

- [ ] **Step 3: Write minimal implementation**

Create `src/kernel/tts_pack_header.rs`:

```rust
//! `.nxtts` pack header/directory parsing — leaf module, zero kernel
//! dependencies, host-testable. Layout (all LE):
//!   [0..8)  magic "NXTTSPK1"
//!   [8..12) sample_rate  [12..16) phoneme_count
//!   [16..20) hidden_dim  [20..24) tensor_count
//!   [24..28) dir_offset  [28..32) data_offset
//! Directory: tensor_count × 40-byte entries at dir_offset:
//!   [0..4) fnv1a(name) [4] rank [5..8) pad
//!   [8..24) dims[4] u32  [24..32) offset u64  [32..40) byte_len u64
//! Tensor data: f16 LE, 64-byte aligned, offsets relative to data_offset.

pub const TTS_PACK_MAGIC: &[u8; 8] = b"NXTTSPK1";
pub const HEADER_BYTES: usize = 32;
pub const TENSOR_ENTRY_BYTES: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TtsPackError {
    TooShort,
    BadMagic,
    BadField,
}

#[derive(Debug, Clone, Copy)]
pub struct TtsPackHeader {
    pub sample_rate: u32,
    pub phoneme_count: u32,
    pub hidden_dim: u32,
    pub tensor_count: u32,
    pub dir_offset: u32,
    pub data_offset: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct TensorEntry {
    pub name_hash: u32,
    pub rank: u8,
    pub dims: [u32; 4],
    pub offset: u64,
    pub byte_len: u64,
}

fn u32le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn u64le(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}

pub fn fnv1a(name: &[u8]) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for &c in name {
        h ^= c as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

pub fn parse_tts_header(bytes: &[u8]) -> Result<TtsPackHeader, TtsPackError> {
    if bytes.len() < HEADER_BYTES {
        return Err(TtsPackError::TooShort);
    }
    if &bytes[..8] != TTS_PACK_MAGIC {
        return Err(TtsPackError::BadMagic);
    }
    let h = TtsPackHeader {
        sample_rate: u32le(bytes, 8),
        phoneme_count: u32le(bytes, 12),
        hidden_dim: u32le(bytes, 16),
        tensor_count: u32le(bytes, 20),
        dir_offset: u32le(bytes, 24),
        data_offset: u32le(bytes, 28),
    };
    if h.sample_rate == 0 || h.tensor_count == 0 || h.dir_offset < HEADER_BYTES as u32 {
        return Err(TtsPackError::BadField);
    }
    Ok(h)
}

pub fn parse_tensor_entry(bytes: &[u8]) -> Result<TensorEntry, TtsPackError> {
    if bytes.len() < TENSOR_ENTRY_BYTES {
        return Err(TtsPackError::TooShort);
    }
    let rank = bytes[4];
    if rank == 0 || rank > 4 {
        return Err(TtsPackError::BadField);
    }
    Ok(TensorEntry {
        name_hash: u32le(bytes, 0),
        rank,
        dims: [u32le(bytes, 8), u32le(bytes, 12), u32le(bytes, 16), u32le(bytes, 20)],
        offset: u64le(bytes, 24),
        byte_len: u64le(bytes, 32),
    })
}
```

Add `pub mod tts_pack_header;` to `src/kernel/mod.rs`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test-host --quiet tts_pack_tests 2>&1 | tail -3`
Expected: `3 passed`.

- [ ] **Step 5: Host converter**

Create `tools/vits_to_nxtts.py`. Follow the structure of `tools/gguf_to_nxllm.py` (argparse, explicit errors). Core requirements:

```python
#!/usr/bin/env python3
"""Convert a Piper VITS voice (.onnx + .onnx.json) to a .nxtts pack.

The kernel never reads ONNX; it sees only the hardened .nxtts format.
Weights are extracted from the ONNX initializer list by name, cast to
float16, 64-byte aligned. Directory keys are FNV-1a hashes of the
original initializer names (collision-checked here at build time).

Usage:
  python3 tools/vits_to_nxtts.py voice.onnx voice.onnx.json out.nxtts
"""
import json, struct, sys
import numpy as np
import onnx
from onnx import numpy_helper

MAGIC = b"NXTTSPK1"

def fnv1a(name: bytes) -> int:
    h = 0x811C9DC5
    for c in name:
        h = ((h ^ c) * 0x01000193) & 0xFFFFFFFF
    return h

def main(onnx_path, json_path, out_path):
    cfg = json.load(open(json_path))
    sample_rate = cfg["audio"]["sample_rate"]
    phoneme_count = cfg["num_symbols"]
    hidden_dim = 192  # lessac-medium; assert from a known tensor below
    model = onnx.load(onnx_path)
    tensors = []  # (name, np_array f16)
    seen = {}
    for init in model.graph.initializer:
        arr = numpy_helper.to_array(init).astype(np.float16)
        h = fnv1a(init.name.encode())
        if h in seen:
            sys.exit(f"FNV collision: {init.name} vs {seen[h]}")
        seen[h] = init.name
        tensors.append((init.name, h, arr))
    # ... write header (32B), directory (40B/entry), 64B-aligned f16 data;
    # emit a manifest json next to out_path mapping name->hash->dims for
    # fixture generation and kernel-side constant generation.
```

Complete the writer per the layout in `tts_pack_header.rs`'s doc comment (header fields, 40-byte entries, offsets relative to `data_offset`). Also emit `out.nxtts.manifest.json` (`{name: {hash, dims, offset}}`).

- [ ] **Step 6: Converter smoke test on the real voice**

Run:
```bash
cd /path/to/nexusai-os && .venv/bin/pip install onnx onnxruntime piper-phonemize numpy 2>&1 | tail -1
mkdir -p assets/tts && curl -L -o assets/tts/en_US-lessac-medium.onnx 'https://huggingface.co/rhasspy/piper-voices/resolve/main/en/en_US/lessac/medium/en_US-lessac-medium.onnx'
curl -L -o assets/tts/en_US-lessac-medium.onnx.json 'https://huggingface.co/rhasspy/piper-voices/resolve/main/en/en_US/lessac/medium/en_US-lessac-medium.onnx.json'
.venv/bin/python tools/vits_to_nxtts.py assets/tts/en_US-lessac-medium.onnx assets/tts/en_US-lessac-medium.onnx.json /tmp/voice.nxtts && ls -la /tmp/voice.nxtts
```
Expected: pack written, ~30–65 MB, tensor count printed, no collisions. Add `assets/tts/*.onnx*` to `.gitignore` (packs are staged like LLM blobs, not committed).

- [ ] **Step 7: Commit**

```bash
git add src/kernel/tts_pack_header.rs src/kernel/mod.rs tools/vits_to_nxtts.py tests/kernel_unit_tests.rs .gitignore
git commit -m "feat(tts): .nxtts pack format — header leaf module + Piper ONNX converter"
```

---

### Task 3: CPU ops for VITS — `tts_ops` leaf module with golden-vector tests

The dominant kernel gap: LayerNorm, conv1d (dilated/grouped), transposed conv1d, small matmul, LeakyReLU. Golden vectors come from NumPy via a fixtures generator so host tests are exact-reference.

**Files:**
- Create: `src/kernel/tts_ops.rs` (leaf)
- Create: `tools/gen_tts_op_fixtures.py`
- Create: `tests/fixtures/tts_ops/` (small `.bin` f32 fixtures, committed — keep each < 64 KB)
- Modify: `src/kernel/mod.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: nothing kernel-side (leaf).
- Produces (all f32, channel-major layout `[channels][time]`, weights passed as `&[f32]` — callers dequantize f16 rows via existing `llm_numerics` helpers):
```rust
pub fn layer_norm(x: &mut [f32], time: usize, channels: usize, gamma: &[f32], beta: &[f32]);
pub fn leaky_relu(x: &mut [f32], slope: f32);
pub fn conv1d(input: &[f32], in_ch: usize, time: usize,
              weight: &[f32], bias: Option<&[f32]>, out_ch: usize,
              kernel: usize, dilation: usize, pad: usize, groups: usize,
              out: &mut [f32]) -> usize; // returns out_time
pub fn conv_transpose1d(input: &[f32], in_ch: usize, time: usize,
              weight: &[f32], bias: Option<&[f32]>, out_ch: usize,
              kernel: usize, stride: usize, pad: usize,
              out: &mut [f32]) -> usize;
pub fn matmul(a: &[f32], m: usize, k: usize, b: &[f32], n: usize, out: &mut [f32]);
pub fn tanh_approx(x: f32) -> f32;
pub fn sigmoid(x: f32) -> f32;
```
Weight layouts match PyTorch/ONNX: conv1d `[out_ch][in_ch/groups][kernel]`, conv_transpose1d `[in_ch][out_ch][kernel]`. Tasks 5–7 call these.

- [ ] **Step 1: Fixtures generator**

Create `tools/gen_tts_op_fixtures.py`:

```python
#!/usr/bin/env python3
"""Golden vectors for tts_ops host tests. Deterministic (seed 7).
Each case: inputs, params, expected output, flat f32 LE .bin files +
a cases.json describing shapes. Reference impls: numpy + manual loops
matching PyTorch semantics (verified against torch where installed)."""
import json, numpy as np
rng = np.random.default_rng(7)
out_dir = "tests/fixtures/tts_ops"
# Cases (keep tiny): conv1d k=3 d=1 pad=1 groups=1 (in 4ch x 16t -> 6ch);
# conv1d k=5 d=3 pad=6 (WaveNet-style); conv1d groups=in_ch (depthwise);
# conv_transpose1d k=16 stride=8 pad=4 (HiFi-GAN upsample geometry);
# layer_norm 16t x 8ch; matmul 4x8 @ 8x5.
# ... write each as name.input.bin/name.weight.bin/name.expected.bin
```

Implement reference conv/conv-transpose with explicit loops (PyTorch semantics: `out_time = time + 2*pad - dilation*(kernel-1) - 1 + 1` for conv; `out_time = (time-1)*stride - 2*pad + kernel` for transpose). Run it; commit the fixtures.

Run: `.venv/bin/python tools/gen_tts_op_fixtures.py && ls tests/fixtures/tts_ops/`
Expected: ~6 cases × 3–4 files each, all small.

- [ ] **Step 2: Write the failing tests**

Append to `tests/kernel_unit_tests.rs`:

```rust
#[path = "../src/kernel/tts_ops.rs"]
mod tts_ops;

mod tts_ops_tests {
    use super::tts_ops as ops;

    fn load_f32(path: &str) -> Vec<f32> {
        let bytes = std::fs::read(format!("tests/fixtures/tts_ops/{path}")).unwrap();
        bytes.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect()
    }
    fn assert_close(got: &[f32], want: &[f32]) {
        assert_eq!(got.len(), want.len());
        for (i, (g, w)) in got.iter().zip(want).enumerate() {
            assert!((g - w).abs() <= 1e-4 + 1e-4 * w.abs(), "idx {i}: {g} vs {w}");
        }
    }

    #[test]
    fn conv1d_k3_matches_reference() {
        let (input, weight, bias, want) = (
            load_f32("conv_k3.input.bin"), load_f32("conv_k3.weight.bin"),
            load_f32("conv_k3.bias.bin"), load_f32("conv_k3.expected.bin"));
        let mut out = vec![0f32; want.len()];
        let t = ops::conv1d(&input, 4, 16, &weight, Some(&bias), 6, 3, 1, 1, 1, &mut out);
        assert_eq!(t, 16);
        assert_close(&out, &want);
    }

    #[test]
    fn conv1d_dilated_matches_reference() { /* conv_k5d3 fixture, same shape */
        let (input, weight, want) = (
            load_f32("conv_k5d3.input.bin"), load_f32("conv_k5d3.weight.bin"),
            load_f32("conv_k5d3.expected.bin"));
        let mut out = vec![0f32; want.len()];
        ops::conv1d(&input, 4, 32, &weight, None, 4, 5, 3, 6, 1, &mut out);
        assert_close(&out, &want);
    }

    #[test]
    fn conv_transpose_upsamples_8x() {
        let (input, weight, want) = (
            load_f32("convt_k16s8.input.bin"), load_f32("convt_k16s8.weight.bin"),
            load_f32("convt_k16s8.expected.bin"));
        let mut out = vec![0f32; want.len()];
        let t = ops::conv_transpose1d(&input, 8, 12, &weight, None, 4, 16, 8, 4, &mut out);
        assert_eq!(t, (12 - 1) * 8 - 8 + 16);
        assert_close(&out, &want);
    }

    #[test]
    fn layer_norm_matmul_activations_match() {
        let (mut x, gamma, beta, want) = (
            load_f32("ln.input.bin"), load_f32("ln.gamma.bin"),
            load_f32("ln.beta.bin"), load_f32("ln.expected.bin"));
        ops::layer_norm(&mut x, 16, 8, &gamma, &beta);
        assert_close(&x, &want);
        let (a, b, want_mm) = (
            load_f32("mm.a.bin"), load_f32("mm.b.bin"), load_f32("mm.expected.bin"));
        let mut out = vec![0f32; 4 * 5];
        ops::matmul(&a, 4, 8, &b, 5, &mut out);
        assert_close(&out, &want_mm);
        assert!((ops::tanh_approx(0.5) - 0.462117).abs() < 1e-4);
        assert!((ops::sigmoid(-1.0) - 0.268941).abs() < 1e-4);
    }
}
```

- [ ] **Step 3: Run tests to verify they fail**

Run: `cargo test-host --quiet tts_ops_tests 2>&1 | tail -5`
Expected: compile FAIL, module not found.

- [ ] **Step 4: Implement `tts_ops`**

Create `src/kernel/tts_ops.rs`. Scalar first, correct semantics; NEON later only if synthesis is too slow (measure in Task 7). Core shapes:

```rust
//! CPU ops for VITS TTS inference — leaf module, zero kernel dependencies,
//! host-testable. f32 activations, channel-major `[ch][time]` layout,
//! PyTorch/ONNX weight layouts and padding semantics.

pub fn layer_norm(x: &mut [f32], time: usize, channels: usize, gamma: &[f32], beta: &[f32]) {
    // VITS LayerNorm normalizes over the CHANNEL axis at each timestep.
    for t in 0..time {
        let mut mean = 0f32;
        for c in 0..channels {
            mean += x[c * time + t];
        }
        mean /= channels as f32;
        let mut var = 0f32;
        for c in 0..channels {
            let d = x[c * time + t] - mean;
            var += d * d;
        }
        let inv = 1.0 / ((var / channels as f32) + 1e-5).sqrt();
        for c in 0..channels {
            let v = (x[c * time + t] - mean) * inv;
            x[c * time + t] = v * gamma[c] + beta[c];
        }
    }
}

pub fn conv1d(
    input: &[f32], in_ch: usize, time: usize,
    weight: &[f32], bias: Option<&[f32]>, out_ch: usize,
    kernel: usize, dilation: usize, pad: usize, groups: usize,
    out: &mut [f32],
) -> usize {
    let out_time = time + 2 * pad - dilation * (kernel - 1);
    let icg = in_ch / groups;
    let ocg = out_ch / groups;
    for oc in 0..out_ch {
        let g = oc / ocg;
        for ot in 0..out_time {
            let mut acc = bias.map_or(0f32, |b| b[oc]);
            for ic in 0..icg {
                let w_base = (oc * icg + ic) * kernel;
                let x_base = (g * icg + ic) * time;
                for k in 0..kernel {
                    let it = ot + k * dilation;
                    if it >= pad && it - pad < time {
                        acc += weight[w_base + k] * input[x_base + (it - pad)];
                    }
                }
            }
            out[oc * out_time + ot] = acc;
        }
    }
    out_time
}

pub fn conv_transpose1d(
    input: &[f32], in_ch: usize, time: usize,
    weight: &[f32], bias: Option<&[f32]>, out_ch: usize,
    kernel: usize, stride: usize, pad: usize,
    out: &mut [f32],
) -> usize {
    let out_time = (time - 1) * stride + kernel - 2 * pad;
    for oc in 0..out_ch {
        let b = bias.map_or(0f32, |b| b[oc]);
        for v in out[oc * out_time..(oc + 1) * out_time].iter_mut() {
            *v = b;
        }
    }
    for ic in 0..in_ch {
        for oc in 0..out_ch {
            let w_base = (ic * out_ch + oc) * kernel;
            for t in 0..time {
                let x = input[ic * time + t];
                for k in 0..kernel {
                    let ot = t * stride + k;
                    if ot >= pad && ot - pad < out_time {
                        out[oc * out_time + (ot - pad)] += weight[w_base + k] * x;
                    }
                }
            }
        }
    }
    out_time
}

pub fn matmul(a: &[f32], m: usize, k: usize, b: &[f32], n: usize, out: &mut [f32]) {
    for i in 0..m {
        for j in 0..n {
            let mut acc = 0f32;
            for p in 0..k {
                acc += a[i * k + p] * b[p * n + j];
            }
            out[i * n + j] = acc;
        }
    }
}

pub fn leaky_relu(x: &mut [f32], slope: f32) {
    for v in x.iter_mut() {
        if *v < 0.0 {
            *v *= slope;
        }
    }
}

pub fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + libm_expf(-x))
}
pub fn tanh_approx(x: f32) -> f32 {
    let e2 = libm_expf(2.0 * x);
    (e2 - 1.0) / (e2 + 1.0)
}

// no_std expf: reuse whatever llm_numerics uses. If llm_numerics::expf is
// private, copy its implementation here (leaf modules must not import
// kernel modules); note the duplication in a comment referencing the source.
fn libm_expf(x: f32) -> f32 { /* copy of llm_numerics exp impl */ }
```

Check how `src/kernel/llm_numerics.rs` computes `exp` (used by its softmax/gelu) and mirror it exactly.

- [ ] **Step 5: Run tests to verify they pass**

Run: `cargo test-host --quiet tts_ops_tests 2>&1 | tail -3`
Expected: `4 passed`.

- [ ] **Step 6: Commit**

```bash
git add src/kernel/tts_ops.rs src/kernel/mod.rs tools/gen_tts_op_fixtures.py tests/fixtures/tts_ops tests/kernel_unit_tests.rs
git commit -m "feat(tts): conv1d/conv-transpose/layernorm/matmul CPU ops with golden-vector tests"
```

---

### Task 4: Text front-end — lexicon + phoneme IDs

Piper models consume espeak IPA phoneme IDs (`phoneme_id_map` in the voice JSON). Kernel does: normalize → word lookup in a host-precomputed lexicon (words phonemized by `piper-phonemize` at build time) → OOV fallback = letter-name spell-out (per spec, imperfect OOV pronunciation is acceptable).

**Files:**
- Create: `src/kernel/tts_text.rs` (leaf)
- Create: `tools/gen_tts_lexicon.py` (emits `src/kernel/tts_lexicon_data.rs`)
- Create: `src/kernel/tts_lexicon_data.rs` (generated, committed)
- Modify: `src/kernel/mod.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: voice JSON `phoneme_id_map`; a word-frequency list (tool downloads `google-10000-english.txt` or uses `/usr/share/dict/words` top slice).
- Produces: `pub fn text_to_phoneme_ids(text: &[u8], out: &mut [i64]) -> usize` — returns ID count including BOS/EOS and inter-phoneme pad IDs exactly as piper does (`[bos, p0, pad, p1, pad, ..., eos]`, IDs from the map: `_`=0 pad, `^`=1 bos, `$`=2 eos). Generated data: `pub static LEXICON: &[(&[u8], &[u8])]` (word → packed u8 phoneme-ID string, sorted for binary search; IDs ≤ 255 for lessac-medium) and `pub static LETTER_IDS: [&[u8]; 26]`.

- [ ] **Step 1: Write the failing test**

```rust
#[path = "../src/kernel/tts_text.rs"]
mod tts_text;

mod tts_text_tests {
    use super::tts_text;

    #[test]
    fn hello_world_produces_framed_ids() {
        let mut ids = [0i64; 128];
        let n = tts_text::text_to_phoneme_ids(b"Hello world", &mut ids);
        assert!(n > 6);
        assert_eq!(ids[0], 1); // BOS ^
        assert_eq!(ids[n - 1], 2); // EOS $
        // interleaved pads: every odd interior slot is 0
        assert!(ids[2] == 0 && ids[4] == 0);
    }

    #[test]
    fn normalizes_case_and_digits() {
        let mut a = [0i64; 256];
        let mut b = [0i64; 256];
        let na = tts_text::text_to_phoneme_ids(b"HELLO 2 you", &mut a);
        let nb = tts_text::text_to_phoneme_ids(b"hello two you", &mut b);
        assert_eq!(&a[..na], &b[..nb]);
    }

    #[test]
    fn oov_spells_out_letters() {
        let mut ids = [0i64; 256];
        let n = tts_text::text_to_phoneme_ids(b"zxqvv", &mut ids);
        assert!(n > 10); // five letter names, not silence
    }
}
```

- [ ] **Step 2: Run to verify fail** — `cargo test-host --quiet tts_text_tests 2>&1 | tail -3`; expect module-not-found.

- [ ] **Step 3: Generator + implementation**

`tools/gen_tts_lexicon.py`: phonemize the top 10,000 English words plus the 26 letter names and number words zero–trillion with `piper_phonemize.phonemize_espeak(word, "en-us")`, map phonemes → IDs via the voice JSON `phoneme_id_map`, emit `src/kernel/tts_lexicon_data.rs` as sorted static tables with a `// @generated by tools/gen_tts_lexicon.py — do not edit` header. Fail the script if any phoneme ID > 255.

`src/kernel/tts_text.rs`: `//! leaf module` header; normalization = ASCII lowercase, strip punctuation to word boundaries, digits → number words (support 0..=999_999 composed from the units/tens/scale word tables; larger numbers read digit-by-digit); words → binary search in `LEXICON`; OOV → per-letter `LETTER_IDS`; assemble `[1, p, 0, p, 0, ..., 2]` framing.

- [ ] **Step 4: Generate data, run tests**

Run: `.venv/bin/python tools/gen_tts_lexicon.py assets/tts/en_US-lessac-medium.onnx.json && cargo test-host --quiet tts_text_tests 2>&1 | tail -3`
Expected: `3 passed`. Check generated file size stays < 400 KB.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/tts_text.rs src/kernel/tts_lexicon_data.rs src/kernel/mod.rs tools/gen_tts_lexicon.py tests/kernel_unit_tests.rs
git commit -m "feat(tts): text front-end — normalization + precomputed piper lexicon"
```

---

### Task 5: Engine scaffold — pack load + text encoder, fixture-verified

From here on, correctness is anchored by **stage fixtures**: `tools/gen_tts_stage_fixtures.py` runs the real ONNX graph with `onnxruntime` on a fixed phrase and dumps each stage's input/output tensors. Host tests run our engine stage against those dumps.

**Files:**
- Create: `src/kernel/tts_engine.rs` (NOT leaf on target — uses alloc + blob loading; but its inference core lives in leaf `src/kernel/tts_infer.rs` so it host-tests)
- Create: `src/kernel/tts_infer.rs` (leaf: all math, operates on a `TtsWeights` view over a `&[u8]` pack)
- Create: `tools/gen_tts_stage_fixtures.py`
- Create: `tests/fixtures/tts_stages/` (phrase "hello world" dumps; keep under 2 MB total by using the shortest phrase and f16-truncating dumps)
- Modify: `src/kernel/mod.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `tts_pack_header` (Task 2), `tts_ops` (Task 3).
- Produces (in `tts_infer.rs`):
```rust
pub struct TtsModel<'a> { /* header + parsed directory + data: &'a [u8] */ }
impl<'a> TtsModel<'a> {
    pub fn parse(pack: &'a [u8]) -> Result<Self, TtsError>;
    pub fn tensor_f32(&self, name_hash: u32, scratch: &mut [f32]) -> Result<TensorView, TtsError>; // dequant f16→f32
    /// Text encoder: phoneme IDs → (hidden `[192][T]`, m_p, logs_p `[192][T]`)
    pub fn encode_text(&self, ids: &[i64], ws: &mut TtsWorkspace) -> Result<usize, TtsError>;
}
pub struct TtsWorkspace { /* Vec<f32> arenas sized from header at load */ }
pub enum TtsError { Pack(TtsPackError), MissingTensor(u32), BufferTooSmall, TimeTooLong }
impl TtsError { pub fn as_str(&self) -> &'static str; }
```
Text encoder architecture (piper VITS `enc_p`): phoneme embedding (scaled by sqrt(192)) → 6 transformer layers, each = windowed relative-position multi-head self-attention (2 heads, window 4, tensors `emb_rel_k`/`emb_rel_v`) + LayerNorm, then FFN of two conv1d (kernel 3, hidden 768) + LayerNorm; final `proj` conv1d k=1 → 384ch split into `m_p`/`logs_p`. Exact tensor names come from the converter manifest — the fixtures generator asserts every name it needs exists in the manifest.

- [ ] **Step 1: Stage fixtures generator.** `tools/gen_tts_stage_fixtures.py`: load the ONNX with `onnxruntime`, add every internal tensor listed in a `STAGES` table as a graph output (standard ORT trick: rewrite `model.graph.output`), run with input `sids/scales` fixed (`noise_scale=0.667, length_scale=1.0, noise_w=0.8`, seed via fixed `z` inputs — dump the random inputs too so the kernel test can inject identical noise), phrase "hello world" phonemized by `piper_phonemize`. Dump per stage: `enc_hidden`, `m_p`, `logs_p`, `durations`, `z_p`, `z`, `wav`. Write `.bin` f32 + `shapes.json`.

Run: `.venv/bin/python tools/gen_tts_stage_fixtures.py assets/tts/en_US-lessac-medium.onnx && ls tests/fixtures/tts_stages/`

- [ ] **Step 2: Failing test**

```rust
#[path = "../src/kernel/tts_infer.rs"]
mod tts_infer;

mod tts_encoder_tests {
    use super::tts_infer::{TtsModel, TtsWorkspace};

    #[test]
    fn text_encoder_matches_onnx_reference() {
        let pack = std::fs::read("/tmp/voice.nxtts").expect("run tools/vits_to_nxtts.py first");
        let model = TtsModel::parse(&pack).unwrap();
        let ids = load_i64("tests/fixtures/tts_stages/phoneme_ids.bin");
        let want_m = load_f32("tests/fixtures/tts_stages/m_p.bin");
        let mut ws = TtsWorkspace::for_model(&model, 512);
        let t = model.encode_text(&ids, &mut ws).unwrap();
        assert_eq!(t, ids.len());
        assert_close_rel(&ws.m_p[..192 * t], &want_m, 2e-2); // f16 weights: looser tol
    }
}
```

(`load_i64`/`load_f32`/`assert_close_rel` as small local helpers; mark test `#[ignore]`-gated on `/tmp/voice.nxtts` existing is NOT allowed — instead the test calls `eprintln!` and returns early if the pack file is absent, so CI without the voice still passes; document this in a comment.)

- [ ] **Step 3: Run to verify fail** — `cargo test-host --quiet tts_encoder_tests`; module not found.

- [ ] **Step 4: Implement.** `tts_infer.rs` (leaf): pack parsing → directory as a sorted-by-hash slice for binary search; `tensor_f32` dequantizes f16→f32 into caller scratch (host: plain loop; target: reuse the NEON `fcvtl` pattern from `llm_engine.rs:3357` — copy the 8-line intrinsic block, do not import). `encode_text` implements the layer stack above using `tts_ops`; workspace arenas: `hidden [192*512]`, `attn [512*512]` etc., sized for `MAX_PHONEMES = 512`. Return `TimeTooLong` beyond that.

- [ ] **Step 5: Test passes** — `cargo test-host --quiet tts_encoder_tests 2>&1 | tail -3`, `1 passed`. Also `cargo build --target aarch64-unknown-none`.

- [ ] **Step 6: Commit**

```bash
git add src/kernel/tts_infer.rs src/kernel/mod.rs tools/gen_tts_stage_fixtures.py tests/fixtures/tts_stages tests/kernel_unit_tests.rs
git commit -m "feat(tts): pack loader + VITS text encoder, verified against ONNX reference"
```

---

### Task 6: Duration predictor, length regulator, flow — `z` matches reference

**Files:**
- Modify: `src/kernel/tts_infer.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: Task 5's `TtsModel`, encoder outputs in `TtsWorkspace`.
- Produces:
```rust
impl<'a> TtsModel<'a> {
    /// Stochastic duration predictor with injected noise (`dp_noise`, len 2*T);
    /// returns per-phoneme integer durations (ceil after length_scale).
    pub fn predict_durations(&self, ws: &mut TtsWorkspace, t: usize, dp_noise: &[f32], length_scale: f32) -> Result<(), TtsError>;
    /// Expand m_p/logs_p by durations; z_p = m_p + exp(logs_p) * noise * noise_scale.
    pub fn length_regulate_and_sample(&self, ws: &mut TtsWorkspace, t: usize, frame_noise: &[f32], noise_scale: f32) -> Result<usize, TtsError>; // returns frames F
    /// Inverse residual-coupling flow: z_p -> z  `[192][F]`.
    pub fn flow_inverse(&self, ws: &mut TtsWorkspace, frames: usize) -> Result<(), TtsError>;
}
/// Deterministic noise for on-target use (host tests inject fixture noise).
pub struct Lcg(pub u64);
impl Lcg { pub fn next_gaussian(&mut self) -> f32; } // Box-Muller over LCG64
```
Flow architecture (piper `flow`): 4 residual coupling blocks, each = split 192ch → 96+96, WaveNet-style `enc` (4 dilated conv layers, kernel 5, dilation 1, gated tanh/sigmoid with `cond` skip) predicting shift for the second half; inverse = subtract shift; channel-flip between blocks. SDP (`dp`): posterior flow inverted with injected noise — port operation-by-operation from the ONNX graph stage dump (the fixtures generator also dumps SDP intermediate `logw`).

- [ ] **Step 1: Failing tests** — three tests mirroring Task 5's pattern: `durations_match_reference` (compare `logw`→durations vs `durations.bin`), `z_p_matches_reference` (inject `frame_noise.bin`), `flow_inverse_matches_reference` (compare `z.bin`, rel tol 2e-2). Same early-return-if-no-pack guard.
- [ ] **Step 2: Verify fail** — `cargo test-host --quiet tts_flow` → missing methods.
- [ ] **Step 3: Implement** the three methods + `Lcg` in `tts_infer.rs`, using `tts_ops::{conv1d, sigmoid, tanh_approx}`. Follow tensor names from the manifest (`dp.*`, `flow.flows.N.*`).
- [ ] **Step 4: Verify pass** — `cargo test-host --quiet tts_flow 2>&1 | tail -3`.
- [ ] **Step 5: Commit** — `git commit -m "feat(tts): duration predictor, length regulator, inverse flow"`

---

### Task 7: HiFi-GAN decoder — full synthesis matches reference WAV

**Files:**
- Modify: `src/kernel/tts_infer.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: `z` from Task 6.
- Produces:
```rust
impl<'a> TtsModel<'a> {
    /// dec: conv_pre → 4×(conv_transpose upsample [8,8,2,2] + MRF resblocks
    /// kernels [3,7,11], dilations [[1,3,5]×3]) → leaky_relu → conv_post → tanh.
    /// Streams output: calls `emit` per rendered chunk of i16 mono samples.
    pub fn decode(&self, ws: &mut TtsWorkspace, frames: usize,
                  emit: &mut dyn FnMut(&[i16])) -> Result<usize, TtsError>; // total samples
    /// One-call synthesis: ids → emit(i16 @ 22050 Hz). Wires Tasks 5+6+7.
    pub fn synthesize(&self, ids: &[i64], seed: u64, ws: &mut TtsWorkspace,
                      emit: &mut dyn FnMut(&[i16])) -> Result<usize, TtsError>;
}
```
Decode in frame-chunks (e.g. 32 z-frames → 32×256 = 8192 samples per emit) to bound workspace: upsample factor total = 256 (8·8·2·2), channels 512→256→128→64→32.

- [ ] **Step 1: Failing tests** — `decoder_matches_reference_wav`: run `decode` on fixture `z.bin`, collect emitted samples, compare against `wav.bin` (i16 after float→i16 conversion `clamp(x*32767)`), assert ≥ 99% of samples within ±64 LSB (f16 weights + chunked edge effects); `synthesize_hello_world_end_to_end`: full pipeline with fixture noise injected via a test-only `synthesize_with_noise` variant, same WAV comparison.
- [ ] **Step 2: Verify fail.**
- [ ] **Step 3: Implement.** Chunked decode must overlap conv receptive fields between chunks: keep a per-layer left-context ring of `dilation*(kernel-1)` samples (max 10 for k=11,d=5 after last upsample — compute per stage). Simplest correct-first approach: decode in ONE shot if `frames ≤ 256` (~3s speech) and return `TimeTooLong` otherwise; leave chunked streaming as a marked follow-up in Milestone 3 when A2DP needs it. State this limit in the doc comment.
- [ ] **Step 4: Verify pass** — `cargo test-host --quiet tts_decoder 2>&1 | tail -3`. Note runtime: host decode of 1.5s audio is ~100M MACs — fine.
- [ ] **Step 5: Commit** — `git commit -m "feat(tts): HiFi-GAN decoder — end-to-end synthesis matches ONNX reference"`

---

### Task 8: Board wiring — blob loading, resampler, `say "<text>"`

**Files:**
- Create: `src/kernel/tts_engine.rs` (target-side: blob load at LBA, global state, resample+sink glue)
- Modify: `src/kernel/pcm.rs` (add `resample_22k05_to_48k`)
- Modify: `src/kernel/cli.rs` (`say <text>`, `say status`)
- Modify: `src/kernel/mod.rs`, `build.rs` (`NEXUSAI_TTS_DISK_BLOB_LBA`, default 2097152 — 1 GiB into the disk, clear of the LLM blob at 262144; document next to it), `tools/append_pack_to_image.py` (accept `--magic NXTTSPK1BLOB`), `Makefile` (stage target `stage-tts-blob`)
- Test: `tests/kernel_unit_tests.rs` (resampler only — blob I/O is target-only)

**Interfaces:**
- Consumes: everything above; `diskblk::read_blocks` pattern from `llm_engine.rs:641-795` (`DiskBlobWeightSource`); sector-header convention `NXLLMPK1BLOB` at `llm_engine.rs:62` (new magic `NXTTSPK1BLOB`).
- Produces:
```rust
// tts_engine.rs
pub fn load_from_disk_blob(now_ticks: u64) -> Result<(), TtsError>; // reads header sector at TTS_BLOB_LBA, allocates Box<[u8]>, reads pack (RAM-resident: packs are ≤64MB)
pub fn is_loaded() -> bool;
pub fn say(text: &[u8], sink: &mut dyn crate::kernel::pcm::PcmSink, uart_progress: Option<&mut dyn FnMut(&str)>) -> Result<u32, TtsError>; // returns samples emitted
// pcm.rs
pub fn resample_22k05_to_48k(input: &[i16], out: &mut alloc::vec::Vec<i16>); // linear interpolation, ratio 160/147
```

- [ ] **Step 1: Failing resampler test** — `resample_ratio_and_continuity`: 22050 input samples → expect 48000±1 out; a 220.5 Hz sine in → zero-crossing count preserved (±2). Append to `pcm` test mod.
- [ ] **Step 2: Verify fail; implement** linear-interp resampler with 32.32 fixed-point phase accumulator (step = 22050·2^32/48000); verify pass.
- [ ] **Step 3: `tts_engine.rs`** — mirror `load_pack_from_disk_blob` (`llm_engine.rs:4603`): read sector 0 at `TTS_BLOB_LBA`, check `NXTTSPK1BLOB` + u64 LE byte length, `Box<[u8]>` alloc, `read_blocks` loop, `TtsModel::parse` validation, stash in `static TTS: Spinlock<Option<...>>` (match however `llm_engine` guards its `LoadedModel` global — copy that synchronization pattern exactly). `say()`: `tts_text::text_to_phoneme_ids` → `synthesize` with `seed = now_ticks` → per-emit: resample → `sink.write`.
- [ ] **Step 4: CLI** — extend the Task 1 `say` arm: `say status` (loaded? sample rate, tensor count), `say tone` (unchanged), `say <anything else>` = speak it: lazy-load blob on first use (print load progress), `JackSink::new()`, call `say()`, print `say: <n> samples, <ms> ms`. Errors print `TtsError::as_str()`.
- [ ] **Step 5: Staging tooling** — `tools/append_pack_to_image.py --magic NXTTSPK1BLOB --lba 2097152 image.img /tmp/voice.nxtts`; Makefile target `stage-tts-blob` wrapping it; extend the relevant `image-orangepi-5b-*` target comment to mention the optional TTS blob.
- [ ] **Step 6: Full check** — `cargo fmt && cargo test-host --quiet && cargo build --target aarch64-unknown-none`; all green. In QEMU (`make run`): `say status` reports not-loaded cleanly, `say hello` reports blob-read failure cleanly (no virtio blob staged) — no panic.
- [ ] **Step 7: On-silicon verification** — stage blob onto the microSD image, flash, boot Orange Pi 5B, serial console: `say tone` (Task 1 regression), `say status`, `say hello world` → audible speech from jack. Record wall-clock from the `say:` timing line; if > 5× real-time, file the NEON pass for `tts_ops::conv1d`/`conv_transpose1d` (4-lane FMA over output channels, same pattern as `llm_engine.rs` `rms_norm`) as the immediate follow-up.
- [ ] **Step 8: Commit**

```bash
git add src/kernel/tts_engine.rs src/kernel/pcm.rs src/kernel/cli.rs src/kernel/mod.rs build.rs tools/append_pack_to_image.py Makefile tests/kernel_unit_tests.rs
git commit -m "feat(tts): 'say <text>' — blob loading, 48k resampler, jack playback"
```

---

## Verification checklist (Milestone 1 done)

- [ ] `cargo test-host --quiet` fully green; `cargo build --target aarch64-unknown-none` green; CI (x86_64 test target) green.
- [ ] On Orange Pi 5B serial console: `say tone` → 440 Hz; `say hello world` → intelligible speech; `say status` sane; unknown-word phrase spells out without crash.
- [ ] QEMU: all `say` verbs degrade with clean messages.
- [ ] Invoke superpowers:verification-before-completion, then superpowers:requesting-code-review before merging.
