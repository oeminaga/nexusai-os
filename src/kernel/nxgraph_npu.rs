//! NPU backend for the `NXGraph` runtime (`kernel::nxgraph::NxBackend`) —
//! INT8 (mode 2) weight staging + matvec dispatch through the board-proven
//! LLM path, plus the `ai nxgraph selftest` fixture runner.
//!
//! NOT pure (touches `drivers::npu` + `drivers::rknpu::mem`); kept
//! soc-agnostic in structure — no `soc-rk3588` cfg gates here because none
//! are needed: `NpuBackend::auto_select` only commits to an RKNPU2 silicon
//! variant under `soc-rk3588` (see the 2026-07-04 probe note in
//! `npu::NpuBackend::auto_select`), and every dispatch failure falls back
//! to CPU per matvec.  This is exactly how the LLM call sites are wired.
//!
//! ## Staging (once per weight, never per matvec)
//!
//! `NXGraph` kind-1 weights arrive ALREADY int8 per-row quantized from the
//! host compiler (`docs/npu/nxgraph.md`), so staging is a pure layout
//! transform: allocate a persistent DMA-coherent buffer from the rknpu
//! mem layer (low-DRAM `BOOT_ALLOCATOR`, 32-bit PA — NEVER the high-DRAM
//! model heap, 2026-07-04 allocator free-list corruption incident), then
//! scatter each row into the native `(rows/32, cols/32, 32, 32)` tile
//! order via the SHARED `rknpu::int8_layout` helper (the same index the
//! LLM engine's Q4 packer scatters through).  One `sync_to_device()`
//! publishes the buffer; every matvec then hands the dispatcher the PA
//! via `LlmInt8MatVecRequest::weights_dma`, skipping the per-call alloc +
//! memcpy — the LLM hot-path win (`Int8WeightEntry` in `llm_engine.rs`).
//! Staged entries are keyed by the model's weight-data pointer, which is
//! stable for the lifetime of the owning `NxModel` (the executor never
//! reallocates decoded weights), so each weight is staged exactly once
//! even when `Conv2D` offers it once per output spatial position.
//!
//! ## Per-call path (mirrors `MatvecOffload::run_int8`)
//!
//! Quantize the UNPADDED activation with `npu::int8_quant::
//! quantize_symmetric_int8` (what `int8_pack::pack_input_int8` calls),
//! zero-pad the quantized vector to the padded `cols`, dispatch one
//! mode-2 job, then dequantize the int32 accumulators as
//! `acc[r] * a_scale * scales[r]` for `r < orig_rows` — padded rows are
//! never written (`NxBackend` contract).  Geometry gates mirror
//! `run_int8`'s hard requirements (32-multiple tiles,
//! `RKNPU2_SINGLE_TASK_MAX_ROWS` = 8192 — the 13-bit `DPU_DATA_CUBE_CHANNEL`
//! ceiling, incident 2026-07-04) but deliberately NOT the LLM's
//! `MIN_NPU_MATVEC_ROWS` (64) throughput heuristic: `NXGraph` targets
//! tiny/small models (`mlp_tiny` is 32×32) where the offload correctness
//! proof, not tok/s, is the point.  Any miss (blob lookup, alloc,
//! submit) returns false → the executor's CPU fallback runs the
//! reference dequant matvec.
//!
//! ## QEMU / Stub behavior (why emulation lives HERE)
//!
//! `NpuBackend::llm_int8_matvec` returns `Err` for the Stub backend —
//! unlike the Q4 path, which has a Stub software emulation
//! (`emulate_llm_q4_matvec` → `LlmOffloadMode::Emulated`) — because the
//! LLM prefers CPU SDOT over an emulated int8 round-trip
//! (`is_hardware_accelerated`).  Adding a Stub arm to the shared int8
//! dispatcher would silently change LLM decode behavior on QEMU, so the
//! emulation lives in THIS backend instead: when the global backend is
//! not hardware-accelerated, the same quantize → tiled-weight →
//! int32-accumulate → dequantize chain is executed in software, reading
//! the STAGED TILED DMA buffer through `int8_layout::tile_index` exactly
//! the way the DPU would.  That exercises the real staging layout on
//! QEMU (a wrong scatter fails the selftest) and counts as an offload
//! with `LlmOffloadMode::Emulated` — the pattern the task contract and
//! the `llm selftest` reporting established.

use alloc::vec::Vec;

use super::int8_gemm;
use super::int8_sym_quant;
use super::nxgraph::{self, NxBackend};
use crate::drivers::npu;
use crate::drivers::rknpu::{int8_layout, mem};

/// One kind-1 weight staged into the native tiled layout in DMA-coherent
/// memory.  Mirrors the relevant slice of `llm_engine::Int8WeightEntry`.
struct StagedWeight {
    /// `w.as_ptr()` of the model's padded int8 data — the staging key
    /// (stable for the model's lifetime; see module doc).
    key: usize,
    /// Native tiled `(rows/32, cols/32, 32, 32)` weights,
    /// `sync_to_device()`'d once at staging time.  Freed on drop — the
    /// `NXGraph` backend is CLI-scoped, so buffers need NOT outlive it
    /// (unlike the LLM's process-lifetime cache).
    dma: mem::DmaBuffer,
    rows: usize, // padded to a 32 multiple by the compiler contract
    cols: usize,
}

/// `NxBackend` implementation that offloads kind-1 matvecs to the RKNPU2
/// INT8 (mode 2) matvec path.  Construct empty; staging is lazy per
/// weight on first use.
pub struct NxNpuBackend {
    staged: Vec<StagedWeight>,
    /// Quantized activation scratch, padded to `cols` (zero tail).
    xq: Vec<i8>,
    /// int32 accumulator scratch, `rows` entries.
    acc: Vec<i32>,
    npu_matvecs: u32,
    /// Offers this backend declined (geometry gate, staging/dispatch
    /// failure) — the executor ran those matvecs on CPU.
    cpu_matvecs: u32,
    last_mode: npu::LlmOffloadMode,
    /// Token rows served by the CPU int8 twin (`gemm_int8`, M > 1).
    gemm_rows: u32,
    /// Batched scratch: quantized activations `m × cols` (zero pad tail)
    /// and one activation scale per token row.
    gq: Vec<i8>,
    ga: Vec<f32>,
}

impl NxNpuBackend {
    pub fn new() -> Self {
        Self {
            staged: Vec::new(),
            xq: Vec::new(),
            acc: Vec::new(),
            npu_matvecs: 0,
            cpu_matvecs: 0,
            last_mode: npu::LlmOffloadMode::Unavailable,
            gemm_rows: 0,
            gq: Vec::new(),
            ga: Vec::new(),
        }
    }

    /// Token rows served by the batched CPU int8 path (M > 1 matmuls).
    pub fn gemm_rows(&self) -> u32 {
        self.gemm_rows
    }

    /// Stage one kind-1 weight ONCE (keyed by data pointer) into the native
    /// tiled layout in DMA-coherent memory; returns its index in `staged`.
    /// The geometry is part of the match so a pointer reuse across models
    /// (backend outliving the `NxModel` that allocated the weight) can never
    /// serve a stale entry with the wrong tile geometry.  `None` on heap
    /// pressure.  Caller guarantees `rows`/`cols` are non-zero 32-multiples
    /// and `w.len() >= rows * cols`.
    fn stage(&mut self, w: &[i8], rows: usize, cols: usize) -> Option<usize> {
        let key = w.as_ptr() as usize;
        if let Some(i) = self
            .staged
            .iter()
            .position(|s| s.key == key && s.rows == rows && s.cols == cols)
        {
            return Some(i);
        }
        let native_len = int8_layout::native_weight_len(rows, cols);
        let dma = mem::alloc_coherent(native_len)?;
        // SAFETY: `dma` backs `native_len` freshly allocated,
        // page-aligned bytes (alloc_coherent rounds UP, so the
        // region is within the allocation); we write it exactly
        // once before the only sync_to_device.
        let data: &mut [i8] =
            unsafe { core::slice::from_raw_parts_mut(dma.va().cast::<i8>(), native_len) };
        data.fill(0);
        for r in 0..rows {
            int8_layout::scatter_row_native(&w[r * cols..(r + 1) * cols], r, cols, data);
        }
        // Publish the packed weights to the point of coherency
        // once; they stay immutable for the backend's lifetime.
        dma.sync_to_device();
        self.staged.push(StagedWeight {
            key,
            dma,
            rows,
            cols,
        });
        Some(self.staged.len() - 1)
    }

    /// (`npu_matvecs`, `cpu_matvecs`) counters for CLI reporting.
    pub fn matvec_counts(&self) -> (u32, u32) {
        (self.npu_matvecs, self.cpu_matvecs)
    }

    pub fn last_mode(&self) -> npu::LlmOffloadMode {
        self.last_mode
    }
}

impl Default for NxNpuBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl NxBackend for NxNpuBackend {
    fn matvec_int8(
        &mut self,
        w: &[i8],
        scales: &[f32],
        rows: u32,
        cols: u32,
        orig_rows: u32,
        k_orig: u32,
        x: &[f32],
        out: &mut [f32],
    ) -> bool {
        let (rows, cols, orig_rows, k_orig) = (
            rows as usize,
            cols as usize,
            orig_rows as usize,
            k_orig as usize,
        );
        // Geometry gates — `run_int8`'s hard requirements, minus the LLM's
        // MIN_NPU_MATVEC_ROWS perf heuristic (see module doc).
        if rows == 0
            || cols == 0
            || rows % 32 != 0
            || cols % 32 != 0
            || rows > npu::RKNPU2_SINGLE_TASK_MAX_ROWS
            || orig_rows > rows
            || orig_rows > out.len()
            || k_orig > cols
            || x.len() != k_orig
            || w.len() < rows * cols
            || scales.len() < rows
        {
            self.cpu_matvecs += 1;
            return false;
        }

        // 1. Stage this weight ONCE into the native tiled layout (see
        //    `stage`).
        let Some(idx) = self.stage(w, rows, cols) else {
            // Heap pressure — CPU fallback for this matvec (the
            // LLM latches staging off entirely; NXGraph models are
            // tiny, so a per-call miss is the right granularity).
            self.cpu_matvecs += 1;
            return false;
        };

        // 2. Per-call activation quant of the UNPADDED x; the pad tail of
        //    the PADDED-K input must be zero (zeros never perturb the
        //    scale, and the DPU still multiplies them).  The tail is
        //    re-zeroed every call — scratch is reused across calls with
        //    different k_orig, and stale quant codes in the pad region
        //    would corrupt the int32 accumulators.
        self.xq.clear();
        self.xq.resize(cols, 0);
        let a_scale = npu::int8_quant::quantize_symmetric_int8(x, &mut self.xq[..k_orig]);
        self.xq[k_orig..].fill(0);
        self.acc.clear();
        self.acc.resize(rows, 0);

        // 3. Dispatch: real RKNPU2 silicon goes through the same entry
        //    the LLM uses (pre-staged `weights_dma`); the QEMU/Stub
        //    backend runs the software emulation of the identical data
        //    path (see module doc for why this is not a Stub arm in the
        //    shared dispatcher).
        let mode = if npu::with_global_backend(|b| b.is_hardware_accelerated()) {
            let staged = &self.staged[idx];
            let mut req = npu::LlmInt8MatVecRequest {
                // STAGED: PA of the persistent DMA buffer (same TILED
                // layout `weights_int8` would carry, sync'd at staging
                // time) — the dispatcher skips the per-call weight copy.
                weights_int8: &[],
                weights_dma: Some((staged.dma.iova(), staged.dma.len())),
                w_scale: 1.0, // per-row scales are applied at dequant below
                input_int8: &self.xq[..cols],
                a_scale,
                rows: staged.rows,
                cols,
                row_bytes: cols,
                output_int32: &mut self.acc[..staged.rows],
                core_slices: None,
            };
            if let Ok(mode) = npu::with_global_backend(|b| b.llm_int8_matvec(&mut req)) {
                mode
            } else {
                // Blob miss / submit failure — CPU fallback; the
                // staged entry stays valid for the next offer.
                self.last_mode = npu::LlmOffloadMode::Unavailable;
                self.cpu_matvecs += 1;
                return false;
            }
        } else {
            // Software emulation of the mode-2 engine: read the STAGED
            // TILED buffer through the same tile index the DPU's weight
            // fetch uses, int8×int8→int32 accumulate over the padded K
            // (the activation pad tail is zeroed above, so the padded
            // columns contribute nothing — bit-identical to the hardware
            // contract and to what the CPU fallback computes in f32).
            let staged = &self.staged[idx];
            let native_len = int8_layout::native_weight_len(staged.rows, staged.cols);
            // SAFETY: `staged.dma` outlives this call and covers
            // `native_len` bytes; read-only access, mailbox-serialised
            // CLI context — no concurrent mutation.
            let tiled: &[i8] =
                unsafe { core::slice::from_raw_parts(staged.dma.va() as *const i8, native_len) };
            for r in 0..staged.rows {
                let mut acc = 0i32;
                for c in 0..staged.cols {
                    acc += i32::from(tiled[int8_layout::tile_index(r, c, staged.cols)])
                        * i32::from(self.xq[c]);
                }
                self.acc[r] = acc;
            }
            npu::LlmOffloadMode::Emulated
        };

        // 4. Dequantize the REAL rows only: out[r] = acc[r] * a_scale *
        //    scales[r], r < orig_rows — padded rows are never written.
        self.last_mode = mode;
        self.npu_matvecs += 1;
        npu::int8_quant::dequant_int32_slice(
            &self.acc[..orig_rows],
            a_scale,
            &scales[..orig_rows],
            &mut out[..orig_rows],
        );
        true
    }

    /// Token-batched matmul (M > 1, 2026-11-15 real-ViT support).
    ///
    /// NEVER dispatched to the NPU: the M > 1 GEMM blob is a board-proven
    /// dead end without a vendor capture (`docs/npu/BATCHED_PREFILL_GEMM.md`,
    /// 2026-10-07), and M single-row submits per matmul (197 for a ViT-B,
    /// 257 for a ViT-g/14 tile) would spend the frame on submit overhead.
    /// Instead it runs the CPU twin of the NPU arithmetic, `int8_gemm.rs`,
    /// over the SAME staged native-tiled weights with the SAME activation
    /// quantiser and dequant order — per token the result is the NPU M=1
    /// result, so a run stays in ONE numeric family whether a row went to
    /// the NPU (patch-embedding positions) or here.
    ///
    /// Always serves (returns `true`): if the weight cannot be tiled or
    /// staged (non-32-multiple geometry, heap pressure) it still computes
    /// the int8 family through the row-major scalar reference, never the
    /// float fallback.
    fn gemm_int8(
        &mut self,
        w: &[i8],
        scales: &[f32],
        rows: u32,
        cols: u32,
        orig_rows: u32,
        k_orig: u32,
        m: u32,
        x: &[f32],
        out: &mut [f32],
    ) -> bool {
        let (rows_u, cols_u, n, k, m_u) = (
            rows as usize,
            cols as usize,
            orig_rows as usize,
            k_orig as usize,
            m as usize,
        );
        self.gemm_rows = self.gemm_rows.saturating_add(m);
        let tileable = rows_u != 0
            && cols_u != 0
            && rows_u % 32 == 0
            && cols_u % 32 == 0
            && n <= rows_u
            && k <= cols_u
            && w.len() >= rows_u * cols_u
            && scales.len() >= rows_u
            && x.len() == m_u * k
            && out.len() >= m_u * n;
        let staged_idx = if tileable {
            self.stage(w, rows_u, cols_u)
        } else {
            None
        };
        let Some(idx) = staged_idx else {
            nxgraph::gemm_int8_rowmajor(
                w,
                scales,
                cols,
                orig_rows,
                k_orig,
                m,
                x,
                &mut self.xq,
                out,
            );
            return true;
        };

        // Quantize every token row on its own scale into the padded-K
        // layout the kernels read (pad tail zero, as on the NPU path).
        self.gq.clear();
        self.gq.resize(m_u * cols_u, 0);
        self.ga.clear();
        self.ga.resize(m_u, 1.0);
        for t in 0..m_u {
            self.ga[t] = npu::int8_quant::quantize_symmetric_int8(
                &x[t * k..(t + 1) * k],
                &mut self.gq[t * cols_u..t * cols_u + k],
            );
        }

        let staged = &self.staged[idx];
        let native_len = int8_layout::native_weight_len(rows_u, cols_u);
        // SAFETY: `staged.dma` outlives this call and covers `native_len`
        // bytes; read-only access, CLI context — no concurrent mutation.
        let tiled: &[i8] =
            unsafe { core::slice::from_raw_parts(staged.dma.va() as *const i8, native_len) };
        let sdot = crate::kernel::cpufeatures::has_dotprod();
        let mut t0 = 0usize;
        while t0 < m_u {
            let mc = (m_u - t0).min(int8_gemm::MAX_M);
            let shape = int8_gemm::GemmShape {
                rows_total: rows_u,
                cols: cols_u,
                row_start: 0,
                row_count: n,
                m: mc,
                out_stride: n,
                out_col0: 0,
            };
            let q = &self.gq[t0 * cols_u..(t0 + mc) * cols_u];
            let a = &self.ga[t0..t0 + mc];
            let o = &mut out[t0 * n..(t0 + mc) * n];
            let ok = if sdot {
                // SAFETY: FEAT_DotProd confirmed at runtime just above.
                unsafe { int8_gemm::gemm_native_sdot(tiled, &shape, q, a, scales, o) }
            } else {
                int8_gemm::gemm_native_scalar(tiled, &shape, q, a, scales, o)
            };
            if !ok {
                // Shape refused by the kernel's own gate — same family via
                // the row-major reference for this chunk.
                nxgraph::gemm_int8_rowmajor(
                    w,
                    scales,
                    cols,
                    orig_rows,
                    k_orig,
                    mc as u32,
                    &x[t0 * k..(t0 + mc) * k],
                    &mut self.xq,
                    o,
                );
            }
            t0 += mc;
        }
        true
    }
}

// ── `ai nxgraph` fixtures ───────────────────────────────────────────────────

/// Baked-in selftest model: byte-identical copy of
/// `tests/fixtures/nxgraph/mlp_tiny/mlp_tiny.nxgraph` (16→32→8 MLP, one
/// unique 32×32 mode-2 geometry — servable by the bundled
/// `32x32x32_m2.rknnblob` on silicon).  Baked into the image so the
/// on-device selftest needs no filesystem staging — same spirit as the
/// rknpu blob registry (`build.rs` scanning `assets/rknpu_matvec/`): a
/// ~3 KB fixed diagnostic payload that lets any boot prove the full
/// stage → dispatch → dequant chain.  The input fixture is the
/// compiler-emitted `input.f32le` (deterministic, the same vector the
/// host-side fidelity tests pin against `expected.f32le`).
const SELFTEST_MODEL: &[u8] = include_bytes!("../../assets/nxgraph/mlp_tiny.nxgraph");
const SELFTEST_INPUT: &[u8] = include_bytes!("../../assets/nxgraph/mlp_tiny_input.f32le");

/// PASS gate — the compiler self-check's metric, NOT an elementwise
/// relative error: `max|cpu-npu| <= ABS_FLOOR + PASS_THRESHOLD *
/// max|cpu_out|` (global relative error + absolute floor, the 2e-2 from
/// `tools/onnx_to_nxgraph.py::MAX_REL_ERR`).  An elementwise 2% gate is
/// unsatisfiable for W8A8 — quantization error does not shrink with
/// near-zero output elements (measured Phase 2: even the compiler's own
/// int8-emulated output violates an elementwise gate on these fixtures;
/// see `assert_golden` in the nxgraph host tests).  `cgraph_npu`'s
/// elementwise `PASS_THRESHOLD` only worked because it compares CPU-vs-CPU
/// (`max_rel` = 0); here the NPU side adds real activation quantization.
const PASS_THRESHOLD: f32 = 0.02;
const ABS_FLOOR: f32 = 1e-3;

/// Result of running the embedded `mlp_tiny` through both backends.
#[derive(Clone, Copy, Debug)]
pub struct NxSelftestResult {
    pub op_count: u32,
    pub weight_count: u32,
    pub npu_matvecs: u32,
    pub cpu_matvecs: u32,
    /// Global relative error `max|cpu-npu| / max|cpu_out|` as
    /// parts-per-thousand (rounded) — display only; the pass decision
    /// compares the unrounded f32 values against the gated tolerance.
    pub max_rel_milli: u32,
    pub mode: npu::LlmOffloadMode,
    pub pass: bool,
}

/// Run the embedded `mlp_tiny` through `nxgraph::CpuBackend` and
/// `NxNpuBackend` on the same embedded input and compare outputs.
/// Two model instances: `NxModel::run` mutates its internal arena, and
/// both output slices must be live for the comparison.
pub fn run_selftest() -> Result<NxSelftestResult, nxgraph::NxError> {
    let input: Vec<f32> = SELFTEST_INPUT
        .chunks_exact(4)
        .map(|s| f32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .collect();
    let mut cpu_model = nxgraph::NxModel::parse(SELFTEST_MODEL)?;
    let mut npu_model = nxgraph::NxModel::parse(SELFTEST_MODEL)?;
    if input.len() != cpu_model.input_numel() {
        return Err(nxgraph::NxError::BadInput);
    }

    let out_cpu: Vec<f32> = {
        let mut backend = nxgraph::CpuBackend;
        cpu_model.run(&input, &mut backend)?.to_vec()
    };
    let mut npu_backend = NxNpuBackend::new();
    let out_npu: Vec<f32> = npu_model.run(&input, &mut npu_backend)?.to_vec();

    let mut max_abs = 0.0f32;
    let mut max_mag = 0.0f32;
    for (a, b) in out_cpu.iter().zip(out_npu.iter()) {
        max_abs = max_abs.max((a - b).abs());
        max_mag = max_mag.max(a.abs());
    }
    let rel = max_abs / max_mag.max(1e-12);
    let (npu_matvecs, cpu_matvecs) = npu_backend.matvec_counts();
    Ok(NxSelftestResult {
        op_count: cpu_model.op_count(),
        weight_count: cpu_model.weight_count(),
        npu_matvecs,
        cpu_matvecs,
        max_rel_milli: libm::roundf(rel * 1000.0) as u32,
        mode: npu_backend.last_mode(),
        pass: max_abs <= ABS_FLOOR + PASS_THRESHOLD * max_mag,
    })
}

/// Baked true-ViT selftest (2026-11-15): byte-identical copies of
/// `tests/fixtures/nxgraph/vit_real_tiny/{vit_real_tiny.nxgraph,
/// input.f32le,expected.f32le}` (~150 KB + 9 KB + 256 B).  The golden is
/// the onnxruntime FLOAT output, so this checks the device's int8 result
/// against an independent implementation, not against itself.
const VIT_SELFTEST_MODEL: &[u8] = include_bytes!("../../assets/nxgraph/vit_real_tiny.nxgraph");
const VIT_SELFTEST_INPUT: &[u8] = include_bytes!("../../assets/nxgraph/vit_real_tiny_input.f32le");
const VIT_SELFTEST_EXPECTED: &[u8] =
    include_bytes!("../../assets/nxgraph/vit_real_tiny_expected.f32le");

/// Same gate as the host test `nx_fixture_real_tiny_int8_cosine`.
const VIT_COSINE_GATE: f32 = 0.999;

/// Result of the true-ViT selftest.
#[derive(Clone, Copy, Debug)]
pub struct NxVitSelftestResult {
    pub op_count: u32,
    pub weight_count: u32,
    pub npu_matvecs: u32,
    pub cpu_matvecs: u32,
    /// Token rows served by the batched CPU int8 twin.
    pub gemm_rows: u32,
    /// M=1 offers the NPU backend declined (`cpu_matvecs`) that were served
    /// on the int8 reference path instead of the float fallback.
    pub int8_fallbacks: u32,
    /// `1000 − round(cosine × 1000)` against the float golden (0 = exact).
    pub cos_loss_milli: u32,
    /// The pure-leaf quantiser the HOST measures with produced the same
    /// codes and scales as the NPU-side quantiser on the baked input.
    pub quant_parity: bool,
    pub mode: npu::LlmOffloadMode,
    pub pass: bool,
}

fn f32le_vec(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|s| f32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .collect()
}

/// `int8_sym_quant` (host twin) vs `npu::int8_quant` (board) on real data:
/// the whole input and each 64-value window of it.  A drift here would mean
/// host quantization-quality figures describe different arithmetic than the
/// device runs.
fn quantizers_agree(xs: &[f32]) -> bool {
    let mut a = alloc::vec![0i8; xs.len().max(16)];
    let mut b = alloc::vec![0i8; xs.len().max(16)];
    let mut check = |win: &[f32]| -> bool {
        let n = win.len();
        let sa = int8_sym_quant::quantize_symmetric_int8(win, &mut a[..n]);
        let sb = npu::int8_quant::quantize_symmetric_int8(win, &mut b[..n]);
        sa.to_bits() == sb.to_bits() && a[..n] == b[..n]
    };
    check(xs) && xs.chunks(64).all(&mut check) && check(&[0.0; 16])
}

/// Run the embedded true `ViT` (`vit_real_tiny`) through `NxNpuBackend` and
/// compare with the baked float golden.
pub fn run_selftest_vit() -> Result<NxVitSelftestResult, nxgraph::NxError> {
    let input = f32le_vec(VIT_SELFTEST_INPUT);
    let expected = f32le_vec(VIT_SELFTEST_EXPECTED);
    let mut model = nxgraph::NxModel::parse(VIT_SELFTEST_MODEL)?;
    if input.len() != model.input_numel() || expected.len() != model.output_numel() {
        return Err(nxgraph::NxError::BadInput);
    }
    // `Int8Family`: an M=1 offer the NPU backend declines (on silicon the
    // 64x608 patch-embedding geometry has no blob) is served on the int8
    // reference path, never the float one — the run stays in one family.
    let mut family = nxgraph::Int8Family::new(NxNpuBackend::new());
    let out: Vec<f32> = model.run(&input, &mut family)?.to_vec();
    let int8_fallbacks = family.int8_fallbacks();
    let backend = family.inner();

    let (mut ab, mut aa, mut bb) = (0.0f64, 0.0f64, 0.0f64);
    for (&x, &y) in out.iter().zip(expected.iter()) {
        ab += f64::from(x) * f64::from(y);
        aa += f64::from(x) * f64::from(x);
        bb += f64::from(y) * f64::from(y);
    }
    let denom = libm::sqrt(aa) * libm::sqrt(bb);
    let cosine = if denom > 0.0 && out.iter().all(|v| v.is_finite()) {
        (ab / denom) as f32
    } else {
        0.0
    };
    let quant_parity = quantizers_agree(&input);
    let (npu_matvecs, cpu_matvecs) = backend.matvec_counts();
    let loss = libm::roundf((1.0 - cosine).clamp(0.0, 1.0) * 1000.0) as u32;
    Ok(NxVitSelftestResult {
        op_count: model.op_count(),
        weight_count: model.weight_count(),
        npu_matvecs,
        cpu_matvecs,
        gemm_rows: backend.gemm_rows(),
        int8_fallbacks,
        cos_loss_milli: loss,
        quant_parity,
        mode: backend.last_mode(),
        pass: cosine >= VIT_COSINE_GATE && quant_parity,
    })
}

/// 64-bit LCG (Numerical-Recipes/Knuth multiplicative constants) — the
/// same family `cgraph_npu::Lcg` and `tts_infer::Lcg` use for
/// deterministic on-target fixtures.  `ai nxgraph run <path>` fills the
/// model input with it: v1 has no input-file plumbing, and the command
/// proves staging + dispatch + executor wiring, not golden accuracy.
pub fn fill_lcg_input(seed: u64, out: &mut [f32]) {
    let mut state = seed;
    for v in out.iter_mut() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        // Uniform in [-0.5, 0.5).
        *v = ((state >> 32) as u32 as f32) / 4_294_967_296.0 - 0.5;
    }
}
