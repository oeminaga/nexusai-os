//! A small picture to draw on (2026-12-28), child of `pdf_text.rs`: filled
//! shapes, lines and images, for the figures of a PDF page.
//!
//! Not a full PDF renderer: a clip is the box around the clip path, lines are
//! solid, gradients and patterns are plain grey, letters come from the
//! caller's font.  Every loop pays from `budget` and asks `tick`: the shapes
//! come from an untrusted file.

// Coordinates and the six numbers of a matrix have the letters the PDF
// standard gives them.
#![allow(clippy::many_single_char_names)]

use alloc::vec::Vec;

use super::{Mat, PdfError};

/// Pixels and edge steps one picture may cost.
const WORK: u64 = 1_500_000_000;
/// Parts of a pixel row looked at for smooth edges.
const SUB: u8 = 4;

/// `[left, bottom, right, top]` in page units, `y` up.
pub type Area = [f64; 4];

pub fn both(a: &Area, b: &Area) -> Area {
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}

/// The smallest box around all points; `None` without any.
pub fn around(points: impl Iterator<Item = [f64; 2]>) -> Option<Area> {
    points.fold(None, |a: Option<Area>, [x, y]| {
        let a = a.unwrap_or([x, y, x, y]);
        Some([a[0].min(x), a[1].min(y), a[2].max(x), a[3].max(y)])
    })
}

/// One closed or open run of points in page units.
#[derive(Clone, Default)]
pub struct Sub {
    pub pts: Vec<[f64; 2]>,
    pub closed: bool,
}

/// An image: `w * h` pixels, 3 bytes each.  Without `rgb` it is a stencil
/// painted in the current colour.  `alpha` has its own size (0 = opaque).
#[derive(Default)]
pub struct Pic {
    pub w: usize,
    pub h: usize,
    pub rgb: Vec<u8>,
    pub alpha: Vec<u8>,
    pub alpha_size: (usize, usize),
    /// Its mask could not be decoded: it covers more than it should.
    pub partial: bool,
}

impl Pic {
    pub fn weight(&self) -> usize {
        self.rgb.len() + self.alpha.len()
    }
}

/// Square root without `std` (Newton); enough for line widths.
pub fn sqrt(v: f64) -> f64 {
    if v.is_nan() || v <= 0.0 || v.is_infinite() {
        return 0.0;
    }
    let mut r = if v > 1.0 { v } else { 1.0 };
    for _ in 0..64 {
        let next = f64::midpoint(r, v / r);
        if (next - r).abs() <= 1e-9 * next {
            return next;
        }
        r = next;
    }
    r
}

/// A line of width `w` as shapes to fill.
pub fn outline(subs: &[Sub], w: f64) -> Result<Vec<Sub>, PdfError> {
    let mut out = Vec::new();
    for s in subs {
        let n = s.pts.len();
        let sides = if s.closed { n } else { n.saturating_sub(1) };
        out.try_reserve(sides).map_err(|_| PdfError::NoMemory)?;
        for i in 0..sides {
            let (p, q) = (s.pts[i], s.pts[(i + 1) % n]);
            let (dx, dy) = (q[0] - p[0], q[1] - p[1]);
            let len = sqrt(dx * dx + dy * dy);
            if len < 1e-6 {
                continue;
            }
            let (ux, uy) = (dx / len * w / 2.0, dy / len * w / 2.0);
            // Corners are closed by drawing half a width further.
            let a = f64::from(u8::from(s.closed || i > 0));
            let b = f64::from(u8::from(s.closed || i + 1 < sides));
            let (p, q) = (
                [p[0] - ux * a, p[1] - uy * a],
                [q[0] + ux * b, q[1] + uy * b],
            );
            out.push(Sub {
                pts: alloc::vec![
                    [p[0] - uy, p[1] + ux],
                    [q[0] - uy, q[1] + ux],
                    [q[0] + uy, q[1] - ux],
                    [p[0] + uy, p[1] - ux],
                ],
                closed: true,
            });
        }
    }
    Ok(out)
}

struct Edge {
    x: f64,
    slope: f64,
    top: f64,
    end: f64,
    dir: i32,
}

pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub rgb: Vec<u8>,
    /// Left and top of the drawn part of the page, pixels per unit.
    left: f64,
    top: f64,
    sx: f64,
    sy: f64,
    budget: u64,
    cover: Vec<f32>,
}

/// Pixel index of a coordinate, inside `0..=max`.
fn index(v: f64, max: usize) -> usize {
    super::floor(v).min(max)
}

fn real(n: usize) -> f64 {
    f64::from(super::small(n))
}

/// `v` painted over `under`.
fn mix(under: &mut u8, v: u8, a: f32) {
    let u = f32::from(*under);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    // Between two bytes, so it is one.
    {
        *under = (u + (f32::from(v) - u) * a + 0.5) as u8;
    }
}

impl Canvas {
    /// White, `w * h` pixels, showing `area`.
    pub fn new(area: &Area, w: usize, h: usize) -> Result<Self, PdfError> {
        let (pw, ph) = (area[2] - area[0], area[3] - area[1]);
        if w == 0 || h == 0 || pw.is_nan() || ph.is_nan() || pw <= 0.0 || ph <= 0.0 {
            return Err(PdfError::Damaged);
        }
        let mut rgb = Vec::new();
        rgb.try_reserve_exact(w * h * 3)
            .map_err(|_| PdfError::NoMemory)?;
        rgb.resize(w * h * 3, 255);
        Ok(Self {
            w,
            h,
            rgb,
            left: area[0],
            top: area[3],
            sx: real(w) / pw,
            sy: real(h) / ph,
            budget: WORK,
            cover: alloc::vec![0.0; w],
        })
    }

    /// Smallest line that still shows: 0.7 pixels, in page units.
    pub fn hairline(&self) -> f64 {
        0.7 / self.sx.min(self.sy)
    }

    /// Is any of `a` on the canvas?
    pub fn shows(&self, a: &Area) -> bool {
        let right = self.left + real(self.w) / self.sx;
        let bottom = self.top - real(self.h) / self.sy;
        a[0] <= right && a[2] >= self.left && a[1] <= self.top && a[3] >= bottom
    }

    pub fn pay(&mut self, n: u64) -> Result<(), PdfError> {
        self.budget = self.budget.checked_sub(n).ok_or(PdfError::TooBig)?;
        Ok(())
    }

    /// First and last+1 pixel column and row of a box.
    fn window(&self, a: &Area) -> (usize, usize, usize, usize) {
        (
            index((a[0] - self.left) * self.sx, self.w),
            index((a[2] - self.left) * self.sx + 1.0, self.w),
            index((self.top - a[3]) * self.sy, self.h),
            index((self.top - a[1]) * self.sy + 1.0, self.h),
        )
    }

    /// The sides of the shapes in pixels, from the top down.
    fn edges(&mut self, subs: &[Sub]) -> Result<Vec<Edge>, PdfError> {
        let count: usize = subs.iter().map(|s| s.pts.len()).sum();
        self.pay(count as u64 * 16)?;
        let mut edges: Vec<Edge> = Vec::new();
        edges
            .try_reserve_exact(count)
            .map_err(|_| PdfError::NoMemory)?;
        for s in subs {
            for (i, p) in s.pts.iter().enumerate() {
                let q = s.pts[(i + 1) % s.pts.len()];
                let to = |p: &[f64; 2]| ((p[0] - self.left) * self.sx, (self.top - p[1]) * self.sy);
                let ((ax, ay), (bx, by)) = (to(p), to(&q));
                if (ay - by).abs() < 1e-9 {
                    continue;
                }
                let slope = (bx - ax) / (by - ay);
                let (x, top, end, dir) = if ay < by {
                    (ax, ay, by, 1)
                } else {
                    (bx, by, ay, -1)
                };
                edges.push(Edge {
                    x,
                    slope,
                    top,
                    end,
                    dir,
                });
            }
        }
        edges.sort_by(|a, b| a.top.total_cmp(&b.top));
        Ok(edges)
    }

    pub fn fill(
        &mut self,
        subs: &[Sub],
        even_odd: bool,
        color: [u8; 3],
        alpha: f64,
        clip: &Area,
        tick: &mut dyn FnMut() -> bool,
    ) -> Result<(), PdfError> {
        let Some(shape) = around(subs.iter().flat_map(|s| s.pts.iter().copied())) else {
            return Ok(());
        };
        let seen = both(&shape, clip);
        if seen[0] > seen[2] || seen[1] > seen[3] {
            return Ok(());
        }
        let (_, _, y0, y1) = self.window(&seen);
        // Columns are cut at the exact clip, rows at the sub-row.
        let cut = (
            ((seen[0] - self.left) * self.sx).max(0.0),
            ((seen[2] - self.left) * self.sx).min(real(self.w)),
        );
        let rows = (
            (self.top - seen[3]) * self.sy,
            (self.top - seen[1]) * self.sy,
        );
        let edges = self.edges(subs)?;
        let mut next = 0;
        let mut active: Vec<usize> = Vec::new();
        let mut hits: Vec<(f64, i32)> = Vec::new();
        for y in y0..y1 {
            let row = real(y);
            while next < edges.len() && edges[next].top < row + 1.0 {
                active.push(next);
                next += 1;
            }
            active.retain(|i| edges[*i].end > row);
            self.pay(active.len() as u64 * 8 + 8)?;
            if y % 16 == 0 && tick() {
                return Err(PdfError::Cancelled);
            }
            let (mut from, mut to) = (self.w, 0usize);
            for part in 0..SUB {
                let at = row + (f64::from(part) + 0.5) / f64::from(SUB);
                if at < rows.0 || at > rows.1 {
                    continue;
                }
                hits.clear();
                for i in &active {
                    let e = &edges[*i];
                    if e.top <= at && at < e.end {
                        hits.push((e.x + (at - e.top) * e.slope, e.dir));
                    }
                }
                hits.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut wind = 0;
                for k in 0..hits.len().saturating_sub(1) {
                    wind += if even_odd { 1 } else { hits[k].1 };
                    let inside = if even_odd { wind % 2 != 0 } else { wind != 0 };
                    let (a, b) = (hits[k].0.max(cut.0), hits[k + 1].0.min(cut.1));
                    if inside && a < b {
                        let (first, last) = (index(a, self.w), index(b, self.w - 1));
                        from = from.min(first);
                        to = to.max(last + 1);
                        self.pay((last + 1).saturating_sub(first) as u64)?;
                        for c in first..=last {
                            let l = real(c);
                            let part = b.min(l + 1.0) - a.max(l);
                            #[allow(clippy::cast_possible_truncation)] // 0..=1
                            {
                                self.cover[c] += part as f32 / f32::from(SUB);
                            }
                        }
                    }
                }
            }
            for c in from..to {
                #[allow(clippy::cast_possible_truncation)] // 0..=1
                let a = self.cover[c].min(1.0) * alpha as f32;
                self.cover[c] = 0.0;
                let at = (y * self.w + c) * 3;
                for (p, v) in self.rgb[at..at + 3].iter_mut().zip(color) {
                    mix(p, v, a);
                }
            }
        }
        Ok(())
    }

    /// `pic` on the unit square that `m` takes to the page.
    pub fn image(
        &mut self,
        pic: &Pic,
        m: &Mat,
        color: [u8; 3],
        alpha: f64,
        clip: &Area,
        tick: &mut dyn FnMut() -> bool,
    ) -> Result<(), PdfError> {
        let [a, b, c, d, e, f] = m.0;
        let det = a * d - b * c;
        let (aw, ah) = pic.alpha_size;
        let whole = (pic.rgb.is_empty() || pic.rgb.len() == pic.w * pic.h * 3)
            && pic.alpha.len() == aw * ah
            && !(pic.rgb.is_empty() && pic.alpha.is_empty());
        if !det.is_finite() || det.abs() < 1e-9 || !whole {
            return Ok(());
        }
        let corners = [
            [e, f],
            [a + e, b + f],
            [c + e, d + f],
            [a + c + e, b + d + f],
        ];
        let Some(shape) = around(corners.into_iter()) else {
            return Ok(());
        };
        let seen = both(&shape, clip);
        if seen[0] > seen[2] || seen[1] > seen[3] {
            return Ok(());
        }
        let (x0, x1, y0, y1) = self.window(&seen);
        // How many image pixels one drawn pixel covers.
        let (iw, ih) = (real(pic.w.max(aw)), real(pic.h.max(ah)));
        let across = ((d / det).abs() * iw).max((b / det).abs() * ih) / self.sx;
        let down = ((c / det).abs() * iw).max((a / det).abs() * ih) / self.sy;
        let steps = |v: f64| super::small(super::floor(v + 0.99).clamp(1, 6));
        let (nx, ny) = (steps(across), steps(down));
        let cost = u64::from(nx * ny) * 2 + 1;
        for y in y0..y1 {
            if y % 16 == 0 && tick() {
                return Err(PdfError::Cancelled);
            }
            self.pay(x1.saturating_sub(x0) as u64 * cost)?;
            for x in x0..x1 {
                let mut sum = [0u32; 4];
                for i in 0..nx * ny {
                    let px = real(x) + (f64::from(i % nx) + 0.5) / f64::from(nx);
                    let py = real(y) + (f64::from(i / nx) + 0.5) / f64::from(ny);
                    let (gx, gy) = (px / self.sx + self.left, self.top - py / self.sy);
                    if gx < seen[0] || gx > seen[2] || gy < seen[1] || gy > seen[3] {
                        continue;
                    }
                    let (gx, gy) = (gx - e, gy - f);
                    let u = (d * gx - c * gy) / det;
                    // The first row of an image is its top.
                    let v = 1.0 - (a * gy - b * gx) / det;
                    if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                        continue;
                    }
                    let at = |w: usize, h: usize| {
                        index(v * real(h), h - 1) * w + index(u * real(w), w - 1)
                    };
                    let al = if pic.alpha.is_empty() {
                        255
                    } else {
                        u32::from(pic.alpha[at(aw, ah)])
                    };
                    sum[3] += al;
                    if !pic.rgb.is_empty() {
                        let p = at(pic.w, pic.h) * 3;
                        for (total, v) in sum.iter_mut().zip(&pic.rgb[p..p + 3]) {
                            *total += u32::from(*v) * al;
                        }
                    }
                }
                if sum[3] == 0 {
                    continue;
                }
                #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
                let part = sum[3] as f32 / (nx * ny * 255) as f32 * alpha as f32;
                let at = (y * self.w + x) * 3;
                let [red, green, blue, all] = sum;
                let seen = if pic.rgb.is_empty() {
                    color
                } else {
                    [red, green, blue].map(|v| u8::try_from(v / all).unwrap_or(255))
                };
                for (p, v) in self.rgb[at..at + 3].iter_mut().zip(seen) {
                    mix(p, v, part);
                }
            }
        }
        Ok(())
    }
}
