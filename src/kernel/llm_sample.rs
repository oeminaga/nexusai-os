//! Next-token sampling for the local LLM engine: temperature, top-k,
//! top-p (nucleus) selection, and a repetition penalty over the current
//! decode's generated tokens.
//!
//! The engine historically hard-argmaxed every decode step
//! (`llm_engine.rs` `PHASE_SAMPLE`), which makes output fully deterministic
//! and — for the agent planning loop — prone to degenerate repetition.
//! This module implements the standard sampling controls as a pure,
//! allocation-free, host-testable core: the caller injects a uniform
//! random float in [0,1) and gets back the winning token index.
//!
//! Allocation-free by design (256k-row vocabs make per-token scratch Vecs
//! expensive on-device); the top-k threshold uses binary search and the
//! nucleus uses a descending distinct-value walk.  Worst case is
//! O(classes × vocab); the nucleus walk is capped (see
//! `MAX_NUCLEUS_CLASSES`) since LLM logit distributions are peaked and
//! close within a few dozen classes in practice.
//!
//! Mirrored by `llm_sample_tests` in `tests/kernel_unit_tests.rs` — keep the
//! semantics in sync.

/// Sampling parameters in integer milli-units (config/CLI-friendly).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct SamplingParams {
    /// Temperature × 1000.  0 = greedy (argmax); 1000 = 1.0 (no scaling).
    pub temperature_milli: u32,
    /// Keep only the k highest-scoring tokens before sampling.  0 = off.
    pub top_k: u32,
    /// Nucleus cumulative-probability threshold × 1000.  1000 = 1.0 = off.
    pub top_p_milli: u32,
    /// Repetition penalty × 1000 (llama.cpp-style) over tokens already
    /// generated in the CURRENT decode — never prompt tokens: plan JSON
    /// must stay free to reuse `"cmd"`, tool names, etc. from the prompt.
    /// 1000 = 1.0 = off (default).  Not applied inside `sample_next` —
    /// the caller runs `apply_repetition_penalty` on the logits first,
    /// so the penalty composes with greedy exactly like with sampling.
    /// Board evidence 2026-09-06: greedy Qwen2.5-1.5B Q4 looped
    /// ("The answer text is a short string of text." × 40) on both the
    /// plan-bench corpus and a plain medical chat question.
    pub rep_penalty_milli: u32,
}

impl SamplingParams {
    /// The pre-sampling behaviour: always the highest-logit token.
    pub const GREEDY: Self = Self {
        temperature_milli: 0,
        top_k: 0,
        top_p_milli: 1000,
        rep_penalty_milli: 1000,
    };

    /// Greedy refers to the random-sampling controls only; a repetition
    /// penalty still applies on top of argmax (that is the whole point —
    /// it breaks greedy's degenerate loops without adding randomness).
    pub fn is_greedy(&self) -> bool {
        self.temperature_milli == 0 && self.top_k == 0 && self.top_p_milli == 1000
    }
}

/// Apply the repetition penalty in place: every distinct token in
/// `recent` (the generated-token window) has its logit divided by the
/// penalty when positive, multiplied when negative — so repeated tokens
/// sink toward the pack either way (llama.cpp semantics).  Each distinct
/// token is penalised ONCE per step regardless of how often it repeated.
/// 0 and 1000 are treated as off; values < 1000 act as a reward and are
/// accepted for experimentation but not recommended on-device.
pub fn apply_repetition_penalty(logits: &mut [f32], recent: &[u32], penalty_milli: u32) {
    if penalty_milli == 0 || penalty_milli == 1000 || recent.is_empty() {
        return;
    }
    let p = penalty_milli as f32 / 1000.0;
    for (i, &t) in recent.iter().enumerate() {
        if recent[..i].contains(&t) {
            continue;
        }
        if let Some(l) = logits.get_mut(t as usize) {
            *l = if *l > 0.0 { *l / p } else { *l * p };
        }
    }
}

/// Cap on distinct logit-value classes walked during nucleus selection.
/// Guards the pathological flat-distribution case (top-p without top-k)
/// from an O(vocab²) scan; on hitting the cap the nucleus accumulated so
/// far is used (its mass is < target — still a valid, narrower nucleus).
const MAX_NUCLEUS_CLASSES: usize = 512;

fn argmax(values: &[f32]) -> usize {
    let mut best = 0usize;
    let mut best_v = f32::NEG_INFINITY;
    for (i, &v) in values.iter().enumerate() {
        if v > best_v {
            best_v = v;
            best = i;
        }
    }
    best
}

/// Binary-search the scaled-logit threshold that keeps (at least) the `k`
/// highest-scoring tokens.  40 halvings of the observed range is far below
/// f32 resolution for any realistic logit spread.
fn topk_threshold(logits: &[f32], inv_t: f32, k: usize) -> f32 {
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for &l in logits {
        let s = l * inv_t;
        if s < lo {
            lo = s;
        }
        if s > hi {
            hi = s;
        }
    }
    for _ in 0..40 {
        let mid = lo + (hi - lo) * 0.5;
        let mut count = 0usize;
        for &l in logits {
            if l * inv_t >= mid {
                count += 1;
            }
        }
        if count >= k {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Select the next token index from `logits` under `params`, using
/// `rand01` ∈ [0,1) as the random source.
///
/// Greedy fast path: `temperature_milli == 0` (or a 1-token vocab) is a
/// plain argmax, byte-identical to the pre-sampling engine behaviour.
// 2026-10-29 (IEC 62304 §5.5.2): exact float comparison retained
// deliberately: `s == cur` is the class-membership test of the typical-p
// sampler — it identifies which class a scaled logit belongs to, and an
// epsilon would merge distinct classes.
#[allow(clippy::float_cmp)]
pub fn sample_next(logits: &[f32], params: &SamplingParams, rand01: f32) -> usize {
    debug_assert!(!logits.is_empty());
    if params.temperature_milli == 0 || logits.len() == 1 {
        return argmax(logits);
    }
    let inv_t = 1000.0 / params.temperature_milli as f32;

    // ── top-k candidate threshold (on scaled logits) ─────────────────────
    let k = params.top_k as usize;
    let thr = if k == 0 || k >= logits.len() {
        f32::NEG_INFINITY // everything is a candidate
    } else {
        topk_threshold(logits, inv_t, k)
    };

    // ── softmax normaliser over candidates (max-subtracted) ──────────────
    let mut max_s = f32::NEG_INFINITY;
    for &l in logits {
        let s = l * inv_t;
        if s >= thr && s > max_s {
            max_s = s;
        }
    }
    let mut total = 0.0f32;
    for &l in logits {
        let s = l * inv_t;
        if s >= thr {
            total += libm::expf(s - max_s);
        }
    }
    if total <= 0.0 {
        return argmax(logits); // numerical collapse — fall back to greedy
    }

    // ── nucleus (top-p) floor ────────────────────────────────────────────
    let mut floor = thr;
    let mut nucleus_mass = total;
    if params.top_p_milli < 1000 {
        let target = (params.top_p_milli as f32 / 1000.0) * total;
        let mut acc = 0.0f32;
        let mut prev = f32::INFINITY;
        for _ in 0..MAX_NUCLEUS_CLASSES {
            // Largest candidate class below the previous one.
            let mut cur = f32::NEG_INFINITY;
            for &l in logits {
                let s = l * inv_t;
                if s >= thr && s < prev && s > cur {
                    cur = s;
                }
            }
            if cur == f32::NEG_INFINITY {
                break; // candidates exhausted
            }
            let mut class_mass = 0.0f32;
            for &l in logits {
                let s = l * inv_t;
                if s >= thr && s == cur {
                    class_mass += libm::expf(s - max_s);
                }
            }
            acc += class_mass;
            floor = cur;
            prev = cur;
            if acc >= target {
                break;
            }
        }
        nucleus_mass = acc.max(class_mass_floor(logits, inv_t, floor, max_s));
    }

    // ── inverse-CDF draw over the nucleus, in index order ────────────────
    let r = rand01.clamp(0.0, 0.999_999_9) * nucleus_mass;
    let mut acc = 0.0f32;
    let mut last = usize::MAX;
    for (i, &l) in logits.iter().enumerate() {
        let s = l * inv_t;
        if s >= floor {
            acc += libm::expf(s - max_s);
            last = i;
            if acc > r {
                return i;
            }
        }
    }
    // Float dust: r landed past the final partial sum — take the last
    // nucleus member rather than wrapping.
    if last == usize::MAX {
        argmax(logits)
    } else {
        last
    }
}

/// Mass of every candidate at or above `floor` — the true nucleus mass when
/// the class walk terminated early (cap hit or exact-target break).
fn class_mass_floor(logits: &[f32], inv_t: f32, floor: f32, max_s: f32) -> f32 {
    let mut mass = 0.0f32;
    for &l in logits {
        let s = l * inv_t;
        if s >= floor {
            mass += libm::expf(s - max_s);
        }
    }
    mass
}

/// Words that end in a period without ending a sentence.  Deliberately
/// short: a miss only lets the answer run one sentence longer (the token
/// cap still bounds it), while a false boundary would cut an answer short.
const NON_TERMINAL_ABBREVIATIONS: &[&[u8]] = &[
    b"dr", b"mr", b"mrs", b"ms", b"vs", b"st", b"mt", b"fig", b"prof", b"approx", b"inc", b"ltd",
    b"jr", b"sr",
];

/// Byte offset just past the end of sentence number `limit` in `text`, once
/// that sentence is CONFIRMED complete — its terminator (`.`, `!`, `?`, plus
/// any closing quote/bracket) is followed by whitespace and then the first
/// byte of further text.  `None` while fewer than `limit` sentences are
/// complete, and always for `limit == 0`.
///
/// This is the decode-side enforcement of an "answer in N sentences" system
/// instruction (2026-11-14): `OLMoE` Q3S obeyed the instruction's format but
/// ran to a third sentence on 2 of 6 knowledge questions, and the reply was
/// then cut mid-word by the token cap.  Waiting for the next sentence's
/// first byte is what makes the cut safe under streaming: decimals ("3.5"),
/// initials and dotted abbreviations ("U.S.", "e.g."), titles ("Dr."),
/// numbered-list markers ("1.") and a lowercase continuation after a short
/// word never count.
/// ASCII terminators only — other scripts are simply never cut.
pub fn sentence_limit_cut(text: &[u8], limit: usize) -> Option<usize> {
    if limit == 0 {
        return None;
    }
    let mut count = 0usize;
    let mut i = 0usize;
    while i < text.len() {
        let b = text[i];
        if b != b'.' && b != b'!' && b != b'?' {
            i += 1;
            continue;
        }
        // Swallow a terminator run ("?!", "...") and closing quotes/brackets.
        let mut end = i + 1;
        while end < text.len() && matches!(text[end], b'.' | b'!' | b'?') {
            end += 1;
        }
        while end < text.len() && matches!(text[end], b'"' | b'\'' | b')' | b']') {
            end += 1;
        }
        // Confirmation: whitespace, then the next sentence's first byte.
        let mut next = end;
        while next < text.len() && text[next].is_ascii_whitespace() {
            next += 1;
        }
        if next == end || next >= text.len() {
            i = end;
            continue;
        }
        let mut boundary = true;
        if b == b'.' && end == i + 1 {
            let mut start = i;
            while start > 0 && text[start - 1].is_ascii_alphanumeric() {
                start -= 1;
            }
            let word = &text[start..i];
            // A lowercase continuation after a SHORT word is treated as an
            // unlisted abbreviation ("min. dose", "ca. 5 mm").  After a
            // longer word it is a sentence the model failed to capitalize
            // (board 2026-11-14, Qwen 1.5B: "...the prostate gland. it can
            // affect...", which let a three-sentence answer through).
            if text[next].is_ascii_lowercase() && word.len() <= 4 {
                boundary = false;
            }
            let line_start = text[..start]
                .iter()
                .rev()
                .find(|c| **c != b' ' && **c != b'\t')
                .is_none_or(|c| *c == b'\n');
            let initial = word.len() == 1 && word[0].is_ascii_alphabetic();
            let list_marker = !word.is_empty() && word.iter().all(u8::is_ascii_digit) && line_start;
            let abbreviation = NON_TERMINAL_ABBREVIATIONS
                .iter()
                .any(|a| a.eq_ignore_ascii_case(word));
            if initial || list_marker || abbreviation {
                boundary = false;
            }
        }
        if boundary {
            count += 1;
            if count == limit {
                return Some(end);
            }
        }
        i = end;
    }
    None
}
