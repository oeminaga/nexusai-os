//! Native RKNPU2 INT8 (mode 2) weight tile layout — the SINGLE source of
//! truth for the scatter index that maps a row-major int8 weight matrix
//! into the hardware's `(rows/32, cols/32, 32, 32)` tiled order.
//!
//! PURE module — `core` only, no kernel imports, no statics — so the host
//! test crate can `#[path]`-mount it (same pattern as `int8_plan.rs`) and
//! pin it against the Task-2 layout oracle (`int8_layout_oracle_tests` in
//! `tests/kernel_unit_tests.rs`, derived by tracing `weight_int8()` in
//! `tools/rknpu_int8_gen/vendor/npu_matmul.c`).
//!
//! Consumers — keep BOTH on this helper; a divergent private copy of the
//! formula is a silent wrong-result class on silicon, exactly what the
//! oracle/crosscheck tests gate:
//!
//!   * `kernel::llm_engine::int8_pack` — Q4→int8 dequant+requant scatter
//!     at LLM staging time (per-row, element-wise as it dequantizes).
//!   * `kernel::nxgraph_npu` — `NXGraph` kind-1 weights arrive ALREADY
//!     int8-per-row-quantized from the host compiler, so staging is a
//!     pure row scatter (`scatter_row_native`) with no quantization.

/// Contraction-dim (K / cols) tile.  Mirrors `drivers::npu::INT8_K_TILE`;
/// kept local so this module stays host-mountable (npu.rs is not) — the
/// two declarations must agree (both are 32 by the RKNPU2 DPU data-cube
/// geometry; the host oracle tests pin the value).
pub const INT8_K_TILE: usize = 32;
/// Output-dim (N / rows) tile.  Mirrors `drivers::npu::INT8_N_TILE` —
/// same keep-in-sync rule as `INT8_K_TILE`.
pub const INT8_N_TILE: usize = 32;

/// Scatter index of logical weight `(row, col)` inside the native tiled
/// `(rows/32, cols/32, 32, 32)` buffer (`cols` = padded K):
///
/// ```text
/// dst = (row/32)*32*cols + (col/32)*1024 + (col%32) + (row%32)*32
/// ```
///
/// (1024 = 32*32 = `INT8_N_TILE * INT8_K_TILE` elements per tile.)
/// Verified Task-2 against `weight_int8(C=cols, k=row+1, c=col+1)` in
/// `npu_matmul.c`; `int8_layout_oracle_tests` is the ground truth.
#[inline]
pub const fn tile_index(row: usize, col: usize, cols: usize) -> usize {
    (row / INT8_N_TILE) * INT8_N_TILE * cols
        + (col / INT8_K_TILE) * (INT8_K_TILE * INT8_N_TILE)
        + (col % INT8_K_TILE)
        + (row % INT8_N_TILE) * INT8_K_TILE
}

/// Native tiled weight buffer length for an `(rows, cols)` matvec: rows
/// padded UP to a 32 multiple; cols must already be a 32 multiple (the
/// 32-multiple padding of BOTH dims is the compiler/dispatcher contract —
/// `docs/npu/nxgraph.md` for `NXGraph`, the bundle geometry for the LLM).
#[inline]
pub const fn native_weight_len(rows: usize, cols: usize) -> usize {
    rows.div_ceil(INT8_N_TILE) * INT8_N_TILE * cols
}

/// Scatter one row-major int8 weight row (`row_vals`, `len <= cols`) into
/// the tiled buffer `dst_native` (the full `native_weight_len` slice;
/// padded row/col regions must already be zero-filled by the caller).
/// This is the pre-quantized twin of the LLM Q4 packer's dequant+scatter
/// loop — identical index math via `tile_index`, no quantization.
pub fn scatter_row_native(row_vals: &[i8], row: usize, cols: usize, dst_native: &mut [i8]) {
    for (c, &v) in row_vals.iter().enumerate() {
        dst_native[tile_index(row, c, cols)] = v;
    }
}
