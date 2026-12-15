//! Whisper encoder + greedy decoder for on-device speech-to-text
//! (2026-12-01) — pure leaf (`core` + `alloc` + `libm`), host-tested against
//! the Hugging Face reference in `tests/stt_tests.rs` (encoder rows within
//! 2e-2, token ids exact on the JFK clip).
//!
//! Weights stay f16 inside the pack (borrowed, never copied — ~73 MiB for
//! tiny.en); each matmul widens one weight row at a time into a scratch row
//! and reuses it across every input position, so the conversion cost is
//! amortised over the 1500 encoder positions. Decoder steps are M=1 matvecs.
//! Performance work (SDOT/int8, worker-pool fan-out) is deliberately left
//! for after the board measures this reference path.

use alloc::vec;
use alloc::vec::Vec;

#[allow(unused_imports)]
use super::stt_mel;
use super::stt_pack_header::{self as hdr, SttPackHeader, TensorEntry, DTYPE_F32};
use super::stt_tokenizer::{EOT, NO_TIMESTAMPS, SOT};

/// Decoded-token cap (Whisper's own limit for one 30 s window is 224).
pub const MAX_TOKENS: usize = 224;
const LN_EPS: f32 = 1e-5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SttError {
    BadPack,
    Cancelled,
}

#[derive(Clone, Copy)]
enum W<'a> {
    F16(&'a [u8]),
    F32(&'a [u8]),
}

impl W<'_> {
    fn len(&self) -> usize {
        match self {
            W::F16(b) => b.len() / 2,
            W::F32(b) => b.len() / 4,
        }
    }
    fn get(&self, i: usize) -> f32 {
        match self {
            W::F16(b) => f16_to_f32(u16::from_le_bytes([b[2 * i], b[2 * i + 1]])),
            W::F32(b) => f32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]),
        }
    }
    fn widen(&self, start: usize, out: &mut [f32]) {
        for (k, o) in out.iter_mut().enumerate() {
            *o = self.get(start + k);
        }
    }
}

/// IEEE 754 binary16 -> binary32 (subnormals, inf and NaN included).
#[must_use]
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let exp = u32::from((h >> 10) & 0x1f);
    let man = u32::from(h & 0x3ff);
    let bits = if exp == 0 {
        if man == 0 {
            sign
        } else {
            // Subnormal: normalise.
            let mut e = 127 - 15 + 1;
            let mut m = man;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | ((e as u32) << 23) | ((m & 0x3ff) << 13)
        }
    } else if exp == 31 {
        sign | 0x7f80_0000 | (man << 13)
    } else {
        sign | ((exp + 127 - 15) << 23) | (man << 13)
    };
    f32::from_bits(bits)
}

struct Lin<'a> {
    w: W<'a>,
    b: Option<W<'a>>,
    n_out: usize,
    n_in: usize,
}

struct Ln<'a> {
    g: W<'a>,
    b: W<'a>,
}

struct EncLayer<'a> {
    ln1: Ln<'a>,
    q: Lin<'a>,
    k: Lin<'a>,
    v: Lin<'a>,
    o: Lin<'a>,
    ln2: Ln<'a>,
    fc1: Lin<'a>,
    fc2: Lin<'a>,
}

struct DecLayer<'a> {
    ln1: Ln<'a>,
    q: Lin<'a>,
    k: Lin<'a>,
    v: Lin<'a>,
    o: Lin<'a>,
    lnx: Ln<'a>,
    xq: Lin<'a>,
    xk: Lin<'a>,
    xv: Lin<'a>,
    xo: Lin<'a>,
    ln2: Ln<'a>,
    fc1: Lin<'a>,
    fc2: Lin<'a>,
}

pub struct SttModel<'a> {
    pub d: usize,
    pub heads: usize,
    pub n_mels: usize,
    pub n_vocab: usize,
    pub n_audio: usize,
    pub n_text: usize,
    pub mel_filters: Vec<f32>,
    conv1_w: W<'a>,
    conv1_b: W<'a>,
    conv2_w: W<'a>,
    conv2_b: W<'a>,
    enc_pos: W<'a>,
    enc: Vec<EncLayer<'a>>,
    enc_ln: Ln<'a>,
    tok_emb: W<'a>,
    dec_pos: W<'a>,
    dec: Vec<DecLayer<'a>>,
    dec_ln: Ln<'a>,
}

/// Activations and caches, sized once per model (~46 MiB f32 for tiny.en:
/// the 3000-frame conv input, the 1500-position activations and the
/// per-layer cross-attention K/V dominate).
pub struct SttWorkspace {
    x: Vec<f32>,
    h: Vec<f32>,
    q: Vec<f32>,
    k: Vec<f32>,
    v: Vec<f32>,
    a: Vec<f32>,
    mlp: Vec<f32>,
    scores: Vec<f32>,
    row: Vec<f32>,
    enc_out: Vec<f32>,
    /// Per decoder layer: cross-attention K and V over the audio (n_audio x d).
    xk: Vec<Vec<f32>>,
    xv: Vec<Vec<f32>>,
    /// Per decoder layer: self-attention K and V cache (n_text x d).
    sk: Vec<Vec<f32>>,
    sv: Vec<Vec<f32>>,
    logits: Vec<f32>,
}

impl SttWorkspace {
    #[must_use]
    pub fn new(m: &SttModel) -> Self {
        let (d, t) = (m.d, m.n_audio);
        let n_dec = m.dec.len();
        Self {
            x: vec![0.0; 2 * t * d],
            h: vec![0.0; 2 * t * d],
            q: vec![0.0; t * d],
            k: vec![0.0; t * d],
            v: vec![0.0; t * d],
            a: vec![0.0; t * d],
            mlp: vec![0.0; t * 4 * d],
            scores: vec![0.0; t.max(m.n_text)],
            row: vec![0.0; 4 * d * 3],
            enc_out: vec![0.0; t * d],
            xk: vec![vec![0.0; t * d]; n_dec],
            xv: vec![vec![0.0; t * d]; n_dec],
            sk: vec![vec![0.0; m.n_text * d]; n_dec],
            sv: vec![vec![0.0; m.n_text * d]; n_dec],
            logits: vec![0.0; m.n_vocab],
        }
    }

    /// As [`Self::new`] but returns `None` instead of aborting when the heap
    /// cannot hold the buffers (the kernel's allocator panics on OOM).
    #[must_use]
    pub fn try_new(m: &SttModel) -> Option<Self> {
        Self::try_new_with(m, &mut |n| {
            let mut v = Vec::new();
            v.try_reserve_exact(n).ok()?;
            v.resize(n, 0.0);
            Some(v)
        })
    }

    /// As [`Self::try_new`] with every buffer from `alloc` (zeroed, length
    /// `n`). The kernel passes the high MODEL_HEAP on boards that have one
    /// (2026-12-02): these ~46 MiB are below the DualHeap's 128 MiB routing
    /// threshold, so a plain Vec lands in the low bump heap, which never
    /// frees — a live speech loop would leak a workspace per turn.
    pub fn try_new_with(
        m: &SttModel,
        alloc: &mut dyn FnMut(usize) -> Option<Vec<f32>>,
    ) -> Option<Self> {
        let mut z = |n: usize| alloc(n);
        let (d, t) = (m.d, m.n_audio);
        let n_dec = m.dec.len();
        let mut layers =
            |z: &mut dyn FnMut(usize) -> Option<Vec<f32>>, n: usize| -> Option<Vec<Vec<f32>>> {
                let mut out = Vec::new();
                out.try_reserve_exact(n_dec).ok()?;
                for _ in 0..n_dec {
                    out.push(z(n)?);
                }
                Some(out)
            };
        Some(Self {
            x: z(2 * t * d)?,
            h: z(2 * t * d)?,
            q: z(t * d)?,
            k: z(t * d)?,
            v: z(t * d)?,
            a: z(t * d)?,
            mlp: z(t * 4 * d)?,
            scores: z(t.max(m.n_text))?,
            row: z(4 * d * 3)?,
            enc_out: z(t * d)?,
            xk: layers(&mut z, t * d)?,
            xv: layers(&mut z, t * d)?,
            sk: layers(&mut z, m.n_text * d)?,
            sv: layers(&mut z, m.n_text * d)?,
            logits: z(m.n_vocab)?,
        })
    }

    /// Zero every activation and cache (2026-12-02): they are derived from
    /// the speaker's audio, and a reused workspace must not keep the last
    /// utterance in RAM between turns.
    pub fn wipe(&mut self) {
        for v in [
            &mut self.x,
            &mut self.h,
            &mut self.q,
            &mut self.k,
            &mut self.v,
            &mut self.a,
            &mut self.mlp,
            &mut self.scores,
            &mut self.row,
            &mut self.enc_out,
            &mut self.logits,
        ] {
            v.fill(0.0);
        }
        for set in [&mut self.xk, &mut self.xv, &mut self.sk, &mut self.sv] {
            for v in set.iter_mut() {
                v.fill(0.0);
            }
        }
    }

    /// Encoder output (`n_audio x d`), valid after `encode`.
    #[must_use]
    pub fn encoder_out(&self) -> &[f32] {
        &self.enc_out
    }
}

struct Loader<'a> {
    b: &'a [u8],
    h: SttPackHeader,
}

impl<'a> Loader<'a> {
    fn t(&self, name: &str, dims: &[usize]) -> Result<W<'a>, SttError> {
        let e: TensorEntry = hdr::find_tensor(self.b, &self.h, name).ok_or(SttError::BadPack)?;
        if usize::from(e.rank) != dims.len()
            || dims
                .iter()
                .zip(e.dims.iter())
                .any(|(&a, &b)| a != b as usize)
        {
            return Err(SttError::BadPack);
        }
        let raw = hdr::tensor_bytes(self.b, &self.h, &e);
        Ok(if e.dtype == DTYPE_F32 {
            W::F32(raw)
        } else {
            W::F16(raw)
        })
    }
    fn lin(&self, p: &str, n_out: usize, n_in: usize, bias: bool) -> Result<Lin<'a>, SttError> {
        let mut name = alloc::string::String::from(p);
        name.push_str(".weight");
        let w = self.t(&name, &[n_out, n_in])?;
        let b = if bias {
            name.truncate(p.len());
            name.push_str(".bias");
            Some(self.t(&name, &[n_out])?)
        } else {
            None
        };
        Ok(Lin { w, b, n_out, n_in })
    }
    fn ln(&self, p: &str, d: usize) -> Result<Ln<'a>, SttError> {
        Ok(Ln {
            g: self.t(&alloc::format!("{p}.weight"), &[d])?,
            b: self.t(&alloc::format!("{p}.bias"), &[d])?,
        })
    }
}

impl<'a> SttModel<'a> {
    /// Bind every tensor of a `.nxstt` pack, checking names and shapes.
    pub fn load(pack: &'a [u8]) -> Result<Self, SttError> {
        let h = hdr::parse_header(pack).map_err(|_| SttError::BadPack)?;
        let l = Loader { b: pack, h };
        let d = h.d_model as usize;
        let nm = h.n_mels as usize;
        let ff = 4 * d;
        let pos = hdr::find_tensor(pack, &h, "encoder.embed_positions.weight")
            .ok_or(SttError::BadPack)?;
        let n_audio = pos.dims[0] as usize;
        let dpos = hdr::find_tensor(pack, &h, "decoder.embed_positions.weight")
            .ok_or(SttError::BadPack)?;
        let n_text = dpos.dims[0] as usize;
        if !geometry_ok(nm, n_audio, h.n_vocab as usize, n_text) {
            return Err(SttError::BadPack);
        }
        let filt = l.t("mel_filters", &[nm, 201])?;
        if !matches!(filt, W::F32(_)) {
            return Err(SttError::BadPack);
        }
        let mut mel_filters = vec![0.0; filt.len()];
        filt.widen(0, &mut mel_filters);
        let mut enc = Vec::new();
        for i in 0..h.n_enc_layers {
            let p = alloc::format!("encoder.layers.{i}");
            enc.push(EncLayer {
                ln1: l.ln(&alloc::format!("{p}.self_attn_layer_norm"), d)?,
                q: l.lin(&alloc::format!("{p}.self_attn.q_proj"), d, d, true)?,
                k: l.lin(&alloc::format!("{p}.self_attn.k_proj"), d, d, false)?,
                v: l.lin(&alloc::format!("{p}.self_attn.v_proj"), d, d, true)?,
                o: l.lin(&alloc::format!("{p}.self_attn.out_proj"), d, d, true)?,
                ln2: l.ln(&alloc::format!("{p}.final_layer_norm"), d)?,
                fc1: l.lin(&alloc::format!("{p}.fc1"), ff, d, true)?,
                fc2: l.lin(&alloc::format!("{p}.fc2"), d, ff, true)?,
            });
        }
        let mut dec = Vec::new();
        for i in 0..h.n_dec_layers {
            let p = alloc::format!("decoder.layers.{i}");
            dec.push(DecLayer {
                ln1: l.ln(&alloc::format!("{p}.self_attn_layer_norm"), d)?,
                q: l.lin(&alloc::format!("{p}.self_attn.q_proj"), d, d, true)?,
                k: l.lin(&alloc::format!("{p}.self_attn.k_proj"), d, d, false)?,
                v: l.lin(&alloc::format!("{p}.self_attn.v_proj"), d, d, true)?,
                o: l.lin(&alloc::format!("{p}.self_attn.out_proj"), d, d, true)?,
                lnx: l.ln(&alloc::format!("{p}.encoder_attn_layer_norm"), d)?,
                xq: l.lin(&alloc::format!("{p}.encoder_attn.q_proj"), d, d, true)?,
                xk: l.lin(&alloc::format!("{p}.encoder_attn.k_proj"), d, d, false)?,
                xv: l.lin(&alloc::format!("{p}.encoder_attn.v_proj"), d, d, true)?,
                xo: l.lin(&alloc::format!("{p}.encoder_attn.out_proj"), d, d, true)?,
                ln2: l.ln(&alloc::format!("{p}.final_layer_norm"), d)?,
                fc1: l.lin(&alloc::format!("{p}.fc1"), ff, d, true)?,
                fc2: l.lin(&alloc::format!("{p}.fc2"), d, ff, true)?,
            });
        }
        Ok(Self {
            d,
            heads: h.n_heads as usize,
            n_mels: nm,
            n_vocab: h.n_vocab as usize,
            n_audio,
            n_text,
            mel_filters,
            conv1_w: l.t("encoder.conv1.weight", &[d, nm, 3])?,
            conv1_b: l.t("encoder.conv1.bias", &[d])?,
            conv2_w: l.t("encoder.conv2.weight", &[d, d, 3])?,
            conv2_b: l.t("encoder.conv2.bias", &[d])?,
            enc_pos: l.t("encoder.embed_positions.weight", &[n_audio, d])?,
            enc,
            enc_ln: l.ln("encoder.layer_norm", d)?,
            tok_emb: l.t("decoder.embed_tokens.weight", &[h.n_vocab as usize, d])?,
            dec_pos: l.t("decoder.embed_positions.weight", &[n_text, d])?,
            dec,
            dec_ln: l.ln("decoder.layer_norm", d)?,
        })
    }

    /// Run the audio encoder on a `n_mels x 2*n_audio` log-mel (mel-major).
    pub fn encode(
        &self,
        ws: &mut SttWorkspace,
        mel: &[f32],
        cancel: &mut dyn FnMut() -> bool,
    ) -> Result<(), SttError> {
        let (d, t) = (self.d, self.n_audio);
        let frames = 2 * t;
        // conv1 (k3, pad1) + GELU -> ws.h as [frames x d]
        conv1d(
            mel,
            self.n_mels,
            frames,
            &self.conv1_w,
            &self.conv1_b,
            d,
            1,
            frames,
            true,
            &mut ws.h,
            &mut ws.row,
        );
        // conv2 expects channel-major input: transpose h [frames x d] -> x [d x frames]
        for f in 0..frames {
            for c in 0..d {
                ws.x[c * frames + f] = ws.h[f * d + c];
            }
        }
        conv1d(
            &ws.x,
            d,
            frames,
            &self.conv2_w,
            &self.conv2_b,
            d,
            2,
            t,
            false,
            &mut ws.h,
            &mut ws.row,
        );
        // ws.h = [t x d]; GELU + positions
        let x = &mut ws.x[..t * d];
        for i in 0..t * d {
            x[i] = gelu(ws.h[i]) + self.enc_pos.get(i);
        }
        for layer in &self.enc {
            if cancel() {
                return Err(SttError::Cancelled);
            }
            // Attention block
            layer_norm(&ws.x[..t * d], t, d, &layer.ln1, &mut ws.h[..t * d]);
            matmul(&ws.h[..t * d], t, &layer.q, &mut ws.q, &mut ws.row);
            matmul(&ws.h[..t * d], t, &layer.k, &mut ws.k, &mut ws.row);
            matmul(&ws.h[..t * d], t, &layer.v, &mut ws.v, &mut ws.row);
            attention(
                &ws.q,
                t,
                &ws.k,
                &ws.v,
                t,
                d,
                self.heads,
                false,
                &mut ws.a,
                &mut ws.scores,
            );
            matmul(&ws.a, t, &layer.o, &mut ws.h, &mut ws.row);
            add(&mut ws.x[..t * d], &ws.h[..t * d]);
            // MLP block
            layer_norm(&ws.x[..t * d], t, d, &layer.ln2, &mut ws.h[..t * d]);
            matmul(&ws.h[..t * d], t, &layer.fc1, &mut ws.mlp, &mut ws.row);
            for v in &mut ws.mlp[..t * 4 * d] {
                *v = gelu(*v);
            }
            matmul(&ws.mlp[..t * 4 * d], t, &layer.fc2, &mut ws.h, &mut ws.row);
            add(&mut ws.x[..t * d], &ws.h[..t * d]);
        }
        layer_norm(&ws.x[..t * d], t, d, &self.enc_ln, &mut ws.enc_out);
        Ok(())
    }

    /// Encode `mel` and greedily decode it into `ids_out` (text tokens only:
    /// the start/no-timestamps prompt and the end token are not included).
    pub fn transcribe(
        &self,
        ws: &mut SttWorkspace,
        mel: &[f32],
        cancel: &mut dyn FnMut() -> bool,
        ids_out: &mut Vec<u32>,
    ) -> Result<(), SttError> {
        ids_out.clear();
        self.encode(ws, mel, cancel)?;
        let t = self.n_audio;
        for (i, layer) in self.dec.iter().enumerate() {
            matmul(&ws.enc_out, t, &layer.xk, &mut ws.xk[i], &mut ws.row);
            matmul(&ws.enc_out, t, &layer.xv, &mut ws.xv[i], &mut ws.row);
        }
        let mut pos = 0usize;
        let mut next = SOT;
        let prompt = [SOT, NO_TIMESTAMPS];
        loop {
            if cancel() {
                return Err(SttError::Cancelled);
            }
            let tok = if pos < prompt.len() {
                prompt[pos]
            } else {
                next
            };
            self.decode_step(ws, tok, pos);
            pos += 1;
            if pos < prompt.len() {
                continue;
            }
            // Greedy over text tokens + EOT; timestamp tokens suppressed.
            let mut best = 0usize;
            for (i, &v) in ws
                .logits
                .iter()
                .enumerate()
                .take(NO_TIMESTAMPS as usize + 1)
            {
                if v > ws.logits[best] {
                    best = i;
                }
            }
            next = best as u32;
            if next == EOT || ids_out.len() >= MAX_TOKENS || pos >= self.n_text {
                break;
            }
            ids_out.push(next);
            if repeat_guard(ids_out) {
                break;
            }
        }
        Ok(())
    }

    fn decode_step(&self, ws: &mut SttWorkspace, tok: u32, pos: usize) {
        let d = self.d;
        let t = self.n_audio;
        let x = &mut ws.x[..d];
        for i in 0..d {
            x[i] = self.tok_emb.get(tok as usize * d + i) + self.dec_pos.get(pos * d + i);
        }
        for (li, layer) in self.dec.iter().enumerate() {
            // Self attention with the KV cache.
            layer_norm(&ws.x[..d], 1, d, &layer.ln1, &mut ws.h[..d]);
            matmul(&ws.h[..d], 1, &layer.q, &mut ws.q, &mut ws.row);
            matmul(
                &ws.h[..d],
                1,
                &layer.k,
                &mut ws.sk[li][pos * d..],
                &mut ws.row,
            );
            matmul(
                &ws.h[..d],
                1,
                &layer.v,
                &mut ws.sv[li][pos * d..],
                &mut ws.row,
            );
            attention(
                &ws.q[..d],
                1,
                &ws.sk[li],
                &ws.sv[li],
                pos + 1,
                d,
                self.heads,
                false,
                &mut ws.a,
                &mut ws.scores,
            );
            matmul(&ws.a[..d], 1, &layer.o, &mut ws.h, &mut ws.row);
            add(&mut ws.x[..d], &ws.h[..d]);
            // Cross attention over the audio.
            layer_norm(&ws.x[..d], 1, d, &layer.lnx, &mut ws.h[..d]);
            matmul(&ws.h[..d], 1, &layer.xq, &mut ws.q, &mut ws.row);
            attention(
                &ws.q[..d],
                1,
                &ws.xk[li],
                &ws.xv[li],
                t,
                d,
                self.heads,
                false,
                &mut ws.a,
                &mut ws.scores,
            );
            matmul(&ws.a[..d], 1, &layer.xo, &mut ws.h, &mut ws.row);
            add(&mut ws.x[..d], &ws.h[..d]);
            // MLP
            layer_norm(&ws.x[..d], 1, d, &layer.ln2, &mut ws.h[..d]);
            matmul(&ws.h[..d], 1, &layer.fc1, &mut ws.mlp, &mut ws.row);
            for v in &mut ws.mlp[..4 * d] {
                *v = gelu(*v);
            }
            matmul(&ws.mlp[..4 * d], 1, &layer.fc2, &mut ws.h, &mut ws.row);
            add(&mut ws.x[..d], &ws.h[..d]);
        }
        layer_norm(&ws.x[..d], 1, d, &self.dec_ln, &mut ws.h[..d]);
        // Logits against the tied token embedding.
        let row = &mut ws.row[..d];
        for (v, logit) in ws.logits.iter_mut().enumerate() {
            self.tok_emb.widen(v * d, row);
            *logit = dot(&ws.h[..d], row);
        }
    }
}

/// Stop a decoding loop: when the tail of `ids` is the same 2..=4-token
/// pattern three times in a row (or one token six times), drop the repeats
/// down to one copy and return `true`. Whisper on silence or noise falls
/// into exactly these loops; a looping transcript must never reach the
/// operator as if it were speech.
pub fn repeat_guard(ids: &mut Vec<u32>) -> bool {
    for p in 1..=4usize {
        let reps = if p == 1 { 6 } else { 3 };
        let n = ids.len();
        if n < p * reps {
            continue;
        }
        let tail = &ids[n - p * reps..];
        if (p..tail.len()).all(|i| tail[i] == tail[i - p]) {
            while ids.len() >= 2 * p
                && ids[ids.len() - p..] == ids[ids.len() - 2 * p..ids.len() - p]
            {
                ids.truncate(ids.len() - p);
            }
            return true;
        }
    }
    false
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    // Four accumulators: lets the compiler vectorise (NEON on aarch64).
    let mut s = [0f32; 4];
    let chunks = a.len() / 4;
    for c in 0..chunks {
        for j in 0..4 {
            s[j] += a[4 * c + j] * b[4 * c + j];
        }
    }
    let mut r = s[0] + s[1] + s[2] + s[3];
    for i in 4 * chunks..a.len() {
        r += a[i] * b[i];
    }
    r
}

fn add(x: &mut [f32], y: &[f32]) {
    for (a, b) in x.iter_mut().zip(y) {
        *a += b;
    }
}

fn gelu(x: f32) -> f32 {
    0.5 * x * (1.0 + libm::erff(x * core::f32::consts::FRAC_1_SQRT_2))
}

fn layer_norm(x: &[f32], rows: usize, d: usize, ln: &Ln, out: &mut [f32]) {
    for r in 0..rows {
        let v = &x[r * d..(r + 1) * d];
        let mean = v.iter().sum::<f32>() / d as f32;
        let var = v.iter().map(|a| (a - mean) * (a - mean)).sum::<f32>() / d as f32;
        let inv = 1.0 / libm::sqrtf(var + LN_EPS);
        for i in 0..d {
            out[r * d + i] = (v[i] - mean) * inv * ln.g.get(i) + ln.b.get(i);
        }
    }
}

/// `out[r][o] = x[r] . W[o] + b[o]` for `rows` input rows.
fn matmul(x: &[f32], rows: usize, l: &Lin, out: &mut [f32], scratch: &mut [f32]) {
    let row = &mut scratch[..l.n_in];
    for o in 0..l.n_out {
        l.w.widen(o * l.n_in, row);
        let b = l.b.map_or(0.0, |b| b.get(o));
        for r in 0..rows {
            out[r * l.n_out + o] = dot(&x[r * l.n_in..(r + 1) * l.n_in], row) + b;
        }
    }
}

/// Multi-head attention, `q` [tq x d], `k`/`v` [tk x d] (row-major). The
/// 1/sqrt(head_dim) scale is applied here (HF scales q after q_proj; same
/// arithmetic up to rounding). `causal` is unused by the callers today: the
/// decoder passes only the cached prefix.
#[allow(clippy::too_many_arguments)]
fn attention(
    q: &[f32],
    tq: usize,
    k: &[f32],
    v: &[f32],
    tk: usize,
    d: usize,
    heads: usize,
    causal: bool,
    out: &mut [f32],
    scores: &mut [f32],
) {
    let hd = d / heads;
    let scale = 1.0 / libm::sqrtf(hd as f32);
    for h in 0..heads {
        let off = h * hd;
        for i in 0..tq {
            let qi = &q[i * d + off..i * d + off + hd];
            let lim = if causal { (i + 1).min(tk) } else { tk };
            let mut max = f32::NEG_INFINITY;
            for j in 0..lim {
                let s = dot(qi, &k[j * d + off..j * d + off + hd]) * scale;
                scores[j] = s;
                max = max.max(s);
            }
            let mut sum = 0f32;
            for s in &mut scores[..lim] {
                *s = libm::expf(*s - max);
                sum += *s;
            }
            let o = &mut out[i * d + off..i * d + off + hd];
            o.fill(0.0);
            for j in 0..lim {
                let w = scores[j] / sum;
                let vj = &v[j * d + off..j * d + off + hd];
                for c in 0..hd {
                    o[c] += w * vj[c];
                }
            }
        }
    }
}

/// 1-D convolution, kernel 3, padding 1. `x` is channel-major
/// [c_in x len_in]; `out` is position-major [len_out x c_out] (the
/// transformer layout). `gelu_out` applies GELU (conv1 only — conv2's GELU is
/// fused with the position add by the caller).
#[allow(clippy::too_many_arguments)]
fn conv1d(
    x: &[f32],
    c_in: usize,
    len_in: usize,
    w: &W,
    b: &W,
    c_out: usize,
    stride: usize,
    len_out: usize,
    gelu_out: bool,
    out: &mut [f32],
    scratch: &mut [f32],
) {
    let wrow = &mut scratch[..c_in * 3];
    for o in 0..c_out {
        w.widen(o * c_in * 3, wrow);
        let bias = b.get(o);
        for p in 0..len_out {
            let mut acc = bias;
            for kk in 0..3 {
                let src = (p * stride + kk) as isize - 1;
                if src < 0 || src as usize >= len_in {
                    continue;
                }
                let s = src as usize;
                for c in 0..c_in {
                    acc += wrow[c * 3 + kk] * x[c * len_in + s];
                }
            }
            out[p * c_out + o] = if gelu_out { gelu(acc) } else { acc };
        }
    }
}

/// The model shapes this engine's fixed front end supports: the English-only
/// Whisper family (80 mels, a 30 s / 3000-frame window, the 51864-token .en
/// vocabulary whose special ids are the `stt_tokenizer` constants). Final
/// review 2026-12-01: a large-v3 (128 mels) or multilingual pack bound
/// cleanly — every tensor matched its own header — and the next `listen`
/// indexed past the mel buffer and reset the device.
#[must_use]
pub fn geometry_ok(n_mels: usize, n_audio: usize, n_vocab: usize, n_text: usize) -> bool {
    n_mels == stt_mel::N_MELS
        && n_audio * 2 == stt_mel::N_FRAMES
        && n_vocab == 51_864
        && n_text >= 2
}
