//! Full-resolution tile scheduler for the real-time detection pipeline
//! (2026-12-09): pure leaf, host-tested, `core` only, no allocation.
//!
//! Why tiles: the detector's input is a fixed square (e.g. 640x640) and a 4K
//! frame downscaled into it loses the small objects the operator cares about.
//! Instead the frame is cut into overlapping full-resolution tiles and the
//! detector sees a few tiles per frame; the NPU budget per frame is K tiles.
//!
//! * Grid: stride = tile - overlap, so an object cut by one tile's edge sits
//!   whole inside the neighbour when it is no larger than `overlap`.  The last
//!   row/column is SNAPPED to the frame edge (its overlap with the previous one
//!   is larger than `overlap`) so no pixel is left uncovered and no tile is
//!   clipped.  A tile larger than the frame becomes one tile clipped to it.
//! * Fixed capacity (`MAX_TILES` = 64, at most 16 positions per axis): 4K at
//!   640/64 is 7x4 = 28.  A geometry that needs more is REFUSED (`grid`
//!   returns `None`), never truncated: a truncated grid would leave pixels
//!   silently unscreened, which a medical detector must not do.
//! * Scheduler: per frame, tiles flagged `hot` (a recent detection nearby)
//!   come first so a tracked object is re-read EVERY frame; the remaining
//!   slots walk the grid round-robin so every tile is revisited within
//!   `sweep_frames` frames.  One slot is always left to the round-robin when
//!   `k >= 2`, otherwise a screen full of hot tiles would starve the sweep and
//!   a new object in a cold corner would never be found.  So at most `k - 1`
//!   hot tiles are taken per frame (accepted trade-off: with more hot tiles
//!   than that, the surplus is read on the sweep like any other tile) and
//!   `sweep_frames(k, hot)` reports the worst case WITH that cap.  At `k = 1`
//!   the cap is 0: hot tiles get NO priority and the scheduler is a pure
//!   round-robin.
//! * The scheduler holds only a tile count and a cursor: on a resolution change
//!   the caller builds a new grid and calls `reset(grid.len())`, so no stale
//!   index can outlive its grid.

/// Hard cap on tiles per grid (4K / 640 / 64 needs 28).
pub const MAX_TILES: usize = 64;
/// Hard cap on tiles handed out per frame.
pub const MAX_PER_FRAME: usize = 16;
const MAX_AXIS: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Debug)]
pub struct TileGrid {
    rects: [Rect; MAX_TILES],
    len: usize,
}

impl TileGrid {
    pub fn tiles(&self) -> &[Rect] {
        &self.rects[..self.len]
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Positions (and the tile extent) along one axis.
fn axis(frame: u32, tile: u32, overlap: u32) -> Option<([u32; MAX_AXIS], usize, u32)> {
    let mut pos = [0u32; MAX_AXIS];
    if frame == 0 || tile == 0 {
        return None;
    }
    if tile >= frame {
        return Some((pos, 1, frame));
    }
    // overlap >= tile would never advance: force at least one pixel.
    let stride = tile.saturating_sub(overlap).max(1);
    let last = frame - tile;
    let mut n = 0;
    let mut p = 0u32;
    while p < last {
        if n >= MAX_AXIS - 1 {
            return None; // would need to drop positions: refuse
        }
        pos[n] = p;
        n += 1;
        p += stride;
    }
    pos[n] = last;
    Some((pos, n + 1, tile))
}

/// `None` for a zero frame/tile or a geometry over capacity (16 per axis,
/// 64 tiles): the caller must pick a bigger tile, never run a gapped grid.
pub fn grid(frame_w: u32, frame_h: u32, tile: u32, overlap: u32) -> Option<TileGrid> {
    let (xs, nx, tw) = axis(frame_w, tile, overlap)?;
    let (ys, ny, th) = axis(frame_h, tile, overlap)?;
    if nx * ny > MAX_TILES {
        return None;
    }
    let mut g = TileGrid {
        rects: [Rect::default(); MAX_TILES],
        len: 0,
    };
    for yi in 0..ny {
        for xi in 0..nx {
            g.rects[g.len] = Rect {
                x: xs[xi],
                y: ys[yi],
                w: tw,
                h: th,
            };
            g.len += 1;
        }
    }
    Some(g)
}

#[derive(Clone, Debug)]
pub struct Scheduler {
    n: usize,
    cursor: usize,
}

impl Scheduler {
    pub fn new(tile_count: usize) -> Self {
        Self {
            n: tile_count.min(MAX_TILES),
            cursor: 0,
        }
    }

    /// New grid (resolution change): restart the sweep.
    pub fn reset(&mut self, tile_count: usize) {
        self.n = tile_count.min(MAX_TILES);
        self.cursor = 0;
    }

    /// Worst-case frames for the round-robin to touch every tile once, with
    /// `hot` hot tiles present: hot tiles take at most `k - 1` slots (see
    /// `next`), so the sweep gets `k - min(hot, k - 1)` slots per frame.
    pub fn sweep_frames(&self, k: usize, hot: usize) -> u32 {
        // Same clamp as `next` (k never exceeds the tile count).
        let k = k.clamp(1, MAX_PER_FRAME).min(self.n).max(1);
        let slots = k - hot.min(k - 1);
        self.n.div_ceil(slots) as u32
    }

    /// Tiles to run on this frame: (count, indices).  Hot tiles first (index
    /// order), the rest round-robin from the cursor.  `hot[i]` for i >= n is
    /// ignored; a short `hot` slice means the missing ones are cold.
    pub fn next(&mut self, k: usize, hot: &[bool]) -> (usize, [u16; 16]) {
        let mut out = [0u16; 16];
        let k = k.min(MAX_PER_FRAME).min(self.n);
        if k == 0 {
            return (0, out);
        }
        let mut taken = 0u64;
        let mut cnt = 0usize;
        let hot_cap = if k >= 2 { k - 1 } else { 0 };
        for i in 0..self.n.min(hot.len()) {
            if cnt >= hot_cap {
                break;
            }
            if hot[i] {
                out[cnt] = i as u16;
                cnt += 1;
                taken |= 1 << i;
            }
        }
        let mut scanned = 0;
        while cnt < k && scanned < self.n {
            let i = self.cursor;
            self.cursor = (self.cursor + 1) % self.n;
            scanned += 1;
            if taken & (1 << i) == 0 {
                out[cnt] = i as u16;
                cnt += 1;
                taken |= 1 << i;
            }
        }
        (cnt, out)
    }
}
