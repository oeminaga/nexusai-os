#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Int8BlobShape {
    pub rows: u32,
    pub cols: u32,
    pub row_bytes: u32,
    pub mode: u32,
    /// Matmul M (activation rows) baked into the blob's data cube — 1 for the
    /// single-token GEMV table, >1 for the batched prefill-GEMM tier
    /// (`docs/npu/BATCHED_PREFILL_GEMM.md`; the kernel keeps the two in
    /// separate registries).  Every M=1 planner below filters `batch == 1`
    /// defensively so a batched shape can never serve a GEMV plan even if the
    /// tables are ever merged.
    pub batch: u32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Int8CoreSlice {
    pub core: usize,
    pub row_start: usize,
    pub rows: usize,
    pub weight_offset_bytes: usize,
    pub output_offset_bytes: usize,
    pub blob_index: usize,
}

pub fn plan_3core_slices(
    rows: usize,
    cols: usize,
    row_bytes: usize,
    blobs: &[Int8BlobShape],
    int8_mode: u32,
    max_single_task_rows: usize,
) -> Option<[Int8CoreSlice; 3]> {
    if rows == 0 || cols == 0 || row_bytes == 0 || !rows.is_multiple_of(96) {
        return None;
    }
    let slice_rows = rows / 3;
    if slice_rows == 0 || !slice_rows.is_multiple_of(32) || slice_rows > max_single_task_rows {
        return None;
    }
    let (blob_index, _) = blobs.iter().enumerate().find(|(_, b)| {
        b.mode == int8_mode
            && b.batch == 1
            && b.rows as usize == slice_rows
            && b.cols as usize == cols
            && b.row_bytes as usize == row_bytes
    })?;
    Some([
        Int8CoreSlice {
            core: 0,
            row_start: 0,
            rows: slice_rows,
            weight_offset_bytes: 0,
            output_offset_bytes: 0,
            blob_index,
        },
        Int8CoreSlice {
            core: 1,
            row_start: slice_rows,
            rows: slice_rows,
            weight_offset_bytes: slice_rows.checked_mul(row_bytes)?,
            output_offset_bytes: slice_rows.checked_mul(4)?,
            blob_index,
        },
        Int8CoreSlice {
            core: 2,
            row_start: slice_rows.checked_mul(2)?,
            rows: slice_rows,
            weight_offset_bytes: slice_rows.checked_mul(2)?.checked_mul(row_bytes)?,
            output_offset_bytes: slice_rows.checked_mul(2)?.checked_mul(4)?,
            blob_index,
        },
    ])
}

/// Smallest and largest part of a matrix (per mille of its rows) the NPU may
/// hold as a share: outside this range one side would only wait.
pub const NPU_SHARE_MIN_PERMILLE: usize = 400;
pub const NPU_SHARE_MAX_PERMILLE: usize = 750;

/// Rows of a `rows x cols` matrix to give the NPU while the CPU computes the
/// rest beside it (2026-12-28, models larger than the NPU's memory).
///
/// Always three equal chunks, one per NPU core: a share that lands on two
/// cores costs as much as the whole matrix (board 2026-11-18, see
/// `llm_engine::HYBRID_DOWN_ROWS`).  Of the shares the blob table serves, the
/// one nearest to `target_permille` wins, the larger one on a tie.  `None` =
/// no share fits; the caller stages the whole matrix.
pub fn plan_npu_share_rows(
    rows: usize,
    cols: usize,
    target_permille: usize,
    blobs: &[Int8BlobShape],
    int8_mode: u32,
    max_single_task_rows: usize,
) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for b in blobs {
        if b.cols as usize != cols {
            continue;
        }
        let share = (b.rows as usize).checked_mul(3)?;
        if share >= rows {
            continue;
        }
        // Cheap range check first: this runs for every matvec.
        let permille = share.checked_mul(1000)? / rows;
        if !(NPU_SHARE_MIN_PERMILLE..=NPU_SHARE_MAX_PERMILLE).contains(&permille)
            || plan_3core_slices(share, cols, cols, blobs, int8_mode, max_single_task_rows)
                .is_none()
        {
            continue;
        }
        let dist = permille.abs_diff(target_permille);
        if best.is_none_or(|(d, r)| dist < d || (dist == d && share > r)) {
            best = Some((dist, share));
        }
    }
    best.map(|(_, share)| share)
}

pub fn plan_padded_3core_rows(
    rows: usize,
    cols: usize,
    row_bytes: usize,
    blobs: &[Int8BlobShape],
    int8_mode: u32,
    max_single_task_rows: usize,
) -> Option<usize> {
    if rows == 0 || cols == 0 || row_bytes == 0 || !rows.is_multiple_of(32) {
        return None;
    }
    let min_slice_rows = rows.checked_add(2)?.checked_div(3)?;
    let slice = blobs
        .iter()
        .filter(|b| {
            let b_rows = b.rows as usize;
            b.mode == int8_mode
                && b.batch == 1
                && b.cols as usize == cols
                && b.row_bytes as usize == row_bytes
                && b_rows >= min_slice_rows
                && b_rows.is_multiple_of(32)
                && b_rows <= max_single_task_rows
        })
        .min_by_key(|b| b.rows)?;
    let padded_rows = (slice.rows as usize).checked_mul(3)?;
    let pad_rows = padded_rows.checked_sub(rows)?;
    if pad_rows > rows / 8 {
        return None;
    }
    Some(padded_rows)
}

/// Largest wave count `plan_padded_multicore_rows` will consider.  Each
/// wave submits one chunk per core (3 lanes), so `w` waves pad to
/// `3w × slice` rows.  Bounded at 4 because every wave costs a group-submit
/// round and the shapes that need this planner — the `n_chunks % 3 != 0`
/// stragglers (the 32000-row `TinyLlama` classifier, 2026-08-21) — are fixed
/// by `w = 2` already; taller shapes would need blobs above the 8192-row
/// single-task ceiling anyway.
pub const INT8_MULTICORE_MAX_WAVES: usize = 4;

/// Exact UNPADDED fused-QKV 3-core slice planner (2026-08-21) — the
/// dispatch-side half of the fused-QKV k/v padding trim
/// (`llm_fuse_plan::choose_fused_qkv_plan`).  The equal-slice planner
/// (`plan_3core_slices`) can only serve GQA fused QKV by padding k/v up to
/// q's row count: `TinyLlama` fuses to 6144 = 3×2048 rows, of which k/v carry
/// 256 REAL rows each — (6144−2560)/6144 ≈ 58 % of the fused weight DMA is
/// padding (the ~22 %-of-token waste of `docs/npu/BATCHED_PREFILL_GEMM.md:181`).
/// When the blob table carries an EXACT blob for each projection's true row
/// count (`TinyLlama`: 2048×2048 for q, 256×2048 for k and v), this planner
/// instead maps one projection per core — core0 = q, core1 = k, core2 = v —
/// over the concatenated unpadded `[q; k; v]` layout that
/// `llm_fuse_plan::plan_fused_qkv` produces.  Core 0 runs the SAME 2048-row
/// job the padded plan gives it, so the group critical path is unchanged
/// while cores 1/2 stream 256 rows instead of 2048.
///
/// Note on the 2026-07-05 board caveat ("keep automatic 3-core dispatch
/// limited to equal slices" — the mixed-blob 2048+2048+1536 split ran slower
/// than sequential): that experiment fanned ONE projection across mixed
/// geometries, and its absolute rates (0.6–1.1 GB/s) predate the
/// clock-boost/reset fixes — ~5× below today's per-core int8 rate, so the
/// measurement belongs to a different performance regime.  This split is the
/// NATURAL per-projection partition: each core runs one exact-geometry blob,
/// and a grouped-submit failure falls back to the exact full-rows
/// single-task blob (correct output, single core).
///
/// Weight/output offsets follow the TILED / flat-i32 chunk-offset
/// convention (`int8_chunk_offsets`): a slice starting at row r0 reads its
/// weights at bytes `r0*row_bytes ..` of the tiled buffer and writes its
/// flat-i32 accumulators at `r0*4 ..`.  Returns `None` — caller falls back
/// to the padded plan — when any projection is 32-misaligned, exceeds the
/// single-task ceiling, or lacks an exact blob.
#[allow(clippy::too_many_arguments)] // mirror of the planner-fn signature family
pub fn plan_qkv_exact_3core_slices(
    q_rows: usize,
    k_rows: usize,
    v_rows: usize,
    cols: usize,
    row_bytes: usize,
    blobs: &[Int8BlobShape],
    int8_mode: u32,
    max_single_task_rows: usize,
) -> Option<[Int8CoreSlice; 3]> {
    if q_rows == 0
        || k_rows == 0
        || v_rows == 0
        || cols == 0
        || row_bytes == 0
        || !q_rows.is_multiple_of(32)
        || !k_rows.is_multiple_of(32)
        || !v_rows.is_multiple_of(32)
        || q_rows > max_single_task_rows
        || k_rows > max_single_task_rows
        || v_rows > max_single_task_rows
    {
        return None;
    }
    let exact_blob = |rows: usize| {
        blobs
            .iter()
            .enumerate()
            .find(|(_, b)| {
                b.mode == int8_mode
                    && b.batch == 1
                    && b.rows as usize == rows
                    && b.cols as usize == cols
                    && b.row_bytes as usize == row_bytes
            })
            .map(|(i, _)| i)
    };
    let (q_blob, k_blob, v_blob) = (
        exact_blob(q_rows)?,
        exact_blob(k_rows)?,
        exact_blob(v_rows)?,
    );
    let v_start = q_rows.checked_add(k_rows)?;
    Some([
        Int8CoreSlice {
            core: 0,
            row_start: 0,
            rows: q_rows,
            weight_offset_bytes: 0,
            output_offset_bytes: 0,
            blob_index: q_blob,
        },
        Int8CoreSlice {
            core: 1,
            row_start: q_rows,
            rows: k_rows,
            weight_offset_bytes: q_rows.checked_mul(row_bytes)?,
            output_offset_bytes: q_rows.checked_mul(4)?,
            blob_index: k_blob,
        },
        Int8CoreSlice {
            core: 2,
            row_start: v_start,
            rows: v_rows,
            weight_offset_bytes: v_start.checked_mul(row_bytes)?,
            output_offset_bytes: v_start.checked_mul(4)?,
            blob_index: v_blob,
        },
    ])
}

/// Balanced fused-QKV 3-core slice planner (2026-08-21) — the critical-path
/// counterpart of `plan_qkv_exact_3core_slices`.  The per-projection split
/// leaves core 0 running the whole q projection (`TinyLlama`: 2048 rows ≈
/// 800 µs while cores 1/2 finish their 256-row jobs in ~100 µs and idle).
/// Output rows are independent, so q may be split ACROSS cores: this
/// planner searches the blob table for three exactly-servable slices
/// (a ≥ b ≥ c, canonical) with a+b+c == `total_rows`, minimising the
/// per-core maximum.  The slices are pure DISPATCH geometry — the fused
/// weight/output layout stays `[q; k; v]` (the engine packs and dequantises
/// the same windows regardless of which core computed them), so numerics
/// are bit-identical to the per-projection split for every row.
///
/// Returns `None` when no triple of exact-blob row counts sums to
/// `total_rows`.  With the 2026-08-21 bundled table the ONLY triple it finds
/// for any shipped model is the per-projection split itself (`TinyLlama`
/// 2560 = 2048+256+256, `Qwen` 2048 = 1536+256+256) — its per-core max
/// equals the per-projection critical path, so `choose_fused_qkv_plan`'s
/// strict-< comparison keeps `PerProjection` and the balanced mode stays
/// inert.  A real balanced win (~854 rows/core on `TinyLlama`) needs blob
/// geometries the table does not have (e.g. 1024×2048 and 512×2048 for
/// 1024+1024+512).  This planner exists so a future blob generation run
/// (host-side, out of scope here) flips the win on without a kernel change;
/// the `npu qkv-split` toggle selects it at runtime.
pub fn plan_qkv_balanced_3core_slices(
    total_rows: usize,
    cols: usize,
    row_bytes: usize,
    blobs: &[Int8BlobShape],
    int8_mode: u32,
    max_single_task_rows: usize,
) -> Option<[Int8CoreSlice; 3]> {
    if total_rows == 0 || cols == 0 || row_bytes == 0 || !total_rows.is_multiple_of(32) {
        return None;
    }
    // Candidate slice geometries: exact blobs for this cols/row_bytes/mode,
    // 32-aligned (TILED contiguity) and within the single-task ceiling.
    // Bounded stack array — the bundled table holds ≤ 8 geometries per
    // (cols, mode) pair today; the linear dedup keeps it alloc-free.
    let mut cand = [0usize; 16];
    let mut n_cand = 0usize;
    for b in blobs {
        let r = b.rows as usize;
        if b.mode != int8_mode
            || b.cols as usize != cols
            || b.row_bytes as usize != row_bytes
            || r == 0
            || !r.is_multiple_of(32)
            || r > max_single_task_rows
            || r > total_rows
            || cand[..n_cand].contains(&r)
        {
            continue;
        }
        if n_cand >= cand.len() {
            break;
        }
        cand[n_cand] = r;
        n_cand += 1;
    }
    // Canonical triples a >= b >= c summing exactly to total_rows; minimise
    // the per-core max, then the spread (a perfectly even triple wins ties).
    let mut best: Option<(usize, usize, usize)> = None;
    for &a in &cand[..n_cand] {
        for &b in &cand[..n_cand] {
            if b > a {
                continue;
            }
            let Some(rest) = total_rows.checked_sub(a + b) else {
                continue;
            };
            if rest > b || rest == 0 {
                continue;
            }
            if !cand[..n_cand].contains(&rest) {
                continue;
            }
            let better = match best {
                None => true,
                Some((ba, bb, bc)) => (a, b, rest) < (ba, bb, bc),
            };
            if better {
                best = Some((a, b, rest));
            }
        }
    }
    let (a, b, c) = best?;
    let blob_index = |rows: usize| {
        blobs
            .iter()
            .enumerate()
            .find(|(_, bl)| {
                bl.mode == int8_mode
                    && bl.rows as usize == rows
                    && bl.cols as usize == cols
                    && bl.row_bytes as usize == row_bytes
            })
            .map(|(i, _)| i)
    };
    Some([
        Int8CoreSlice {
            core: 0,
            row_start: 0,
            rows: a,
            weight_offset_bytes: 0,
            output_offset_bytes: 0,
            blob_index: blob_index(a)?,
        },
        Int8CoreSlice {
            core: 1,
            row_start: a,
            rows: b,
            weight_offset_bytes: a.checked_mul(row_bytes)?,
            output_offset_bytes: a.checked_mul(4)?,
            blob_index: blob_index(b)?,
        },
        Int8CoreSlice {
            core: 2,
            row_start: a.checked_add(b)?,
            rows: c,
            weight_offset_bytes: a.checked_add(b)?.checked_mul(row_bytes)?,
            output_offset_bytes: a.checked_add(b)?.checked_mul(4)?,
            blob_index: blob_index(c)?,
        },
    ])
}

/// Multi-wave padded planner (2026-08-21) — the straggler fix for tall
/// shapes whose exact chunk count does not fan across 3 cores evenly.  The
/// dispatcher's chunked fan-out submits in waves of 3 (one chunk per core),
/// so a shape tiling into `n` chunks with `n % 3 != 0` ends on a partial
/// wave: the `TinyLlama` classifier 32000×2048 = 4×8000-row chunks runs wave
/// 1 on three cores and wave 2 on ONE core — a 2× straggler (board
/// telemetry 2026-08-21: 7979 µs ≈ 8.2 GB/s vs 13–14.6 GB/s for balanced
/// 3-core shapes).  32000 cannot tile 3-core-evenly at all: 32000/3 is not
/// integral, so NO chunk count divisible by 3 divides it.  The fix pads
/// rows UP to `3w × slice` for the smallest wave count `w` and smallest
/// bundled slice blob that keep the pad within the same `rows/8` budget
/// `plan_padded_3core_rows` uses — for the classifier `w = 2`,
/// `slice = 5632`: 33792 = 6×5632 balances as two full 3-core waves (11264
/// rows/core vs the straggler's 16000) at 5.6 % extra weight DMA.
///
/// NUMERICS: unchanged for every real row.  Each output row is an
/// independent int8×int8 dot product, and the pad rows read ZERO weight
/// bytes (the staging path `fill(0)`s the padded tail before packing the
/// real rows) whose accumulators land beyond `rows` and are never consumed
/// — the caller dequantises `[..rows]` only.  Chunk blob, input bytes and
/// per-row scales are identical to the unpadded dispatch.
///
/// Wave-1 geometries are deliberately NOT considered (that is
/// `plan_padded_3core_rows`' job and the call site tries it first), so
/// shapes servable single-wave keep their existing plan bit-for-bit.  Among
/// `w ≥ 2` the smallest per-core row count wins; ties keep the fewer-wave
/// plan (fewer group submits).  Returns `None` when no wave count in
/// `2..=max_waves` fits the pad budget — the caller then keeps the legacy
/// exact chunking, straggler and all.
///
/// The per-core score is computed against the chunk the DISPATCHER will
/// actually pick (`largest_int8_chunk_rows`, mirroring
/// `npu::int8_chunk_blob`'s largest-divisor rule), not the planner's slice:
/// a bigger blob can MERGE slice pairs — `MedGemma-4B` 23040 = 9×2560 is
/// dispatched as 5×4608 chunks (waves 3+2, 9216 rows/core instead of the
/// naive 7680) — and only the merged score is honest.  Even so the merged
/// dispatch beats the unpadded straggler there (10240 rows/core).
pub fn plan_padded_multicore_rows(
    rows: usize,
    cols: usize,
    row_bytes: usize,
    blobs: &[Int8BlobShape],
    int8_mode: u32,
    max_single_task_rows: usize,
    max_waves: usize,
) -> Option<usize> {
    if rows == 0 || cols == 0 || row_bytes == 0 || !rows.is_multiple_of(32) {
        return None;
    }
    // (per-core rows, padded rows) — per-core rows is the makespan proxy.
    let mut best: Option<(usize, usize)> = None;
    for waves in 2..=max_waves {
        let Some(lanes) = 3usize.checked_mul(waves) else {
            break;
        };
        let Some(min_slice_rows) = rows
            .checked_add(lanes - 1)
            .and_then(|r| r.checked_div(lanes))
        else {
            break;
        };
        let Some(slice) = blobs
            .iter()
            .filter(|b| {
                let b_rows = b.rows as usize;
                b.mode == int8_mode
                    && b.cols as usize == cols
                    && b.row_bytes as usize == row_bytes
                    && b_rows >= min_slice_rows
                    && b_rows.is_multiple_of(32)
                    && b_rows <= max_single_task_rows
            })
            .min_by_key(|b| b.rows)
        else {
            continue;
        };
        let slice_rows = slice.rows as usize;
        let Some(padded_rows) = slice_rows.checked_mul(lanes) else {
            break;
        };
        let Some(pad_rows) = padded_rows.checked_sub(rows) else {
            continue;
        };
        if pad_rows > rows / 8 {
            continue;
        }
        // Score by the dispatch the padded rows will actually get: the
        // largest chunk blob tiling them, fanned out in waves of 3.
        let Some(chunk_rows) = largest_int8_chunk_rows(
            padded_rows,
            cols,
            row_bytes,
            blobs,
            int8_mode,
            max_single_task_rows,
        ) else {
            continue;
        };
        let n_chunks = padded_rows / chunk_rows;
        let Some(per_core_rows) = n_chunks
            .checked_add(2)
            .and_then(|n| n.checked_div(3))
            .and_then(|w| w.checked_mul(chunk_rows))
        else {
            continue;
        };
        if best.is_none_or(|(score, _)| per_core_rows < score) {
            best = Some((per_core_rows, padded_rows));
        }
    }
    best.map(|(_, padded_rows)| padded_rows)
}

/// Number of times chunk `chunk` of a SEQUENTIAL chunked dispatch is
/// submitted: 2 for chunk 0 of the first sequential dispatch of a boot
/// (`first_of_boot`), 1 otherwise — steady-state per-matvec cost unchanged.
///
/// First-of-boot warm resubmit (board wedge 2026-09-13): the FIRST
/// sequential INT8 submit after boot can report the 0x300 DPU-done pair
/// while its int32 output buffer reads back all zeros — the compute never
/// ran (`docs/npu-session-handoff.md:19`).  Board fingerprint: `ai nxgraph
/// selftest` as the first NPU command of a boot fails with matvec 1
/// all-zero / matvec 2 correct (`max_rel` = 0.616, the exact host-simulated
/// "job 1 zero / job 2 correct" signature), while the identical dispatcher
/// passes when any earlier submit ran (`npu int8-selftest` first → PASS,
/// and every later dispatch in that boot).  All per-boot one-shots fire
/// inside that first dispatch — the clock boost + `vdd_npu` 800→850 mV
/// ramp and PVTPLL select (`npu.rs::ensure_npu_clock_once`; its 2026-07-02
/// note records this exact all-zero signature for a clock raise without
/// the rail), the reset pulse, and the first IOMMU-bypass force — compressed
/// into the ~ms before the first `PC_OP_EN` strobe, whereas mtx512 and the
/// LLM model-load path boost long before their first strobe.  A wedged
/// job still asserts DPU-done, so the only in-band recovery is to submit
/// the SAME job again: the int8 matvec is a pure function of (input,
/// weights) → output and the readback region is fully overwritten per
/// dispatch, so whichever attempt actually computes leaves correct data —
/// board-proven by the selftest's matvec 2.  This is deliberately NOT the
/// removed raw-status-heuristic resubmit (job.rs header): unconditional,
/// once per boot, the proven program sequence, fully completed before the
/// caller proceeds — no stale done bits can leak into a later wait window.
/// Submits to issue for the FIRST dispatch of a boot on the grouped 3-core
/// and multicore chunk-fan-out routes: 2 when `first_of_boot`, else 1.
///
/// The sequential companion below warms only chunk 0; these routes submit
/// the whole matvec in one batch, so the warm pass is the batch itself.
///
/// Why they need it too (board 2026-09-14): the original warm resubmit
/// covered ONLY the sequential loop, and `rknpu_run_llm_int8_matvec` reaches
/// that loop last — the grouped 3-core path returns before it, and the
/// chunk fan-out path sets `chunks_done_multicore` and skips it.  3-core is
/// enabled by default, so the LLM's first matvec of a boot took an
/// unwarmed route and still decoded token 1 from a zeroed output buffer
/// ("`UGCNServer.ugc.noscript()`") after the fix was flashed.  The silent-zero
/// wedge is a property of the FIRST submit after boot, not of any one route.
///
/// Resubmitting is safe here for the same reason as the sequential path: an
/// int8 matvec is a pure function of (input, weights) -> output, and every
/// route fully overwrites the readback region (the grouped slices partition
/// `[0, rows)` exactly; the fan-out chunks tile it exactly), so whichever
/// pass actually computes leaves correct data.
pub fn int8_first_dispatch_submit_count(first_of_boot: bool) -> usize {
    if first_of_boot {
        2
    } else {
        1
    }
}

pub fn int8_sequential_submit_count(chunk: usize, first_of_boot: bool) -> usize {
    if chunk == 0 && first_of_boot {
        2
    } else {
        1
    }
}

/// Largest bundled chunk-blob row count tiling `rows` exactly — the
/// planner-side mirror of `npu::int8_chunk_blob`'s selection rule (same
/// cols/`row_bytes`/mode, 32-aligned, within the single-task ceiling,
/// `rows % chunk == 0`), so `plan_padded_multicore_rows` scores the dispatch
/// the kernel will actually perform.  Kept on `Int8BlobShape` because this
/// module must stay host-mountable without `npu.rs`.
fn largest_int8_chunk_rows(
    rows: usize,
    cols: usize,
    row_bytes: usize,
    blobs: &[Int8BlobShape],
    int8_mode: u32,
    max_single_task_rows: usize,
) -> Option<usize> {
    blobs
        .iter()
        .filter(|b| {
            let b_rows = b.rows as usize;
            b.mode == int8_mode
                && b.cols as usize == cols
                && b.row_bytes as usize == row_bytes
                && b_rows > 0
                && b_rows <= max_single_task_rows
                && b_rows.is_multiple_of(32)
                && rows.is_multiple_of(b_rows)
        })
        .max_by_key(|b| b.rows)
        .map(|b| b.rows as usize)
}

// ---------------------------------------------------------------------------
// Batched (M>1) prefill-GEMM planning (docs/npu/BATCHED_PREFILL_GEMM.md,
// wired 2026-10-06).  Pure planners over the BATCHED blob tier (`batch > 1`
// shapes — the M=1 GEMV table is never consulted here, and every filter
// below pins `batch == m` so a GEMV blob can never serve a batched plan).
// ---------------------------------------------------------------------------

/// Chunk row-count for one batched (batch == `m`) projection of
/// `rows x cols`: the exact single-task blob `(m, rows, cols)` when `rows`
/// fits the 13-bit `DPU_DATA_CUBE_CHANNEL` ceiling, else the largest
/// 32-aligned chunk blob `(m, chunk, cols)` tiling `rows` exactly (the
/// TILED weight layout keeps each 32-aligned row slice contiguous, so chunk
/// `c` reads weight bytes `c*chunk*cols ..` — the same offset rule as the
/// M=1 `int8_chunk_blob`, weight DMA being batch-invariant).  `row_bytes ==
/// cols` for every mode-2 blob (one byte per int8 element).
pub fn plan_int8_batched_chunk_rows(
    m: usize,
    rows: usize,
    cols: usize,
    blobs: &[Int8BlobShape],
    int8_mode: u32,
    max_single_task_rows: usize,
) -> Option<usize> {
    if m <= 1 || rows == 0 || cols == 0 {
        return None;
    }
    let serves = |b_rows: usize| {
        blobs.iter().any(|b| {
            b.mode == int8_mode
                && b.batch as usize == m
                && b.rows as usize == b_rows
                && b.cols as usize == cols
                && b.row_bytes as usize == cols
        })
    };
    if rows <= max_single_task_rows && serves(rows) {
        return Some(rows);
    }
    blobs
        .iter()
        .filter(|b| {
            let b_rows = b.rows as usize;
            b.mode == int8_mode
                && b.batch as usize == m
                && b.cols as usize == cols
                && b.row_bytes as usize == cols
                && b_rows > 0
                && b_rows <= max_single_task_rows
                && b_rows.is_multiple_of(32)
                && rows.is_multiple_of(b_rows)
        })
        .max_by_key(|b| b.rows)
        .map(|b| b.rows as usize)
}

/// The largest batch M serving EVERY one of a layer's projection `shapes`
/// (`(rows, cols)` pairs: fused-QKV, wo, fused gate/up, down) from the
/// batched tier.  Returns `None` when any projection is unservable at any
/// M — the model's prefill then stays on the byte-identical M=1 GEMV loop.
/// The min-across-shapes rule keeps every projection in a tile at the SAME
/// M (a tile mixes no per-projection M values: one activation quantisation
/// pass feeds them all).
pub fn plan_batched_prefill_m(
    shapes: &[(usize, usize)],
    blobs: &[Int8BlobShape],
    int8_mode: u32,
    max_single_task_rows: usize,
) -> Option<usize> {
    let mut m_min: Option<usize> = None;
    for &(rows, cols) in shapes {
        // Max batch serving this shape: scan distinct batch values present
        // in the tier (small: ~14 entries) rather than 1..=2047.
        let mut shape_max: Option<usize> = None;
        for b in blobs {
            let m = b.batch as usize;
            if m <= 1 || shape_max.is_some_and(|cur| m <= cur) {
                continue;
            }
            if plan_int8_batched_chunk_rows(m, rows, cols, blobs, int8_mode, max_single_task_rows)
                .is_some()
            {
                shape_max = Some(m);
            }
        }
        let shape_max = shape_max?;
        m_min = Some(m_min.map_or(shape_max, |cur: usize| cur.min(shape_max)));
    }
    m_min.filter(|&m| m > 1)
}

/// Tile split for `remaining` prefill tokens at batch `m`:
/// `(full m-wide tiles, tail)`.  The tail runs the M=1 GEMV loop — simpler
/// than padding (no dead-token KV rows to mask) and bit-exact by
/// construction (the tail IS the old path).
pub const fn prefill_tile_split(remaining: usize, m: usize) -> (usize, usize) {
    if m == 0 {
        return (0, remaining);
    }
    (remaining / m, remaining % m)
}

// ---------------------------------------------------------------------------
// Stacked dispatch (2026-11-15, MoE experts).  N tasks of ONE geometry, each
// reading its OWN weight buffer, submitted in waves of up to three (one per
// NPU core).  Every task shares the dispatcher's input and output scratch
// buffers at per-task offsets, so the lease, the input copy, the reset and
// the readback happen once per stack instead of once per task.
//
// Used for the routed experts of one MoE layer: the fused gate+up
// projections (all experts read the SAME activation — `shared_input`) and
// the down projections (one activation per expert).
// ---------------------------------------------------------------------------

/// Most tasks one stacked call may carry (`OLMoE` routes 8 experts per layer;
/// the bound keeps the per-call bookkeeping on the stack).
pub const INT8_STACK_MAX_TASKS: usize = 16;

/// Scratch layout of a stacked call.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Int8StackPlan {
    /// Byte distance between consecutive tasks' inputs; 0 = every task
    /// reads the same `cols` input bytes.
    pub input_stride: usize,
    /// Bytes of input scratch the stack reads.
    pub input_bytes: usize,
    /// Total int32 accumulators written (`tasks * rows`); task `i` owns
    /// `[i * rows, (i + 1) * rows)`.
    pub output_rows: usize,
}

/// Lay out a stack of `tasks` matvecs of `rows x cols`.  `None` when the
/// shape is not a single-task mode-2 geometry (`row_bytes == cols`, both
/// dims 32-aligned, `rows` within the single-task ceiling) or the task count
/// is out of range.  Per-task inputs are spaced a 64-byte multiple apart so
/// no two tasks' activations share a cache line.
pub fn plan_int8_stack(
    tasks: usize,
    rows: usize,
    cols: usize,
    row_bytes: usize,
    shared_input: bool,
    max_single_task_rows: usize,
) -> Option<Int8StackPlan> {
    if tasks == 0
        || tasks > INT8_STACK_MAX_TASKS
        || rows == 0
        || rows > max_single_task_rows
        || !rows.is_multiple_of(32)
        || cols == 0
        || !cols.is_multiple_of(32)
        || row_bytes != cols
    {
        return None;
    }
    let (input_stride, input_bytes) = if shared_input {
        (0, cols)
    } else {
        let stride = cols.checked_add(63)? & !63;
        (stride, stride.checked_mul(tasks - 1)?.checked_add(cols)?)
    };
    Some(Int8StackPlan {
        input_stride,
        input_bytes,
        output_rows: tasks.checked_mul(rows)?,
    })
}

/// `(input byte offset, output byte offset)` of task `task` in the shared
/// scratch buffers, or `None` past the end of the stack / on overflow.
pub fn int8_stack_task_offsets(
    plan: &Int8StackPlan,
    task: usize,
    rows: usize,
) -> Option<(u32, u32)> {
    if rows == 0 || task >= plan.output_rows / rows {
        return None;
    }
    let input = u32::try_from(task.checked_mul(plan.input_stride)?).ok()?;
    let output = u32::try_from(task.checked_mul(rows)?.checked_mul(4)?).ok()?;
    Some((input, output))
}

/// Group submits a stack of `tasks` needs: three tasks per wave, one per core.
pub const fn int8_stack_waves(tasks: usize) -> usize {
    tasks.div_ceil(3)
}
