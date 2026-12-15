//! Host tests for the speech-to-text leaves (2026-12-01, plan
//! docs/superpowers/plans/2026-12-01-stt-listen-file.md). Pure modules are
//! `#[path]`-mounted exactly like tests/kernel_unit_tests.rs does.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/wav.rs"]
mod wav;

// ---------------------------------------------------------------- WAV ----

fn wav_bytes(
    fmt_tag: u16,
    channels: u16,
    rate: u32,
    bits: u16,
    extra: &[u8],
    data: &[u8],
) -> Vec<u8> {
    let block = u32::from(channels) * u32::from(bits) / 8;
    let mut fmt = Vec::new();
    fmt.extend_from_slice(&fmt_tag.to_le_bytes());
    fmt.extend_from_slice(&channels.to_le_bytes());
    fmt.extend_from_slice(&rate.to_le_bytes());
    fmt.extend_from_slice(&(rate * block).to_le_bytes());
    fmt.extend_from_slice(&(block as u16).to_le_bytes());
    fmt.extend_from_slice(&bits.to_le_bytes());
    fmt.extend_from_slice(extra);
    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    body.extend_from_slice(b"fmt ");
    body.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
    body.extend_from_slice(&fmt);
    body.extend_from_slice(b"data");
    body.extend_from_slice(&(data.len() as u32).to_le_bytes());
    body.extend_from_slice(data);
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn pcm16(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// WAVE_FORMAT_EXTENSIBLE `extra` block with the given subformat tag.
fn extensible_extra(sub_tag: u16) -> Vec<u8> {
    let mut e = Vec::new();
    e.extend_from_slice(&22u16.to_le_bytes()); // cbSize
    e.extend_from_slice(&16u16.to_le_bytes()); // valid bits
    e.extend_from_slice(&4u32.to_le_bytes()); // channel mask
    e.extend_from_slice(&sub_tag.to_le_bytes());
    e.extend_from_slice(&[
        0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
    ]);
    e
}

#[test]
fn parses_pcm16_mono_16k() {
    let b = wav_bytes(1, 1, 16000, 16, &[], &pcm16(&[0, 1000, -1000, 32767]));
    let info = wav::parse(&b).unwrap();
    assert_eq!(info.sample_rate, 16000);
    assert_eq!(info.channels, 1);
    assert_eq!(info.data.len(), 8);
    let mut out = Vec::new();
    assert!(!wav::to_mono_16k_f32(&b, &info, &mut out, 480_000));
    assert_eq!(out.len(), 4);
    assert!((out[1] - 1000.0 / 32768.0).abs() < 1e-6);
}

#[test]
fn skips_list_chunk_before_data() {
    let b = wav_bytes(1, 1, 16000, 16, &[], &pcm16(&[5, 6]));
    // Insert a LIST chunk between fmt and data.
    let pos = b.windows(4).position(|w| w == b"data").unwrap();
    let mut c = b[..pos].to_vec();
    c.extend_from_slice(b"LIST");
    c.extend_from_slice(&3u32.to_le_bytes());
    c.extend_from_slice(&[1, 2, 3, 0]); // odd size + pad byte
    c.extend_from_slice(&b[pos..]);
    let riff_len = (c.len() - 8) as u32;
    c[4..8].copy_from_slice(&riff_len.to_le_bytes());
    let info = wav::parse(&c).unwrap();
    assert_eq!(&c[info.data.clone()], &pcm16(&[5, 6])[..]);
}

#[test]
fn rejects_float32_and_extensible_nonpcm() {
    let f = wav_bytes(3, 1, 16000, 32, &[], &[0; 8]);
    assert_eq!(
        wav::parse(&f).unwrap_err(),
        wav::WavError::UnsupportedFormat
    );
    let b8 = wav_bytes(1, 1, 16000, 8, &[], &[0; 8]);
    assert_eq!(
        wav::parse(&b8).unwrap_err(),
        wav::WavError::UnsupportedFormat
    );
    let ext_float = wav_bytes(0xFFFE, 1, 16000, 16, &extensible_extra(3), &[0; 8]);
    assert_eq!(
        wav::parse(&ext_float).unwrap_err(),
        wav::WavError::UnsupportedFormat
    );
    let ext_pcm = wav_bytes(0xFFFE, 1, 16000, 16, &extensible_extra(1), &pcm16(&[1, 2]));
    assert!(wav::parse(&ext_pcm).is_ok());
    assert_eq!(wav::parse(b"RIFX").unwrap_err(), wav::WavError::TooShort);
    let mut bad = wav_bytes(1, 1, 16000, 16, &[], &[0; 4]);
    bad[0] = b'X';
    assert_eq!(wav::parse(&bad).unwrap_err(), wav::WavError::NotRiff);
    // data chunk length beyond the file
    let mut trunc = wav_bytes(1, 1, 16000, 16, &[], &pcm16(&[1, 2, 3, 4]));
    trunc.truncate(trunc.len() - 4);
    let info = wav::parse(&trunc).unwrap();
    assert_eq!(
        info.data.len(),
        4,
        "a cut-short data chunk is clamped, not refused"
    );
}

#[test]
fn resample_48k_stereo_to_16k_mono() {
    let n = 48_000;
    let mut s = Vec::with_capacity(n * 2);
    for i in 0..n {
        let v = (f64::from(i as u32) * 2.0 * core::f64::consts::PI * 1000.0 / 48000.0).sin();
        let x = (v * 16000.0) as i16;
        s.push(x);
        s.push(x);
    }
    let b = wav_bytes(1, 2, 48000, 16, &[], &pcm16(&s));
    let info = wav::parse(&b).unwrap();
    let mut out = Vec::new();
    wav::to_mono_16k_f32(&b, &info, &mut out, 480_000);
    assert!((out.len() as i64 - 16000).abs() <= 1, "len {}", out.len());
    let crossings = out
        .windows(2)
        .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
        .count();
    // 1 kHz for 1 s = 2000 sign changes.
    assert!(
        (crossings as i64 - 2000).abs() <= 40,
        "crossings {crossings}"
    );
}

#[test]
fn truncates_at_max_samples() {
    let b = wav_bytes(1, 1, 16000, 16, &[], &pcm16(&[1; 100]));
    let info = wav::parse(&b).unwrap();
    let mut out = Vec::new();
    assert!(wav::to_mono_16k_f32(&b, &info, &mut out, 40));
    assert_eq!(out.len(), 40);
}

// ---------------------------------------------------------------- mel ----

#[allow(dead_code)]
#[path = "../src/kernel/stt_mel.rs"]
mod stt_mel;

const FIX: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/stt/");

fn read_f32(name: &str) -> Vec<f32> {
    std::fs::read(format!("{FIX}{name}"))
        .unwrap()
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

fn jfk_samples() -> Vec<f32> {
    let b = std::fs::read(format!("{FIX}jfk.wav")).unwrap();
    let info = wav::parse(&b).unwrap();
    let mut s = Vec::new();
    wav::to_mono_16k_f32(&b, &info, &mut s, 480_000);
    s
}

fn jfk_mel() -> Vec<f32> {
    let filters = read_f32("mel_filters.f32");
    let mut mel = vec![0f32; stt_mel::N_MELS * stt_mel::N_FRAMES];
    stt_mel::log_mel(&jfk_samples(), &filters, &mut mel);
    mel
}

#[test]
fn mel_matches_reference() {
    let mel = jfk_mel();
    let want = read_f32("mel_jfk_head.f32");
    let mut worst = 0f32;
    for m in 0..stt_mel::N_MELS {
        for t in 0..200 {
            let d = (mel[m * stt_mel::N_FRAMES + t] - want[m * 200 + t]).abs();
            worst = worst.max(d);
        }
    }
    assert!(worst < 1e-3, "max abs diff {worst}");
}

#[test]
fn mel_of_silence_is_floor() {
    let filters = read_f32("mel_filters.f32");
    let mut mel = vec![1f32; stt_mel::N_MELS * stt_mel::N_FRAMES];
    stt_mel::log_mel(&[], &filters, &mut mel);
    // log10(1e-10) = -10, clamp keeps it, (x + 4) / 4 = -1.5
    assert!(mel.iter().all(|&v| (v + 1.5).abs() < 1e-6));
}

// --------------------------------------------------------------- pack ----

#[allow(dead_code)]
#[path = "../src/kernel/stt_pack_header.rs"]
mod stt_pack_header;

fn synthetic_pack() -> Vec<u8> {
    std::fs::read(format!("{FIX}synthetic.nxstt")).unwrap()
}

#[test]
fn rejects_bad_magic() {
    let mut p = synthetic_pack();
    p[0] = b'X';
    assert_eq!(
        stt_pack_header::parse_header(&p).unwrap_err(),
        stt_pack_header::SttPackError::BadMagic
    );
    assert_eq!(
        stt_pack_header::parse_header(&p[..10]).unwrap_err(),
        stt_pack_header::SttPackError::TooShort
    );
}

#[test]
fn rejects_dir_out_of_bounds() {
    let mut p = synthetic_pack();
    p[32..36].copy_from_slice(&1_000_000u32.to_le_bytes()); // tensor_count
    assert_eq!(
        stt_pack_header::parse_header(&p).unwrap_err(),
        stt_pack_header::SttPackError::BadField
    );
    let mut q = synthetic_pack();
    let n = q.len();
    q.truncate(n - 64); // last tensor's data cut off
    assert_eq!(
        stt_pack_header::parse_header(&q).unwrap_err(),
        stt_pack_header::SttPackError::BadField
    );
}

#[test]
fn finds_tensor_by_name() {
    let p = synthetic_pack();
    let h = stt_pack_header::parse_header(&p).unwrap();
    assert_eq!(
        (h.n_mels, h.d_model, h.n_heads, h.n_vocab, h.tensor_count),
        (4, 8, 2, 3, 3)
    );
    let e = stt_pack_header::find_tensor(&p, &h, "decoder.embed_tokens.weight").unwrap();
    assert_eq!(
        (e.rank, e.dtype, e.dims),
        (2, stt_pack_header::DTYPE_F16, [3, 8, 0, 0])
    );
    let raw = stt_pack_header::tensor_bytes(&p, &h, &e);
    // f16 23.0 = 0x4DC0 (last element of arange(24))
    assert_eq!(&raw[raw.len() - 2..], &[0xC0, 0x4D]);
    let m = stt_pack_header::find_tensor(&p, &h, "mel_filters").unwrap();
    assert_eq!(
        (m.dtype, m.byte_len),
        (stt_pack_header::DTYPE_F32, 4 * 201 * 4)
    );
    assert!(stt_pack_header::find_tensor(&p, &h, "nope").is_none());
}

// ---------------------------------------------------------- tokenizer ----

#[allow(dead_code)]
#[path = "../src/kernel/stt_tokenizer.rs"]
mod stt_tokenizer;

/// The real whisper-tiny.en pack (`make pack-whisper-tiny`), or None with a
/// printed notice — the 72 MiB pack is never committed.
fn real_pack() -> Option<Vec<u8>> {
    match std::env::var("STT_PACK") {
        Ok(p) => Some(std::fs::read(p).expect("STT_PACK unreadable")),
        Err(_) => {
            eprintln!("SKIP: set STT_PACK=<whisper-tiny-en.nxstt> for real-model tests");
            None
        }
    }
}

fn golden_ids() -> Vec<u32> {
    std::fs::read_to_string(format!("{FIX}ids_jfk.txt"))
        .unwrap()
        .split_whitespace()
        .map(|t| t.parse().unwrap())
        .collect()
}

#[test]
fn skips_specials() {
    let p = synthetic_pack();
    let h = stt_pack_header::parse_header(&p).unwrap();
    let v = stt_tokenizer::SttVocab::from_pack(&p, &h).unwrap();
    let mut s = String::new();
    // id 2 = "<|endoftext|>" is >= the synthetic pack's 2 ordinary tokens?
    // The rule is id-based: ids >= EOT (50256) are special. Synthetic ids are
    // all ordinary, so decode them all; out-of-range ids are skipped.
    v.decode(&[1, 0, 99_999, stt_tokenizer::EOT], &mut s);
    assert_eq!(s, " hi!");
}

#[test]
fn decodes_reference_ids() {
    let Some(p) = real_pack() else { return };
    let h = stt_pack_header::parse_header(&p).unwrap();
    let v = stt_tokenizer::SttVocab::from_pack(&p, &h).unwrap();
    let mut s = String::new();
    let mut ids = golden_ids();
    ids.insert(0, stt_tokenizer::SOT);
    ids.push(stt_tokenizer::EOT);
    v.decode(&ids, &mut s);
    let want = std::fs::read_to_string(format!("{FIX}text_jfk.txt")).unwrap();
    assert_eq!(s, want.trim_end_matches('\n'));
}

// -------------------------------------------------------------- model ----

#[allow(dead_code)]
#[path = "../src/kernel/stt_infer.rs"]
mod stt_infer;

#[test]
fn encoder_matches_reference() {
    let Some(p) = real_pack() else { return };
    let m = stt_infer::SttModel::load(&p).unwrap();
    let mut ws = stt_infer::SttWorkspace::new(&m);
    m.encode(&mut ws, &jfk_mel(), &mut || false).unwrap();
    let want = read_f32("enc_jfk.f32");
    let d = 384;
    let mut worst = 0f32;
    for (row, t) in [0usize, 99].iter().enumerate() {
        for i in 0..d {
            worst = worst.max((ws.encoder_out()[t * d + i] - want[row * d + i]).abs());
        }
    }
    assert!(worst < 2e-2, "max abs diff {worst}");
}

#[test]
fn transcribes_jfk() {
    let Some(p) = real_pack() else { return };
    let m = stt_infer::SttModel::load(&p).unwrap();
    let mut ws = stt_infer::SttWorkspace::new(&m);
    let mut ids = Vec::new();
    m.transcribe(&mut ws, &jfk_mel(), &mut || false, &mut ids)
        .unwrap();
    assert_eq!(ids, golden_ids());
}

#[test]
fn silence_yields_no_repeat_loop() {
    let Some(p) = real_pack() else { return };
    let filters = read_f32("mel_filters.f32");
    let mut mel = vec![0f32; stt_mel::N_MELS * stt_mel::N_FRAMES];
    stt_mel::log_mel(&[], &filters, &mut mel);
    let m = stt_infer::SttModel::load(&p).unwrap();
    let mut ws = stt_infer::SttWorkspace::new(&m);
    let mut ids = Vec::new();
    m.transcribe(&mut ws, &mel, &mut || false, &mut ids)
        .unwrap();
    assert!(
        ids.len() <= 8,
        "silence produced {} tokens: {ids:?}",
        ids.len()
    );
}

#[test]
fn repeat_guard_cuts_loops() {
    let mut ids = vec![7u32, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4];
    assert!(stt_infer::repeat_guard(&mut ids));
    assert_eq!(ids, vec![7, 1, 2, 3, 4]);
    let mut ok = vec![1u32, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    assert!(!stt_infer::repeat_guard(&mut ok));
    let mut single = vec![5u32; 12];
    assert!(stt_infer::repeat_guard(&mut single));
    assert_eq!(single, vec![5]);
}

#[test]
fn cancel_returns_cancelled() {
    let Some(p) = real_pack() else { return };
    let m = stt_infer::SttModel::load(&p).unwrap();
    let mut ws = stt_infer::SttWorkspace::try_new(&m).expect("workspace");
    let mut ids = Vec::new();
    let r = m.transcribe(&mut ws, &jfk_mel(), &mut || true, &mut ids);
    assert_eq!(r, Err(stt_infer::SttError::Cancelled));
}

#[test]
fn load_rejects_synthetic_shape_mismatch() {
    // The synthetic pack lacks the encoder/decoder tensors.
    assert_eq!(
        stt_infer::SttModel::load(&synthetic_pack()).err(),
        Some(stt_infer::SttError::BadPack)
    );
}

// ------------------------------------------------- review fixes (final) ----

#[test]
fn dims_overflow_is_refused() {
    // Forge the first directory entry: rank 4, dims 2^16 each (product
    // 2^64 wraps to 0 in release, panics in dev), byte_len 0, offset 0.
    let mut p = synthetic_pack();
    let dir = u32::from_le_bytes(p[36..40].try_into().unwrap()) as usize;
    p[dir + 4] = 4;
    for k in 0..4 {
        p[dir + 8 + 4 * k..dir + 12 + 4 * k].copy_from_slice(&65_536u32.to_le_bytes());
    }
    p[dir + 24..dir + 40].fill(0);
    assert_eq!(
        stt_pack_header::parse_header(&p).unwrap_err(),
        stt_pack_header::SttPackError::BadField
    );
}

#[test]
fn geometry_is_whisper_en_only() {
    // tiny.en / base.en / small.en / medium.en share this front end.
    assert!(stt_infer::geometry_ok(80, 1500, 51864, 448));
    assert!(
        !stt_infer::geometry_ok(128, 1500, 51864, 448),
        "large-v3: 128 mels"
    );
    assert!(
        !stt_infer::geometry_ok(80, 1500, 51865, 448),
        "multilingual: other special ids"
    );
    assert!(
        !stt_infer::geometry_ok(80, 750, 51864, 448),
        "audio context != 3000 mel frames"
    );
    assert!(
        !stt_infer::geometry_ok(80, 1500, 51864, 1),
        "text context < prompt"
    );
    assert!(!stt_infer::geometry_ok(4, 1500, 3, 448), "synthetic pack");
}

#[test]
fn rejects_absurd_rate_and_channel_count() {
    // Security review 2026-12-01: a 1 Hz rate or 65535 channels turned the
    // 30 s resample into tens of billions of operations (watchdog stall).
    for (ch, rate) in [
        (1u16, 1u32),
        (1, 7_999),
        (1, 192_001),
        (9, 16_000),
        (65_535, 16_000),
    ] {
        let b = wav_bytes(1, ch, rate, 16, &[], &vec![0u8; usize::from(ch) * 2]);
        assert_eq!(
            wav::parse(&b).unwrap_err(),
            wav::WavError::UnsupportedFormat,
            "ch={ch} rate={rate}"
        );
    }
    for (ch, rate) in [(1u16, 8_000u32), (8, 192_000), (2, 44_100)] {
        let b = wav_bytes(1, ch, rate, 16, &[], &vec![0u8; usize::from(ch) * 2]);
        assert!(wav::parse(&b).is_ok(), "ch={ch} rate={rate}");
    }
}

#[test]
fn raw_pcm_info_bounds() {
    // In-memory PCM (live capture, 2026-12-02): same limits as a WAV header.
    let i = wav::raw_info(32_000, 16_000, 1).unwrap();
    assert_eq!((i.sample_rate, i.channels, i.data), (16_000, 1, 0..32_000));
    // Odd tail dropped to whole frames.
    assert_eq!(wav::raw_info(32_003, 16_000, 2).unwrap().data, 0..32_000);
    assert_eq!(
        wav::raw_info(0, 16_000, 1).unwrap_err(),
        wav::WavError::TooShort
    );
    assert_eq!(
        wav::raw_info(100, 1, 1).unwrap_err(),
        wav::WavError::UnsupportedFormat
    );
    assert_eq!(
        wav::raw_info(100, 16_000, 9).unwrap_err(),
        wav::WavError::UnsupportedFormat
    );
    assert_eq!(
        wav::raw_info(100, 16_000, 0).unwrap_err(),
        wav::WavError::UnsupportedFormat
    );
}

#[test]
fn workspace_wipe_and_custom_alloc() {
    let Some(p) = real_pack() else { return };
    let m = stt_infer::SttModel::load(&p).unwrap();
    let mut calls = 0usize;
    let mut ws = stt_infer::SttWorkspace::try_new_with(&m, &mut |n| {
        calls += 1;
        Some(vec![0f32; n])
    })
    .unwrap();
    assert!(
        calls >= 15,
        "every buffer comes from the supplied allocator ({calls})"
    );
    m.encode(&mut ws, &jfk_mel(), &mut || false).unwrap();
    assert!(ws.encoder_out().iter().any(|&v| v != 0.0));
    ws.wipe();
    assert!(
        ws.encoder_out().iter().all(|&v| v == 0.0),
        "wipe leaves audio-derived data"
    );
}

#[test]
fn engine_sequence_repro() {
    // Mirrors stt_engine::transcribe: pre-sized buffers, reused workspace.
    let Some(p) = real_pack() else { return };
    let m = stt_infer::SttModel::load(&p).unwrap();
    let mut ws = stt_infer::SttWorkspace::try_new_with(&m, &mut |n| Some(vec![0f32; n])).unwrap();
    for round in 0..2 {
        let b = std::fs::read(format!("{FIX}jfk.wav")).unwrap();
        let info = wav::parse(&b).unwrap();
        let mut samples = vec![0f32; stt_mel::N_SAMPLES];
        samples.clear();
        wav::to_mono_16k_f32(&b, &info, &mut samples, stt_mel::N_SAMPLES);
        let mut mel = vec![0f32; stt_mel::N_MELS * stt_mel::N_FRAMES];
        stt_mel::log_mel(&samples, &m.mel_filters, &mut mel);
        let mut ids = Vec::new();
        m.transcribe(&mut ws, &mel, &mut || false, &mut ids)
            .unwrap();
        ws.wipe();
        assert_eq!(ids, golden_ids(), "round {round}");
    }
}

// ------------------------------------------- end of speech (2026-12-02) ----
// Same cases as tests/python/test_audio_endpointer.py: the Rust leaf and the
// Python `audio.Endpointer` must agree.

#[allow(dead_code)]
#[path = "../src/kernel/speech_endpoint.rs"]
mod speech_endpoint;

use speech_endpoint::{Endpointer, Turn};

fn feed(ep: &mut Endpointer, levels: &[u32]) -> Turn {
    let mut last = Turn::Wait;
    for &v in levels {
        last = ep.feed(v);
    }
    last
}

#[test]
fn endpoint_noise_then_speech_then_silence() {
    let mut ep = Endpointer::new(20, 700, 200, 30);
    assert_eq!(feed(&mut ep, &[100; 50]), Turn::Wait);
    assert_eq!(feed(&mut ep, &[3000; 60]), Turn::Speech);
    assert_eq!(feed(&mut ep, &[100; 34]), Turn::Speech);
    assert_eq!(ep.feed(100), Turn::Done);
    assert_eq!(ep.feed(9000), Turn::Done, "done is sticky");
}

#[test]
fn endpoint_click_pause_max_and_loud_room() {
    let mut ep = Endpointer::new(20, 700, 200, 30);
    feed(&mut ep, &[100; 25]);
    let mut seen = false;
    for v in [5000u32; 3].iter().chain([100u32; 60].iter()) {
        seen |= ep.feed(*v) == Turn::Speech;
    }
    assert!(!seen, "a 60 ms click is not speech");

    let mut ep = Endpointer::new(20, 700, 200, 30);
    feed(&mut ep, &[100; 25]);
    feed(&mut ep, &[3000; 20]);
    feed(&mut ep, &[100; 15]);
    assert_eq!(
        feed(&mut ep, &[3000; 20]),
        Turn::Speech,
        "300 ms pause keeps the turn"
    );

    let mut ep = Endpointer::new(20, 700, 200, 2);
    feed(&mut ep, &[100; 25]);
    assert_eq!(feed(&mut ep, &[3000; 101]), Turn::Done, "max length");

    let mut ep = Endpointer::new(20, 700, 200, 30);
    feed(&mut ep, &[2000; 50]);
    assert_eq!(
        feed(&mut ep, &[2500; 20]),
        Turn::Wait,
        "loud fan raises the bar"
    );
}

#[test]
fn phrase_cut_for_live_speech() {
    use speech_endpoint::phrase_cut;
    // Nothing complete yet: too few words, or the mark is the last byte
    // (the word may still grow, e.g. "3." before "5").
    assert_eq!(phrase_cut(b"The pressure is normal"), None);
    assert_eq!(phrase_cut(b"The pressure is normal."), None);
    // A mark followed by a space cuts after the mark.
    let t = b"The pressure is normal. The next";
    assert_eq!(phrase_cut(t), Some(23));
    assert_eq!(&t[..23], b"The pressure is normal.");
    assert_eq!(phrase_cut(b"If it rises, call"), Some(12));
    // A decimal point never cuts; a short opener is kept with what follows.
    assert_eq!(phrase_cut(b"It is 3.5 now"), None);
    assert_eq!(phrase_cut(b"Yes. It is fine. And"), Some(16));
    // Six complete words are a piece even with no mark.
    let w = b"one two three four five six seven";
    assert_eq!(phrase_cut(w), Some(28));
    assert_eq!(&w[..28], b"one two three four five six ");
    assert_eq!(phrase_cut(b"one two three four five six"), None);
    // A newline ends a piece; leading blank lines do not.
    assert_eq!(phrase_cut(b"First point\nSecond"), Some(12));
    assert_eq!(phrase_cut(b"\n\nFirst"), None);
    // Non-ASCII text: the cut lands after ASCII, both halves stay UTF-8.
    let u = "Die Gr\u{f6}\u{df}e ist normal. Weiter".as_bytes();
    let c = phrase_cut(u).unwrap();
    assert!(std::str::from_utf8(&u[..c]).is_ok() && std::str::from_utf8(&u[c..]).is_ok());
    // Repeated cutting consumes the whole text in order.
    let mut rest: &[u8] = b"Take one tablet now, then rest for a while and drink water. ";
    let mut pieces = 0;
    while let Some(c) = phrase_cut(rest) {
        assert!(c > 0);
        rest = &rest[c..];
        pieces += 1;
    }
    assert!(pieces >= 3 && rest.iter().all(u8::is_ascii_whitespace));
}

#[path = "../src/kernel/pcm_ring.rs"]
mod pcm_ring;

#[test]
fn pcm_ring_spsc_order_and_bounds() {
    let r: pcm_ring::PcmRing<8> = pcm_ring::PcmRing::new();
    assert!(r.is_empty() && r.capacity() == 7 && r.pop().is_none());
    // Takes only what fits, keeps order, wraps.
    assert_eq!(r.push(&[1, 2, 3, 4, 5]), 5);
    assert_eq!(r.push(&[6, 7, 8, 9]), 2);
    assert_eq!(r.len(), 7);
    assert_eq!(r.push(&[99]), 0);
    for want in 1..=4 {
        assert_eq!(r.pop(), Some(want));
    }
    assert_eq!(r.push(&[8, 9, 10, 11, 12]), 4);
    for want in 5..=11 {
        assert_eq!(r.pop(), Some(want));
    }
    assert!(r.pop().is_none() && r.is_empty());
    r.push(&[1, 2]);
    r.clear();
    assert!(r.is_empty() && r.pop().is_none());
}

#[test]
fn pcm_ring_two_threads_lose_nothing() {
    use std::sync::Arc;
    let r: Arc<pcm_ring::PcmRing<64>> = Arc::new(pcm_ring::PcmRing::new());
    let p = Arc::clone(&r);
    const N: i32 = 20_000;
    let producer = std::thread::spawn(move || {
        let mut next = 0i32;
        while next < N {
            let hi = (next + 5).min(N);
            let chunk: Vec<i16> = (next..hi).map(|v| (v % 30_000) as i16).collect();
            next += p.push(&chunk) as i32;
        }
    });
    let mut got = 0i32;
    while got < N {
        if let Some(s) = r.pop() {
            assert_eq!(i32::from(s), got % 30_000);
            got += 1;
        }
    }
    producer.join().unwrap();
    assert!(r.is_empty());
}

#[test]
fn endpoint_rms() {
    let loud: Vec<u8> = [0x10u8, 0x27].repeat(320);
    assert_eq!(speech_endpoint::rms(&loud), 10_000);
    assert_eq!(speech_endpoint::rms(&[0u8; 640]), 0);
    assert_eq!(speech_endpoint::rms(&[]), 0);
}

// ------------------------------------------- microphone gate (2026-12-02) --

#[allow(dead_code)]
#[path = "../src/kernel/speech_gate.rs"]
mod speech_gate;

#[test]
fn mic_gate_decisions() {
    use speech_gate::{decide, Refusal, Who};
    // A person just pressed a key or tapped: push-to-talk.
    let op = Who {
        capability: true,
        agent: false,
        autonomy_full: false,
        human_recent: true,
        ambient_grant: false,
    };
    // Master switch off: nobody records, not even the operator's own script.
    assert_eq!(decide(false, op), Err(Refusal::AmbientOff));
    assert_eq!(decide(true, op), Ok(()));
    // An app without a signed Microphone grant.
    let app = Who {
        capability: false,
        ..op
    };
    assert_eq!(decide(true, app), Err(Refusal::NoCapability));
    // Agent-started scripts only under autonomy Full.
    let agent = Who { agent: true, ..op };
    assert_eq!(decide(true, agent), Err(Refusal::AgentNeedsFull));
    assert_eq!(
        decide(
            true,
            Who {
                autonomy_full: true,
                ..agent
            }
        ),
        Ok(())
    );
    // Nobody touched the device lately: continuous listening needs the
    // separate signed Ambient grant.
    let background = Who {
        human_recent: false,
        ..op
    };
    assert_eq!(decide(true, background), Err(Refusal::NeedsAmbientGrant));
    assert_eq!(
        decide(
            true,
            Who {
                ambient_grant: true,
                ..background
            }
        ),
        Ok(())
    );
    // Order: the switch is reported first (one clear reason).
    assert_eq!(
        decide(
            false,
            Who {
                capability: false,
                agent: true,
                ..background
            }
        ),
        Err(Refusal::AmbientOff)
    );
    assert!(Refusal::AmbientOff.as_str().contains("speech ambient on"));
    assert!(Refusal::NeedsAmbientGrant.as_str().contains("push-to-talk"));
}

#[test]
fn human_recency_window() {
    use speech_gate::human_recent;
    let freq = 24_000_000u64;
    assert!(human_recent(Some(1_000), 1_000 + 4 * freq, freq));
    assert!(!human_recent(Some(1_000), 1_000 + 6 * freq, freq));
    assert!(!human_recent(None, 10, freq), "no input since boot");
}

#[test]
fn ambient_conf_round_trip() {
    use speech_gate::{conf_text, parse_conf};
    assert_eq!(parse_conf(conf_text(true).as_bytes()), Some(true));
    assert_eq!(parse_conf(conf_text(false).as_bytes()), Some(false));
    // Anything else (torn write, edited file) is not trusted: build default.
    assert_eq!(parse_conf(b"ambient o"), None);
    assert_eq!(parse_conf(b"ambient on\nextra"), None);
    assert_eq!(parse_conf(b""), None);
}

#[test]
fn press_token_binds_to_owner() {
    use speech_gate::{token_matches, OWNER_CONSOLE};
    // A line typed at the local console: the operator's own scripts
    // (default script id 1, or no script yet) may use it.
    assert!(token_matches(OWNER_CONSOLE, 1));
    assert!(token_matches(OWNER_CONSOLE, 0));
    // ...not a signed app that happens to be running.
    assert!(!token_matches(OWNER_CONSOLE, 40));
    // A tap in an app's own window belongs to that app only.
    assert!(token_matches(40, 40));
    assert!(!token_matches(40, 41));
    assert!(!token_matches(40, 1));
    // No token.
    assert!(!token_matches(speech_gate::OWNER_NONE, 1));
}

#[test]
fn spoken_yes_no_is_strict() {
    use speech_endpoint::spoken_yes_no;
    assert_eq!(spoken_yes_no("Yes."), Some(true));
    assert_eq!(spoken_yes_no(" yeah, go ahead"), Some(true));
    assert_eq!(spoken_yes_no("Go ahead."), Some(true));
    assert_eq!(spoken_yes_no("Do it"), Some(true));
    assert_eq!(spoken_yes_no("No."), Some(false));
    assert_eq!(spoken_yes_no("Yes, no, stop"), Some(false));
    assert_eq!(spoken_yes_no("never mind"), Some(false));
    assert_eq!(spoken_yes_no(""), None);
    assert_eq!(spoken_yes_no("maybe later"), None);
    assert_eq!(spoken_yes_no("go to the kitchen"), None);
    assert_eq!(
        spoken_yes_no("yes I think that would be a very good idea"),
        None
    );
}

#[test]
fn spoken_action_offer_rules() {
    use speech_endpoint::{spoken_explain_lead, spoken_reply_text, spoken_wants_action};
    assert!(spoken_wants_action("Show me the network status.", true));
    assert!(spoken_wants_action("What is the network status?", true));
    assert!(spoken_wants_action("Run the daily check workflow", false));
    assert!(!spoken_wants_action("Tell me a joke", false));
    assert!(!spoken_wants_action("What is a firewall?", true));
    assert!(!spoken_wants_action(
        "Please explain the firewall status",
        true
    ));
    assert!(!spoken_wants_action(
        "How does the workflow engine work?",
        true
    ));
    assert!(spoken_explain_lead("Why is the sky blue"));
    assert!(spoken_explain_lead("tell me about the firewall"));
    assert!(!spoken_explain_lead("check the firewall"));
    assert_eq!(spoken_reply_text(" Bed three. "), "Bed three");
}

#[test]
fn spoken_plain_strips_console_dressing() {
    let mut out = [0u8; 64];
    let n =
        speech_endpoint::spoken_plain(b"\x1b[32magent:\x1b[0m  ok\r\n\tlink   up\x07\n", &mut out);
    assert_eq!(&out[..n], b"agent: ok link up ");
    let mut small = [0u8; 4];
    let n = speech_endpoint::spoken_plain("ab\u{00e9}\u{00e9}".as_bytes(), &mut small);
    assert_eq!(&small[..n], "ab\u{00e9}".as_bytes());
}
