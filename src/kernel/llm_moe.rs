//! `MoE` router top-k selection — pure leaf module with zero kernel
//! dependencies (host-testable via `#[path]` mount in
//! `tests/kernel_unit_tests.rs`, same discipline as `llm_model_arch`).
//!
//! Semantics match the OLMoE-1B-7B reference path (HF
//! `transformers/models/olmoe/modeling_olmoe.py:OlmoeSparseMoeBlock` and
//! llama.cpp `llm_build_moe_ffn` with `LLAMA_EXPERT_GATING_FUNC_TYPE_SOFTMAX`):
//!
//! 1. `softmax` over ALL expert logits (numerically stable, max-subtracted).
//! 2. Select the `k` highest-probability experts — softmax is monotone, so
//!    this is the top-k by raw logit; ties break toward the LOWER expert
//!    index for determinism.
//! 3. The selected experts' softmax probabilities become their weights.
//!    When `norm_topk_prob` is set (Qwen-MoE style) the weights are
//!    renormalized to sum to 1; when clear (`OLMoE`, Mixtral — llama.cpp
//!    `norm_w=false`) they are used raw.

/// One selected expert: index into the layer's expert stack plus its
/// routing weight (post-softmax, optionally renormalized).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct MoeRoute {
    pub expert: u32,
    pub weight: f32,
}

/// Compute the softmax routing weights for `logits`, select the top `k`,
/// and write them into `out` ordered by descending weight.  Returns the
/// number of routes written (`min(k, logits.len())`, 0 when `k == 0` or the
/// logits are empty — the caller treats 0 as a corrupt pack).
///
/// When `norm_topk_prob` is true the returned weights are rescaled to sum
/// to 1.0; otherwise they are the raw softmax probabilities of the selected
/// experts (their sum is < 1, which is the OLMoE/Mixtral reference
/// behaviour — the unselected mass is simply dropped).
pub fn route_topk(logits: &[f32], k: usize, norm_topk_prob: bool, out: &mut [MoeRoute]) -> usize {
    let n = logits.len().min(out.len());
    let k = k.min(n);
    if k == 0 {
        return 0;
    }

    // Stable softmax over the full expert set.  f64 accumulation keeps the
    // normaliser accurate enough that the f32 weights match the reference
    // implementations bit-closely (the router has ≤ a few hundred experts,
    // so the pass is noise next to the expert matvecs it gates).
    let mut max = f32::NEG_INFINITY;
    for &l in logits {
        if l > max {
            max = l;
        }
    }
    let mut sum = 0.0f64;
    for &l in logits {
        sum += f64::from(libm::expf(l - max));
    }
    if sum <= 0.0 || !sum.is_finite() {
        // Degenerate logits (all -inf / NaN): refuse rather than routing to
        // arbitrary experts — the caller maps 0 routes to a decode error.
        return 0;
    }

    // O(n·k) selection with deterministic tie-break (lower index wins).
    // n ≤ 256 and k ≤ 16 for every plausible pack, so this is far cheaper
    // than materialising and sorting a copy.
    let mut used = [false; 256];
    if logits.len() > used.len() {
        return 0;
    }
    let mut written = 0usize;
    for slot in out.iter_mut().take(k) {
        let mut best: Option<usize> = None;
        let mut best_w = f32::NEG_INFINITY;
        for (i, &l) in logits.iter().enumerate() {
            if used[i] {
                continue;
            }
            let w = libm::expf(l - max) / sum as f32;
            if best.is_none() || w > best_w {
                best = Some(i);
                best_w = w;
            }
        }
        let Some(i) = best else { break };
        used[i] = true;
        *slot = MoeRoute {
            expert: i as u32,
            weight: best_w,
        };
        written += 1;
    }

    if norm_topk_prob {
        let sel_sum: f32 = out[..written].iter().map(|r| r.weight).sum();
        if sel_sum > 0.0 {
            for r in &mut out[..written] {
                r.weight /= sel_sum;
            }
        }
    }
    written
}

// NOTE: one MoE layer's router weight matrix is `expert_count` rows × `dim`
// cols, but no size helper is defined here — the kernel derives it from the
// `QuantTensor` row layout; this leaf stays geometry-free.
