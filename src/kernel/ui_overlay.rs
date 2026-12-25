//! Drawings over the picture of an NXUI `camera` widget (2026-12-18, owner:
//! "python ui/nxui should be able to put overlay over the hdmi input
//! streaming").  Pure leaf - `core` + `alloc` only: the text form a script
//! hands over (`app.overlay(id, shapes)` in `ui.py`, carried by
//! `app.set(id, 'overlay:...')`), its bounded parser, and the painter that
//! puts the shapes into rows of the scaled picture BEFORE they reach the
//! screen - picture and drawing arrive as one frame, never the picture
//! first and the drawing a moment later.  Host tests `tests/ui_frame_tests.rs`.
//!
//! Positions are in THOUSANDTHS of the camera picture (0 = left / top edge,
//! 1000 = right / bottom edge), so a script places a box on what it saw in
//! the frame without knowing the widget's size, the screen mode or the fit;
//! with `fit=cover` a shape outside the shown part is cut, with `mirror=on`
//! it is flipped with the picture.
//!
//! One shape per line (`\n` or `;` between them, blank lines skipped):
//!
//! ```text
//! rect <x> <y> <w> <h> [#color [thickness]]      outline, default #00ff00 2
//! fill <x> <y> <w> <h> [#color [percent]]        tinted area, default #000000 50
//! line <x1> <y1> <x2> <y2> [#color [thickness]]  default #00ff00 2
//! text <x> <y> <#color> <size> <words...>        size 1..4, at most 64 bytes
//! ```
//!
//! Bounds: [`MAX_SHAPES`] shapes, [`MAX_SRC`] bytes of description,
//! thickness 1..=16 screen pixels, so a script cannot make a frame cost
//! more than a fixed amount of work.  The glyphs of `text` are drawn by the
//! engine (this leaf has no font); [`Map::point`] says where.

use alloc::string::String;
use alloc::vec::Vec;

/// Most shapes of one overlay.
pub const MAX_SHAPES: usize = 64;
/// Longest `text` of one shape, in bytes.
pub const MAX_TEXT: usize = 64;
/// Longest overlay description, in bytes.
pub const MAX_SRC: usize = 8192;
/// Largest line / outline thickness, in screen pixels.
pub const MAX_THICK: u8 = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    /// Outline of a box.
    Rect {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        color: u32,
        thick: u8,
    },
    /// A box tinted with `color` at `percent` (100 = solid).
    Fill {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        color: u32,
        percent: u8,
    },
    Line {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        color: u32,
        thick: u8,
    },
    /// Words starting at a point; `size` is the font scale 1..=4.
    Text {
        x: i32,
        y: i32,
        color: u32,
        size: u8,
        text: String,
    },
}

/// The shapes a script put over one `camera` widget.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Overlay {
    pub shapes: Vec<Shape>,
}

impl Overlay {
    /// Overwrite the words before the memory is freed (interpreter reset,
    /// 2026-12-24): a label can be a patient's name.
    pub fn forget(&mut self) {
        for s in &mut self.shapes {
            if let Shape::Text { text, .. } = s {
                zeroize::Zeroize::zeroize(text);
            }
        }
        self.shapes.clear();
    }
}

/// `#rgb` or `#rrggbb` as opaque ARGB.
fn color(tok: &str) -> Option<u32> {
    let hex = tok.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        3 => {
            let (r, g, b) = (v >> 8 & 0xF, v >> 4 & 0xF, v & 0xF);
            Some(0xFF00_0000 | (r * 17) << 16 | (g * 17) << 8 | (b * 17))
        }
        6 => Some(0xFF00_0000 | v),
        _ => None,
    }
}

/// A position or size in thousandths: 0..=1000, plain digits.
fn milli(tok: &str) -> Option<i32> {
    if tok.is_empty() || tok.len() > 4 || !tok.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    tok.parse::<i32>().ok().filter(|v| *v <= 1000)
}

fn small(tok: &str, lo: u8, hi: u8) -> Option<u8> {
    if tok.is_empty() || tok.len() > 3 || !tok.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    tok.parse::<u8>().ok().filter(|v| (lo..=hi).contains(v))
}

/// `[#color [n]]` at the end of a shape line; nothing may follow.
fn tail<'a>(
    mut it: impl Iterator<Item = &'a str>,
    def_color: u32,
    def_n: u8,
    lo: u8,
    hi: u8,
) -> Option<(u32, u8)> {
    let c = match it.next() {
        None => return Some((def_color, def_n)),
        Some(t) => color(t)?,
    };
    let n = match it.next() {
        None => def_n,
        Some(t) => small(t, lo, hi)?,
    };
    it.next().is_none().then_some((c, n))
}

fn shape(line: &str) -> Option<Shape> {
    const GREEN: u32 = 0xFF00_FF00;
    let (verb, rest) = line.split_once(char::is_whitespace)?;
    if verb == "text" {
        // Four fields, then the words as they are (inner blanks kept).
        let mut rest = rest.trim_start();
        let mut field = || {
            let (f, r) = rest.split_once(char::is_whitespace)?;
            rest = r.trim_start();
            Some(f)
        };
        let (x, y) = (milli(field()?)?, milli(field()?)?);
        let c = color(field()?)?;
        let size = small(field()?, 1, 4)?;
        let text = rest.trim_end();
        if text.is_empty() || text.len() > MAX_TEXT || text.chars().any(char::is_control) {
            return None;
        }
        return Some(Shape::Text {
            x,
            y,
            color: c,
            size,
            text: String::from(text),
        });
    }
    let mut it = rest.split_whitespace();
    let mut n = || milli(it.next()?);
    let (a, b, c, d) = (n()?, n()?, n()?, n()?);
    match verb {
        "rect" => {
            let (color, thick) = tail(it, GREEN, 2, 1, MAX_THICK)?;
            Some(Shape::Rect {
                x: a,
                y: b,
                w: c,
                h: d,
                color,
                thick,
            })
        }
        "fill" => {
            let (color, percent) = tail(it, 0xFF00_0000, 50, 0, 100)?;
            Some(Shape::Fill {
                x: a,
                y: b,
                w: c,
                h: d,
                color,
                percent,
            })
        }
        "line" => {
            let (color, thick) = tail(it, GREEN, 2, 1, MAX_THICK)?;
            Some(Shape::Line {
                x1: a,
                y1: b,
                x2: c,
                y2: d,
                color,
                thick,
            })
        }
        _ => None,
    }
}

/// Parse an overlay description.  `Err(())` for anything this file does not
/// describe - the whole description is refused, never a part of it drawn.
/// An empty description is an empty overlay (nothing drawn).
pub fn parse(src: &str) -> Result<Overlay, ()> {
    if src.len() > MAX_SRC {
        return Err(());
    }
    let mut shapes = Vec::new();
    for line in src.split(['\n', ';']) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if shapes.len() == MAX_SHAPES {
            return Err(());
        }
        shapes.push(shape(line).ok_or(())?);
    }
    Ok(Overlay { shapes })
}

/// Where the picture is on its own drawn area: the frame size, the shown
/// part of it (`ui_frame::window`), the drawn size and the mirror flag.
#[derive(Clone, Copy, Debug)]
pub struct Map {
    pub frame_w: usize,
    pub frame_h: usize,
    /// Shown part of the frame: x, y, w, h in source pixels.
    pub win: (usize, usize, usize, usize),
    pub dst_w: usize,
    pub dst_h: usize,
    pub mirror: bool,
}

impl Map {
    fn axis(p: i32, frame: usize, w0: usize, wn: usize, dst: usize) -> i64 {
        let src = i64::from(p) * frame as i64 / 1000;
        (src - w0 as i64) * dst as i64 / (wn.max(1) as i64)
    }

    /// Column of the EDGE at `p` thousandths (may lie outside the picture).
    fn edge_x(&self, p: i32) -> i64 {
        let x = Self::axis(p, self.frame_w, self.win.0, self.win.2, self.dst_w);
        if self.mirror {
            self.dst_w as i64 - x
        } else {
            x
        }
    }

    fn edge_y(&self, p: i32) -> i64 {
        Self::axis(p, self.frame_h, self.win.1, self.win.3, self.dst_h)
    }

    /// Pixel of the POINT at (`x`, `y`) thousandths, relative to the drawn
    /// picture's top-left corner (may lie outside it).
    pub fn point(&self, x: i32, y: i32) -> (i64, i64) {
        let px = Self::axis(x, self.frame_w, self.win.0, self.win.2, self.dst_w);
        let px = if self.mirror {
            self.dst_w as i64 - 1 - px
        } else {
            px
        };
        (px, self.edge_y(y))
    }

    /// The box `x, y, w, h` (thousandths) as `[x0, x1) x [y0, y1)` pixels.
    fn span(&self, x: i32, y: i32, w: i32, h: i32) -> (i64, i64, i64, i64) {
        let (a, b) = (self.edge_x(x), self.edge_x(x + w));
        (a.min(b), a.max(b), self.edge_y(y), self.edge_y(y + h))
    }
}

/// One band of the picture: rows `y0 .. y0 + rows`, `w` pixels a row.
struct Band<'a> {
    px: &'a mut [u32],
    w: i64,
    y0: i64,
    rows: i64,
    /// The rows are a LAYER of their own (straight-alpha ARGB, transparent
    /// where nothing is drawn) that a display plane blends over the
    /// picture, not the picture itself.
    layer: bool,
}

impl Band<'_> {
    /// Tint `[x0, x1) x [y0, y1)` (picture pixels) with `color`.
    fn tint(&mut self, x0: i64, x1: i64, y0: i64, y1: i64, color: u32, percent: u8) {
        let (x0, x1) = (x0.max(0), x1.min(self.w));
        let (y0, y1) = (y0.max(self.y0), y1.min(self.y0 + self.rows));
        if x0 >= x1 || y0 >= y1 || percent == 0 {
            return;
        }
        let a = u32::from(percent.min(100));
        for y in y0..y1 {
            let at = ((y - self.y0) * self.w + x0) as usize;
            let Some(row) = self.px.get_mut(at..at + (x1 - x0) as usize) else {
                return;
            };
            if a == 100 {
                row.fill(color | 0xFF00_0000);
                continue;
            }
            if self.layer {
                // "Over" on a straight-alpha layer: what the plane's blend
                // with the picture then gives is the tint of the picture.
                let sa = (a * 255 + 50) / 100;
                for p in row {
                    let da = *p >> 24;
                    if da == 0 {
                        *p = (sa << 24) | (color & 0x00FF_FFFF);
                        continue;
                    }
                    let rest = da * (255 - sa);
                    let oa = sa + (rest + 127) / 255;
                    let mix = |sh: u32| {
                        let (c, o) = (color >> sh & 0xFF, *p >> sh & 0xFF);
                        (((c * sa * 255 + o * rest) / (oa * 255)).min(255)) << sh
                    };
                    *p = (oa.min(255) << 24) | mix(16) | mix(8) | mix(0);
                }
                continue;
            }
            for p in row {
                let mix = |sh: u32| {
                    let (c, o) = (color >> sh & 0xFF, *p >> sh & 0xFF);
                    ((c * a + o * (100 - a) + 50) / 100) << sh
                };
                *p = 0xFF00_0000 | mix(16) | mix(8) | mix(0);
            }
        }
    }

    /// A straight line of `thick` pixels between two picture pixels: the
    /// square of that size swept along the segment, one span per row, so
    /// the cost is the band's rows whatever the length.  Coordinates are
    /// doubled inside (half pixels) to keep whole numbers.
    fn line(&mut self, a: (i64, i64), b: (i64, i64), color: u32, thick: u8) {
        let t = i64::from(thick.clamp(1, MAX_THICK));
        let (lo, hi) = if a.1 <= b.1 { (a, b) } else { (b, a) };
        let (dx, dy) = (hi.0 - lo.0, hi.1 - lo.1);
        // Rows the swept square can touch.
        let first = (lo.1 - t).max(self.y0);
        let last = (hi.1 + t).min(self.y0 + self.rows - 1);
        for y in first..=last {
            // Half-pixel rows of the centre line this row sees.
            let (r0, r1) = ((2 * y - t).max(2 * lo.1), (2 * y + t).min(2 * hi.1));
            if r0 > (2 * y + t - 1).min(2 * hi.1) {
                continue;
            }
            let at = |r: i64| {
                if dy == 0 {
                    2 * lo.0
                } else {
                    2 * lo.0 + (r - 2 * lo.1) * dx / dy
                }
            };
            let (mut x0, mut x1) = (at(r0), at(r1));
            if dy == 0 {
                x1 = 2 * hi.0;
            }
            if x0 > x1 {
                core::mem::swap(&mut x0, &mut x1);
            }
            let (x0, x1) = ((x0 - (t - 1)).div_euclid(2), (x1 + (t - 1)).div_euclid(2));
            self.tint(x0, x1 + 1, y, y + 1, color, 100);
        }
    }
}

/// Paint `ov` into rows `y0 .. y0 + rows` of the scaled picture (`out`,
/// `map.dst_w` pixels a row, as `ui_frame::scale_rows` wrote them).  Shapes
/// are drawn in their order, later over earlier; `Text` is skipped (the
/// engine draws glyphs after the rows are on the screen buffer).  Any split
/// of the picture into bands gives the same pixels.
/// Rows `[y0, y1)` of the drawn picture outside which [`paint`] changes no
/// pixel (words are not painted here and do not count).  A caller that
/// paints into a buffer another engine reads (a scanout buffer) cleans the
/// cache for these rows only.  Generous by the thickest line; `None` when
/// nothing is painted.
pub fn rows(ov: &Overlay, map: &Map) -> Option<(usize, usize)> {
    let pad = i64::from(MAX_THICK) + 1;
    let (mut lo, mut hi) = (i64::MAX, i64::MIN);
    for s in &ov.shapes {
        let (ya, yb) = match *s {
            Shape::Rect { x, y, h, .. } | Shape::Fill { x, y, h, .. } => {
                (map.point(x, y).1, map.point(x, y.saturating_add(h)).1)
            }
            Shape::Line { x1, y1, x2, y2, .. } => (map.point(x1, y1).1, map.point(x2, y2).1),
            Shape::Text { .. } => continue,
        };
        lo = lo.min(ya.min(yb) - pad);
        hi = hi.max(ya.max(yb) + pad + 1);
    }
    let (lo, hi) = (lo.max(0), hi.min(map.dst_h as i64));
    (lo < hi).then_some((lo as usize, hi as usize))
}

/// One box per shape, `(x0, x1, y0, y1)` half-open in the drawn picture,
/// outside which [`paint`] changes no pixel for that shape (words excluded,
/// as in [`rows`]).  Generous by the thickest line.  For a caller that
/// cleans the cache for what it painted: the union of ROWS is the whole
/// picture as soon as one line runs top to bottom (33 MiB a frame at 4K,
/// board 2026-12-19), the boxes of a grid are a few thin strips.
pub fn boxes(ov: &Overlay, map: &Map, out: &mut alloc::vec::Vec<(usize, usize, usize, usize)>) {
    let pad = i64::from(MAX_THICK) + 1;
    let (w, h) = (map.dst_w as i64, map.dst_h as i64);
    for s in &ov.shapes {
        let (a, b) = match *s {
            Shape::Rect {
                x, y, w: sw, h: sh, ..
            }
            | Shape::Fill {
                x, y, w: sw, h: sh, ..
            } => (
                map.point(x, y),
                map.point(x.saturating_add(sw), y.saturating_add(sh)),
            ),
            Shape::Line { x1, y1, x2, y2, .. } => (map.point(x1, y1), map.point(x2, y2)),
            Shape::Text { .. } => continue,
        };
        let (x0, x1) = ((a.0.min(b.0) - pad).max(0), (a.0.max(b.0) + pad + 1).min(w));
        let (y0, y1) = ((a.1.min(b.1) - pad).max(0), (a.1.max(b.1) + pad + 1).min(h));
        if x0 < x1 && y0 < y1 {
            out.push((x0 as usize, x1 as usize, y0 as usize, y1 as usize));
        }
    }
}

pub fn paint(ov: &Overlay, map: &Map, y0: usize, rows: usize, out: &mut [u32]) {
    paint_into(ov, map, y0, rows, out, false);
}

/// [`paint`] into a LAYER: `out` holds straight-alpha ARGB rows, transparent
/// (0) where nothing was drawn, for a display plane that blends them over
/// the picture.  Blended so, the result is what [`paint`] gives on the
/// picture itself, to within rounding.  Paint each row once: a second pass
/// over a tinted row tints it again.
pub fn paint_layer(ov: &Overlay, map: &Map, y0: usize, rows: usize, out: &mut [u32]) {
    paint_into(ov, map, y0, rows, out, true);
}

fn paint_into(ov: &Overlay, map: &Map, y0: usize, rows: usize, out: &mut [u32], layer: bool) {
    if map.dst_w == 0 || out.len() < rows * map.dst_w {
        return;
    }
    let mut band = Band {
        px: out,
        w: map.dst_w as i64,
        y0: y0 as i64,
        rows: rows as i64,
        layer,
    };
    for s in &ov.shapes {
        match *s {
            Shape::Fill {
                x,
                y,
                w,
                h,
                color,
                percent,
            } => {
                let (x0, x1, y0, y1) = map.span(x, y, w, h);
                band.tint(x0, x1, y0, y1, color, percent);
            }
            Shape::Rect {
                x,
                y,
                w,
                h,
                color,
                thick,
            } => {
                let (x0, x1, y0, y1) = map.span(x, y, w, h);
                // Inside the box, never thicker than half of it.
                let t = i64::from(thick.clamp(1, MAX_THICK))
                    .min((x1 - x0 + 1) / 2)
                    .min((y1 - y0 + 1) / 2);
                band.tint(x0, x1, y0, y0 + t, color, 100);
                band.tint(x0, x1, y1 - t, y1, color, 100);
                band.tint(x0, x0 + t, y0 + t, y1 - t, color, 100);
                band.tint(x1 - t, x1, y0 + t, y1 - t, color, 100);
            }
            Shape::Line {
                x1,
                y1,
                x2,
                y2,
                color,
                thick,
            } => band.line(map.point(x1, y1), map.point(x2, y2), color, thick),
            Shape::Text { .. } => {}
        }
    }
}
