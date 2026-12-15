//! Pure decision logic for zero-copy direct scanout (page-flip Increment 1)
//! and the double-buffered page-flip chain (Increment 2).
//!
//! No hardware, no allocation, `no_std` — fully host-testable. See
//! `docs/superpowers/specs/2026-06-20-page-flip-zero-copy-scanout-design.md`.
//!
//! Increment 1 makes VOP2 scan the GUI working buffer directly so `end_frame`
//! drops the per-frame full-framebuffer copy and only cleans the dirty rows.
//! Increment 2 (`FlipChain`) instead keeps TWO scanout buffers and flips the
//! plane's FB address at the frame boundary — the working buffer stays
//! off-screen, so mid-compose states can never be scanned out.

#![allow(dead_code)]

/// Required physical-address alignment for a VOP2 linear scanout base.
pub const SCANOUT_ALIGN: usize = 64;

/// Decide whether direct (zero-copy) scanout can be enabled for a display.
///
/// All conditions must hold:
/// - the display has a boot/handoff FB and is NOT virtio-gpu,
/// - a live VOP2 plane was found,
/// - the plane geometry matches the GUI mode,
/// - the plane stride is packed (`plane_stride == plane_width`, VIR in pixels) —
///   a padded plane would shear when scanning the packed working buffer,
/// - the working buffer base is non-zero and aligned to `SCANOUT_ALIGN`.
#[inline]
pub fn can_direct_scanout(
    handoff_present: bool,
    virtio_active: bool,
    plane_found: bool,
    plane_width: usize,
    plane_height: usize,
    plane_stride: usize,
    mode_width: usize,
    mode_height: usize,
    pixels_phys: usize,
) -> bool {
    handoff_present
        && !virtio_active
        && plane_found
        && plane_width == mode_width
        && plane_height == mode_height
        && plane_stride == plane_width
        && pixels_phys != 0
        && pixels_phys.is_multiple_of(SCANOUT_ALIGN)
}

/// Byte range `[start, end)` to clean from the working buffer so the VOP2 DMA
/// sees the newly-drawn dirty rows. Returns `None` when nothing is dirty.
///
/// `dy_max` is exclusive (one past the last dirty row), matching the
/// `DIRTY_Y_MAX` convention; it is clamped to `mode_height`. The buffer is
/// packed at `mode_width` (4 bytes/pixel).
#[inline]
pub fn dirty_clean_range(
    pixels_phys: usize,
    dy_min: usize,
    dy_max: usize,
    mode_height: usize,
    mode_width: usize,
) -> Option<(usize, usize)> {
    let dy_max = if dy_max > mode_height {
        mode_height
    } else {
        dy_max
    };
    if dy_min >= dy_max {
        return None;
    }
    let row_bytes = mode_width.saturating_mul(4);
    let start = pixels_phys.saturating_add(dy_min.saturating_mul(row_bytes));
    let end = pixels_phys.saturating_add(dy_max.saturating_mul(row_bytes));
    Some((start, end))
}

// ── Page-flip double buffering (Increment 2) ─────────────────────────────────
// Increment 1 (above) is single-buffered zero-copy: VOP2 scans the compose
// buffer live, so mid-frame intermediate states leak on cache eviction.
// Increment 2 keeps the compose buffer off-screen entirely: two scanout
// buffers (the inherited handoff FB + one heap buffer) alternate as the VOP2
// plane's YRGB_MST, swapped at the frame boundary (cfg_done latches on FS).

/// Physical addresses of the VOP2 plane's framebuffer-address register field
/// are 32-bit (`w(yrgb_off, fb as u32)` in `repoint_plane_fb`), so both scanout
/// buffers must live below 4 GiB.
pub const FLIP_ADDR_LIMIT: usize = 0x1_0000_0000;

/// Double-buffered scanout chain: `front` is the buffer the VOP2 plane
/// currently scans; `back` is the buffer the next present copies into. After
/// the copy, the plane is repointed at `back` (latched at the next frame
/// boundary) and `swap()` exchanges the roles, so the following present
/// targets the other buffer. Pure bookkeeping — no MMIO, no allocation.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FlipChain {
    front_phys: usize,
    back_phys: usize,
    active: bool,
}

impl FlipChain {
    /// A chain with both buffers assigned, ready to present.
    pub const fn new(front_phys: usize, back_phys: usize) -> Self {
        Self {
            front_phys,
            back_phys,
            active: true,
        }
    }

    /// The disabled/empty chain (no buffers assigned).
    pub const fn inactive() -> Self {
        Self {
            front_phys: 0,
            back_phys: 0,
            active: false,
        }
    }

    /// Physical base of the buffer the plane is scanning now.
    pub const fn front(&self) -> usize {
        self.front_phys
    }

    /// Physical base of the buffer the next present must copy into.
    pub const fn back(&self) -> usize {
        self.back_phys
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Exchange front/back roles after a repoint has been issued for `back`.
    pub fn swap(&mut self) {
        core::mem::swap(&mut self.front_phys, &mut self.back_phys);
    }

    /// Mark the chain unused (runtime opt-out / mode change). Buffer addresses
    /// are kept so the caller can re-activate without reallocating.
    pub fn deactivate(&mut self) {
        self.active = false;
    }
}

/// Decide whether page-flip double buffering can be set up for a display.
///
/// All conditions must hold:
/// - the display runs the RK3588 native backend (only it owns a VOP2 plane
///   that `repoint_plane_fb` can flip),
/// - a live scanout FB exists (`handoff_ok`: handoff registered AND
///   `mmio_base` pointing at it — that FB becomes the chain's front buffer),
/// - the compositor mode is sane (nonzero; the caller's FB-sized checks
///   already bound it to the hardware mode).
///
/// Plane geometry/stride and the back-buffer address are checked separately
/// by [`flip_geometry_ok`] — they only become known after the VOP2 probe and
/// the back-buffer allocation.
#[inline]
pub fn can_flip(
    backend_is_native_rk3588: bool,
    mode_w: usize,
    mode_h: usize,
    handoff_ok: bool,
) -> bool {
    backend_is_native_rk3588 && handoff_ok && mode_w > 0 && mode_h > 0
}

/// Geometry/address gate for the two flip buffers, evaluated after the plane
/// probe and the back-buffer allocation:
/// - the inherited plane must match the GUI mode exactly (the flip only swaps
///   the FB address; VOP2 keeps the inherited VIR/ACT geometry),
/// - the plane stride must be packed (`plane_stride == plane_width`, VIR in
///   pixels): both chain buffers are packed at `mode_width`, a padded plane
///   would shear,
/// - the back buffer base must be non-zero, `SCANOUT_ALIGN`-aligned, and the
///   whole `mode_w * mode_h * 4` frame must sit below [`FLIP_ADDR_LIMIT`]
///   (`YRGB_MST` is a 32-bit register).
#[inline]
pub fn flip_geometry_ok(
    plane_width: usize,
    plane_height: usize,
    plane_stride: usize,
    mode_width: usize,
    mode_height: usize,
    back_phys: usize,
) -> bool {
    plane_width == mode_width
        && plane_height == mode_height
        && plane_stride == plane_width
        && back_phys != 0
        && back_phys.is_multiple_of(SCANOUT_ALIGN)
        && back_phys.saturating_add(mode_width.saturating_mul(mode_height).saturating_mul(4))
            <= FLIP_ADDR_LIMIT
}
