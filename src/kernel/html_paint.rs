//! Draws a part of a laid-out HTML page: child of `html_page.rs` (2026-12-29).

use alloc::vec::Vec;

use super::css::Style;
use super::glyph::{Cache, Glyphs};
use super::layout::{font, Item, Layout, What};
use super::{Area, DocError, Pic, Picture, Work};

/// Pictures in the size they are shown in, most of them at once.
#[derive(Default)]
pub struct Scaled {
    kept: Vec<(u32, i32, i32, Vec<u32>)>,
    pixels: usize,
}

const MAX_KEPT: usize = 8 * 1024 * 1024;

impl Scaled {
    /// `None` = take the pixels of the picture itself.
    fn get(
        &mut self,
        number: u32,
        p: &Picture,
        w: i32,
        h: i32,
        work: &mut Work<'_>,
    ) -> Result<Option<&[u32]>, DocError> {
        if (p.w as i32, p.h as i32) == (w, h) {
            return Ok(None);
        }
        let same = |k: &(u32, i32, i32, Vec<u32>)| (k.0, k.1, k.2) == (number, w, h);
        let at = match self.kept.iter().position(same) {
            Some(i) => i,
            None => {
                let size = w as usize * h as usize;
                if self.pixels + size > MAX_KEPT {
                    self.wipe();
                }
                if size > MAX_KEPT || self.kept.try_reserve(1).is_err() {
                    return Ok(None);
                }
                let Some(px) = average(p, w as usize, h as usize, work)? else {
                    return Ok(None);
                };
                self.kept.push((number, w, h, px));
                self.pixels += size;
                self.kept.len() - 1
            }
        };
        Ok(Some(&self.kept[at].3))
    }

    /// Overwrite and drop them all.
    pub fn wipe(&mut self) {
        for (.., px) in &mut self.kept {
            super::erase(px);
        }
        self.kept.clear();
        self.pixels = 0;
    }
}

/// The picture in another size: every pixel is the mean of what it covers.
/// A larger one repeats pixels.
fn average(
    p: &Picture,
    w: usize,
    h: usize,
    work: &mut Work<'_>,
) -> Result<Option<Vec<u32>>, DocError> {
    let mut out = Vec::new();
    if out.try_reserve_exact(w * h).is_err() {
        return Ok(None);
    }
    let range = |i: usize, n: usize, of: usize| {
        let a = i * of / n;
        (a, ((i + 1) * of / n).max(a + 1).min(of))
    };
    for y in 0..h {
        let (y0, y1) = range(y, h, p.h);
        for _ in y0..y1 {
            work.pay(p.w.max(w) as u64)?;
        }
        for x in 0..w {
            let (x0, x1) = range(x, w, p.w);
            let (mut a, mut rgb) = (0u64, [0u64; 3]);
            for row in y0..y1 {
                for px in &p.px[row * p.w + x0..row * p.w + x1] {
                    let alpha = u64::from(px >> 24);
                    a += alpha;
                    for (sum, shift) in rgb.iter_mut().zip([16, 8, 0]) {
                        *sum += u64::from(px >> shift & 0xFF) * alpha;
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u64;
            let c = rgb.map(|v| if a == 0 { 0 } else { ((v + a / 2) / a) as u32 });
            out.push((((a + n / 2) / n) as u32) << 24 | c[0] << 16 | c[1] << 8 | c[2]);
        }
    }
    Ok(Some(out))
}

fn blend(under: u32, over: u32, cover: u32) -> u32 {
    let a = (over >> 24) * cover / 255;
    let mix = |shift: u32| {
        let (u, o) = (under >> shift & 0xFF, over >> shift & 0xFF);
        ((u * (255 - a) + o * a + 127) / 255) << shift
    };
    0xFF00_0000 | mix(16) | mix(8) | mix(0)
}

/// The part of the page that is drawn: `w` x `h` from (0, `y`).
pub struct Band {
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
    /// Pixels drawn that nobody paid for yet.
    spent: u64,
}

impl Band {
    pub fn new(y: i32, w: i32, h: i32, back: u32) -> Result<Self, DocError> {
        let mut px = Vec::new();
        let n = w as usize * h as usize;
        px.try_reserve_exact(n).map_err(|_| DocError::NoMemory)?;
        px.resize(n, blend(0xFFFF_FFFF, back, 255));
        Ok(Self {
            y,
            w,
            h,
            px,
            spent: 0,
        })
    }

    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        if color >> 24 == 0 {
            return;
        }
        let (x0, x1) = (x.clamp(0, self.w), x.saturating_add(w).clamp(0, self.w));
        let y = y - self.y;
        let rows = y.clamp(0, self.h)..y.saturating_add(h).clamp(0, self.h);
        self.spent += rows.len() as u64 * (16 + (x1 - x0).max(0) as u64);
        for row in rows {
            let at = (row * self.w) as usize;
            let Some(line) = self.px.get_mut(at + x0 as usize..at + x1.max(x0) as usize) else {
                return;
            };
            if color >> 24 == 255 {
                line.fill(color);
            } else {
                line.iter_mut().for_each(|p| *p = blend(*p, color, 255));
            }
        }
    }

    pub fn frame(&mut self, x: i32, y: i32, w: i32, h: i32, b: [u8; 4], c: [u32; 4]) {
        let [t, r, u, l] = b.map(i32::from);
        self.fill(x, y, w, t.min(h), c[0]);
        self.fill(x, y + h - u.min(h), w, u.min(h), c[2]);
        self.fill(x, y + t, l, h - t - u, c[3]);
        self.fill(x + w - r, y + t, r, h - t - u, c[1]);
    }
}

pub struct Parts<'a> {
    pub layout: &'a Layout,
    pub styles: &'a [Style],
    pub pics: &'a [Pic],
    pub scaled: &'a mut Scaled,
    pub cache: &'a mut Cache,
    pub fonts: &'a mut dyn Glyphs,
}

/// `marked`: places to put a frame around.
pub fn draw<'m>(
    p: &mut Parts<'_>,
    band: &mut Band,
    marked: impl Iterator<Item = &'m Area>,
    work: &mut Work<'_>,
) -> Result<(), DocError> {
    let (top, bottom) = (band.y, band.y + band.h);
    for it in &p.layout.items {
        work.pay(1 + core::mem::take(&mut band.spent))?;
        let s = p.styles.get(it.node as usize).unwrap_or(&Style::FIRST);
        match &it.what {
            What::Box {
                w,
                h,
                back,
                border,
                edge,
            } => {
                if it.y < bottom && it.y.saturating_add(*h) > top {
                    band.fill(it.x, it.y, *w, *h, *back);
                    band.frame(it.x, it.y, *w, *h, *border, *edge);
                }
            }
            What::Text { from, to, w } => {
                // Letters may reach over their line, but not by a whole size.
                if it.y - 2 * s.size < bottom && it.y + s.size > top {
                    let text = &p.layout.text[*from as usize..*to as usize];
                    words(p.cache, p.fonts, band, it, s, text, *w, work)?;
                }
            }
            What::Picture { pic, w, h } => {
                if it.y < bottom && it.y.saturating_add(*h) > top {
                    picture(p, band, it, *pic, *w, *h, work)?;
                }
            }
        }
    }
    for a in marked {
        work.pay(1 + core::mem::take(&mut band.spent))?;
        band.frame(a.x - 2, a.y - 2, a.w + 4, a.h + 4, [2; 4], [0xFF1A_73E8; 4]);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)] // the parts of the page, borrowed one by one
fn words(
    cache: &mut Cache,
    fonts: &mut dyn Glyphs,
    band: &mut Band,
    it: &Item,
    s: &Style,
    text: &str,
    w: i32,
    work: &mut Work<'_>,
) -> Result<(), DocError> {
    let font = font(s);
    let mut pen = it.x;
    for c in text.chars() {
        // A letter leans or reaches back by less than its size.
        if pen >> 6 > band.w + 2 * s.size {
            break;
        }
        cache.get(c, font, fonts);
        work.pay(1 + core::mem::take(&mut cache.made) as u64)?;
        let m = cache.get(c, font, fonts);
        let (x0, y0) = ((pen + 32 >> 6) + m.x, it.y + m.y - band.y);
        pen = pen.saturating_add(m.advance).min(i32::MAX - 32);
        if m.w == 0 || x0 >= band.w {
            continue;
        }
        work.pay(m.alpha.len() as u64)?;
        for (y, row) in (y0..).zip(m.alpha.chunks_exact(m.w)) {
            if !(0..band.h).contains(&y) {
                continue;
            }
            for (x, cover) in (x0..).zip(row) {
                if *cover != 0 && (0..band.w).contains(&x) {
                    let px = &mut band.px[(y * band.w + x) as usize];
                    *px = blend(*px, s.color, u32::from(*cover));
                }
            }
        }
    }
    let thick = (s.size / 14).max(1);
    let (x, w) = (it.x >> 6, (w >> 6).max(1));
    if s.underline {
        band.fill(x, it.y + (s.size / 10).max(1), w, thick, s.color);
    }
    if s.strike {
        band.fill(x, it.y - s.size * 3 / 10, w, thick, s.color);
    }
    Ok(())
}

fn picture(
    p: &mut Parts<'_>,
    band: &mut Band,
    it: &Item,
    number: u32,
    w: i32,
    h: i32,
    work: &mut Work<'_>,
) -> Result<(), DocError> {
    let Some(Pic::Ready(pic)) = p.pics.get(number as usize) else {
        // Its place, until it is here.
        band.fill(it.x, it.y, w, h, 0xFFEE_EEEE);
        band.frame(it.x, it.y, w, h, [1; 4], [0xFFCC_CCCC; 4]);
        return Ok(());
    };
    if pic.w == 0 || pic.h == 0 {
        return Ok(());
    }
    let ready = p.scaled.get(number, pic, w, h, work)?;
    for y in it.y.max(band.y)..(it.y + h).min(band.y + band.h) {
        let row = (y - it.y) as usize;
        let cols = it.x.max(0)..(it.x + w).min(band.w);
        work.pay(16 + cols.len() as u64)?;
        for x in cols {
            let col = (x - it.x) as usize;
            let c = match ready {
                Some(px) => px[row * w as usize + col],
                // In its own size, or too large to keep in another.
                None => pic.px[row * pic.h / h as usize * pic.w + col * pic.w / w as usize],
            };
            let px = &mut band.px[((y - band.y) * band.w + x) as usize];
            *px = blend(*px, c, 255);
        }
    }
    Ok(())
}
