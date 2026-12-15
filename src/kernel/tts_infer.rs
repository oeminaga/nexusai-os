//! VITS text-encoder inference core — leaf module (core + alloc only, no
//! kernel imports beyond the two sibling leaf modules `tts_pack_header` and
//! `tts_ops`, referenced via `super::`). Host-testable against onnxruntime
//! stage fixtures.
//!
//! Implements Piper VITS `enc_p` (the text encoder / prior) over a `.nxtts`
//! pack: phoneme-id embedding → 6 relative-position transformer layers →
//! projection to `m_p` / `logs_p`. The arithmetic is scalar-first f32
//! (correctness over speed); weights are dequantized f16→f32 on demand.
//!
//! ## Provenance of the non-weight scalars
//! Baked from the converter manifest's `skipped` section (the ONNX graph
//! excludes rank-0 float constants from the pack), verified 2026-07:
//!   * `EMB_SCALE`  = 13.856406211853027  (`/enc_p/Constant_output_0`, √192)
//!   * `ATTN_SCALE` =  9.797959327697754  (`.../attn_layers.0/Constant_10`, √96)
//!   * `LayerNorm` eps 9.999999747378752e-06 (== f32 `1e-5`) lives in
//!     `tts_ops::layer_norm`, matching the graph's `norm_layers_*` eps.
//!     The attention mask-fill (-10000.0) is unused here: a single sequence has
//!     an all-ones mask, so every `* x_mask` / masked-softmax is a no-op.
//!
//! ## Tensor names
//! This export names the phoneme embedding `"sid"` (not a torch module path);
//! every other tensor *is* a torch path, e.g.
//! `enc_p.encoder.attn_layers.0.conv_q.weight`. Rather than hardcode 111
//! hashes, names are built at runtime and hashed with the pack's own `fnv1a`
//! (each constructed name was verified against the manifest hash).

#![allow(dead_code)]

use alloc::vec;
use alloc::vec::Vec;

use super::tts_ops;
use super::tts_pack_header::{
    fnv1a, parse_tensor_entry, parse_tts_header, TensorEntry, TtsPackError, HEADER_BYTES,
    TENSOR_ENTRY_BYTES,
};

// --- Architecture constants (Piper en_US-lessac-medium, verified vs graph) --
const HIDDEN: usize = 192; // encoder channels C
const N_HEADS: usize = 2;
const HEAD_DIM: usize = HIDDEN / N_HEADS; // 96 = k_channels
const N_LAYERS: usize = 6;
const FFN_HIDDEN: usize = 768;
const FFN_KERNEL: usize = 3;
const WINDOW: usize = 4; // relative-position window; emb_rel_* have 2*W+1=9 rows
const REL_ROWS: usize = 2 * WINDOW + 1;
const PROJ_OUT: usize = 2 * HIDDEN; // 384 -> split into m_p / logs_p

/// Phoneme-embedding scale √HIDDEN (manifest `/enc_p/Constant_output_0`).
const EMB_SCALE: f32 = 13.856_406;
/// Attention score scale √`HEAD_DIM` (manifest `.../attn_layers.0/Constant_10`).
const ATTN_SCALE: f32 = 9.797_959;

/// Hard cap on sequence length; workspace arenas are sized for this and
/// anything longer returns `TimeTooLong` rather than overrunning.
pub const MAX_PHONEMES: usize = 512;

// --- Flow / stochastic-duration-predictor constants (verified vs ONNX graph) -
/// Coupling split: 192 → 96 + 96 (`half_channels`).
const HALF: usize = HIDDEN / 2;
/// `ResidualCouplingLayers` live at `flow.flows.{0,2,4,6}` (Flips between them).
const FLOW_BLOCKS: usize = 4;
/// `WaveNet` `enc` depth / kernel (dilation 1, pad 2) inside each coupling layer.
const WN_LAYERS: usize = 4;
const WN_KERNEL: usize = 5;
const WN_PAD: usize = (WN_KERNEL - 1) / 2; // 2
/// SDP `DDSConv` (dilated depth-separable) depth / kernel; dilations = 3^i.
const DDS_LAYERS: usize = 3;
const DDS_KERNEL: usize = 3;
/// Piecewise rational-quadratic spline (`ConvFlow`) parameters.
const SPLINE_BINS: usize = 10;
const SPLINE_PROJ: usize = SPLINE_BINS * 3 - 1; // 29 = widths(10)+heights(10)+deriv(9)
const TAIL_BOUND: f32 = 5.0; // manifest /dp/flows.*/Constant_19 (± linear tail)
const MIN_BIN: f32 = 1e-3; // DEFAULT_MIN_BIN_WIDTH / _HEIGHT (manifest Constant_83)
const MIN_DERIV: f32 = 1e-3; // DEFAULT_MIN_DERIVATIVE
/// `ConvFlow` divides unnormalized widths/heights by √`filter_channels` = √192.
const SPLINE_SCALE: f32 = 13.856_406;
/// SDP noise-w: the raw `dp_noise` is scaled by this before the inverse flow.
/// Baked (not a method arg) — Piper `noise_scale_w`, `scales[2]` = 0.8 in the
/// fixtures (manifest `/dp/Mul_1` multiplies `RandomNormalLike` by `scales[2]`).
const NOISE_W: f32 = 0.8;

/// Hard cap on expanded frame count (~47 s at 22.05 kHz / 256 hop); flow arenas
/// are sized for this and anything longer returns `UtteranceTooLong`.
pub const MAX_FRAMES: usize = 4096;

// --- HiFi-GAN decoder constants (Piper en_US-lessac-medium, verified vs graph)
// dec = conv_pre(192→256, k7 p3) → LeakyRelu(0.1) → 3 upsample stages → final
// LeakyRelu(0.01) → conv_post(32→1, k7 p3, NO bias) → tanh.
//
// NB this voice is a 3-stage / ResBlock2 decoder, NOT the 4-stage [3,7,11]
// ResBlock1 the task brief guessed at. Verified from the ONNX graph
// (tools/gen_tts_stage_fixtures.py graph dump, 2026-07):
//   * upsample_rates      = [8, 8, 4]   (total ×256, matches wav = frames·256)
//   * upsample_kernels    = [16, 16, 8] (ConvTranspose, pad = (k-stride)/2)
//   * channels 256 → 128 → 64 → 32
//   * resblock_kernels    = [3, 5, 7]   (3 resblocks per stage, 9 total)
//   * resblock_dilations  = [[1,2],[2,6],[3,12]] (ResBlock2: 2 convs per block)
//   * MRF combine = Σ resblocks / 3     (explicit graph Div by Constant 3)
const DEC_PRE_CH: usize = 256;
const DEC_STAGES: usize = 3;
/// Per upsample stage: (`out_channels`, kernel, stride, pad). Input channels are
/// [256, 128, 64] (= previous stage's out / `conv_pre` for stage 0).
const DEC_UPS: [(usize, usize, usize, usize); DEC_STAGES] =
    [(128, 16, 8, 4), (64, 16, 8, 4), (32, 8, 4, 2)];
const DEC_RESBLOCKS_PER_STAGE: usize = 3;
/// Kernel size of each of the 3 resblocks in a stage.
const DEC_RB_KERNEL: [usize; DEC_RESBLOCKS_PER_STAGE] = [3, 5, 7];
/// The two per-resblock dilations (`ResBlock2` has 2 convs). Pad = d·(k-1)/2.
const DEC_RB_DILATION: [[usize; 2]; DEC_RESBLOCKS_PER_STAGE] = [[1, 2], [2, 6], [3, 12]];
/// Total upsampling factor = Π strides = 256 (samples per input frame).
const DEC_UPSAMPLE: usize = 256;
/// Body `LeakyReLU` slope (pre-upsample + resblock pre-activations).
const DEC_LRELU: f32 = 0.1;
/// Final pre-conv_post `LeakyReLU` slope (graph `/dec/LeakyRelu_3`, alpha 0.01).
const DEC_LRELU_POST: f32 = 0.01;

/// Hard cap on decoder input frames for the M1 one-shot path (~3 s at
/// 22.05 kHz / 256 hop). Decoder arenas are sized for this; a longer frame
/// count returns `UtteranceTooLong`. Chunked streaming (overlap-save left-context
/// per layer) is a Milestone-3 follow-up when A2DP needs bounded latency.
pub const MAX_DEC_FRAMES: usize = 256;

/// Synthesis noise scales (Piper `scales`, matches the fixtures' meta):
/// `noise_scale` (prior), `length_scale` (durations). `NOISE_W` (SDP) is baked
/// into `predict_durations`.
const NOISE_SCALE: f32 = 0.667;
const LENGTH_SCALE: f32 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TtsError {
    Pack(TtsPackError),
    MissingTensor(u32),
    BufferTooSmall,
    TimeTooLong,
    /// The requested utterance expands to more decoder frames than the M1
    /// one-shot cap (`MAX_DEC_FRAMES`, ~3 s) supports — a normal long
    /// sentence, not a malformed input. Distinct from `TimeTooLong` (which is
    /// the phoneme-count cap, `MAX_PHONEMES`) so the CLI message is accurate.
    UtteranceTooLong,
    /// A phoneme id in the input sequence is >= the pack's `phoneme_count`.
    PhonemeIdOutOfRange,
    /// `tts_engine::say`/`status` called before a voice pack was loaded.
    NotLoaded,
    /// Disk-blob header/body read failed (no device, short device, or a
    /// `read_block`/`read_blocks` I/O error from the block driver).
    DiskReadFailed,
    /// Disk-blob header sector present but the magic or declared size field
    /// is malformed or exceeds the accepted cap.
    BlobInvalid,
    /// Pack allocation failed (`try_reserve_exact` returned `Err`) — reported
    /// cleanly instead of panicking the kernel via `handle_alloc_error`.
    AllocFailed,
    /// The `PcmSink` refused `start()`/`write()` (audio hardware unavailable
    /// or a downstream write failure).
    SinkUnavailable,
    /// The engine's global-state lock could not be acquired within the wait
    /// bound (stuck/crashed holder on another core, or same-hart reentrancy).
    LockBusy,
    /// A workspace/scratch arena allocation failed (`try_reserve` returned
    /// `Err`) — reported cleanly instead of panicking the kernel via
    /// `handle_alloc_error`.
    OutOfMemory,
}

impl TtsError {
    pub fn as_str(self) -> &'static str {
        match self {
            TtsError::Pack(_) => "tts pack parse error",
            TtsError::MissingTensor(_) => "tts tensor not found in pack",
            TtsError::BufferTooSmall => "tts scratch buffer too small",
            TtsError::TimeTooLong => "tts sequence exceeds MAX_PHONEMES",
            TtsError::UtteranceTooLong => {
                "tts utterance too long (~3s max in M1); say something shorter"
            }
            TtsError::PhonemeIdOutOfRange => "tts phoneme id exceeds pack vocab",
            TtsError::NotLoaded => "tts voice pack not loaded",
            TtsError::DiskReadFailed => "tts disk-blob read failed",
            TtsError::BlobInvalid => "tts disk-blob header invalid",
            TtsError::AllocFailed => "tts pack allocation failed",
            TtsError::SinkUnavailable => "tts audio sink unavailable",
            TtsError::LockBusy => "tts engine busy, try again",
            TtsError::OutOfMemory => "tts workspace allocation failed",
        }
    }
}

impl From<TtsPackError> for TtsError {
    fn from(e: TtsPackError) -> Self {
        TtsError::Pack(e)
    }
}

/// Shape metadata for a dequantized tensor; the f32 data itself lives in the
/// caller-provided scratch slice passed to [`TtsModel::tensor_f32`].
#[derive(Debug, Clone, Copy)]
pub struct TensorView {
    pub dims: [u32; 4],
    pub rank: u8,
    pub len: usize,
}

/// Parsed `.nxtts` pack: header + hash-sorted directory + f16 data blob.
pub struct TtsModel<'a> {
    pub sample_rate: u32,
    pub phoneme_count: u32,
    pub hidden_dim: u32,
    dir: Vec<TensorEntry>, // sorted by name_hash for binary search
    data: &'a [u8],        // pack bytes at/after data_offset
}

impl<'a> TtsModel<'a> {
    pub fn parse(pack: &'a [u8]) -> Result<Self, TtsError> {
        let h = parse_tts_header(pack)?;
        let dir_start = h.dir_offset as usize;
        let count = h.tensor_count as usize;
        let dir_end = dir_start
            .checked_add(count * TENSOR_ENTRY_BYTES)
            .ok_or(TtsError::Pack(TtsPackError::BadField))?;
        if dir_end > pack.len() || (h.data_offset as usize) > pack.len() {
            return Err(TtsError::Pack(TtsPackError::TooShort));
        }
        // A pack with no phoneme vocabulary (or no hidden dim) can never run
        // inference; reject here so encode_text can't underflow `vocab - 1`.
        if h.phoneme_count == 0 || h.hidden_dim == 0 {
            return Err(TtsError::Pack(TtsPackError::BadField));
        }
        let mut dir = Vec::with_capacity(count);
        for i in 0..count {
            let at = dir_start + i * TENSOR_ENTRY_BYTES;
            dir.push(parse_tensor_entry(&pack[at..at + TENSOR_ENTRY_BYTES])?);
        }
        dir.sort_unstable_by_key(|e| e.name_hash);
        const { assert!(HEADER_BYTES == 32) }
        Ok(TtsModel {
            sample_rate: h.sample_rate,
            phoneme_count: h.phoneme_count,
            hidden_dim: h.hidden_dim,
            dir,
            data: &pack[h.data_offset as usize..],
        })
    }

    fn entry(&self, name_hash: u32) -> Result<&TensorEntry, TtsError> {
        let idx = self
            .dir
            .binary_search_by_key(&name_hash, |e| e.name_hash)
            .map_err(|_| TtsError::MissingTensor(name_hash))?;
        Ok(&self.dir[idx])
    }

    /// Dequantize a tensor's f16 payload into `scratch`, returning its shape.
    pub fn tensor_f32(&self, name_hash: u32, scratch: &mut [f32]) -> Result<TensorView, TtsError> {
        let e = *self.entry(name_hash)?;
        let off = e.offset as usize;
        let byte_len = e.byte_len as usize;
        let n = byte_len / 2;
        if scratch.len() < n {
            return Err(TtsError::BufferTooSmall);
        }
        let end = off
            .checked_add(byte_len)
            .ok_or(TtsError::Pack(TtsPackError::TooShort))?;
        let src = self
            .data
            .get(off..end)
            .ok_or(TtsError::Pack(TtsPackError::TooShort))?;
        dequant_f16(src, &mut scratch[..n]);
        Ok(TensorView {
            dims: e.dims,
            rank: e.rank,
            len: n,
        })
    }

    /// Convenience: dequantize by constructed name, hashed with the pack fnv1a.
    fn load(&self, name: &str, scratch: &mut [f32]) -> Result<usize, TtsError> {
        let v = self.tensor_f32(fnv1a(name.as_bytes()), scratch)?;
        Ok(v.len)
    }

    /// Text encoder: phoneme IDs → (`hidden`, `m_p`, `logs_p`), each channel-
    /// major `[HIDDEN][T]`, written into `ws`. Returns `T = ids.len()`.
    pub fn encode_text(&self, ids: &[i64], ws: &mut TtsWorkspace) -> Result<usize, TtsError> {
        let t = ids.len();
        if t == 0 {
            return Ok(0);
        }
        if t > ws.max_t {
            return Err(TtsError::TimeTooLong);
        }

        // 1) Embedding lookup + √HIDDEN scale → x[C][T] (channel-major).
        //    `sid` is [phoneme_count, HIDDEN] row-major.
        let vocab = self.phoneme_count as usize;
        self.load("sid", &mut ws.embed)?;
        for (col, &id) in ids.iter().enumerate() {
            // Out-of-vocab ids are a caller bug (the text front-end only
            // emits ids from the voice's own phoneme_id_map); fail loudly
            // rather than silently reading a wrong embedding row.
            if id < 0 || id as usize >= vocab {
                return Err(TtsError::PhonemeIdOutOfRange);
            }
            let row = id as usize;
            for c in 0..HIDDEN {
                ws.x[c * t + col] = ws.embed[row * HIDDEN + c] * EMB_SCALE;
            }
        }

        for layer in 0..N_LAYERS {
            self.attention_block(layer, t, ws)?;
            self.ffn_block(layer, t, ws)?;
        }

        // Final projection (conv1d k=1, 192→384) then split into m_p / logs_p.
        self.load_named(&layer_proj_name("weight"), &mut ws.w)?;
        self.load_named(&layer_proj_name("bias"), &mut ws.bias)?;
        tts_ops::conv1d(
            &ws.x,
            HIDDEN,
            t,
            &ws.w,
            Some(&ws.bias),
            PROJ_OUT,
            1,
            1,
            0,
            1,
            &mut ws.tmp,
        );
        // hidden output = encoder result (x); m_p = channels 0..192, logs_p = 192..384
        ws.hidden[..HIDDEN * t].copy_from_slice(&ws.x[..HIDDEN * t]);
        ws.m_p[..HIDDEN * t].copy_from_slice(&ws.tmp[..HIDDEN * t]);
        ws.logs_p[..HIDDEN * t].copy_from_slice(&ws.tmp[HIDDEN * t..2 * HIDDEN * t]);
        Ok(t)
    }

    fn load_named(&self, name: &TensorName, scratch: &mut [f32]) -> Result<usize, TtsError> {
        self.load(name.as_str(), scratch)
    }

    /// Relative-position multi-head self-attention + residual + `LayerNorm`.
    fn attention_block(
        &self,
        layer: usize,
        t: usize,
        ws: &mut TtsWorkspace,
    ) -> Result<(), TtsError> {
        // q, k, v via conv1d k=1 (== per-timestep linear).
        for (which, dst) in [(AttnW::Q, 0usize), (AttnW::K, 1), (AttnW::V, 2)] {
            self.load(&attn_name(layer, which, false), &mut ws.w)?;
            self.load(&attn_name(layer, which, true), &mut ws.bias)?;
            let out: &mut [f32] = match dst {
                0 => &mut ws.q,
                1 => &mut ws.k,
                _ => &mut ws.v,
            };
            tts_ops::conv1d(
                &ws.x,
                HIDDEN,
                t,
                &ws.w,
                Some(&ws.bias),
                HIDDEN,
                1,
                1,
                0,
                1,
                out,
            );
        }
        // Scale q by 1/√HEAD_DIM up-front (matches graph's Div on the query).
        let inv = 1.0 / ATTN_SCALE;
        for v in &mut ws.q[..HIDDEN * t] {
            *v *= inv;
        }
        // Relative-position embeddings (shared across heads): [REL_ROWS][HEAD_DIM].
        self.load(&rel_name(layer, true), &mut ws.rel_k)?;
        self.load(&rel_name(layer, false), &mut ws.rel_v)?;

        // Per head, compute scores → softmax → weighted value + relative value.
        for h in 0..N_HEADS {
            let base = h * HEAD_DIM;
            for i in 0..t {
                // scores[j] for this query position i.
                let scores = &mut ws.scores[..t];
                for (j, item) in scores.iter_mut().enumerate().take(t) {
                    let mut s = 0f32;
                    for d in 0..HEAD_DIM {
                        s += ws.q[(base + d) * t + i] * ws.k[(base + d) * t + j];
                    }
                    // Relative-key term, nonzero only within ±WINDOW.
                    let delta = j as isize - i as isize;
                    if delta.unsigned_abs() <= WINDOW {
                        let r = (delta + WINDOW as isize) as usize;
                        let mut sr = 0f32;
                        for d in 0..HEAD_DIM {
                            sr += ws.q[(base + d) * t + i] * ws.rel_k[r * HEAD_DIM + d];
                        }
                        s += sr;
                    }
                    (*item) = s;
                }
                // softmax over j (mask is all-ones for a single sequence).
                let mut mx = f32::NEG_INFINITY;
                for &s in scores.iter() {
                    if s > mx {
                        mx = s;
                    }
                }
                let mut sum = 0f32;
                for s in scores.iter_mut() {
                    *s = expf(*s - mx);
                    sum += *s;
                }
                let norm = 1.0 / sum;
                for s in scores.iter_mut() {
                    *s *= norm;
                }
                // output[d] = Σ_j p[j]·v[j] + Σ_{|Δ|≤W} p[j]·rel_v[Δ+W]
                for d in 0..HEAD_DIM {
                    let mut o = 0f32;
                    for (j, item) in scores.iter().enumerate().take(t) {
                        o += (*item) * ws.v[(base + d) * t + j];
                    }
                    ws.attn[(base + d) * t + i] = o;
                }
                for (j, item) in scores.iter().enumerate().take(t) {
                    let delta = j as isize - i as isize;
                    if delta.unsigned_abs() > WINDOW {
                        continue;
                    }
                    let r = (delta + WINDOW as isize) as usize;
                    let p = *item;
                    for d in 0..HEAD_DIM {
                        ws.attn[(base + d) * t + i] += p * ws.rel_v[r * HEAD_DIM + d];
                    }
                }
            }
        }

        // Output projection conv_o (k=1) then residual add into x.
        self.load(&attn_name(layer, AttnW::O, false), &mut ws.w)?;
        self.load(&attn_name(layer, AttnW::O, true), &mut ws.bias)?;
        tts_ops::conv1d(
            &ws.attn,
            HIDDEN,
            t,
            &ws.w,
            Some(&ws.bias),
            HIDDEN,
            1,
            1,
            0,
            1,
            &mut ws.tmp,
        );
        for i in 0..HIDDEN * t {
            ws.x[i] += ws.tmp[i];
        }
        // LayerNorm (over channels) with layer's gamma/beta.
        self.load(&norm_name(layer, 1, true), &mut ws.gamma)?;
        self.load(&norm_name(layer, 1, false), &mut ws.beta)?;
        tts_ops::layer_norm(&mut ws.x[..HIDDEN * t], t, HIDDEN, &ws.gamma, &ws.beta);
        Ok(())
    }

    /// Position-wise FFN: conv1d(k3,192→768) → `ReLU` → conv1d(k3,768→192),
    /// residual, `LayerNorm`.
    fn ffn_block(&self, layer: usize, t: usize, ws: &mut TtsWorkspace) -> Result<(), TtsError> {
        // conv_1: 192 → 768, kernel 3, pad 1.
        self.load(&ffn_name(layer, 1, false), &mut ws.w)?;
        self.load(&ffn_name(layer, 1, true), &mut ws.bias)?;
        tts_ops::conv1d(
            &ws.x,
            HIDDEN,
            t,
            &ws.w,
            Some(&ws.bias),
            FFN_HIDDEN,
            FFN_KERNEL,
            1,
            1,
            1,
            &mut ws.ffn_hidden,
        );
        // ReLU (leaky_relu slope 0).
        tts_ops::leaky_relu(&mut ws.ffn_hidden[..FFN_HIDDEN * t], 0.0);
        // conv_2: 768 → 192, kernel 3, pad 1.
        self.load(&ffn_name(layer, 2, false), &mut ws.w)?;
        self.load(&ffn_name(layer, 2, true), &mut ws.bias)?;
        tts_ops::conv1d(
            &ws.ffn_hidden,
            FFN_HIDDEN,
            t,
            &ws.w,
            Some(&ws.bias),
            HIDDEN,
            FFN_KERNEL,
            1,
            1,
            1,
            &mut ws.tmp,
        );
        for i in 0..HIDDEN * t {
            ws.x[i] += ws.tmp[i];
        }
        self.load(&norm_name(layer, 2, true), &mut ws.gamma)?;
        self.load(&norm_name(layer, 2, false), &mut ws.beta)?;
        tts_ops::layer_norm(&mut ws.x[..HIDDEN * t], t, HIDDEN, &ws.gamma, &ws.beta);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Task 6: stochastic duration predictor (`dp`), length regulator, flow.
    // -----------------------------------------------------------------------

    /// Stochastic duration predictor (inverse). Conditions on the encoder
    /// output (`ws.hidden`), inverts the SDP normalizing flow with the injected
    /// `dp_noise` (raw, `[2·t]`; scaled by `NOISE_W` here), and writes integer
    /// per-phoneme durations `ceil(exp(logw) · length_scale)` into
    /// `ws.durations` (length `t`).
    pub fn predict_durations(
        &self,
        ws: &mut TtsWorkspace,
        t: usize,
        dp_noise: &[f32],
        length_scale: f32,
    ) -> Result<(), TtsError> {
        if t == 0 {
            ws.durations.clear();
            return Ok(());
        }
        if t > ws.max_t {
            return Err(TtsError::TimeTooLong);
        }
        if dp_noise.len() < 2 * t {
            return Err(TtsError::BufferTooSmall);
        }

        // --- Conditioning head: g = proj(convs(pre(enc_hidden))) [HIDDEN][t] ---
        // pre: conv1d k1 HIDDEN->HIDDEN over the encoder output.
        self.load("dp.pre.weight", &mut ws.w)?;
        self.load("dp.pre.bias", &mut ws.bias)?;
        tts_ops::conv1d(
            &ws.hidden[..HIDDEN * t],
            HIDDEN,
            t,
            &ws.w,
            Some(&ws.bias),
            HIDDEN,
            1,
            1,
            0,
            1,
            &mut ws.dp_a,
        );
        // convs: DDSConv (3 layers) in place on dp_a, no external conditioning.
        self.ddsconv(
            "dp.convs",
            &mut ws.dp_a,
            None,
            t,
            &mut ws.w,
            &mut ws.bias,
            &mut ws.gamma,
            &mut ws.beta,
            &mut ws.dds_y,
            &mut ws.dds_z,
        )?;
        // proj: conv1d k1 HIDDEN->HIDDEN → conditioning g (x_mask all ones).
        self.load("dp.proj.weight", &mut ws.w)?;
        self.load("dp.proj.bias", &mut ws.bias)?;
        tts_ops::conv1d(
            &ws.dp_a[..HIDDEN * t],
            HIDDEN,
            t,
            &ws.w,
            Some(&ws.bias),
            HIDDEN,
            1,
            1,
            0,
            1,
            &mut ws.dp_g,
        );

        // --- Latent z0/z1 = dp_noise · NOISE_W, [2][t] (channel-major) ---
        for (i, item) in dp_noise.iter().enumerate().take(2 * t) {
            ws.dp_z[i] = (*item) * NOISE_W;
        }

        // Inverse flow stack (see module notes): the reversed SDP flows reduce
        // to [Flip, CF7, Flip, CF5, Flip, CF3, Flip, ElementwiseAffine0].
        // ConvFlow indices applied in reverse: 7, 5, 3.
        for &cf in &[7usize, 5, 3] {
            self.flip2(&mut ws.dp_z, t);
            self.convflow_inverse(cf, t, ws)?;
        }
        self.flip2(&mut ws.dp_z, t);
        // ElementwiseAffine (flows.0), reverse: (z - m) · exp(-logs) per channel.
        self.load("dp.flows.0.m", &mut ws.bias)?; // m[2]
        let m0 = ws.bias[0];
        let m1 = ws.bias[1];
        self.load("/dp/flows.0/Exp_output_0", &mut ws.bias)?; // exp(-logs)[2]
        let e0 = ws.bias[0];
        let e1 = ws.bias[1];
        for j in 0..t {
            ws.dp_z[j] = (ws.dp_z[j] - m0) * e0;
            ws.dp_z[t + j] = (ws.dp_z[t + j] - m1) * e1;
        }

        // logw = z0 (channel 0). durations = ceil(exp(logw) · length_scale).
        ws.durations.clear();
        for j in 0..t {
            let w = expf(ws.dp_z[j]) * length_scale;
            ws.durations.push(libm::ceilf(w) as u32);
        }
        Ok(())
    }

    /// `DDSConv` (dilated depth-separable conv, 3 layers) in place on `buf`
    /// `[HIDDEN][t]`. `prefix` is the module path (`"dp.convs"` or
    /// `"dp.flows.N.convs"`); optional `cond` (`[HIDDEN][t]`) is added once up
    /// front (the `ConvFlow` conditioning `g`). All scratch is passed as disjoint
    /// borrows so callers can hand in distinct `TtsWorkspace` fields.
    #[allow(clippy::too_many_arguments)]
    fn ddsconv(
        &self,
        prefix: &str,
        buf: &mut [f32],
        cond: Option<&[f32]>,
        t: usize,
        w: &mut [f32],
        bias: &mut [f32],
        gamma: &mut [f32],
        beta: &mut [f32],
        dds_y: &mut [f32],
        dds_z: &mut [f32],
    ) -> Result<(), TtsError> {
        if let Some(g) = cond {
            for i in 0..HIDDEN * t {
                buf[i] += g[i];
            }
        }
        for i in 0..DDS_LAYERS {
            let dil = pow_usize(DDS_KERNEL, i);
            let pad = (DDS_KERNEL - 1) * dil / 2;
            // convs_sep[i]: depthwise conv (groups = HIDDEN), kernel 3.
            self.load(&dds_name(prefix, "convs_sep", i, false), w)?;
            self.load(&dds_name(prefix, "convs_sep", i, true), bias)?;
            tts_ops::conv1d(
                &buf[..HIDDEN * t],
                HIDDEN,
                t,
                w,
                Some(bias),
                HIDDEN,
                DDS_KERNEL,
                dil,
                pad,
                HIDDEN,
                dds_y,
            );
            // norms_1[i] → gelu.
            self.load(&dds_name(prefix, "norms_1", i, true), gamma)?;
            self.load(&dds_name(prefix, "norms_1", i, false), beta)?;
            tts_ops::layer_norm(&mut dds_y[..HIDDEN * t], t, HIDDEN, gamma, beta);
            gelu_slice(&mut dds_y[..HIDDEN * t]);
            // convs_1x1[i]: conv k1 HIDDEN->HIDDEN.
            self.load(&dds_name(prefix, "convs_1x1", i, false), w)?;
            self.load(&dds_name(prefix, "convs_1x1", i, true), bias)?;
            tts_ops::conv1d(
                &dds_y[..HIDDEN * t],
                HIDDEN,
                t,
                w,
                Some(bias),
                HIDDEN,
                1,
                1,
                0,
                1,
                dds_z,
            );
            // norms_2[i] → gelu.
            self.load(&dds_name(prefix, "norms_2", i, true), gamma)?;
            self.load(&dds_name(prefix, "norms_2", i, false), beta)?;
            tts_ops::layer_norm(&mut dds_z[..HIDDEN * t], t, HIDDEN, gamma, beta);
            gelu_slice(&mut dds_z[..HIDDEN * t]);
            // residual: x = x + y.
            for k in 0..HIDDEN * t {
                buf[k] += dds_z[k];
            }
        }
        Ok(())
    }

    /// `ConvFlow` (piecewise rational-quadratic spline coupling) inverse for
    /// `dp.flows.{idx}`. Transforms channel 1 of `ws.dp_z` using channel 0 as
    /// the pre-input and `ws.dp_g` as `DDSConv` conditioning.
    fn convflow_inverse(
        &self,
        idx: usize,
        t: usize,
        ws: &mut TtsWorkspace,
    ) -> Result<(), TtsError> {
        // h = pre(x0): conv k1 1->HIDDEN over channel 0 (dp_z[0..t]).
        self.load(&cf_name(idx, "pre", "weight"), &mut ws.w)?;
        self.load(&cf_name(idx, "pre", "bias"), &mut ws.bias)?;
        tts_ops::conv1d(
            &ws.dp_z[0..t],
            1,
            t,
            &ws.w,
            Some(&ws.bias),
            HIDDEN,
            1,
            1,
            0,
            1,
            &mut ws.cf_h,
        );
        // convs: DDSConv conditioned on g = dp_g (disjoint field borrows).
        let convs_prefix = cf_convs_prefix(idx);
        self.ddsconv(
            convs_prefix.as_str(),
            &mut ws.cf_h,
            Some(&ws.dp_g[..HIDDEN * t]),
            t,
            &mut ws.w,
            &mut ws.bias,
            &mut ws.gamma,
            &mut ws.beta,
            &mut ws.dds_y,
            &mut ws.dds_z,
        )?;
        // proj: conv k1 HIDDEN->SPLINE_PROJ.
        self.load(&cf_name(idx, "proj", "weight"), &mut ws.w)?;
        self.load(&cf_name(idx, "proj", "bias"), &mut ws.bias)?;
        tts_ops::conv1d(
            &ws.cf_h[..HIDDEN * t],
            HIDDEN,
            t,
            &ws.w,
            Some(&ws.bias),
            SPLINE_PROJ,
            1,
            1,
            0,
            1,
            &mut ws.cf_proj,
        );
        // Per-timestep spline: transform x1 = dp_z[t + j].
        let mut uw = [0f32; SPLINE_BINS];
        let mut uh = [0f32; SPLINE_BINS];
        let mut ud = [0f32; SPLINE_BINS - 1];
        for j in 0..t {
            for b in 0..SPLINE_BINS {
                uw[b] = ws.cf_proj[b * t + j] / SPLINE_SCALE;
                uh[b] = ws.cf_proj[(SPLINE_BINS + b) * t + j] / SPLINE_SCALE;
            }
            for (b, udb) in ud.iter_mut().enumerate() {
                *udb = ws.cf_proj[(2 * SPLINE_BINS + b) * t + j];
            }
            let x1 = ws.dp_z[t + j];
            ws.dp_z[t + j] = rqs_inverse(x1, &uw, &uh, &ud);
        }
        Ok(())
    }

    /// Length regulator + prior sample. Expands `m_p`/`logs_p` by the integer
    /// `ws.durations` to `F = Σdurations` frames, then draws the prior:
    /// `z_p = m_p_exp + exp(logs_p_exp) · frame_noise · noise_scale`, written to
    /// `ws.z` `[HIDDEN][F]`. Returns `F`.
    // 2026-10-29 (IEC 62304 §5.5.2): pure DSP helper kept on the model type for call-site symmetry; it operates only on workspace arguments.
    #[allow(clippy::unused_self)]
    pub fn length_regulate_and_sample(
        &self,
        ws: &mut TtsWorkspace,
        t: usize,
        frame_noise: &[f32],
        noise_scale: f32,
    ) -> Result<usize, TtsError> {
        if ws.durations.len() != t {
            return Err(TtsError::BufferTooSmall);
        }
        let mut frames = 0usize;
        for &d in &ws.durations {
            frames += d as usize;
        }
        if frames > ws.max_frames {
            return Err(TtsError::UtteranceTooLong);
        }
        if frame_noise.len() < HIDDEN * frames {
            return Err(TtsError::BufferTooSmall);
        }
        // Expand: frame f belongs to phoneme i (durations laid out contiguously).
        for c in 0..HIDDEN {
            let mut f = 0usize;
            for i in 0..t {
                let mp = ws.m_p[c * t + i];
                let lp = ws.logs_p[c * t + i];
                let sd = expf(lp);
                for _ in 0..ws.durations[i] {
                    let n = frame_noise[c * frames + f];
                    ws.z[c * frames + f] = mp + sd * n * noise_scale;
                    f += 1;
                }
            }
        }
        Ok(frames)
    }

    /// Inverse residual-coupling flow: `z_p → z`, `[HIDDEN][frames]`, in place on
    /// `ws.z`. Four `ResidualCouplingLayer`s (`flow.flows.{6,4,2,0}`) applied in
    /// reverse with channel-flips between them (see module notes).
    pub fn flow_inverse(&self, ws: &mut TtsWorkspace, frames: usize) -> Result<(), TtsError> {
        if frames > ws.max_frames {
            return Err(TtsError::UtteranceTooLong);
        }
        if frames == 0 {
            return Ok(());
        }
        // reversed(flows) = [Flip, RCL6, Flip, RCL4, Flip, RCL2, Flip, RCL0].
        for &flow in &[6usize, 4, 2, 0] {
            self.flip_channels(&mut ws.z, frames);
            self.coupling_inverse(flow, frames, ws)?;
        }
        Ok(())
    }

    /// One `ResidualCouplingLayer` inverse (`mean_only`): split 96+96,
    /// `m = post(WN(pre(x0)))`, `x1 ← x1 - m`.
    fn coupling_inverse(
        &self,
        flow: usize,
        f: usize,
        ws: &mut TtsWorkspace,
    ) -> Result<(), TtsError> {
        let block = flow / 2; // 0,2,4,6 → 0..4 for the WN weight tables
                              // pre: conv k1 HALF->HIDDEN on x0 = z[0..HALF].
        self.load(flow_name(flow, "pre", "weight").as_str(), &mut ws.w)?;
        self.load(flow_name(flow, "pre", "bias").as_str(), &mut ws.bias)?;
        tts_ops::conv1d(
            &ws.z[0..HALF * f],
            HALF,
            f,
            &ws.w,
            Some(&ws.bias),
            HIDDEN,
            1,
            1,
            0,
            1,
            &mut ws.f_pre,
        );
        // WN enc → stats accumulator in f_out [HIDDEN][f].
        self.wavenet(block, f, ws)?;
        // post: conv k1 HIDDEN->HALF.
        self.load(flow_name(flow, "post", "weight").as_str(), &mut ws.w)?;
        self.load(flow_name(flow, "post", "bias").as_str(), &mut ws.bias)?;
        tts_ops::conv1d(
            &ws.f_out[..HIDDEN * f],
            HIDDEN,
            f,
            &ws.w,
            Some(&ws.bias),
            HALF,
            1,
            1,
            0,
            1,
            &mut ws.f_stats,
        );
        // x1 = x1 - m (mean-only; logs = 0). x1 = z[HALF..HIDDEN].
        for i in 0..HALF * f {
            ws.z[HALF * f + i] -= ws.f_stats[i];
        }
        Ok(())
    }

    /// `WaveNet` `enc` (4 gated dilated-conv layers, no conditioning) over
    /// `ws.f_pre` `[HIDDEN][f]`; writes the summed skip output to `ws.f_out`.
    fn wavenet(&self, block: usize, f: usize, ws: &mut TtsWorkspace) -> Result<(), TtsError> {
        // running x starts at f_pre; skip accumulator f_out starts at 0.
        for v in &mut ws.f_out[..HIDDEN * f] {
            *v = 0.0;
        }
        for l in 0..WN_LAYERS {
            // in_layers[l]: conv k5 dil1 pad2 HIDDEN->2·HIDDEN.
            self.load(wn_in_name(block, l), &mut ws.w)?;
            self.load(&flow_enc_bias(block, "in_layers", l), &mut ws.bias)?;
            tts_ops::conv1d(
                &ws.f_pre[..HIDDEN * f],
                HIDDEN,
                f,
                &ws.w,
                Some(&ws.bias),
                2 * HIDDEN,
                WN_KERNEL,
                1,
                WN_PAD,
                1,
                &mut ws.f_in,
            );
            // gated activation: acts = tanh(a[:HIDDEN]) · sigmoid(a[HIDDEN:]).
            for c in 0..HIDDEN {
                for x in 0..f {
                    let ta = tts_ops::tanh_approx(ws.f_in[c * f + x]);
                    let sa = tts_ops::sigmoid(ws.f_in[(HIDDEN + c) * f + x]);
                    ws.f_acts[c * f + x] = ta * sa;
                }
            }
            // res_skip_layers[l]: conv k1. out = 2·HIDDEN (l<3) or HIDDEN (l==3).
            let rs_out = if l < WN_LAYERS - 1 {
                2 * HIDDEN
            } else {
                HIDDEN
            };
            self.load(wn_res_name(block, l), &mut ws.w)?;
            self.load(&flow_enc_bias(block, "res_skip_layers", l), &mut ws.bias)?;
            tts_ops::conv1d(
                &ws.f_acts[..HIDDEN * f],
                HIDDEN,
                f,
                &ws.w,
                Some(&ws.bias),
                rs_out,
                1,
                1,
                0,
                1,
                &mut ws.f_rs,
            );
            if l < WN_LAYERS - 1 {
                // res into running x (f_pre), skip into f_out.
                for i in 0..HIDDEN * f {
                    ws.f_pre[i] += ws.f_rs[i];
                    ws.f_out[i] += ws.f_rs[HIDDEN * f + i];
                }
            } else {
                for i in 0..HIDDEN * f {
                    ws.f_out[i] += ws.f_rs[i];
                }
            }
        }
        Ok(())
    }

    /// Full-channel reversal `torch.flip(x, [1])` over `[HIDDEN][f]`: row `c`
    /// swaps with row `HIDDEN-1-c`.
    // 2026-10-29 (IEC 62304 §5.5.2): pure DSP helper kept on the model type for call-site symmetry; it operates only on workspace arguments.
    #[allow(clippy::unused_self)]
    fn flip_channels(&self, z: &mut [f32], f: usize) {
        for c in 0..HALF {
            let (lo, hi) = (c, HIDDEN - 1 - c);
            for x in 0..f {
                z.swap(lo * f + x, hi * f + x);
            }
        }
    }

    /// 2-channel flip for the SDP latent `[2][t]` (`torch.flip(z, [1])`).
    // 2026-10-29 (IEC 62304 §5.5.2): pure DSP helper kept on the model type for call-site symmetry; it operates only on workspace arguments.
    #[allow(clippy::unused_self)]
    fn flip2(&self, z: &mut [f32], t: usize) {
        for j in 0..t {
            z.swap(j, t + j);
        }
    }

    // -----------------------------------------------------------------------
    // Task 7: HiFi-GAN decoder (`dec`) and end-to-end synthesis.
    // -----------------------------------------------------------------------

    /// HiFi-GAN decoder: `z` `[HIDDEN][frames]` (in `ws.z`) → mono i16 @
    /// `sample_rate`, streamed to `emit` in i16 chunks. Returns total samples
    /// (`frames · 256`).
    ///
    /// dec = `conv_pre(192→256`, k7 p3) → LeakyReLU(0.1) → 3× \[ `ConvTranspose`
    /// upsample + MRF(3 `ResBlock2`, kernels \[3,5,7\], dilations
    /// \[\[1,2\],\[2,6\],\[3,12\]\]) summed and ÷3 \] → LeakyReLU(0.01) →
    /// `conv_post(32→1`, k7 p3, no bias) → tanh → clamp(x·32767).
    ///
    /// One-shot: `frames > MAX_DEC_FRAMES` (~3 s) returns `UtteranceTooLong`;
    /// chunked streaming is a Milestone-3 follow-up (see `MAX_DEC_FRAMES`).
    pub fn decode(
        &self,
        ws: &mut TtsWorkspace,
        frames: usize,
        emit: &mut dyn FnMut(&[i16]),
    ) -> Result<usize, TtsError> {
        if frames == 0 {
            return Ok(0);
        }
        if frames > ws.max_dec_frames {
            return Err(TtsError::UtteranceTooLong);
        }

        // conv_pre: z[HIDDEN][frames] → dec_x[256][frames].
        self.load("dec.conv_pre.weight", &mut ws.w)?;
        self.load("dec.conv_pre.bias", &mut ws.bias)?;
        tts_ops::conv1d(
            &ws.z[..HIDDEN * frames],
            HIDDEN,
            frames,
            &ws.w,
            Some(&ws.bias),
            DEC_PRE_CH,
            7,
            1,
            3,
            1,
            &mut ws.dec_x,
        );
        let mut cc = DEC_PRE_CH; // current channels (dec_x)
        let mut ct = frames; // current time

        for (s, item) in DEC_UPS.iter().enumerate().take(DEC_STAGES) {
            let (oc, k, stride, pad) = *item;
            // Pre-upsample activation on the running feature map.
            tts_ops::leaky_relu(&mut ws.dec_x[..cc * ct], DEC_LRELU);
            // ConvTranspose upsample: dec_x[cc][ct] → dec_up[oc][ot].
            self.load(&dec_ups_name(s, false), &mut ws.w)?;
            self.load(&dec_ups_name(s, true), &mut ws.bias)?;
            let ot = tts_ops::conv_transpose1d(
                &ws.dec_x[..cc * ct],
                cc,
                ct,
                &ws.w,
                Some(&ws.bias),
                oc,
                k,
                stride,
                pad,
                &mut ws.dec_up,
            );
            let n = oc * ot;
            // MRF: accumulate the 3 resblocks into dec_x (now free), ÷3 at end.
            for v in &mut ws.dec_x[..n] {
                *v = 0.0;
            }
            for r in 0..DEC_RESBLOCKS_PER_STAGE {
                let rb = s * DEC_RESBLOCKS_PER_STAGE + r;
                let kk = DEC_RB_KERNEL[r];
                // ResBlock2: x_run starts at the (shared) upsample output.
                ws.dec_run[..n].copy_from_slice(&ws.dec_up[..n]);
                for (c, item) in DEC_RB_DILATION[r].iter().enumerate() {
                    let dil = *item;
                    let p = dil * (kk - 1) / 2;
                    // la = leaky_relu(x_run); tmp = conv(la); x_run += tmp.
                    ws.dec_la[..n].copy_from_slice(&ws.dec_run[..n]);
                    tts_ops::leaky_relu(&mut ws.dec_la[..n], DEC_LRELU);
                    self.load(&dec_rb_name(rb, c, false), &mut ws.w)?;
                    self.load(&dec_rb_name(rb, c, true), &mut ws.bias)?;
                    tts_ops::conv1d(
                        &ws.dec_la[..n],
                        oc,
                        ot,
                        &ws.w,
                        Some(&ws.bias),
                        oc,
                        kk,
                        dil,
                        p,
                        1,
                        &mut ws.dec_tmp,
                    );
                    for i in 0..n {
                        ws.dec_run[i] += ws.dec_tmp[i];
                    }
                }
                for i in 0..n {
                    ws.dec_x[i] += ws.dec_run[i];
                }
            }
            let inv = 1.0 / DEC_RESBLOCKS_PER_STAGE as f32;
            for v in &mut ws.dec_x[..n] {
                *v *= inv;
            }
            cc = oc;
            ct = ot;
        }

        // Final activation (slope 0.01) → conv_post (32→1, k7 p3, no bias).
        tts_ops::leaky_relu(&mut ws.dec_x[..cc * ct], DEC_LRELU_POST);
        self.load("dec.conv_post.weight", &mut ws.w)?;
        tts_ops::conv1d(
            &ws.dec_x[..cc * ct],
            cc,
            ct,
            &ws.w,
            None,
            1,
            7,
            1,
            3,
            1,
            &mut ws.dec_up,
        );
        // tanh → i16, streamed in fixed chunks to bound the emit buffer.
        let total = ct;
        let mut chunk = [0i16; 512];
        let mut i = 0;
        while i < total {
            let n = (total - i).min(chunk.len());
            for (j, slot) in chunk[..n].iter_mut().enumerate() {
                let v = tts_ops::tanh_approx(ws.dec_up[i + j]);
                *slot = (v * 32767.0).clamp(-32768.0, 32767.0) as i16;
            }
            emit(&chunk[..n]);
            i += n;
        }
        Ok(total)
    }

    /// End-to-end synthesis: phoneme IDs → mono i16 @ `sample_rate`, streamed to
    /// `emit`. Wires encoder → SDP durations → length regulator/prior → inverse
    /// flow → decoder, drawing all randomness from a seeded LCG (Box-Muller).
    pub fn synthesize(
        &self,
        ids: &[i64],
        seed: u64,
        ws: &mut TtsWorkspace,
        emit: &mut dyn FnMut(&[i16]),
    ) -> Result<usize, TtsError> {
        let t = self.encode_text(ids, ws)?;
        if t == 0 {
            return Ok(0);
        }
        let mut rng = Lcg(seed);
        // Noise comes from the preallocated workspace arena (no per-call heap
        // allocation — arena discipline, see for_model). The arena is taken
        // out of `ws` for the duration of the borrow-conflicting calls and
        // restored before returning (capacity is preserved either way).
        let mut noise = core::mem::take(&mut ws.synth_noise);
        let result = (|| {
            // dp_noise [2·t] feeds the SDP.
            for v in &mut noise[..2 * t] {
                *v = rng.next_gaussian();
            }
            self.predict_durations(ws, t, &noise[..2 * t], LENGTH_SCALE)?;
            let frames: usize = ws.durations.iter().map(|&d| d as usize).sum();
            // Early cap check: `decode()` rejects frames > MAX_DEC_FRAMES, but
            // that check only fires after `length_regulate_and_sample` and
            // `flow_inverse` have already done tens of seconds of expensive
            // work expanding + inverting the flow. Fail fast here instead —
            // a normal long sentence should error immediately, not after
            // running (and discarding) the whole inverse-flow pipeline.
            if frames > ws.max_dec_frames {
                return Err(TtsError::UtteranceTooLong);
            }
            // Defense in depth: the arena-sizing cap (should never trip given
            // the tighter check above, since max_dec_frames < max_frames).
            if frames > ws.max_frames {
                return Err(TtsError::UtteranceTooLong);
            }
            // frame_noise [HIDDEN·frames] feeds the prior sample.
            for v in &mut noise[..HIDDEN * frames] {
                *v = rng.next_gaussian();
            }
            let f =
                self.length_regulate_and_sample(ws, t, &noise[..HIDDEN * frames], NOISE_SCALE)?;
            self.flow_inverse(ws, f)?;
            self.decode(ws, f, emit)
        })();
        ws.synth_noise = noise;
        result
    }

    /// Deterministic synthesis with caller-supplied noise (fixture injection for
    /// host tests / reproducible reference matches). Same pipeline as
    /// [`synthesize`] but noise and scales are explicit rather than LCG-drawn.
    #[allow(clippy::too_many_arguments)]
    pub fn synthesize_with_noise(
        &self,
        ids: &[i64],
        dp_noise: &[f32],
        frame_noise: &[f32],
        noise_scale: f32,
        length_scale: f32,
        ws: &mut TtsWorkspace,
        emit: &mut dyn FnMut(&[i16]),
    ) -> Result<usize, TtsError> {
        let t = self.encode_text(ids, ws)?;
        if t == 0 {
            return Ok(0);
        }
        self.predict_durations(ws, t, dp_noise, length_scale)?;
        let f = self.length_regulate_and_sample(ws, t, frame_noise, noise_scale)?;
        self.flow_inverse(ws, f)?;
        self.decode(ws, f, emit)
    }
}

/// Preallocated scratch arenas for one `encode_text` call, sized at load for
/// `max_t ≤ MAX_PHONEMES`. Public fields `hidden`/`m_p`/`logs_p` hold the
/// encoder outputs (channel-major `[HIDDEN][T]`).
pub struct TtsWorkspace {
    max_t: usize,
    max_frames: usize,
    max_dec_frames: usize,
    // outputs
    pub hidden: Vec<f32>,
    pub m_p: Vec<f32>,
    pub logs_p: Vec<f32>,
    /// Per-phoneme integer durations (filled by `predict_durations`).
    pub durations: Vec<u32>,
    /// Prior sample / flow latent, channel-major `[HIDDEN][frames]`. Holds
    /// `z_p` after `length_regulate_and_sample`, `z` after `flow_inverse`.
    pub z: Vec<f32>,
    // SDP (duration predictor) scratch, sized by max_t.
    dp_a: Vec<f32>,
    dp_g: Vec<f32>,
    dp_z: Vec<f32>,
    dds_y: Vec<f32>,
    dds_z: Vec<f32>,
    cf_h: Vec<f32>,
    cf_proj: Vec<f32>,
    // Flow WaveNet scratch, sized by max_frames.
    f_pre: Vec<f32>,
    f_in: Vec<f32>,
    f_acts: Vec<f32>,
    f_rs: Vec<f32>,
    f_out: Vec<f32>,
    f_stats: Vec<f32>,
    // Decoder (HiFi-GAN) arenas, sized by max_dec_frames (see for_model).
    dec_x: Vec<f32>,   // running feature map / conv_pre out / MRF accumulator
    dec_up: Vec<f32>,  // upsample (ConvTranspose) output / conv_post out
    dec_run: Vec<f32>, // per-resblock running value
    dec_la: Vec<f32>,  // leaky_relu(x_run) conv input
    dec_tmp: Vec<f32>, // conv output scratch
    /// LCG noise arena for `synthesize` (`dp_noise` then `frame_noise`, reused):
    /// sized `HIDDEN·max_frames` (≥ `2·max_t`), so no per-call allocation.
    synth_noise: Vec<f32>,
    // activations
    x: Vec<f32>,
    q: Vec<f32>,
    k: Vec<f32>,
    v: Vec<f32>,
    attn: Vec<f32>,
    ffn_hidden: Vec<f32>,
    tmp: Vec<f32>,
    scores: Vec<f32>,
    // weight scratch (reused per tensor)
    w: Vec<f32>,
    bias: Vec<f32>,
    gamma: Vec<f32>,
    beta: Vec<f32>,
    rel_k: Vec<f32>,
    rel_v: Vec<f32>,
    embed: Vec<f32>,
}

/// Fail-soft zeroed-arena allocation: `try_reserve_exact` + `resize`, so an
/// exhausted heap surfaces as `Err(OutOfMemory)` instead of panicking the
/// kernel via `handle_alloc_error`. (`resize` after a successful exact
/// reserve cannot reallocate.)
fn try_zeroed(len: usize) -> Result<Vec<f32>, TtsError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len)
        .map_err(|_| TtsError::OutOfMemory)?;
    v.resize(len, 0.0);
    Ok(v)
}

impl TtsWorkspace {
    /// Host-test convenience wrapper around [`Self::try_for_model`].
    /// KERNEL paths must call `try_for_model` instead — this panics on
    /// allocation failure (acceptable only under std test harnesses).
    pub fn for_model(model: &TtsModel, max_phonemes: usize) -> Self {
        Self::try_for_model(model, max_phonemes)
            .unwrap_or_else(|_| panic!("TtsWorkspace allocation failed"))
    }

    /// Allocate arenas for a sequence of up to `max_phonemes` (clamped to
    /// `MAX_PHONEMES`). `embed` is sized from the model's phoneme count.
    /// Every arena is allocated fail-soft; an exhausted heap returns
    /// `Err(TtsError::OutOfMemory)` rather than panicking.
    pub fn try_for_model(model: &TtsModel, max_phonemes: usize) -> Result<Self, TtsError> {
        let max_t = max_phonemes.min(MAX_PHONEMES);
        let ct = HIDDEN * max_t;
        let max_frames = MAX_FRAMES;
        let cf = HIDDEN * max_frames;
        // Decoder arena width: the widest per-stage feature map is the last
        // upsample stage's output, 32 ch × (256·frames) samples = 8192·frames
        // f32. At MAX_DEC_FRAMES=256 that is 8192·256 = 2,097,152 f32 (8 MiB)
        // per arena × 5 arenas ≈ 40 MiB total — the dominant workspace cost,
        // bounded by the one-shot MAX_DEC_FRAMES cap (chunked streaming would
        // shrink this to a per-chunk arena; deferred to Milestone 3).
        let max_dec_frames = MAX_DEC_FRAMES;
        let dec_wide = 32 * DEC_UPSAMPLE * max_dec_frames;
        // Largest single weight tensor: decoder ups.0 (256*128*16 = 524288),
        // wider than the ffn conv (768*192*3) and any Task-5/6 weight.
        let w_cap = (FFN_HIDDEN * HIDDEN * FFN_KERNEL).max(DEC_PRE_CH * 128 * 16);
        let vocab = model.phoneme_count.max(1) as usize;
        let mut durations = Vec::new();
        durations
            .try_reserve_exact(max_t)
            .map_err(|_| TtsError::OutOfMemory)?;
        Ok(TtsWorkspace {
            max_t,
            max_frames,
            max_dec_frames,
            hidden: try_zeroed(ct)?,
            m_p: try_zeroed(ct)?,
            logs_p: try_zeroed(ct)?,
            durations,
            z: try_zeroed(cf)?,
            dp_a: try_zeroed(ct)?,
            dp_g: try_zeroed(ct)?,
            dp_z: try_zeroed(2 * max_t)?,
            dds_y: try_zeroed(ct)?,
            dds_z: try_zeroed(ct)?,
            cf_h: try_zeroed(ct)?,
            cf_proj: try_zeroed(SPLINE_PROJ * max_t)?,
            f_pre: try_zeroed(cf)?,
            f_in: try_zeroed(2 * cf)?,
            f_acts: try_zeroed(cf)?,
            f_rs: try_zeroed(2 * cf)?,
            f_out: try_zeroed(cf)?,
            f_stats: try_zeroed(HALF * max_frames)?,
            dec_x: try_zeroed(dec_wide)?,
            dec_up: try_zeroed(dec_wide)?,
            dec_run: try_zeroed(dec_wide)?,
            dec_la: try_zeroed(dec_wide)?,
            dec_tmp: try_zeroed(dec_wide)?,
            // HIDDEN·max_frames (786432 f32 = 3 MiB) ≥ 2·max_t (dp phase):
            // one arena serves both noise draws sequentially.
            synth_noise: try_zeroed(cf.max(2 * max_t))?,
            x: try_zeroed(ct)?,
            q: try_zeroed(ct)?,
            k: try_zeroed(ct)?,
            v: try_zeroed(ct)?,
            attn: try_zeroed(ct)?,
            ffn_hidden: try_zeroed(FFN_HIDDEN * max_t)?,
            tmp: try_zeroed(PROJ_OUT * max_t)?, // fits proj (384*T) and any conv out
            scores: try_zeroed(max_t)?,
            w: try_zeroed(w_cap)?,
            bias: try_zeroed(FFN_HIDDEN.max(PROJ_OUT))?,
            gamma: try_zeroed(HIDDEN)?,
            beta: try_zeroed(HIDDEN)?,
            rel_k: try_zeroed(REL_ROWS * HEAD_DIM)?,
            rel_v: try_zeroed(REL_ROWS * HEAD_DIM)?,
            embed: try_zeroed(vocab * HIDDEN)?,
        })
    }
}

// ---------------------------------------------------------------------------
// f16 → f32 dequantization
//
// Host + generic path: exact scalar bit-manipulation (no libm/std float
// methods). On aarch64 the same conversion is available as the `fcvtl`
// NEON widening used by `llm_engine.rs`; that intrinsic path is intentionally
// deferred (scalar is correct and encode_text is not yet latency-critical —
// mirrors the tts_ops "NEON deferred to Task 7" stance).
// ---------------------------------------------------------------------------
fn dequant_f16(src: &[u8], dst: &mut [f32]) {
    for (i, out) in dst.iter_mut().enumerate() {
        let bits = u16::from_le_bytes([src[2 * i], src[2 * i + 1]]);
        *out = f16_to_f32(bits);
    }
}

#[inline]
fn f16_to_f32(h: u16) -> f32 {
    let sign = u32::from(h & 0x8000) << 16;
    let exp = (h >> 10) & 0x1f;
    let mant = u32::from(h & 0x03ff);
    let bits = if exp == 0 {
        if mant == 0 {
            sign // ±0
        } else {
            // Subnormal: renormalize into f32's normalized range.
            let mut e: i32 = -1;
            let mut m = mant;
            while m & 0x0400 == 0 {
                m <<= 1;
                e += 1;
            }
            let m = m & 0x03ff;
            sign | (((127 - 15 - e) as u32) << 23) | (m << 13)
        }
    } else if exp == 0x1f {
        sign | 0x7f80_0000 | (mant << 13) // ±inf / NaN
    } else {
        sign | (((i32::from(exp) - 15 + 127) as u32) << 23) | (mant << 13)
    };
    f32::from_bits(bits)
}

#[inline]
fn expf(x: f32) -> f32 {
    libm::expf(x)
}

#[inline]
fn pow_usize(base: usize, exp: usize) -> usize {
    let mut r = 1;
    for _ in 0..exp {
        r *= base;
    }
    r
}

pub(crate) fn erf_f32(x: f32) -> f32 {
    let y = libm::erff(x);
    if y.is_finite() || !x.is_finite() {
        y
    } else {
        // Do not let one non-finite approximation poison every later
        // activation. Retry through the f64 implementation; NaN inputs
        // still follow the original propagation path above.
        libm::erf(f64::from(x)) as f32
    }
}

/// Exact GELU `0.5·x·(1 + erf(x/√2))` (matches the ONNX `Erf` graph, not the
/// tanh approximation) applied in place.
fn gelu_slice(x: &mut [f32]) {
    const INV_SQRT2: f32 = core::f32::consts::FRAC_1_SQRT_2;
    for v in x.iter_mut() {
        *v = 0.5 * *v * (1.0 + erf_f32(*v * INV_SQRT2));
    }
}

#[inline]
fn softplus(x: f32) -> f32 {
    // log(1+e^x); numerically stable for large x.
    if x > 20.0 {
        x
    } else {
        libm::log1pf(expf(x))
    }
}

/// Softmax over a small fixed-length slice, in place.
fn softmax_inplace(x: &mut [f32]) {
    let mut mx = f32::NEG_INFINITY;
    for &v in x.iter() {
        if v > mx {
            mx = v;
        }
    }
    let mut sum = 0f32;
    for v in x.iter_mut() {
        *v = expf(*v - mx);
        sum += *v;
    }
    let inv = 1.0 / sum;
    for v in x.iter_mut() {
        *v *= inv;
    }
}

/// Inverse of one unconstrained piecewise rational-quadratic spline element
/// (VITS `transforms.py`, `inverse=True`, linear tails, `tail_bound = 5`).
/// `uw`/`uh` are the (already √-scaled) unnormalized widths/heights,
/// `ud` the `SPLINE_BINS-1` unnormalized inner derivatives.
fn rqs_inverse(
    input: f32,
    uw: &[f32; SPLINE_BINS],
    uh: &[f32; SPLINE_BINS],
    ud: &[f32; SPLINE_BINS - 1],
) -> f32 {
    // Linear tails: identity outside [-tail_bound, tail_bound].
    if !(-TAIL_BOUND..=TAIL_BOUND).contains(&input) {
        return input;
    }
    let nb = SPLINE_BINS;
    let (left, right) = (-TAIL_BOUND, TAIL_BOUND);
    let (bottom, top) = (-TAIL_BOUND, TAIL_BOUND);

    // widths → cumwidths [nb+1] mapped to [left,right].
    let mut widths = *uw;
    softmax_inplace(&mut widths);
    for w in &mut widths {
        *w = MIN_BIN + (1.0 - MIN_BIN * nb as f32) * *w;
    }
    let mut cumwidths = [0f32; SPLINE_BINS + 1];
    let mut acc = 0f32;
    for i in 0..nb {
        cumwidths[i] = (right - left) * acc + left;
        acc += widths[i];
    }
    cumwidths[nb] = right;
    cumwidths[0] = left;
    let bin_widths: [f32; SPLINE_BINS] = core::array::from_fn(|i| cumwidths[i + 1] - cumwidths[i]);

    // heights → cumheights [nb+1] mapped to [bottom,top].
    let mut heights = *uh;
    softmax_inplace(&mut heights);
    for h in &mut heights {
        *h = MIN_BIN + (1.0 - MIN_BIN * nb as f32) * *h;
    }
    let mut cumheights = [0f32; SPLINE_BINS + 1];
    let mut acch = 0f32;
    for i in 0..nb {
        cumheights[i] = (top - bottom) * acch + bottom;
        acch += heights[i];
    }
    cumheights[nb] = top;
    cumheights[0] = bottom;
    let bin_heights: [f32; SPLINE_BINS] =
        core::array::from_fn(|i| cumheights[i + 1] - cumheights[i]);

    // derivatives [nb+1]: boundaries = 1.0 (linear-tail continuity), inner =
    // min_deriv + softplus(ud).
    let mut derivatives = [0f32; SPLINE_BINS + 1];
    derivatives[0] = 1.0;
    derivatives[nb] = 1.0;
    for i in 0..nb - 1 {
        derivatives[i + 1] = MIN_DERIV + softplus(ud[i]);
    }

    // searchsorted on cumheights: bin = (#{cumheights <= input}) - 1, clamped.
    // (VITS nudges the last edge by 1e-6; here the boundary is exact ±5.)
    let mut bin = 0usize;
    for i in 0..nb {
        if input >= cumheights[i + 1] {
            bin = i + 1;
        }
    }
    if bin >= nb {
        bin = nb - 1;
    }

    let input_cumheights = cumheights[bin];
    let input_cumwidths = cumwidths[bin];
    let input_bin_width = bin_widths[bin];
    let input_height = bin_heights[bin];
    let delta = input_height / input_bin_width;
    let d0 = derivatives[bin];
    let d1 = derivatives[bin + 1];

    let dy = input - input_cumheights;
    let a = dy * (d0 + d1 - 2.0 * delta) + input_height * (delta - d0);
    let b = input_height * d0 - dy * (d0 + d1 - 2.0 * delta);
    let c = -delta * dy;
    let discriminant = b * b - 4.0 * a * c;
    let root = 2.0 * c / (-b - libm::sqrtf(discriminant));
    root * input_bin_width + input_cumwidths
}

/// Deterministic on-target noise: Box-Muller over a 64-bit LCG (host tests
/// inject fixture noise instead). Constants are the classic Numerical-Recipes
/// LCG multiplier/increment.
pub struct Lcg(pub u64);

impl Lcg {
    #[inline]
    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 32) as u32
    }
    #[inline]
    fn next_unit(&mut self) -> f32 {
        // (0,1] to avoid log(0) in Box-Muller.
        ((self.next_u32() as f32) + 1.0) / 4_294_967_296.0
    }
    /// One standard-normal sample via the Box-Muller transform.
    pub fn next_gaussian(&mut self) -> f32 {
        let u1 = self.next_unit();
        let u2 = self.next_unit();
        let r = libm::sqrtf(-2.0 * libm::logf(u1));
        r * libm::cosf(2.0 * core::f32::consts::PI * u2)
    }
}

// ---------------------------------------------------------------------------
// Tensor-name construction. Names are built into a fixed stack buffer and
// hashed with the pack's fnv1a; no heap formatting, no hardcoded hash table.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum AttnW {
    Q,
    K,
    V,
    O,
}

/// A name assembled into a stack buffer; `as_str` yields the built &str.
struct TensorName {
    buf: [u8; 64],
    len: usize,
}
impl TensorName {
    fn as_str(&self) -> &str {
        // SAFETY: only ASCII bytes are written by the builders below.
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

struct NameBuilder {
    buf: [u8; 64],
    len: usize,
}
impl NameBuilder {
    fn new() -> Self {
        NameBuilder {
            buf: [0; 64],
            len: 0,
        }
    }
    /// Append, truncating at the buffer edge instead of panicking. A
    /// truncated name simply fails the later hash lookup (`MissingTensor`)
    /// rather than crashing; the longest real name is 44 bytes < 64.
    fn s(mut self, part: &str) -> Self {
        let avail = self.buf.len() - self.len;
        let b = &part.as_bytes()[..part.len().min(avail)];
        self.buf[self.len..self.len + b.len()].copy_from_slice(b);
        self.len += b.len();
        self
    }
    fn n(mut self, mut v: usize) -> Self {
        // append decimal (single/double digit layer indices are all we need)
        if self.len >= self.buf.len() {
            return self;
        }
        if v == 0 {
            self.buf[self.len] = b'0';
            self.len += 1;
            return self;
        }
        let start = self.len;
        while v > 0 && self.len < self.buf.len() {
            self.buf[self.len] = b'0' + (v % 10) as u8;
            self.len += 1;
            v /= 10;
        }
        self.buf[start..self.len].reverse();
        self
    }
    fn build(self) -> TensorName {
        TensorName {
            buf: self.buf,
            len: self.len,
        }
    }
}

fn attn_name(layer: usize, which: AttnW, bias: bool) -> TensorName {
    let m = match which {
        AttnW::Q => "conv_q",
        AttnW::K => "conv_k",
        AttnW::V => "conv_v",
        AttnW::O => "conv_o",
    };
    NameBuilder::new()
        .s("enc_p.encoder.attn_layers.")
        .n(layer)
        .s(".")
        .s(m)
        .s(if bias { ".bias" } else { ".weight" })
        .build()
}

fn rel_name(layer: usize, is_k: bool) -> TensorName {
    NameBuilder::new()
        .s("enc_p.encoder.attn_layers.")
        .n(layer)
        .s(if is_k { ".emb_rel_k" } else { ".emb_rel_v" })
        .build()
}

fn ffn_name(layer: usize, conv: usize, bias: bool) -> TensorName {
    NameBuilder::new()
        .s("enc_p.encoder.ffn_layers.")
        .n(layer)
        .s(".conv_")
        .n(conv)
        .s(if bias { ".bias" } else { ".weight" })
        .build()
}

/// `norm_layers_{which}.{layer}.{gamma|beta}` (which ∈ {1,2}).
fn norm_name(layer: usize, which: usize, gamma: bool) -> TensorName {
    NameBuilder::new()
        .s("enc_p.encoder.norm_layers_")
        .n(which)
        .s(".")
        .n(layer)
        .s(if gamma { ".gamma" } else { ".beta" })
        .build()
}

fn layer_proj_name(field: &str) -> TensorName {
    NameBuilder::new().s("enc_p.proj.").s(field).build()
}

/// `DDSConv` sub-tensor name: `{prefix}.{sub}.{i}.{suffix}` where `suffix` is
/// weight/bias for conv subs and gamma/beta for `norms_*`. `alt` selects the
/// second suffix (bias / gamma per the caller's convention).
fn dds_name(prefix: &str, sub: &str, i: usize, alt: bool) -> TensorName {
    let is_norm = sub.as_bytes().starts_with(b"norms");
    let suffix = if is_norm {
        if alt {
            ".gamma"
        } else {
            ".beta"
        }
    } else if alt {
        ".bias"
    } else {
        ".weight"
    };
    NameBuilder::new()
        .s(prefix)
        .s(".")
        .s(sub)
        .s(".")
        .n(i)
        .s(suffix)
        .build()
}

/// SDP `ConvFlow` sub-tensor: `dp.flows.{idx}.{module}.{field}`.
fn cf_name(idx: usize, module: &str, field: &str) -> TensorName {
    NameBuilder::new()
        .s("dp.flows.")
        .n(idx)
        .s(".")
        .s(module)
        .s(".")
        .s(field)
        .build()
}

/// SDP `ConvFlow` `DDSConv` prefix: `dp.flows.{idx}.convs`.
fn cf_convs_prefix(idx: usize) -> TensorName {
    NameBuilder::new().s("dp.flows.").n(idx).s(".convs").build()
}

/// Main-flow coupling sub-tensor: `flow.flows.{flow}.{module}.{field}`
/// (module ∈ {pre, post}).
fn flow_name(flow: usize, module: &str, field: &str) -> TensorName {
    NameBuilder::new()
        .s("flow.flows.")
        .n(flow)
        .s(".")
        .s(module)
        .s(".")
        .s(field)
        .build()
}

/// `WaveNet` `enc` bias name: `flow.flows.{flow}.enc.{sub}.{l}.bias`
/// (`sub` ∈ {`in_layers`, `res_skip_layers`}). `block` indexes flows 0,2,4,6.
fn flow_enc_bias(block: usize, sub: &str, l: usize) -> TensorName {
    NameBuilder::new()
        .s("flow.flows.")
        .n(block * 2)
        .s(".enc.")
        .s(sub)
        .s(".")
        .n(l)
        .s(".bias")
        .build()
}

/// Decoder upsample `ConvTranspose` name: `dec.ups.{s}.weight|bias`.
fn dec_ups_name(s: usize, bias: bool) -> TensorName {
    NameBuilder::new()
        .s("dec.ups.")
        .n(s)
        .s(if bias { ".bias" } else { ".weight" })
        .build()
}

/// Decoder resblock conv name: `dec.resblocks.{rb}.convs.{c}.weight|bias`.
fn dec_rb_name(rb: usize, c: usize, bias: bool) -> TensorName {
    NameBuilder::new()
        .s("dec.resblocks.")
        .n(rb)
        .s(".convs.")
        .n(c)
        .s(if bias { ".bias" } else { ".weight" })
        .build()
}

// WaveNet in_layers / res_skip_layers weights are stored under the graph's
// `onnx::Conv_NNNN` initializer names (weight-norm folded at export), NOT torch
// paths. Tables indexed by [block 0..4 = flows 0/2/4/6][layer 0..4], resolved
// from the ONNX graph (each Conv node's weight input, verified 2026-07).
const WN_IN_CONV: [[&str; WN_LAYERS]; FLOW_BLOCKS] = [
    [
        "onnx::Conv_8240",
        "onnx::Conv_8246",
        "onnx::Conv_8252",
        "onnx::Conv_8258",
    ], // flows.0
    [
        "onnx::Conv_8216",
        "onnx::Conv_8222",
        "onnx::Conv_8228",
        "onnx::Conv_8234",
    ], // flows.2
    [
        "onnx::Conv_8192",
        "onnx::Conv_8198",
        "onnx::Conv_8204",
        "onnx::Conv_8210",
    ], // flows.4
    [
        "onnx::Conv_8168",
        "onnx::Conv_8174",
        "onnx::Conv_8180",
        "onnx::Conv_8186",
    ], // flows.6
];
const WN_RES_CONV: [[&str; WN_LAYERS]; FLOW_BLOCKS] = [
    [
        "onnx::Conv_8243",
        "onnx::Conv_8249",
        "onnx::Conv_8255",
        "onnx::Conv_8261",
    ], // flows.0
    [
        "onnx::Conv_8219",
        "onnx::Conv_8225",
        "onnx::Conv_8231",
        "onnx::Conv_8237",
    ], // flows.2
    [
        "onnx::Conv_8195",
        "onnx::Conv_8201",
        "onnx::Conv_8207",
        "onnx::Conv_8213",
    ], // flows.4
    [
        "onnx::Conv_8171",
        "onnx::Conv_8177",
        "onnx::Conv_8183",
        "onnx::Conv_8189",
    ], // flows.6
];

fn wn_in_name(block: usize, l: usize) -> &'static str {
    WN_IN_CONV[block][l]
}
fn wn_res_name(block: usize, l: usize) -> &'static str {
    WN_RES_CONV[block][l]
}

// Convenience: allow `&TensorName` where `&str` name is expected via load().
impl core::ops::Deref for TensorName {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}
