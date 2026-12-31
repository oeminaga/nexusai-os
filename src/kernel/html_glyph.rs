//! Letters of an HTML page at any size: child of `html_page.rs` (2026-12-29).
//!
//! The font packs hold five sizes.  A letter of another size is made from the
//! next larger one by averaging, and kept; slanting makes the italics.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// A letter as the font has it, in a line box `box_h` pixels high.
#[derive(Clone, Default)]
pub struct Raw {
    pub box_h: i32,
    /// From the top of the box to the line the letters stand on.
    pub ascent: i32,
    pub advance: i32,
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub h: usize,
    /// `w * h` coverages.
    pub alpha: Vec<u8>,
}

pub trait Glyphs {
    /// The letter in a box of at least `box_h` pixels when there is one, else
    /// the largest; something for every character.
    fn raw(&mut self, c: char, bold: bool, mono: bool, box_h: i32) -> Raw;
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Font {
    pub size: i32,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
}

/// A letter ready to be drawn.  `advance` in 1/64 pixel; `x` from the pen,
/// `y` from the line the letters stand on.
#[derive(Default)]
pub struct Mask {
    pub advance: i32,
    /// Of the font: how far letters reach over and under the line.
    pub up: i32,
    pub down: i32,
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub alpha: Vec<u8>,
}

#[derive(Default)]
pub struct Cache {
    masks: BTreeMap<(Font, char), Mask>,
    bytes: usize,
    /// Work spent on new letters that nobody paid for yet.
    pub made: usize,
}

const MAX_CACHE: usize = 8 * 1024 * 1024;
/// Italics lean one pixel in five.
const LEAN: f32 = 0.2;

fn floor(v: f32) -> i32 {
    let n = v as i32;
    n - i32::from((n as f32) > v)
}

impl Cache {
    pub fn get(&mut self, c: char, font: Font, from: &mut dyn Glyphs) -> &Mask {
        if self.bytes > MAX_CACHE {
            self.masks.clear();
            self.bytes = 0;
        }
        let (bytes, made) = (&mut self.bytes, &mut self.made);
        self.masks.entry((font, c)).or_insert_with(|| {
            let mask = scale(&from.raw(c, font.bold, font.mono, box_of(font.size)), font);
            *bytes += mask.alpha.len() + 96;
            *made += mask.alpha.len() + 96;
            mask
        })
    }

    /// Width of `s` in 1/64 pixel.
    pub fn width(&mut self, s: &str, font: Font, from: &mut dyn Glyphs) -> i32 {
        s.chars().fold(0i32, |w, c| {
            w.saturating_add(self.get(c, font, from).advance)
        })
    }
}

/// The line box for a font size: the packs count theirs that way.
fn box_of(size: i32) -> i32 {
    (size * 6 + 2) / 5
}

/// One axis of the averaging: the source pixels under target pixel `i` and how
/// much of each, for a picture that starts at `at` and is `by` times smaller.
fn under(i: f32, at: f32, by: f32, n: usize) -> (usize, usize, f32, f32) {
    let (a, b) = ((i - at) * by, (i + 1.0 - at) * by);
    let (a, b) = (a.max(0.0), b.min(n as f32));
    if b <= a {
        return (0, 0, 0.0, 0.0);
    }
    let last = floor(b - 0.0001).max(0) as usize;
    (floor(a) as usize, (last + 1).min(n), a, b)
}

fn scale(raw: &Raw, font: Font) -> Mask {
    let box_h = box_of(font.size);
    let by = raw.box_h.max(1) as f32 / box_h as f32;
    let px = |v: i32| v as f32 / by;
    let up = floor(px(raw.ascent) + 0.5);
    let mut m = Mask {
        advance: floor(px(raw.advance * 64) + 0.5).max(0),
        up,
        down: box_h - up,
        ..Mask::default()
    };
    if raw.w == 0 || raw.h == 0 || raw.alpha.len() < raw.w * raw.h {
        return m;
    }
    let lean = if font.italic { LEAN } else { 0.0 };
    // Target rectangle, from the pen and the line.
    let (top, bottom) = (
        px(raw.y - raw.ascent),
        px(raw.y + raw.h as i32 - raw.ascent),
    );
    let (left, right) = (px(raw.x), px(raw.x + raw.w as i32));
    let y0 = floor(top);
    let y1 = floor(bottom + 0.999);
    let x0 = floor(left - lean * bottom.max(0.0));
    let x1 = floor(right - lean * top.min(0.0) + 0.999);
    let (w, h) = ((x1 - x0).max(0) as usize, (y1 - y0).max(0) as usize);
    let mut alpha = Vec::new();
    if w * h > 1 << 20 || alpha.try_reserve_exact(w * h).is_err() {
        return m;
    }
    let area = by * by;
    for y in y0..y1 {
        let (r0, r1, a, b) = under(y as f32, top, by, raw.h);
        let shift = -lean * (y as f32 + 0.5);
        for x in x0..x1 {
            let (c0, c1, l, r) = under(x as f32 - shift, left, by, raw.w);
            let mut sum = 0.0;
            for row in r0..r1 {
                let tall = (b.min(row as f32 + 1.0) - a.max(row as f32)).max(0.0);
                for col in c0..c1 {
                    let wide = (r.min(col as f32 + 1.0) - l.max(col as f32)).max(0.0);
                    sum += f32::from(raw.alpha[row * raw.w + col]) * tall * wide;
                }
            }
            alpha.push((sum / area + 0.5).min(255.0) as u8);
        }
    }
    (m.x, m.y, m.w, m.alpha) = (x0, y0, w, alpha);
    m
}
