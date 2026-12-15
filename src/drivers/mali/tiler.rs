//! Mali-G610 tiler hierarchy-mask selector.
//!
//! Ports `GENX(pan_select_tiler_hierarchy_mask)` from Mesa:
//!   src/panfrost/lib/pan_desc.c (PAN_ARCH=10, Valhall CSF)
//!
//! Canonical source (fetched 2026-06-27, mesa main):
//! <https://gitlab.freedesktop.org/mesa/mesa/-/blob/main/src/panfrost/lib/pan_desc.c>
//!
//! The upstream C signature is:
//! ```c
//! unsigned GENX(pan_select_tiler_hierarchy_mask)(
//!     unsigned width, unsigned height,
//!     unsigned max_levels, unsigned tile_size,
//!     unsigned mem_budget);
//! ```
//! Called from panvk as:
//! ```c
//! panvk_select_tiler_hierarchy_mask(
//!     phys_dev, &cmdbuf->state.gfx,
//!     phys_dev->csf.tiler.chunk_size - 64);
//! // which unpacks to:
//! // GENX(pan_select_tiler_hierarchy_mask)(
//! //   fb_width, fb_height,
//! //   tiler_features.max_levels, fb->tile_size_px,
//! //   chunk_size - 64)
//! ```
//! (src/panfrost/vulkan/panvk_cmd_draw.h lines 297-309,
//!  src/panfrost/vulkan/csf/panvk_vX_cmd_draw.c line 1164)
//!
//! # Embedded defaults for Mali-G610 (PAN_ARCH = 10)
//!
//! Since Task 1 exposes only three arguments (width, height, mem_budget),
//! the following values are baked in for Valhall / Mali-G610:
//!
//! - `max_levels = 8`: TILER_FEATURES register default; the comment in
//!   `pan_props.c` reads *"Default value (2^9 bytes and 8 levels)"*. With
//!   max_levels >= 8 the code path is `hierarchy_mask = BITFIELD_MASK(8) = 0xFF`.
//!
//! - `tile_size = 256` (16 × 16 pixels²): minimum tile size for v10; the
//!   formula `pan_max_effective_tile_size(10) = 32 * 32 = 1024` is an upper
//!   bound set elsewhere by tile-buffer budget; 16×16 is the documented
//!   hardware minimum and the safe starting point for a diagnostic clear.
//!
//! # Algorithm (exact translation from pan_desc.c)
//!
//! ```text
//! PAN_BIN_LEVEL_COUNT = 12
//!
//! pan_calc_bins_pointer_size(w, h, tile_size, mask):
//!   bin_ptr_size = 8  (PAN_ARCH < 12)
//!   bins_x[0] = ceil(w / 16)
//!   bins_y[0] = ceil(h / 16)
//!   bins[0]   = bins_x[0] * bins_y[0]
//!   for i in 1..12:
//!     bins_x[i] = ceil(bins_x[i-1] / 2)
//!     bins_y[i] = ceil(bins_y[i-1] / 2)
//!     bins[i]   = bins_x[i] * bins_y[i]
//!   bins_enabled = Σ bins[i] for each set bit i in mask
//!   return ceil(bins_enabled / 8) * 8 * bin_ptr_size
//!
//! select_hierarchy_mask(w, h, mem_budget):
//!   max_levels = 8, tile_size = 256
//!   // max_levels >= 8 → full mask
//!   hierarchy_mask = BITFIELD_MASK(8) = 0xFF
//!   // shift if needed
//!   max_fb_wh = max(w, h)
//!   last_hierarchy_bit = util_last_bit(ceil(max_fb_wh / 16))
//!   if last_hierarchy_bit > max_levels:
//!     hierarchy_mask <<= last_hierarchy_bit - max_levels
//!   // disable fine levels under effective tile_size
//!   disable_hierarchies = largest d such that tile_size > (16*16) << (2*d)
//!   hierarchy_mask &= ~BITFIELD_MASK(disable_hierarchies)
//!   // trim to fit mem_budget
//!   while disable_hierarchies < PAN_BIN_LEVEL_COUNT:
//!     if pan_calc_bins_pointer_size(w, h, tile_size, hierarchy_mask) < mem_budget: break
//!     disable_hierarchies += 1
//!     hierarchy_mask &= ~BITFIELD_MASK(disable_hierarchies)
//!   return hierarchy_mask
//! ```

// ── Tiler heap allocator (single-chunk, panthor model) ─────────────────────
//
// Grounding sources (fetched 2026-06-27):
//
// 1. Chunk header layout — torvalds/linux panthor_heap.c
//    `struct panthor_heap_chunk_header { u64 next; u32 unknown[14]; }`
//    `next` encoding: (prev_gpuva & GENMASK_ULL(63,12)) | (chunk_size >> 12)
//    or 0 if there is no previous (next) chunk.
//
// 2. Heap context Base/Bottom/Top — Mesa panvk_vX_gpu_queue.c lines 752-756:
//    ```c
//    cfg.size   = tiler_heap->chunk_size;
//    cfg.base   = thc.first_heap_chunk_gpu_va;      // VA of first (only) chunk
//    cfg.bottom = cfg.base + 64;                    // skip 64-byte chunk header
//    cfg.top    = cfg.base + cfg.size;              // end of chunk region
//    ```
//
// 3. CHUNK_SIZE_BYTES — 256 KiB (0x4_0000): the v10 minimum chunk size and
//    the safe lower bound for a diagnostic no-geometry clear.  panvk uses
//    2 MiB (panvk_physical_device.c line 454: `chunk_size = 2 * 1024 * 1024`)
//    but 256 KiB avoids wasting memory for a single-shot diagnostic.
//
// 4. Chunk-size enum (2-bit field at bit 8 of TilerHeap): 256KiB=0, 512KiB=1,
//    1MiB=2, 2MiB=3.  This is a project-local extension in genxml_v10.rs;
//    upstream Mesa v10.xml `Tiler Heap` has no such field (uses Size only).
//    For 256KiB the enum value is 0 (field zeroed).

/// Tiler chunk size for the diagnostic clear: 256 KiB.
///
/// This is the minimum valid chunk size for v10 / Mali-G610 (confirmed by the
/// panthor kernel driver which enforces `chunk_size >= SZ_128K`; 256 KiB is
/// one step above the absolute minimum and safely larger than any hierarchy
/// bins-pointer buffer for typical display resolutions).
pub const CHUNK_SIZE_BYTES: u32 = 0x4_0000; // 256 KiB

/// Write the 64-byte tiler heap chunk header into `out`.
///
/// # Format (panthor_heap.c `struct panthor_heap_chunk_header`)
///
/// ```text
/// offset  size  field
///      0     8  next  (encoded GPU VA; 0 = no next chunk)
///      8    56  MBZ
/// ```
///
/// `next` encoding: `(next_gpu_va & !0xFFF) | (chunk_size >> 12)`.
/// When `next_gpu_va == 0` the whole `next` word is 0 (no subsequent chunk).
///
/// # Panics
///
/// Panics if `out.len() < 64`.
pub fn pack_chunk_header(next_gpu_va: u64, chunk_size: u32, out: &mut [u8]) {
    // Zero the 64-byte region.
    for b in out[..64].iter_mut() {
        *b = 0;
    }
    let next: u64 = if next_gpu_va == 0 {
        0
    } else {
        (next_gpu_va & !0xFFF) | ((chunk_size >> 12) as u64)
    };
    out[0..8].copy_from_slice(&next.to_le_bytes());
    // bytes 8..64 are already zero (MBZ u32[14])
}

/// Returns the chunk-size enum value (2-bit) for `chunk_size_bytes`.
///
/// Mapping (project-local extension; genxml_v10.rs `TilerHeap.chunk_size`):
/// 256 KiB → 0, 512 KiB → 1, 1 MiB → 2, 2 MiB → 3.
/// Values that don't match a named enum are clamped to the highest defined
/// level (3) with a note; in practice only the four named sizes are used.
fn chunk_size_enum(chunk_size_bytes: u32) -> u8 {
    match chunk_size_bytes {
        0x4_0000 => 0,  // 256 KiB
        0x8_0000 => 1,  // 512 KiB
        0x10_0000 => 2, // 1 MiB
        _ => 3,         // 2 MiB or unsupported (saturate to highest defined)
    }
}

/// Pack the 32-byte tiler heap context descriptor for a single-chunk heap.
///
/// Fills a [`crate::drivers::mali::genxml_v10::TilerHeap`] and packs it into
/// `out`.  The mapping follows Mesa `panvk_vX_gpu_queue.c` lines 752-756:
///
/// | Field   | Value                               |
/// |---------|-------------------------------------|
/// | Type    | Buffer (9, default)                 |
/// | Buffer type | Tiler heap (2, default)         |
/// | Size    | `chunk_size_bytes` (4096-aligned)   |
/// | Base    | `chunk_base_gpu_va`                 |
/// | Bottom  | `chunk_base_gpu_va + 64`            |
/// | Top     | `chunk_base_gpu_va + chunk_size_bytes` |
///
/// `Bottom = Base + 64` skips the 64-byte chunk header (the free-list pointer
/// region written by [`pack_chunk_header`]).  `Top = Base + size` is the
/// exclusive end of the chunk's usable region.
///
/// # Panics
///
/// Panics if `out.len() < 32`.
pub fn pack_heap_context(chunk_base_gpu_va: u64, chunk_size_bytes: u32, out: &mut [u8]) {
    use super::genxml_v10::TilerHeap;

    let ctx = TilerHeap {
        r#type: 9,      // Descriptor Type: Buffer
        buffer_type: 2, // Buffer Type: Tiler heap
        chunk_size: chunk_size_enum(chunk_size_bytes),
        partitioning: 0,
        size: chunk_size_bytes,
        base: chunk_base_gpu_va,
        bottom: chunk_base_gpu_va + 64,
        top: chunk_base_gpu_va + chunk_size_bytes as u64,
    };
    ctx.pack(&mut out[..TilerHeap::SIZE]);
}

// ── Bin level count & hierarchy mask ────────────────────────────────────────

/// Number of bin levels tracked by the tiler (mirrors `PAN_BIN_LEVEL_COUNT`
/// in pan_desc.c).
const PAN_BIN_LEVEL_COUNT: usize = 12;

/// `bin_ptr_size` for PAN_ARCH < 12 (Valhall = arch 10).
const BIN_PTR_SIZE: u32 = 8;

/// Compute the bins-pointer buffer size in bytes for the given hierarchy mask.
///
/// Direct port of `pan_calc_bins_pointer_size` (pan_desc.c, PAN_ARCH=10):
///
/// ```c
/// const uint32_t bin_ptr_size = 8; /* PAN_ARCH < 12 */
/// bins_x[0] = DIV_ROUND_UP(width, 16);
/// bins_y[0] = DIV_ROUND_UP(height, 16);
/// for i in 1..12: bins_x[i]=ceil(bins_x[i-1]/2), ...
/// bins_enabled = Σ bins[i] for set bits i in mask
/// return ceil(bins_enabled / 8) * 8 * bin_ptr_size
/// ```
fn calc_bins_ptr_size(width: u32, height: u32, hierarchy_mask: u32) -> u32 {
    let mut bins_x = [0u32; PAN_BIN_LEVEL_COUNT];
    let mut bins_y = [0u32; PAN_BIN_LEVEL_COUNT];
    let mut bins = [0u32; PAN_BIN_LEVEL_COUNT];

    bins_x[0] = width.div_ceil(16);
    bins_y[0] = height.div_ceil(16);
    bins[0] = bins_x[0] * bins_y[0];

    for i in 1..PAN_BIN_LEVEL_COUNT {
        bins_x[i] = bins_x[i - 1].div_ceil(2);
        bins_y[i] = bins_y[i - 1].div_ceil(2);
        bins[i] = bins_x[i] * bins_y[i];
    }

    let mut bins_enabled: u32 = 0;
    for i in 0..PAN_BIN_LEVEL_COUNT {
        if (hierarchy_mask & (1 << i)) != 0 {
            bins_enabled += bins[i];
        }
    }

    bins_enabled.div_ceil(8) * 8 * BIN_PTR_SIZE
}

/// Return the position of the most-significant set bit, 1-indexed
/// (returns 0 for x = 0).  Mirrors Mesa's `util_last_bit`.
fn util_last_bit(x: u32) -> u32 {
    if x == 0 {
        0
    } else {
        32 - x.leading_zeros()
    }
}

/// Select the tiler polygon-list hierarchy mask for a given framebuffer size
/// and memory budget.
///
/// This is a faithful port of `GENX(pan_select_tiler_hierarchy_mask)` from
/// Mesa `src/panfrost/lib/pan_desc.c`, compiled for PAN_ARCH = 10 (Mali-G610,
/// Valhall CSF).  Two parameters that are dynamic in the Mesa driver are
/// baked in as constants appropriate for the RK3588 / Mali-G610 diagnostic:
///
/// | Parameter      | Value | Source |
/// |----------------|-------|--------|
/// | `max_levels`   | 8     | `pan_props.c` default ("2^9 bytes and 8 levels") |
/// | `tile_size`    | 256   | 16 × 16 px² — minimum tile size for arch 10 |
///
/// # Arguments
///
/// * `fb_width`  — framebuffer width in pixels
/// * `fb_height` — framebuffer height in pixels
/// * `chunk_size_minus_64` — tiler chunk size minus the 64-byte header
///   (`phys_dev->csf.tiler.chunk_size - 64`) — used as the memory budget
///
/// # Returns
///
/// A 13-bit hierarchy mask (up to 8 non-zero bits in practice for v10).
pub fn select_hierarchy_mask(fb_width: u32, fb_height: u32, chunk_size_minus_64: u32) -> u32 {
    // Baked defaults for Mali-G610 / PAN_ARCH = 10.
    // max_levels >= 8 → full 8-bit mask (BITFIELD_MASK(8)).
    let max_levels: u32 = 8;
    // tile_size = 16 × 16 pixels²; minimum hardware tile for arch 10.
    let tile_size: u32 = 16 * 16;
    let mem_budget = chunk_size_minus_64;

    // max_levels >= 8 → hierarchy_mask = BITFIELD_MASK(8) = 0xFF.
    // If max_levels < 8 the C code spreads bits via a lookup table and resets
    // max_levels to 8; that branch is unreachable with our baked default.
    let mut hierarchy_mask: u32 = (1u32 << max_levels) - 1; // 0xFF

    // Always enable the level that covers the whole FB; shift the mask up if
    // the FB requires more levels than max_levels.
    let max_fb_wh = fb_width.max(fb_height);
    let last_hierarchy_bit = util_last_bit(max_fb_wh.div_ceil(16));
    if last_hierarchy_bit > max_levels {
        hierarchy_mask <<= last_hierarchy_bit - max_levels;
    }

    // Disable fine hierarchy levels that fall under the effective tile size.
    // For tile_size = 256 (16×16): 256 > (16*16) << 0 is false → disable_hierarchies = 0.
    let mut disable_hierarchies: u32 = 0;
    while tile_size > (16 * 16) << (disable_hierarchies * 2) {
        disable_hierarchies += 1;
    }
    // Clear the lowest disable_hierarchies bits.
    if disable_hierarchies > 0 {
        hierarchy_mask &= !((1u32 << disable_hierarchies) - 1);
    }

    // Trim fine levels until the bins-pointer buffer fits within the budget.
    while disable_hierarchies < PAN_BIN_LEVEL_COUNT as u32 {
        let bins_ptr_size = calc_bins_ptr_size(fb_width, fb_height, hierarchy_mask);
        if bins_ptr_size < mem_budget {
            break;
        }
        disable_hierarchies += 1;
        if disable_hierarchies > 0 {
            hierarchy_mask &= !((1u32 << disable_hierarchies) - 1);
        }
    }

    hierarchy_mask
}

// ── Tiler context packer (Task 5) ────────────────────────────────────────────

/// Size of the packed `TilerContext` descriptor in bytes (== 192).
pub const TILER_CONTEXT_SIZE: usize = super::genxml_v10::TilerContext::SIZE;

/// Geometry buffer size for a single tiler CS queue root chunk.
///
/// Mesa panvk allocates the TilerHeap descriptor BO as `(64 * 1024) + 4096` bytes,
/// placing the 32-byte TilerHeap descriptor at byte offset 0 and a 64 KiB geometry
/// buffer immediately after (at offset 4096, page-aligned). The subqueue context
/// `geom_buf` word encodes the geometry buffer as:
///   `(desc_va + 4096) | ((64 * 1024) >> 12)` = `(desc_va + 4096) | 0x10`
/// where the low 12 bits carry the size in 4 KiB pages (64 KiB / 4096 = 16 = 0x10).
///
/// Source: Mesa panvk_vX_gpu_queue.c lines 440–444 (fetched 2026-06-27):
///   `cs_ctx->render.geom_buf = (cs_ctx->render.tiler_heap + 4096) | ((64 * 1024) >> 12);`
pub const GEOM_BUF_SIZE: usize = 64 * 1024;

/// Encode the TilerContext `Scratch@word8` value given the geometry-buffer GPU VA.
///
/// `geom_buf_va` must be 4 KiB-aligned (i.e. the low 12 bits are zero); this function
/// ORs in the size encoding: `(64 KiB >> 12) = 16 = 0x10`.
///
/// The returned value is written verbatim into `TilerContext.scratch` (bit offset 256).
#[inline]
pub fn encode_geom_buf(geom_buf_va: u64) -> u64 {
    debug_assert!(
        geom_buf_va & 0xFFF == 0,
        "geom_buf_va must be 4 KiB-aligned"
    );
    geom_buf_va | ((GEOM_BUF_SIZE as u64) >> 12)
}

/// Pack a v10 `Tiler Context` descriptor into `out`.
///
/// Fills a [`super::genxml_v10::TilerContext`] for a no-geometry diagnostic
/// clear and writes the 192-byte packed form into `out`.
///
/// Field mapping (grounded from Mesa `pan_desc.c` / `get_tiler_desc` for a
/// clear-only no-geometry draw):
///
/// | Field            | Value                                               |
/// |------------------|-----------------------------------------------------|
/// | `polygon_list`   | 0 — no geometry                                     |
/// | `hierarchy_mask` | caller-supplied (from `select_hierarchy_mask`)      |
/// | `fb_width`       | framebuffer width (packed as `width - 1`)           |
/// | `fb_height`      | framebuffer height (packed as `height - 1`)         |
/// | `heap`           | GPU VA of the TilerHeap descriptor BO (word 6)      |
/// | `scratch`        | geometry-buffer encoded VA (Scratch@word8 = geom_buf) |
/// | `heap_start`     | 0 — HW fills at runtime                             |
/// | `heap_end`       | 0 — HW fills at runtime                             |
///
/// ## `geom_buf` encoding (Scratch@word8)
///
/// Grounded from Mesa `panvk_vX_gpu_queue.c` lines 440–444:
///   `render.geom_buf = (render.tiler_heap + 4096) | ((64*1024) >> 12)`
/// The caller must pass the already-encoded value from [`encode_geom_buf`]:
///   `geom_buf = (tiler_heap_desc_va + 4096) | 0x10`
/// For a `RUN_FULLSCREEN` diagnostic (no polygon list), this field is allocated
/// but never accessed by the GPU. Providing it correctly avoids DATA_INVALID faults
/// caused by the HW reading a zeroed descriptor word.
///
/// # Panics
///
/// Panics if `out.len() < TILER_CONTEXT_SIZE` (192).
pub fn pack_tiler_context(
    fb_width: u16,
    fb_height: u16,
    hierarchy_mask: u32,
    heap_ctx_gpu_va: u64,
    geom_buf: u64,
    out: &mut [u8],
) {
    use super::genxml_v10::TilerContext;

    let ctx = TilerContext {
        polygon_list: 0,
        hierarchy_mask: (hierarchy_mask & 0x1FFF) as u16,
        // Match panvk get_tiler_desc tiler_tmpl: first_provoking_vertex defaults to true
        // (get_first_provoking_vertex → U_TRISTATE_UNSET → true, the Vulkan default). The
        // FBD/RT provoking-vertex mode must agree; leaving this 0 diverges from the reference.
        // sample_pattern=0 (single sample) and layer_count=1 already match panvk's template.
        first_provoking_vertex: true,
        fb_width,
        fb_height,
        heap: heap_ctx_gpu_va,
        scratch: geom_buf,
        heap_start: 0,
        heap_end: 0,
        ..Default::default()
    };
    ctx.pack(&mut out[..TilerContext::SIZE]);
}
