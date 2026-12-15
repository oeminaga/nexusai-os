#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FusedQkvInput {
    pub q_rows: usize,
    pub k_rows: usize,
    pub v_rows: usize,
    pub cols: usize,
    pub q_offset: usize,
    pub k_offset: usize,
    pub v_offset: usize,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FusedQkvPlan {
    pub rows: usize,
    pub cols: usize,
    pub q_out: usize,
    pub k_out: usize,
    pub v_out: usize,
    pub q_offset: usize,
    pub k_offset: usize,
    pub v_offset: usize,
}

pub fn plan_fused_qkv(input: FusedQkvInput) -> Option<FusedQkvPlan> {
    if input.q_rows == 0
        || input.k_rows == 0
        || input.v_rows == 0
        || input.cols == 0
        || !input.q_rows.is_multiple_of(32)
        || !input.k_rows.is_multiple_of(32)
        || !input.v_rows.is_multiple_of(32)
        || !input.cols.is_multiple_of(32)
    {
        return None;
    }

    let kv_out = input.q_rows.checked_add(input.k_rows)?;
    let rows = kv_out.checked_add(input.v_rows)?;
    if rows > 8192 || rows % 16 != 0 {
        return None;
    }

    Some(FusedQkvPlan {
        rows,
        cols: input.cols,
        q_out: 0,
        k_out: input.q_rows,
        v_out: kv_out,
        q_offset: input.q_offset,
        k_offset: input.k_offset,
        v_offset: input.v_offset,
    })
}

pub fn plan_fused_qkv_padded_3core(input: FusedQkvInput) -> Option<FusedQkvPlan> {
    if input.q_rows == 0
        || input.k_rows == 0
        || input.v_rows == 0
        || input.cols == 0
        || !input.q_rows.is_multiple_of(32)
        || !input.k_rows.is_multiple_of(32)
        || !input.v_rows.is_multiple_of(32)
        || !input.cols.is_multiple_of(32)
    {
        return None;
    }

    let slice_rows = input.q_rows.max(input.k_rows).max(input.v_rows);
    let rows = slice_rows.checked_mul(3)?;
    if rows % 96 != 0 {
        return None;
    }

    Some(FusedQkvPlan {
        rows,
        cols: input.cols,
        q_out: 0,
        k_out: slice_rows,
        v_out: slice_rows.checked_mul(2)?,
        q_offset: input.q_offset,
        k_offset: input.k_offset,
        v_offset: input.v_offset,
    })
}

/// Which exact-slice dispatch geometry a fused-QKV plan dispatches with
/// (2026-08-21).  Both ride the same unpadded `[q; k; v]` fused layout —
/// the slices are pure dispatch geometry, so the choice is numerics-neutral.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FusedQkvSliceMode {
    /// One projection per core (core0 = q, core1 = k, core2 = v) — the
    /// board-proven split; core 0's q job is the critical path.
    PerProjection,
    /// Even 3-way row split (q may straddle cores) — shorter critical path
    /// when the blob table tiles one (`int8_plan::plan_qkv_balanced_3core_slices`).
    Balanced,
}

/// Fused-QKV plan SELECTION (2026-08-21) — the k/v padding trim.  The padded
/// 3-core plan (`plan_fused_qkv_padded_3core`) rounds GQA k/v up to q's row
/// count so the equal-slice dispatcher can fan the fused matvec across all
/// three NPU cores; for `TinyLlama` that streams 6144 rows of weight DMA of
/// which only 2560 are real ((6144−2560)/6144 ≈ 58 % padding — the
/// ~22 %-of-token waste of `docs/npu/BATCHED_PREFILL_GEMM.md:181`).  When the
/// blob table serves BOTH the unpadded fused row count AND an exact
/// per-projection blob for q, k and v individually, prefer the UNPADDED
/// exact plan: the dispatcher then gets explicit per-core slices (core0 = q,
/// core1 = k, core2 = v from `int8_plan::plan_qkv_exact_3core_slices`), so
/// cores 1/2 stream 256 real rows instead of 2048 padded ones while core 0
/// keeps the padded plan's exact 2048-row job — the group critical path is
/// unchanged, only the dead DMA disappears.
///
/// NUMERICS: bit-identical for every consumed row.  The NPU computes each
/// output row as an independent int8×int8 dot of the shared input with one
/// weight row, so dropping padding rows cannot change any real row — and
/// the padded rows were never consumed: the caller dequantises only
/// `[q_out, +q_rows)` / `[k_out, +k_rows)` / `[v_out, +v_rows)`, and those
/// windows hold the SAME packed weight rows (same source rows, same per-row
/// scales) under either plan.
///
/// Selection order (exact plan only entered when `has_blob(rows, cols)`):
/// (1) `Balanced` when a balanced exact split exists AND its per-core
/// maximum beats the per-projection split's (`balanced_max_rows` vs
/// `proj_max_rows` — the caller passes `None` for either when its planner
/// found no exact tiling, and for balanced also when the `npu qkv-split`
/// toggle is `proj`); (2) `PerProjection` when its exact split exists;
/// (3) the padded plan when its rows are servable — kept ahead of the bare
/// exact plan because 3-core-padded beats single-core-unpadded when no
/// per-core split exists; (4) the bare exact plan (its blob gate is the
/// caller's final check, exactly as before the trim).  `None` when no plan
/// is even geometrically valid.
pub fn choose_fused_qkv_plan(
    input: FusedQkvInput,
    has_blob: impl Fn(usize, usize) -> bool,
    proj_max_rows: Option<usize>,
    balanced_max_rows: Option<usize>,
) -> Option<(FusedQkvPlan, Option<FusedQkvSliceMode>)> {
    let exact = plan_fused_qkv(input);
    let padded = plan_fused_qkv_padded_3core(input).filter(|p| has_blob(p.rows, p.cols));
    if let Some(p) = exact {
        if has_blob(p.rows, p.cols) {
            if let Some(balanced) = balanced_max_rows {
                if proj_max_rows.is_none_or(|proj| balanced < proj) {
                    return Some((p, Some(FusedQkvSliceMode::Balanced)));
                }
            }
            if proj_max_rows.is_some() {
                return Some((p, Some(FusedQkvSliceMode::PerProjection)));
            }
        }
    }
    if let Some(p) = padded {
        return Some((p, None));
    }
    exact.map(|p| (p, None))
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FusedGateUpInput {
    pub gate_rows: usize,
    pub up_rows: usize,
    pub cols: usize,
    pub gate_offset: usize,
    pub up_offset: usize,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FusedGateUpPlan {
    pub rows: usize,
    pub cols: usize,
    pub gate_out: usize,
    pub up_out: usize,
    pub gate_offset: usize,
    pub up_offset: usize,
}

/// FFN gate/up (w1/w3) fusion planner (2026-08-21), the `SwiGLU` analogue of
/// `plan_fused_qkv`: both projections read the SAME post-ffn_rms activation
/// vector, so one concatenated (`gate_rows` + `up_rows`) × cols matmul serves
/// both with a single input quantize/pack and a single dispatch.
///
/// Unlike QKV there is deliberately NO padded 3-core variant IN THE LAYOUT
/// PLANNER: in every Llama-family arch w1 and w3 have IDENTICAL row counts
/// (both map dim → `hidden_dim`), so exact concatenation already carries
/// zero padding — the ~22 % weight-DMA padding waste noted for fused-QKV
/// k/v (`docs/npu/BATCHED_PREFILL_GEMM.md:181`) does not exist here, and
/// padding the LAYOUT would only re-introduce it.  (2026-08-21 follow-up:
/// DISPATCH-side padding is a different story — the call site may stage and
/// dispatch a multi-wave-padded row count via
/// `int8_plan::plan_padded_multicore_rows` to balance the 3-core fan-out,
/// e.g. `TinyLlama` 11264 = 2×5632 on two cores → 12288 = 6×2048 over two
/// full waves; the pad tail is zero-filled and never dequantised, so the
/// zero-padding layout property above is unaffected.)  The fused row count
/// also exceeds the 8192 single-task ceiling for every bundled model
/// (2 × `hidden_dim` = 11264…20480), so the 8192 cap from `plan_fused_qkv`
/// is intentionally absent: tall shapes are served by the dispatcher's
/// chunked / multi-core fan-out (the 32000-row classifier already proves
/// that route), and the blob-availability check at the call site is the
/// real gate.
pub fn plan_fused_gate_up(input: FusedGateUpInput) -> Option<FusedGateUpPlan> {
    if input.gate_rows == 0
        || input.up_rows == 0
        || input.cols == 0
        || !input.gate_rows.is_multiple_of(32)
        || !input.up_rows.is_multiple_of(32)
        || !input.cols.is_multiple_of(32)
    {
        return None;
    }

    let rows = input.gate_rows.checked_add(input.up_rows)?;
    if rows % 16 != 0 {
        return None;
    }

    Some(FusedGateUpPlan {
        rows,
        cols: input.cols,
        gate_out: 0,
        up_out: input.gate_rows,
        gate_offset: input.gate_offset,
        up_offset: input.up_offset,
    })
}
