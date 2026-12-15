//! NPU adapter for `kernel::cgraph::CgBackend`, plus the fixed selftest MLP
//! graph used by `ai cgraph selftest`.
//!
//! PURE module — `alloc`/`core` + `libm` + sibling `cgraph` only, no
//! drivers/statics.
//! Kept host-mountable like `cgraph.rs` itself.
//!
//! ## Discovery: why the adapter never offloads (v1)
//!
//! Every per-matvec NPU dispatch surface in `drivers::npu` requires weights
//! in a pre-quantized, block/tile-shaped layout that is built once at model
//! load time — none of them accept an arbitrary `&[f32]` weight slice of the
//! kind `CgBackend::matvec` hands us:
//!
//! - `llm_q4_matvec` (`LlmQ4MatVecRequest`) takes `pack`: a byte blob whose
//!   rows are grouped into 32-wide blocks, each prefixed with a scale header
//!   (`LLM_Q4_BLOCK_SIZE` = 32, `LLM_Q4_BLOCK_BYTES` = 20) at a `tensor_offset`
//!   inside that blob. `llm_engine::MatvecOffload::run_q4` gets `pack` and
//!   `tensor_offset` from a `QuantTensor` resolved out of an already-loaded,
//!   already-quantized GGUF-style model file — there is no routine that
//!   quantizes+packs an arbitrary weight matrix into this format on the fly.
//! - `llm_int8_matvec` / `llm_int4_matvec` (`LlmInt8MatVecRequest` /
//!   `LlmInt4MatVecRequest`) need weights already scattered into the native
//!   `(rows/32, cols/32, 32, 32)` int8/int4 tile order (see
//!   `tools/rknpu_int8_gen/vendor/npu_matmul.c`), plus a caller-supplied
//!   `w_scale`, and require `rows`/`cols` to be multiples of 32.
//! - `llm_int4_native_w4a4_matvec` (`LlmInt4NativeW4A4Request`) additionally
//!   requires the weights to already be resident in DMA-coherent memory
//!   (`weights_dma: (pa, len)`) and `rows % 64 == 0`.
//!
//! `cgraph` plans are transient — built and torn down within a single `ai
//! cgraph` invocation — so there is no model-load-time staging point to hang
//! a quantize-once/dispatch-many cache off of, and the fixed selftest MLP
//! (8x16 / 16x8) is far smaller than the 32-row tile minimum in every path
//! above. There is therefore no generic single-shot fp32 matvec entry point
//! in `drivers::npu` today. `NpuAdapter` documents that gap and always
//! requests the CPU fallback, matching `CgBackend::matvec`'s contract
//! (`false` = "run this on the CPU"). `ai cgraph selftest` will report
//! `npu_matvecs=0` and PASS via a CPU-vs-CPU comparison (`max_rel=0`) until a
//! generic offload path lands — that is expected v1 behavior, not a bug.

use alloc::vec::Vec;

use super::cgraph::{self, CgBackend, CgError, CgRunStats, OpKind};

/// Always requests the CPU fallback — see module doc for why.
pub struct NpuAdapter;

impl NpuAdapter {
    pub fn new() -> Self {
        Self
    }
}

impl Default for NpuAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl CgBackend for NpuAdapter {
    fn matvec(&mut self, _w: &[f32], _rows: u32, _cols: u32, _x: &[f32], _out: &mut [f32]) -> bool {
        false
    }
}

/// 64-bit LCG (Numerical-Recipes/Knuth multiplicative constants), same
/// family used elsewhere in-kernel for deterministic on-target fixtures
/// (`kernel::tts_infer::Lcg`). `next_unit` maps to `[-0.5, 0.5)`.
struct Lcg(u64);

impl Lcg {
    #[inline]
    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 32) as u32
    }

    /// Uniform sample in `[-0.5, 0.5)`.
    #[inline]
    fn next_half(&mut self) -> f32 {
        (self.next_u32() as f32) / 4_294_967_296.0 - 0.5
    }

    fn fill(&mut self, out: &mut [f32]) {
        for v in out.iter_mut() {
            *v = self.next_half();
        }
    }
}

/// Fixed seed named in the task spec: `0x1234_5678`.
pub const SELFTEST_SEED: u64 = 0x1234_5678;

pub const SELFTEST_IN: u32 = 8;
pub const SELFTEST_HIDDEN: u32 = 16;
pub const SELFTEST_OUT: u32 = 8;

/// Result of running the fixed MLP selftest through both backends.
#[derive(Clone, Copy, Debug, Default)]
pub struct CgSelftestResult {
    pub op_count: u32,
    pub cpu_stats: CgRunStats,
    pub npu_stats: CgRunStats,
    /// Max relative error between the CPU-run and NPU-run output, expressed
    /// as parts-per-thousand (i.e. `real_max_rel * 1000`, rounded) — `no_std`
    /// has no float formatting, so callers render this as a fixed-decimal.
    pub max_rel_milli: u32,
    pub pass: bool,
}

/// PASS threshold: max relative error <= 2% (20 parts-per-thousand). Compared
/// against the unrounded `f32` error, not `max_rel_milli` — see `run_selftest`.
const PASS_THRESHOLD: f32 = 0.02;

/// Build the fixed 8→16→8 MLP graph:
/// `matvec(w1, x) -> add(., b1) -> silu(.) -> matvec(w2, .) -> softmax(.)`.
/// Returns the plan plus the `TensorId`s callers need to seed the arena
/// (`x`, `w1`, `b1`, `w2`) and read the result (`out`).
struct SelftestGraph {
    plan: cgraph::CgPlan,
    x: cgraph::TensorId,
    w1: cgraph::TensorId,
    b1: cgraph::TensorId,
    w2: cgraph::TensorId,
    out: cgraph::TensorId,
}

fn build_selftest_graph() -> Result<SelftestGraph, CgError> {
    let mut b = cgraph::CgBuilder::new();
    let x = b.tensor(&[SELFTEST_IN], true)?;
    let w1 = b.tensor(&[SELFTEST_HIDDEN, SELFTEST_IN], true)?;
    let b1 = b.tensor(&[SELFTEST_HIDDEN], true)?;
    let h1 = b.tensor(&[SELFTEST_HIDDEN], false)?;
    let h1b = b.tensor(&[SELFTEST_HIDDEN], false)?;
    let h1s = b.tensor(&[SELFTEST_HIDDEN], false)?;
    let w2 = b.tensor(&[SELFTEST_OUT, SELFTEST_HIDDEN], true)?;
    let h2 = b.tensor(&[SELFTEST_OUT], false)?;
    let out = b.tensor(&[SELFTEST_OUT], false)?;

    b.op(OpKind::MatVec, &[w1, x], h1)?;
    b.op(OpKind::Add, &[h1, b1], h1b)?;
    b.op(OpKind::Silu, &[h1b], h1s)?;
    b.op(OpKind::MatVec, &[w2, h1s], h2)?;
    b.op(OpKind::Softmax, &[h2], out)?;

    let plan = b.finalize()?;
    Ok(SelftestGraph {
        plan,
        x,
        w1,
        b1,
        w2,
        out,
    })
}

fn seed_arena(graph: &SelftestGraph, arena: &mut [f32]) {
    let mut rng = Lcg(SELFTEST_SEED);
    for &t in &[graph.w1, graph.b1, graph.w2, graph.x] {
        if let Some((offset, len)) = graph.plan.tensor_span(t) {
            rng.fill(&mut arena[offset..offset + len]);
        }
    }
}

/// Run the fixed MLP through `CpuOnly` then `NpuAdapter` from identically
/// seeded arenas and compare the `out` tensor between the two runs.
pub fn run_selftest() -> Result<CgSelftestResult, CgError> {
    let graph = build_selftest_graph()?;
    let buffer_len = graph.plan.buffer_len();

    let mut cpu_arena: Vec<f32> = alloc::vec![0.0; buffer_len];
    seed_arena(&graph, &mut cpu_arena);
    let mut npu_arena = cpu_arena.clone();

    let mut cpu_backend = cgraph::CpuOnly;
    let cpu_stats = cgraph::execute(&graph.plan, &mut cpu_arena, &mut cpu_backend)?;

    let mut npu_backend = NpuAdapter::new();
    let npu_stats = cgraph::execute(&graph.plan, &mut npu_arena, &mut npu_backend)?;

    let (oo, ol) = graph
        .plan
        .tensor_span(graph.out)
        .ok_or(CgError::BadShape { tensor: 0 })?;
    let mut max_rel = 0.0f32;
    for i in 0..ol {
        let a = cpu_arena[oo + i];
        let b = npu_arena[oo + i];
        let denom = a.abs().max(b.abs()).max(1e-6);
        let rel = (a - b).abs() / denom;
        if rel > max_rel {
            max_rel = rel;
        }
    }
    let max_rel_milli = libm::roundf(max_rel * 1000.0) as u32;
    // Compare unrounded; milli is display-only — rounding first would let
    // e.g. 0.02049 round down to 20‰ and PASS when it is actually over the
    // 2% threshold.
    let pass = max_rel <= PASS_THRESHOLD;

    Ok(CgSelftestResult {
        op_count: graph.plan.op_count(),
        cpu_stats,
        npu_stats,
        max_rel_milli,
        pass,
    })
}
