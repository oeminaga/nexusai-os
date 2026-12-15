//! Sharp enlargement of the builtin bitmap font (pure leaf, host-testable).
//!
//! Edge Neo is one 8×16 one-bit strike.  Until 2026-11-29 every larger size
//! was that bitmap run through bilinear + sharpen (`font_raster`), which
//! draws a diagonal as a soft wavy staircase — most visible in the large
//! vital values of the monitor screens.  This module enlarges a glyph from
//! its OUTLINE instead:
//!
//! 1. the exact pixel-edge contours of the bitmap (ink 8-connected);
//! 2. only staircase runs are replaced by the straight line through the step
//!    midpoints, with a half-pixel blend into the neighbouring straight edge;
//! 3. the polygons are filled into the same cell, `gw*scale × char_h*scale`.
//!
//! Stems, bars, counters and stroke ends stay exactly where the bitmap has
//! them, so a glyph keeps its topology at every scale.  That is the reason
//! for this method: ordinary curve tracing (potrace) on an 8×16 bitmap closed
//! the waist of `8` — `98` read as `90` — and turned `R` into `A` (host
//! specimen, 2026-11-29), which a monitor screen cannot have.  Advance and
//! height do not change, so the value-fit and never-cut logic of the medical
//! widgets (`vitals_bus::fit_scale`) is untouched.
//!
//! All geometry is integer: contour coordinates are in half pixels, the fill
//! is in 1/256 output pixels.  No float, no table, no generated data.

use alloc::vec::Vec;

/// Vertical samples per output row.  Horizontal coverage is exact per sample
/// row, so 8 rows give 45° and 2:1 edges an even ramp at every scale.
const SUB: i64 = 8;

/// E, S, W, N with y down: a contour runs clockwise, ink on its right.
const DIRS: [(i32, i32); 4] = [(1, 0), (0, 1), (-1, 0), (0, -1)];

/// A step edge is exactly one pixel long (half-pixel units).
const STEP_LEN: i32 = 2;
/// The longest edge that still counts as part of a staircase run (2 px): a
/// 2:1 slope is straightened, the underside of a `T` bar is not.
const RUN_MAX: i32 = 4;
/// How far a staircase blends into the straight edge next to it (0.5 px).
const ENTRY: i32 = 1;

type Pt = (i32, i32);

/// Exact pixel-edge contours of the glyph, collinear vertices merged, in
/// PIXEL units.  `rows[r]` bit `c` (LSB = leftmost column) is ink.
fn contours(rows: &[u16], gw: usize, char_h: usize) -> Vec<Vec<Pt>> {
    let ink = |r: i32, c: i32| -> bool {
        r >= 0
            && c >= 0
            && (r as usize) < char_h.min(rows.len())
            && (c as usize) < gw.min(16)
            && rows[r as usize] & (1u16 << c as usize) != 0
    };
    let vw = gw + 1;
    let vh = char_h + 1;
    // Outgoing boundary edges per grid vertex, one bit per direction.
    let mut out = alloc::vec![0u8; vw * vh];
    let at = |x: i32, y: i32| y as usize * vw + x as usize;
    for r in 0..char_h as i32 {
        for c in 0..gw as i32 {
            if !ink(r, c) {
                continue;
            }
            if !ink(r - 1, c) {
                out[at(c, r)] |= 1; // top edge, east
            }
            if !ink(r, c + 1) {
                out[at(c + 1, r)] |= 2; // right edge, south
            }
            if !ink(r + 1, c) {
                out[at(c + 1, r + 1)] |= 4; // bottom edge, west
            }
            if !ink(r, c - 1) {
                out[at(c, r + 1)] |= 8; // left edge, north
            }
        }
    }
    let mut polys = Vec::new();
    for start in 0..out.len() {
        while out[start] != 0 {
            let mut d = out[start].trailing_zeros() as usize;
            out[start] &= !(1 << d);
            let mut v: Pt = ((start % vw) as i32, (start / vw) as i32);
            let mut pts: Vec<Pt> = Vec::new();
            let mut dirs: Vec<usize> = Vec::new();
            pts.push(v);
            dirs.push(d);
            loop {
                v = (v.0 + DIRS[d].0, v.1 + DIRS[d].1);
                let cell = &mut out[at(v.0, v.1)];
                // Where two ink pixels touch only at a corner, the LEFT turn
                // keeps them joined: a one-pixel diagonal stays one stroke.
                let pick = [(d + 3) % 4, d, (d + 1) % 4]
                    .into_iter()
                    .find(|nd| *cell & (1 << nd) != 0);
                let Some(nd) = pick else {
                    break; // back at the start: the loop is closed
                };
                *cell &= !(1 << nd);
                d = nd;
                pts.push(v);
                dirs.push(d);
            }
            let n = pts.len();
            let merged: Vec<Pt> = (0..n)
                .filter(|&i| dirs[i] != dirs[(i + n - 1) % n])
                .map(|i| pts[i])
                .collect();
            polys.push(merged);
        }
    }
    polys
}

/// Straighten the staircase runs of one contour.  In: pixel units.  Out:
/// HALF-pixel units.
fn straighten(poly: &[Pt]) -> Vec<Pt> {
    let n = poly.len();
    let p: Vec<Pt> = poly.iter().map(|&(x, y)| (x * 2, y * 2)).collect();
    if n < 4 {
        return p;
    }
    let nx = |i: usize| (i + 1) % n;
    let pv = |i: usize| (i + n - 1) % n;
    let e: Vec<Pt> = (0..n)
        .map(|i| (p[nx(i)].0 - p[i].0, p[nx(i)].1 - p[i].1))
        .collect();
    let len: Vec<i32> = e.iter().map(|d| d.0.abs() + d.1.abs()).collect();
    // Turn at vertex i, between the edge arriving and the edge leaving.
    let turn: Vec<i32> = (0..n)
        .map(|i| (e[pv(i)].0 * e[i].1 - e[pv(i)].1 * e[i].0).signum())
        .collect();
    // A zigzag edge turns one way at its start and the other at its end.
    let zig: Vec<bool> = (0..n).map(|i| turn[i] != turn[nx(i)]).collect();
    let core: Vec<bool> = (0..n)
        .map(|i| {
            zig[i]
                && len[i] == STEP_LEN
                && ((zig[pv(i)] && len[pv(i)] <= RUN_MAX) || (zig[nx(i)] && len[nx(i)] <= RUN_MAX))
        })
        .collect();
    let step: Vec<bool> = (0..n)
        .map(|i| core[i] || (zig[i] && len[i] <= RUN_MAX && core[pv(i)] && core[nx(i)]))
        .collect();
    let mut out: Vec<Pt> = Vec::with_capacity(n * 2);
    let mut push = |q: Pt| {
        if out.last() != Some(&q) {
            out.push(q);
        }
    };
    for i in 0..n {
        if step[i] {
            push((p[i].0 + e[i].0 / 2, p[i].1 + e[i].1 / 2));
            continue;
        }
        let u = (e[i].0.signum(), e[i].1.signum());
        let c = (len[i] / 2).min(ENTRY);
        if step[pv(i)] {
            push((p[i].0 + u.0 * c, p[i].1 + u.1 * c));
        } else {
            push(p[i]);
        }
        if step[nx(i)] {
            let q = p[nx(i)];
            push((q.0 - u.0 * c, q.1 - u.1 * c));
        }
    }
    out
}

/// Coverage map (0..=255, row-major) of the glyph enlarged `scale` times,
/// with `pad` empty pixels on every side: `gw*scale + 2*pad` wide,
/// `char_h*scale + 2*pad` high — the layout of `font.rs`'s glyph atlas.
pub fn coverage(rows: &[u16], gw: usize, char_h: usize, scale: usize, pad: usize) -> Vec<u8> {
    let scale = scale.max(1);
    let ow = gw * scale + 2 * pad;
    let oh = char_h * scale + 2 * pad;
    let mut data = alloc::vec![0u8; ow * oh];
    // Polygon edges in 1/256 output pixels.  A half-pixel unit is
    // `scale * 128`, so every vertex y is a multiple of 128 and no sample
    // row (16 + 32k within a pixel) ever passes through a vertex.
    let fx = |h: i32| i64::from(h) * scale as i64 * 128 + pad as i64 * 256;
    let mut edges: Vec<(i64, i64, i64, i64)> = Vec::new();
    for poly in contours(rows, gw, char_h) {
        let s = straighten(&poly);
        let n = s.len();
        for i in 0..n {
            let (a, b) = (s[i], s[(i + 1) % n]);
            if a.1 != b.1 {
                edges.push((fx(a.0), fx(a.1), fx(b.0), fx(b.1)));
            }
        }
    }
    if edges.is_empty() {
        return data;
    }
    let mut acc = alloc::vec![0i64; ow];
    let mut xs: Vec<i64> = Vec::new();
    for oy in 0..oh {
        acc.iter_mut().for_each(|a| *a = 0);
        for k in 0..SUB {
            let ys = oy as i64 * 256 + (2 * k + 1) * 256 / (2 * SUB);
            xs.clear();
            for &(x0, y0, x1, y1) in &edges {
                if (y0 <= ys) != (y1 <= ys) {
                    xs.push(x0 + (ys - y0) * (x1 - x0) / (y1 - y0));
                }
            }
            xs.sort_unstable();
            // Even-odd: a counter is a contour inside a contour.
            for pair in xs.chunks_exact(2) {
                let (xa, xb) = (pair[0].max(0), pair[1].min(ow as i64 * 256));
                if xb <= xa {
                    continue;
                }
                let first = (xa / 256) as usize;
                let last = (((xb - 1) / 256) as usize).min(ow - 1);
                for (px, cell) in acc.iter_mut().enumerate().take(last + 1).skip(first) {
                    let lo = xa.max(px as i64 * 256);
                    let hi = xb.min((px as i64 + 1) * 256);
                    *cell += hi - lo;
                }
            }
        }
        for (px, &a) in acc.iter().enumerate() {
            data[oy * ow + px] = ((a * 255 + 128 * SUB) / (256 * SUB)).clamp(0, 255) as u8;
        }
    }
    data
}
