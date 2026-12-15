//! Fit pre-flight for the PLANNER classifier's INT8 NPU weight staging.
//!
//! Leaf module with no kernel-internal imports — path-mountable by host-side
//! unit tests (see `tests/kernel_unit_tests.rs`).
//!
//! Background (2026-10-02, board): the planner slot's classifier (`lm_head`,
//! vocab×dim) INT8 staging alloc tripped the global staging-OOM latch with
//! 2 MB of low heap free, latching the WHOLE model to CPU — so the planner
//! classifier was force-pinned to CPU.  After the KV caches moved to the
//! high-DRAM `MODEL_HEAP` the low heap has ~168 MB more headroom on the
//! `npu-high-dram-model-heap` image, so the pin became fit-aware
//! (2026-10-05): the engine estimates the staging footprint and compares it
//! against the low-heap free space BEFORE the first planner decode, allowing
//! the NPU when the alloc is provably safe and keeping the CPU pin (with one
//! UART line saying why) when it is not.  The in-flight OOM latch
//! (`NPU_STAGING_OOM_LATCHED`) is unchanged — this check is a pre-flight
//! guard, not a replacement.

#![allow(dead_code)]

/// Safety margin the low heap must retain AFTER the classifier staging
/// alloc for the fit check to pass.  32 MiB = 2× the kernel-wide admission
/// headroom (`resource::MIN_HEADROOM`, 16 MiB).  The free-space estimate
/// (`low_heap_free_bytes`) overstates what a single best-fit allocation can
/// actually grab because the free list fragments, and the 1.5B classifier
/// staging (~233 MB int8) is the largest single staging allocation in the
/// system — the margin absorbs fragmentation slop plus the small companion
/// allocations (page-rounding, per-row `w_scale` vec, `SmoothQuant` scratch)
/// the staging path performs alongside the DMA buffer itself.
pub const CLASSIFIER_STAGING_FIT_MARGIN_BYTES: u64 = 32 * 1024 * 1024;

/// Row-tile the INT8 native weight layout pads up to (matches
/// `drivers::rknpu::int8_layout::INT8_N_TILE`; duplicated here so this leaf
/// stays import-free — the 32-row tile is the fixed RKNPU2 compiler
/// contract, not a tunable).
const INT8_ROW_TILE: usize = 32;

/// Native INT8 tiled staging bytes for an `(rows, cols)` weight tensor —
/// rows padded UP to a 32 multiple, one int8 byte per weight.  Same formula
/// as `int8_layout::native_weight_len`; callers pass the PLANNED dispatch
/// rows (including any multi-core padding) so the estimate matches the real
/// `alloc_coherent` request.
pub const fn classifier_staging_bytes(rows: usize, cols: usize) -> usize {
    rows.div_ceil(INT8_ROW_TILE) * INT8_ROW_TILE * cols
}

/// True when the low heap can absorb `staging_bytes` and still retain
/// [`CLASSIFIER_STAGING_FIT_MARGIN_BYTES`].  Saturating: a staging size
/// within the margin of `u64::MAX` never "fits" by wraparound.
pub const fn classifier_staging_fits(free_bytes: u64, staging_bytes: u64) -> bool {
    free_bytes >= staging_bytes.saturating_add(CLASSIFIER_STAGING_FIT_MARGIN_BYTES)
}

/// Low-heap (`BOOT_ALLOCATOR`) free-space estimate from the allocator
/// counters: region span minus bytes currently in use.  Best-effort — split
/// overhead counts as in-use and free-list fragmentation is NOT deducted
/// (the fit margin above exists precisely because this overstates the
/// allocatable amount).
pub const fn low_heap_free_bytes(
    heap_start: usize,
    heap_end: usize,
    bytes_allocated: u64,
    bytes_freed: u64,
) -> u64 {
    (heap_end.saturating_sub(heap_start) as u64)
        .saturating_sub(bytes_allocated.saturating_sub(bytes_freed))
}
