//! LLM load-admission memory budget — pure math, host-tested.
//!
//! Single source of truth for `llm_engine::memory_budget_ok`.  The
//! 2026-10-02 board incident (planner's last 9 MB staging alloc OOM'd with
//! 2 MB free in the 2.81 GiB low heap, tripping the global NPU→CPU latch)
//! traced to three dishonesties in the old estimate:
//!
//!   1. KV caches were priced as f16 (`×2` per element) while the actual
//!      `Workspace` buffers are f32 (`×4`) — a 2× undercount, 84 MB per
//!      model pair at ctx 2048.  (The f16 KV design was reverted on the
//!      board: the f16 dot was compute-bound on the fcvtl barrier, so the
//!      2× f32 bandwidth is free — see `attn_head_kernel`.)
//!   2. Dispatch-row padding was ignored: the estimate priced staged int8
//!      tensors at `align32(rows)`, but the dispatcher pads rows UP to the
//!      bundled blob geometry (`int8_plan::plan_padded_3core_rows` /
//!      `plan_padded_multicore_rows`), which this module now shares.
//!   3. The non-LLM low-heap baseline (VGA pixel store, Mali, DMA bounce,
//!      tokenizers, GC margins) and allocator fragmentation were not
//!      charged at all.
//!
//! Post-2026-10-02 routing facts the estimate relies on:
//!   * KV caches allocate on the high-DRAM `MODEL_HEAP` when it is online
//!     (CPU-only buffers; `highdram::alloc_zeroed_f32_from`).
//!   * The PLANNER slot's classifier is never NPU-staged (CPU `par_sdot`
//!     matvec — `MatvecOffload::planner_slot`), so the parked planner's
//!     staging excludes the vocab×dim classifier.
//!   * NPU DMA staging stays pinned to the low heap (`alloc_coherent`'s
//!     u32-PA rule) — staging is THE low-heap binding term.

use crate::drivers::rknpu::{int8_layout, int8_plan};

/// Model geometry the budget math needs (mirror of the `LlamaConfig`
/// fields; kept as a separate struct so this module stays leaf-pure and
/// host-mountable).
#[derive(Copy, Clone, Debug)]
pub struct ModelGeometry {
    pub dim: usize,
    pub hidden_dim: usize,
    pub layers: usize,
    pub heads: usize,
    pub kv_heads: usize,
    pub vocab_size: usize,
    pub seq_len: usize,
    /// Per-head attention dim (`head_dim`, or 0 = derive as dim/heads).
    pub head_dim: usize,
    /// The layer weights have no NPU form (ternary packs, 2026-12-23): only
    /// the classifier is ever staged.  Without this a 0.9 GB `BitNet` 2B
    /// pack was charged ~2 GB of int8 staging that never happens.
    pub layers_on_cpu: bool,
}

impl ModelGeometry {
    pub fn head_size(&self) -> usize {
        if self.head_dim > 0 {
            self.head_dim
        } else {
            self.dim / self.heads.max(1)
        }
    }

    pub fn kv_dim(&self) -> usize {
        self.head_size() * self.kv_heads
    }
}

/// Non-LLM low-heap baseline charged to every admission: VGA pixel store
/// (mode-fit since 2026-10-02 — 8.3 MB at 1080p, plus the flip-chain back
/// buffer), Mali descriptor/heap, DMA bounce buffers, both tokenizers, and
/// the `MicroPython` GC margin.  Conservative on purpose: this is the number
/// that was invisible to the old estimate while the board was at 100%.
pub const NON_LLM_LOW_BASELINE_BYTES: usize = 120 * 1024 * 1024;

/// Fragmentation multiplier applied to the low-heap need (≈1.15×).  The
/// linked-list allocator is best-fit with coalescing, but multi-hundred-MB
/// staging buffers interleaved with tokenizer/GUI churn strand holes; the
/// 2026-10-02 OOM fired with ~2 MB free against a nominally-fitting plan.
pub const FRAG_SCALE_NUM: u64 = 23;
pub const FRAG_SCALE_DEN: u64 = 20;

/// f32 KV cache bytes for one model (key + value), ctx = `seq_len`.
pub fn kv_cache_bytes(g: &ModelGeometry) -> usize {
    g.layers
        .saturating_mul(g.seq_len)
        .saturating_mul(g.kv_dim())
        .saturating_mul(2)
        .saturating_mul(4)
}

/// f32 per-token workspaces EXCLUDING the KV caches: `x/xb/xb2/q/q_scaled`
/// (dim×6 — `q_scaled` spans `q_dim` = `heads×head_size` ≤ dim for every shipped
/// arch), hb/hb2 (hidden×2), k/v (`kv_dim×2`), att (`heads×seq_len`), logits
/// (vocab).
pub fn workspace_low_bytes(g: &ModelGeometry) -> usize {
    let elems = g
        .dim
        .saturating_mul(6)
        .saturating_add(g.hidden_dim.saturating_mul(2))
        .saturating_add(g.kv_dim().saturating_mul(2))
        .saturating_add(g.heads.saturating_mul(g.seq_len))
        .saturating_add(g.vocab_size);
    elems.saturating_mul(4)
}

/// NPU fp16/int8 activation scratch (`npu_input_fp16`/`npu_output_fp16`
/// sized to max(dim, hidden) / max(dim, hidden, vocab) u16 lanes).
pub fn scratch_bytes(g: &ModelGeometry) -> usize {
    let input = g.dim.max(g.hidden_dim);
    let output = g.dim.max(g.hidden_dim).max(g.vocab_size);
    input.saturating_add(output).saturating_mul(2)
}

/// Dispatch-time row count for a staged shape: the padded plan the
/// dispatcher will actually use (shared planners, so the estimate can no
/// longer drift from the dispatch), or the bare row count when 3-core
/// padding is disabled or no plan fits the pad budget.
fn dispatch_rows(rows: usize, cols: usize, p: &BudgetParams) -> usize {
    if !p.three_core {
        return rows;
    }
    int8_plan::plan_padded_3core_rows(
        rows,
        cols,
        cols,
        p.blobs,
        p.int8_mode,
        p.max_single_task_rows,
    )
    .or_else(|| {
        int8_plan::plan_padded_multicore_rows(
            rows,
            cols,
            cols,
            p.blobs,
            p.int8_mode,
            p.max_single_task_rows,
            int8_plan::INT8_MULTICORE_MAX_WAVES,
        )
    })
    .unwrap_or(rows)
}

/// One staged tensor's low-heap cost: the native TILED int8 buffer
/// (1 byte/weight, 32-row-aligned) plus its per-row f32 scale vector.
fn staged_shape_bytes(rows: usize, cols: usize, p: &BudgetParams) -> usize {
    let r = dispatch_rows(rows, cols, p);
    int8_layout::native_weight_len(r, cols).saturating_add(r.saturating_mul(4))
}

/// Fused QKV staged rows — mirrors the engine's layout choice
/// (`llm_fuse_plan::choose_fused_qkv_plan`).  When the exact
/// per-projection 3-core split is servable (the shipped blob tables,
/// incl. the batch==1 filter that keeps the batched-GEMM tier out), the
/// engine stages the UNPADDED `[q; k; v]` concatenation; the padded
/// 3-core fallback rounds k/v up to q's row count (3·q staged rows —
/// `TinyLlama`'s 58 %-padding case); otherwise the bare concatenation
/// goes to the single-task fused blob.  Pricing this through the
/// generic padded-row planners instead would invent rows no layout
/// has (host-test `staging_estimate_shares_the_padded_row_planners`).
fn qkv_staged_rows(g: &ModelGeometry, p: &BudgetParams) -> usize {
    let dim = g.dim;
    let kv = g.kv_dim();
    let bare = dim.saturating_add(kv.saturating_mul(2));
    if !p.three_core {
        return bare;
    }
    if int8_plan::plan_qkv_exact_3core_slices(
        dim,
        kv,
        kv,
        dim,
        dim,
        p.blobs,
        p.int8_mode,
        p.max_single_task_rows,
    )
    .is_some()
    {
        return bare;
    }
    let padded = dim.saturating_mul(3);
    if int8_plan::plan_3core_slices(
        padded,
        dim,
        dim,
        p.blobs,
        p.int8_mode,
        p.max_single_task_rows,
    )
    .is_some()
    {
        return padded;
    }
    bare
}

/// NPU int8 weight-staging bytes for a model: per layer the fused QKV
/// (`q_dim+2·kv_dim)×dim`, wo dim×dim, fused gate/up (2·hidden)×dim and w2
/// dim×hidden; plus the vocab×dim classifier — but only when this slot's
/// classifier is NPU-staged (the planner's runs on CPU, 2026-10-02).
/// Call with `stages_on_npu == false` (non-board-local builds) → 0.
pub fn staging_estimate_bytes(
    g: &ModelGeometry,
    classifier_on_npu: bool,
    p: &BudgetParams,
) -> usize {
    if !p.stages_on_npu {
        return 0;
    }
    let dim = g.dim;
    let hid = g.hidden_dim;
    let qkv_rows = qkv_staged_rows(g, p);
    let qkv =
        int8_layout::native_weight_len(qkv_rows, dim).saturating_add(qkv_rows.saturating_mul(4));
    let per_layer = qkv
        .saturating_add(staged_shape_bytes(dim, dim, p))
        .saturating_add(staged_shape_bytes(hid.saturating_mul(2), dim, p))
        .saturating_add(staged_shape_bytes(dim, hid, p));
    let mut total = if g.layers_on_cpu {
        0
    } else {
        per_layer.saturating_mul(g.layers)
    };
    if classifier_on_npu {
        total = total.saturating_add(staged_shape_bytes(g.vocab_size, dim, p));
    }
    total
}

/// Whole-model int8 staging above this can never fit the low heap beside
/// anything else; such a model stages partially (2026-12-19, Qwen3-4B).
pub const PARTIAL_STAGING_MODEL_BYTES: u64 = 2 * 1024 * 1024 * 1024 + 512 * 1024 * 1024;

/// Low-heap bytes a partially staged model leaves alone: DMA bounce
/// buffers, the planner's and the coder's needs, console and file-system
/// allocations all come from the same heap.
pub const PARTIAL_STAGING_RESERVE_BYTES: usize = 384 * 1024 * 1024;

/// Contiguous low-heap block that must remain beside a partially staged
/// tensor, so NPU scratch buffers and other large requests still find room.
pub const PARTIAL_STAGING_CONTIG_BYTES: usize = 64 * 1024 * 1024;

/// May a partially staged model put this tensor in the low heap?  The free
/// TOTAL alone is not enough: after a model switch the heap was fragmented,
/// the total passed and the 24 MiB allocation still failed, which set the
/// OOM latch before high DRAM was ever tried (5 Plus board 2026-12-28).
pub fn partial_staging_fits(free_bytes: u64, largest_block: usize, want: usize) -> bool {
    free_bytes >= want.saturating_add(PARTIAL_STAGING_RESERVE_BYTES) as u64
        && largest_block >= want.saturating_add(PARTIAL_STAGING_CONTIG_BYTES)
}

/// Low-heap share that weight staging leaves free while it has a choice:
/// 1/4, which keeps the heap under its 80 % pressure line.
const STAGING_COMFORT_DIV: u64 = 4;

/// Model-heap block that must remain beside the staged weights of a model
/// that would also fit low.  A 32 GiB board has that; the 4 GiB window of an
/// 8 GiB board never does, so its placement stays what it was.
pub const STAGING_HIGH_RESERVE_BYTES: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StagingPlace {
    /// Low heap, reachable by every device.
    Low,
    /// Model heap, reachable by the NPU through its IOMMU.
    High,
}

/// Memory state for one [`staging_places`] decision, in bytes.
#[derive(Clone, Copy, Debug)]
pub struct StagingRoom {
    pub low_total: u64,
    pub low_free: u64,
    pub low_largest: usize,
    /// Largest model-heap block; 0 without a model heap, or for a buffer
    /// that must stay low.
    pub high_largest: u64,
}

/// Where to try to put `want` bytes of NPU weights, in this order; an empty
/// list = nowhere, the tensor runs on the CPU.
///
/// Until 2026-12-29 only a `partial` model (larger than the low heap) could
/// use the model heap.  Every other model filled the low heap without leaving
/// a reserve: a 32 GiB 5 Plus stood at 90 % heap use beside 13 GiB of free
/// model heap, close to the OOM latch that takes ALL matvecs off the NPU.
pub fn staging_places(partial: bool, room: &StagingRoom, want: usize) -> &'static [StagingPlace] {
    use StagingPlace::{High, Low};
    let after = room.low_free.saturating_sub(want as u64);
    let comfortable = after >= room.low_total / STAGING_COMFORT_DIV
        && room.low_largest >= want.saturating_add(PARTIAL_STAGING_CONTIG_BYTES);
    let high = if partial {
        room.high_largest >= want as u64
    } else {
        room.high_largest >= (want as u64).saturating_add(STAGING_HIGH_RESERVE_BYTES)
    };
    let low = !partial || partial_staging_fits(room.low_free, room.low_largest, want);
    match (comfortable, high, low) {
        (true, true, true) => &[Low, High],
        (false, true, true) => &[High, Low],
        (_, true, false) => &[High],
        (_, false, true) => &[Low],
        (_, false, false) => &[],
    }
}

/// True when the whole int8 staging (one byte per weight of every projection
/// and the classifier) cannot fit the low heap.  The one rule for the stager
/// (`LoadedModel::staging_exceeds_low_heap`) and for admission: until
/// 2026-12-27 admission did not know it and refused Qwen3-4B on every board.
pub fn stages_partially(g: &ModelGeometry) -> bool {
    if g.layers_on_cpu {
        return false;
    }
    let q_dim = g.head_size() * g.heads;
    let per_layer = 2 * q_dim * g.dim + 2 * g.kv_dim() * g.dim + 3 * g.dim * g.hidden_dim;
    (g.layers * per_layer + g.vocab_size * g.dim) as u64 > PARTIAL_STAGING_MODEL_BYTES
}

/// Shared budget parameters (heap sizes + dispatcher state) for one
/// admission decision.
pub struct BudgetParams<'a> {
    /// Bundled mode-2 int8 blob shapes (`npu::rknpu2_int8_planner_blob_shapes`).
    pub blobs: &'a [int8_plan::Int8BlobShape],
    pub int8_mode: u32,
    pub max_single_task_rows: usize,
    /// `npu::rknpu2_int8_3core_enabled()` — padding is only staged when on.
    pub three_core: bool,
    /// False on non-`board-local-llm` builds (no real RKNPU DMA staging).
    pub stages_on_npu: bool,
    /// True when the high-DRAM `MODEL_HEAP` is online: packs (≥128 MiB router
    /// threshold) and the explicitly-routed KV caches land HIGH, off the
    /// low heap.  When false, both count against the low heap.
    pub model_heap_online: bool,
    pub low_heap_bytes: usize,
}

/// One model's admission footprint.
pub struct ModelLoad<'a> {
    /// Resident pack bytes (the resident-if-fits window or the full pack).
    pub pack_bytes: usize,
    pub geometry: &'a ModelGeometry,
    /// Whether this slot's classifier (`lm_head`) is NPU-staged.  False for
    /// the planner slot (CPU classifier, 2026-10-02).
    pub classifier_on_npu: bool,
    /// Whether this slot stages its weights for the NPU at all.  False for
    /// the CODER slot (2026-11-29): a second dense 1.5B's int8 staging
    /// (~1.2 GiB) cannot share the 2.81 GiB low heap with the primary's and
    /// the planner's, so that slot runs every matvec on the CPU kernels and
    /// costs the low heap only its workspaces and scratch.
    pub npu_staged: bool,
}

impl BudgetParams<'_> {
    /// `opportunistic`: a partially staged model is charged the reserve it
    /// must leave free instead of its whole staging, because it takes only
    /// what is free above that reserve.
    fn model_low_bytes(&self, m: &ModelLoad, opportunistic: bool) -> usize {
        let staging = if !m.npu_staged || !self.stages_on_npu {
            0
        } else if opportunistic && stages_partially(m.geometry) {
            PARTIAL_STAGING_RESERVE_BYTES
        } else {
            staging_estimate_bytes(m.geometry, m.classifier_on_npu, self)
        };
        let mut need = workspace_low_bytes(m.geometry)
            .saturating_add(scratch_bytes(m.geometry))
            .saturating_add(staging);
        if !self.model_heap_online {
            // No high heap: packs and KV caches land low too.
            need = need
                .saturating_add(m.pack_bytes)
                .saturating_add(kv_cache_bytes(m.geometry));
        }
        need
    }
}

/// Low-heap bytes the loading model plus every parked one (planner slot,
/// coder slot) will actually hold at once (pre-fragmentation).
pub fn low_heap_need_bytes(p: &BudgetParams, current: &ModelLoad, parked: &[&ModelLoad]) -> usize {
    // A PARKED partial model has already filled the low heap down to its
    // reserve.  A CPU-only load lives in that reserve; one that stages for
    // the NPU would hit the hard OOM latch, so it sees the full charge.
    let parked_opportunistic = !current.npu_staged;
    let mut need = NON_LLM_LOW_BASELINE_BYTES.saturating_add(p.model_low_bytes(current, true));
    for m in parked {
        need = need.saturating_add(p.model_low_bytes(m, parked_opportunistic));
    }
    need
}

/// The low-heap binding constraint (the one that fired on the board
/// 2026-08-28 and again 2026-10-02): need × ≈1.15 fragmentation must fit in
/// 7/8 of the low heap, leaving the OS its working set.
pub fn low_heap_fits(p: &BudgetParams, current: &ModelLoad, parked: &[&ModelLoad]) -> bool {
    let (need, limit) = low_heap_demand(p, current, parked);
    need <= limit
}

/// `(scaled need, limit)` of the low-heap rule.
fn low_heap_demand(p: &BudgetParams, current: &ModelLoad, parked: &[&ModelLoad]) -> (u64, u64) {
    let need = low_heap_need_bytes(p, current, parked) as u64;
    (
        need.saturating_mul(FRAG_SCALE_NUM) / FRAG_SCALE_DEN,
        (p.low_heap_bytes as u64) * 7 / 8,
    )
}

/// Why a load was not admitted, with the numbers the operator needs.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// True: the low (DMA) heap; false: the configured `llm budget`.
    pub low_heap: bool,
    pub need: u64,
    pub limit: u64,
}

/// Both admission rules; `None` = the load may go ahead.
pub fn admission_refusal(
    p: &BudgetParams,
    current: &ModelLoad,
    parked: &[&ModelLoad],
    budget_bytes: u64,
) -> Option<Refusal> {
    let total = total_estimate_bytes(p, current, parked);
    if total > budget_bytes {
        return Some(Refusal {
            low_heap: false,
            need: total,
            limit: budget_bytes,
        });
    }
    let (need, limit) = low_heap_demand(p, current, parked);
    (need > limit).then_some(Refusal {
        low_heap: true,
        need,
        limit,
    })
}

/// Whole-system estimate (all heaps) for the operator-configured
/// `llm_runtime::memory_budget_bytes` cap: pack + full workspace (incl.
/// f32 KV) + scratch + staging, for the loading model and the parked ones.
/// The staging of a partially staged model is left out: it uses memory that
/// is free anyway and stops (CPU matvecs) when there is none.
pub fn total_estimate_bytes(p: &BudgetParams, current: &ModelLoad, parked: &[&ModelLoad]) -> u64 {
    let one = |m: &ModelLoad| -> u64 {
        (m.pack_bytes as u64)
            .saturating_add(workspace_low_bytes(m.geometry) as u64)
            .saturating_add(kv_cache_bytes(m.geometry) as u64)
            .saturating_add(scratch_bytes(m.geometry) as u64)
            .saturating_add(if m.npu_staged && !stages_partially(m.geometry) {
                staging_estimate_bytes(m.geometry, m.classifier_on_npu, p) as u64
            } else {
                0
            })
    };
    let mut total = one(current);
    for m in parked {
        total = total.saturating_add(one(m));
    }
    total
}
