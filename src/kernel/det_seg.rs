//! Segmentation layer of the real-time detection pipeline (2026-12-09, M1
//! Task 8 of docs/superpowers/specs/2026-12-09-realtime-4k-detection-design.md).
//! Pure leaf: no I/O, no heap, no locks.  Host tests in `tests/det_tests.rs`.
//!
//! A segmentation model runs on the COARSE whole-frame input only (never per
//! tile) and outputs per-class logits `[1, C, MAP_H, MAP_W]` = `[1, C, 90,
//! 160]`.  `decode_classes` reduces them to a class map (argmax per pixel,
//! ties to the LOWER class index, like numpy `argmax`); any non-finite logit
//! fails the decode, and a failed decode is never published.
//!
//! `outlines` traces, for one class, the OUTER boundary of every 4-connected
//! region as a closed polygon at MODEL (class-map) resolution.  Points are
//! vertices of the pixel-corner lattice: x in 0..=w, y in 0..=h (pixel
//! (px, py) covers [px, px+1] x [py, py+1]), so a one-pixel region is a
//! 4-corner square and every polygon encloses area.  `to_frame` maps a point
//! to source-frame pixels through the letterbox the coarse input was built
//! with (the overlay, Task 10, draws them).
//!
//! Output layout of `outlines` (fixed buffer of `OUTLINE_CAP` = 512 points):
//! each region is `start, corner_1, ..., corner_k (== start), BREAK`, i.e.
//! the first point is repeated at the end (explicit closure) and
//! `Point::BREAK` (`u16::MAX`, `u16::MAX`) ends the polygon.  Regions come in
//! raster order of their top-left pixel.  Holes are not emitted (the outer
//! boundary is the outline).
//!
//! Method (crack following): the boundary is walked along pixel edges with
//! the region on the right (clockwise on screen, y down); at each lattice
//! vertex the two pixels ahead decide the turn (right when the ahead-right
//! pixel is outside, left when the ahead-left pixel is inside, else
//! straight), which keeps diagonal-only neighbours apart (4-connectivity).
//! Only direction changes are emitted.  A loop is started from the first
//! raster pixel whose top edge is a boundary not yet walked (a 1800-byte
//! bitmap on the stack); the shoelace sign tells an outer boundary (> 0)
//! from a hole (< 0).
//!
//! Capacity (fair share, fix round 1): the outer regions are counted first
//! and each gets `OUTLINE_CAP / n` points (start + corners + BREAK).  A
//! region whose corners fit is exact.  Otherwise it is SIMPLIFIED by keeping
//! every s-th corner (s = ceil(k / (share - 3))) and always the last corner,
//! which is the start - closed, every kept vertex on the true boundary.
//! When the share is too small for that to keep >= 3 distinct vertices
//! (share < `MIN_SPACE`), the region is drawn as its BOUNDING QUAD (4
//! corners, closed; the last resort - it is not on the boundary).  So no
//! region is dropped up to `MAX_REGIONS` = 512 / 6 = 85 (a quad needs 6
//! points); beyond that the first 85 in raster order are drawn and the rest
//! are counted in `Outlines::omitted`, never silently lost.

use super::det_decode::Letterbox;

/// Class-map size (the `MaskSet` resolution).
pub const MAP_W: usize = 160;
pub const MAP_H: usize = 90;
pub const MAP_LEN: usize = MAP_W * MAP_H;
/// Points per `outlines` call.
pub const OUTLINE_CAP: usize = 512;
/// Smallest share that is simplified along the boundary; below it a region
/// is drawn as its bounding quad (see module doc).
pub const MIN_SPACE: usize = 9;
/// Points of a bounding-quad region: start + 4 corners + BREAK.
pub const QUAD_POINTS: usize = 6;
/// Regions that are always drawn (none omitted up to this count).
pub const MAX_REGIONS: usize = OUTLINE_CAP / QUAD_POINTS;

/// What `outlines` wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Outlines {
    /// Points used in the buffer.
    pub used: usize,
    /// Regions drawn (polygons in the buffer).
    pub regions: u16,
    /// Of `regions`, how many are drawn as their bounding QUAD (not on the
    /// boundary): the overlay draws those dashed so an approximation never
    /// reads as a traced outline.
    pub quads: u16,
    /// Bit i set = polygon i (in buffer order) is a bounding quad.
    pub quad_mask: [u64; 2],
    /// Regions of the class NOT drawn (only beyond `MAX_REGIONS`).
    pub omitted: u16,
}

impl Outlines {
    /// True when polygon `i` (buffer order) is a bounding quad.
    pub fn is_quad(&self, i: usize) -> bool {
        i < 128 && self.quad_mask[i / 64] & (1 << (i % 64)) != 0
    }
}

/// A vertex of the class-map corner lattice (x 0..=w, y 0..=h).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    pub x: u16,
    pub y: u16,
}

impl Point {
    /// Ends one polygon in the `outlines` buffer.
    pub const BREAK: Point = Point {
        x: u16::MAX,
        y: u16::MAX,
    };
}

/// One frame's class map plus what is needed to map it to the frame.
#[derive(Clone)]
pub struct MaskSet {
    /// Seq and capture time of the frame it describes (same as its
    /// detections).
    pub seq: u64,
    pub t_ms: u64,
    /// Class-map size (`MAP_W` x `MAP_H`).
    pub w: u16,
    pub h: u16,
    /// Number of classes the model outputs.
    pub n_classes: u8,
    /// Coarse input placement: letterbox of the whole frame into the
    /// segmentation model's `in_w` x `in_h` input.
    pub lb: Letterbox,
    pub in_w: u32,
    pub in_h: u32,
    pub frame_w: u32,
    pub frame_h: u32,
    /// Class per pixel, row-major.
    pub classes: [u8; MAP_LEN],
}

impl MaskSet {
    pub const fn empty() -> Self {
        Self {
            seq: 0,
            t_ms: 0,
            w: MAP_W as u16,
            h: MAP_H as u16,
            n_classes: 0,
            lb: Letterbox {
                scale_x1000: 1000,
                pad_x: 0,
                pad_y: 0,
            },
            in_w: 0,
            in_h: 0,
            frame_w: 0,
            frame_h: 0,
            classes: [0; MAP_LEN],
        }
    }
}

impl Default for MaskSet {
    fn default() -> Self {
        Self::empty()
    }
}

/// Class map from `[1, c, MAP_H, MAP_W]` logits (planar).  False (and the
/// set left partly written, never to be published) when the size is wrong,
/// `c` is not 1..=255 or any logit is not finite.
pub fn decode_classes(out: &[f32], c: usize, set: &mut MaskSet) -> bool {
    if c == 0 || c > 255 || out.len() != c * MAP_LEN {
        return false;
    }
    for i in 0..MAP_LEN {
        let mut best = out[i];
        if !best.is_finite() {
            return false;
        }
        let mut k = 0u8;
        for ch in 1..c {
            let v = out[ch * MAP_LEN + i];
            if !v.is_finite() {
                return false;
            }
            if v > best {
                best = v;
                k = ch as u8;
            }
        }
        set.classes[i] = k;
    }
    set.w = MAP_W as u16;
    set.h = MAP_H as u16;
    set.n_classes = c as u8;
    true
}

fn inside(set: &MaskSet, c: u8, x: i32, y: i32) -> bool {
    x >= 0
        && y >= 0
        && (x as usize) < MAP_W
        && (y as usize) < MAP_H
        && set.classes[y as usize * MAP_W + x as usize] == c
}

/// Pixel ahead of vertex (vx, vy) along d, on the side n (n = +-right normal).
fn ahead(vx: i32, vy: i32, dx: i32, dy: i32, nx: i32, ny: i32) -> (i32, i32) {
    let fx = if dx + nx > 0 { vx } else { vx - 1 };
    let fy = if dy + ny > 0 { vy } else { vy - 1 };
    (fx, fy)
}

/// Walk one boundary loop from the top-left vertex of pixel (sx, sy),
/// heading east.  Marks every walked top edge in `seen`, calls `corner` at
/// each direction change, returns (corners, twice the signed area).
fn trace(
    set: &MaskSet,
    c: u8,
    sx: i32,
    sy: i32,
    seen: &mut [u8; MAP_LEN / 8],
    corner: &mut dyn FnMut(i32, i32),
) -> (usize, i64) {
    let (mut vx, mut vy) = (sx, sy);
    let (mut dx, mut dy) = (1i32, 0i32);
    let mut corners = 0usize;
    let mut area2 = 0i64;
    // Every directed lattice edge is walked at most once per loop.
    let max_steps = 4 * (MAP_W + 1) * (MAP_H + 1);
    for _ in 0..max_steps {
        if dx == 1 {
            let i = vy as usize * MAP_W + vx as usize;
            seen[i / 8] |= 1 << (i % 8);
        }
        let (nx, ny) = (vx + dx, vy + dy);
        area2 += i64::from(vx) * i64::from(ny) - i64::from(nx) * i64::from(vy);
        vx = nx;
        vy = ny;
        // Right normal on screen (y down): (-dy, dx).
        let (rx, ry) = (-dy, dx);
        let (ax, ay) = ahead(vx, vy, dx, dy, rx, ry);
        let (bx, by) = ahead(vx, vy, dx, dy, -rx, -ry);
        let (ndx, ndy) = if !inside(set, c, ax, ay) {
            (rx, ry) // turn right
        } else if inside(set, c, bx, by) {
            (-rx, -ry) // turn left
        } else {
            (dx, dy)
        };
        if (ndx, ndy) != (dx, dy) {
            corners += 1;
            corner(vx, vy);
        }
        dx = ndx;
        dy = ndy;
        if vx == sx && vy == sy && dx == 1 && dy == 0 {
            break;
        }
    }
    (corners, area2)
}

/// Closed outer outlines of every region of `class` with a fair share of
/// the buffer each (see the module doc for the layout and the capacity
/// rule).
pub fn outlines(set: &MaskSet, class: u8, out: &mut [Point; OUTLINE_CAP]) -> Outlines {
    // Pass A: count the outer regions.
    let mut seen = [0u8; MAP_LEN / 8];
    let mut total = 0usize;
    for_each_loop(set, class, &mut seen, |_, _, k, area2| {
        if area2 > 0 && k > 0 {
            total += 1;
        }
    });
    let mut res = Outlines::default();
    if total == 0 {
        return res;
    }
    let drawn = total.min(MAX_REGIONS);
    res.omitted = (total - drawn) as u16;
    let share = OUTLINE_CAP / drawn;
    // Pass B: draw (fresh marks; each loop again found once).
    let mut seen = [0u8; MAP_LEN / 8];
    let mut starts = [(0u16, 0u16, 0u16); MAX_REGIONS];
    let mut ns = 0usize;
    for_each_loop(set, class, &mut seen, |x, y, k, area2| {
        if area2 > 0 && k > 0 && ns < drawn {
            starts[ns] = (x as u16, y as u16, k.min(u16::MAX as usize) as u16);
            ns += 1;
        }
    });
    let mut n = 0usize;
    let mut scratch = [0u8; MAP_LEN / 8];
    for &(x, y, k) in &starts[..ns] {
        let (x, y, k) = (i32::from(x), i32::from(y), usize::from(k));
        out[n] = Point {
            x: x as u16,
            y: y as u16,
        };
        n += 1;
        if k + 2 <= share || share >= MIN_SPACE {
            let stride = if k + 2 <= share {
                1
            } else {
                k.div_ceil(share - 3)
            };
            let mut idx = 0usize;
            trace(set, class, x, y, &mut scratch, &mut |cx, cy| {
                idx += 1;
                // The last corner is the start vertex: always kept.
                if idx.is_multiple_of(stride) || idx == k {
                    out[n] = Point {
                        x: cx as u16,
                        y: cy as u16,
                    };
                    n += 1;
                }
            });
        } else {
            // Bounding quad, clockwise from the start's corner row.
            let (mut x0, mut y0, mut x1, mut y1) = (x, y, x, y);
            trace(set, class, x, y, &mut scratch, &mut |cx, cy| {
                x0 = x0.min(cx);
                y0 = y0.min(cy);
                x1 = x1.max(cx);
                y1 = y1.max(cy);
            });
            n -= 1;
            let i = usize::from(res.regions);
            res.quad_mask[i / 64] |= 1 << (i % 64);
            res.quads += 1;
            for (px, py) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)] {
                out[n] = Point {
                    x: px as u16,
                    y: py as u16,
                };
                n += 1;
            }
        }
        out[n] = Point::BREAK;
        n += 1;
        res.regions += 1;
    }
    res.used = n;
    res
}

/// Call `f(x, y, corners, area2)` once per boundary loop of `class`, in
/// raster order of the loop's first top edge.
fn for_each_loop(
    set: &MaskSet,
    class: u8,
    seen: &mut [u8; MAP_LEN / 8],
    mut f: impl FnMut(i32, i32, usize, i64),
) {
    for y in 0..MAP_H as i32 {
        for x in 0..MAP_W as i32 {
            if !inside(set, class, x, y) || inside(set, class, x, y - 1) {
                continue;
            }
            let i = y as usize * MAP_W + x as usize;
            if seen[i / 8] & (1 << (i % 8)) != 0 {
                continue;
            }
            let (k, area2) = trace(set, class, x, y, seen, &mut |_, _| {});
            f(x, y, k, area2);
        }
    }
}

/// Source-frame pixel of a class-map lattice point, through the coarse
/// input's letterbox.  Clamping: a point inside the letterbox PAD (the model
/// may label pad pixels) is pulled to the frame edge - `saturating_sub` of
/// the pad gives 0 on the top/left, `min(frame_w/h)` caps the bottom/right -
/// so an outline never leaves the frame; such a point is an edge artefact
/// of the pad, not picture content.  Integer division rounds toward the
/// top-left (at most one source pixel per model pixel of error).
pub fn to_frame(set: &MaskSet, p: Point) -> (u32, u32) {
    let w = u64::from(set.w.max(1));
    let h = u64::from(set.h.max(1));
    let mx = u64::from(p.x) * u64::from(set.in_w) / w;
    let my = u64::from(p.y) * u64::from(set.in_h) / h;
    let s = u64::from(set.lb.scale_x1000.max(1));
    let fx = mx.saturating_sub(u64::from(set.lb.pad_x)) * 1000 / s;
    let fy = my.saturating_sub(u64::from(set.lb.pad_y)) * 1000 / s;
    (
        fx.min(u64::from(set.frame_w)) as u32,
        fy.min(u64::from(set.frame_h)) as u32,
    )
}

/// Class 0 of the segmentation map is BACKGROUND: never filled or
/// outlined.  NXUI `video classes=` entry i names seg class i+1 (fix round
/// 1, Task 10).  Returns the entry index for `class`, `None` for background.
pub fn seg_entry(class: u8) -> Option<usize> {
    (class != 0).then(|| usize::from(class) - 1)
}
