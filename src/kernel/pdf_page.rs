//! Tables and figures of a PDF page (2026-12-28), child of `pdf_text.rs`.
//!
//! A PDF has neither: it has lines, words and pieces of pictures.  Tables are
//! found the two usual ways: by their ruling lines ("lattice"), and where
//! there are none by words that stand in columns ("stream", `ruled` = false:
//! a guess).  A figure is a region where pictures and shapes touch; it is
//! drawn whole, because one diagram is often a hundred pieces.

// Coordinates and the six numbers of a matrix have the letters the PDF
// standard gives them.
#![allow(clippy::many_single_char_names)]

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;

use super::super::png_enc::PngWriter;
use super::draw::{around, both, outline, sqrt, Area, Canvas, Pic, Sub};
use super::{floor, room, small, Frag, Mat, Obj, Pdf, PdfError, Run, State, MAX_FRAGS, WORD_GAP};

const MAX_ITEMS: usize = 8_000;
const MAX_RULES: usize = 2_000;
const MAX_CELLS: usize = 20_000;
const MAX_POINTS: usize = 200_000;
/// Bytes of decoded images kept while one picture is drawn.
const MAX_PICS: usize = 48 * 1024 * 1024;
/// Smallest figure in points: icons, bullets and lines of text made of
/// pictures are smaller.
const MIN_FIGURE: f64 = 36.0;
/// Longest side of a drawn figure in pixels.
const MAX_SIDE: f64 = 2400.0;

/// RGB pixels, width, height.
pub type Pixels = (Vec<u8>, usize, usize);

/// Work to decode an image, from the size its dictionary gives.
fn decode_cost(head: &Obj) -> u64 {
    let [w, h] = [&b"Width"[..], b"Height"].map(|k| head.get(k).uint().unwrap_or(4096));
    w.saturating_mul(h).clamp(1 << 14, 1 << 24) as u64 * 4
}

/// What this leaf cannot do itself.
pub struct Tools {
    /// Baseline JPEG to RGB; one with more pixels than given is refused.
    pub jpeg: fn(&[u8], usize) -> Option<Pixels>,
    /// Width (at most 16) and rows of a character; bit 0 is the left pixel.
    pub glyph: fn(char) -> (usize, [u16; 16]),
}

pub struct Table {
    /// Left, bottom, right, top in points from the lower left corner.
    pub area: Area,
    /// Its columns are marked by lines; false = a guess from the words.
    pub ruled: bool,
    pub caption: String,
    /// Every row has the same number of cells.  A cell over several rows or
    /// columns stands in its first one, the others are empty.  A table
    /// without lines at its sides has one row for each line of text.
    pub rows: Vec<Vec<String>>,
}

impl Table {
    /// Add the table to `out` as CSV: the caption, the rows, an empty line.
    /// A cell a spreadsheet would run as a formula gets a ' in front.
    pub fn to_csv(&self, out: &mut String) -> Result<(), PdfError> {
        if !self.caption.is_empty() {
            csv_cell(&self.caption, out)?;
            out.push('\n');
        }
        for row in &self.rows {
            for (i, c) in row.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                csv_cell(c, out)?;
            }
            out.push('\n');
        }
        room(out, 1)?;
        out.push('\n');
        Ok(())
    }
}

fn csv_cell(s: &str, out: &mut String) -> Result<(), PdfError> {
    room(out, 2 * s.len() + 8)?;
    // -5 is a number; -A1 and -2+3 are not.
    let number = |c: char| c.is_ascii_digit() || matches!(c, '.' | ',' | ' ' | '%');
    let sign = s.starts_with(['+', '-']) && !s[1..].chars().all(number);
    let formula = s.len() > 1 && (sign || s.starts_with(['=', '@']));
    let mark = if formula { "'" } else { "" };
    if s.contains(['"', ',', '\n']) {
        out.push('"');
        out.push_str(mark);
        for (i, part) in s.split('"').enumerate() {
            out.push_str(if i > 0 { "\"\"" } else { "" });
            out.push_str(part);
        }
        out.push('"');
    } else {
        out.push_str(mark);
        out.push_str(s);
    }
    Ok(())
}

pub struct Figure {
    pub area: Area,
    pub caption: String,
    /// Words that are text in the file, not in a picture.
    pub words: String,
    /// The object, when the figure is one upright image and nothing else.
    lone: Option<u32>,
}

#[derive(Default)]
pub struct PageParts {
    pub tables: Vec<Table>,
    pub figures: Vec<Figure>,
    /// The page draws more than this reader looks at.
    pub cut: bool,
}

pub struct Picture {
    /// `jpg` (the file's own bytes) or `png`.
    pub kind: &'static str,
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
    /// Pieces left out: image formats this reader does not decode.
    pub missing: u32,
}

struct Item {
    area: Area,
    image: bool,
    /// Object of an upright image that nothing cuts.
    lone: Option<u32>,
    /// Pixels per point of an image.
    fine: f64,
}

/// A horizontal or vertical line: its place, and from where to where.
#[derive(Clone, Copy)]
struct Rule {
    at: f64,
    from: f64,
    to: f64,
}

/// What the graphics operators of a page add up to.
#[derive(Default)]
pub(super) struct Art {
    canvas: Option<(Canvas, Tools)>,
    items: Vec<Item>,
    flat: Vec<Rule>,
    tall: Vec<Rule>,
    page: Area,
    path: Vec<Sub>,
    points: usize,
    clip_next: bool,
    pics: Vec<(u32, Option<Rc<Pic>>)>,
    missing: u32,
    cut: bool,
}

/// Fill and line settings, part of the graphics state.
#[derive(Clone)]
pub(super) struct Pen {
    fill: [u8; 3],
    line: [u8; 3],
    fill_ink: bool,
    line_ink: bool,
    fill_alpha: f64,
    line_alpha: f64,
    /// Of the forms around this one: a form drawn as a group fades whole.
    group_alpha: f64,
    width: f64,
    pub(super) clip: Area,
}

impl Pen {
    /// A form shows only what is within its box.  Inside one that is a group,
    /// what was set outside stays in force.
    pub(super) fn enter_form(&mut self, edge: Option<Area>, m: &Mat, group: bool) {
        if let Some([a, b, c, d]) = edge {
            let corners = [(a, b), (c, b), (a, d), (c, d)];
            if let Some(b) = around(corners.into_iter().map(|(x, y)| apply(m, x, y))) {
                self.clip = both(&self.clip, &b);
            }
        }
        if group {
            self.group_alpha *= self.fill_alpha;
            (self.fill_alpha, self.line_alpha) = (1.0, 1.0);
        }
    }

    /// Something at this place can be seen.
    pub(super) fn shows(&self, x: f64, y: f64) -> bool {
        holds(&self.clip, x, y) && self.group_alpha > 0.02
    }

    fn fill_cover(&self) -> f64 {
        self.fill_alpha * self.group_alpha
    }

    fn line_cover(&self) -> f64 {
        self.line_alpha * self.group_alpha
    }
}

impl Default for Pen {
    fn default() -> Self {
        Self {
            fill: [0; 3],
            line: [0; 3],
            fill_ink: false,
            line_ink: false,
            fill_alpha: 1.0,
            line_alpha: 1.0,
            group_alpha: 1.0,
            width: 1.0,
            clip: [-1e9, -1e9, 1e9, 1e9],
        }
    }
}

fn byte(v: f64) -> u8 {
    u8::try_from(floor(v.clamp(0.0, 1.0) * 255.0 + 0.5)).unwrap_or(255)
}

/// Colour operands; a pattern (a name) is drawn as light grey.
fn color(args: &[Obj], ink: bool) -> [u8; 3] {
    if matches!(args.last(), Some(Obj::Name(_))) {
        return [200; 3];
    }
    let n = |i: usize| args.get(i).and_then(Obj::num).unwrap_or(0.0);
    match args.len() {
        1 if ink => [byte(1.0 - n(0)); 3],
        1 => [byte(n(0)); 3],
        3 => [byte(n(0)), byte(n(1)), byte(n(2))],
        4 => [0, 1, 2].map(|i| byte(1.0 - n(i) - n(3))),
        _ => [128; 3],
    }
}

fn apply(m: &Mat, x: f64, y: f64) -> [f64; 2] {
    let [a, b, c, d, e, f] = m.0;
    [a * x + c * y + e, b * x + d * y + f]
}

fn touch(a: &Area, b: &Area, gap: f64) -> bool {
    a[0] <= b[2] + gap && b[0] <= a[2] + gap && a[1] <= b[3] + gap && b[1] <= a[3] + gap
}

fn join(a: &Area, b: &Area) -> Area {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn size(a: &Area) -> f64 {
    (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0)
}

fn holds(a: &Area, x: f64, y: f64) -> bool {
    a[0] <= x && x <= a[2] && a[1] <= y && y <= a[3]
}

impl Art {
    fn add(&mut self, item: Item) {
        if item.area[0] > item.area[2] || item.area[1] > item.area[3] {
            return;
        }
        if self.items.len() < MAX_ITEMS {
            self.items.push(item);
        } else {
            self.cut = true;
        }
    }

    fn rule(&mut self, p: [f64; 2], q: [f64; 2]) {
        let (dx, dy) = ((p[0] - q[0]).abs(), (p[1] - q[1]).abs());
        let (list, at, a, b) = if dy < 0.6 && dx > 3.0 {
            (&mut self.flat, f64::midpoint(p[1], q[1]), p[0], q[0])
        } else if dx < 0.6 && dy > 3.0 {
            (&mut self.tall, f64::midpoint(p[0], q[0]), p[1], q[1])
        } else {
            return;
        };
        if list.len() < 8 * MAX_RULES {
            list.push(Rule {
                at,
                from: a.min(b),
                to: a.max(b),
            });
        } else {
            self.cut = true;
        }
    }

    fn point(&mut self, p: [f64; 2], start: bool) {
        if self.points >= MAX_POINTS || !p[0].is_finite() || !p[1].is_finite() {
            self.cut = true;
            return;
        }
        self.points += 1;
        // After `h` a path goes on from where the closed part began.
        let again = match self.path.last() {
            Some(s) if s.closed => s.pts.first().copied(),
            _ => None,
        };
        if start || self.path.is_empty() || again.is_some() {
            self.path.push(Sub::default());
        }
        if let Some(s) = self.path.last_mut() {
            if let (Some(a), false) = (again, start) {
                s.pts.push(a);
            }
            s.pts.push(p);
        }
    }

    /// A path operator.  `None`: not one of them.
    fn build(&mut self, op: &[u8], n: &dyn Fn(usize) -> f64, m: &Mat) -> Option<()> {
        let at = |i: usize| apply(m, n(i), n(i + 1));
        match op {
            b"m" => self.point(at(0), true),
            b"l" => self.point(at(0), false),
            b"h" => {
                if let Some(s) = self.path.last_mut() {
                    s.closed = true;
                }
            }
            b"re" => {
                let (x, y, w, h) = (n(0), n(1), n(2), n(3));
                self.point(apply(m, x, y), true);
                self.point(apply(m, x + w, y), false);
                self.point(apply(m, x + w, y + h), false);
                self.point(apply(m, x, y + h), false);
                if let Some(s) = self.path.last_mut() {
                    s.closed = true;
                }
            }
            b"c" | b"v" | b"y" => {
                let last = self.path.last().and_then(|s| s.pts.last().copied());
                let p0 = last.unwrap_or_else(|| at(0));
                let (p1, p2, p3) = match op {
                    b"c" => (at(0), at(2), at(4)),
                    b"v" => (p0, at(0), at(2)),
                    _ => (at(0), at(2), at(2)),
                };
                for i in 1..=10 {
                    let t = f64::from(i) / 10.0;
                    let s = 1.0 - t;
                    let mix = |k: usize| {
                        s * s * s * p0[k]
                            + 3.0 * s * s * t * p1[k]
                            + 3.0 * s * t * t * p2[k]
                            + t * t * t * p3[k]
                    };
                    self.point([mix(0), mix(1)], false);
                }
            }
            _ => return None,
        }
        Some(())
    }

    /// Paint the path with `op` and forget it.
    fn paint(
        &mut self,
        op: &[u8],
        pen: &mut Pen,
        scale: f64,
        tick: &mut dyn FnMut() -> bool,
    ) -> Result<(), PdfError> {
        let mut path = core::mem::take(&mut self.path);
        self.points = 0;
        if matches!(op, b"s" | b"b" | b"b*") {
            if let Some(s) = path.last_mut() {
                s.closed = true;
            }
        }
        let fill = matches!(op, b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*");
        let line = matches!(op, b"S" | b"s" | b"B" | b"B*" | b"b" | b"b*");
        let even_odd = op.ends_with(b"*");
        let shape = around(path.iter().flat_map(|s| s.pts.iter().copied()));
        if let Some((canvas, _)) = &mut self.canvas {
            if fill {
                canvas.fill(&path, even_odd, pen.fill, pen.fill_cover(), &pen.clip, tick)?;
            }
            if line {
                let w = (pen.width * scale).max(canvas.hairline());
                let edge = outline(&path, w)?;
                canvas.fill(&edge, false, pen.line, pen.line_cover(), &pen.clip, tick)?;
            }
        } else if let Some(shape) = shape.filter(|_| fill || line) {
            let seen = both(&shape, &pen.clip);
            let white = |c: [u8; 3]| c.iter().all(|v| *v > 250);
            let line = line && pen.line_cover() > 0.02;
            let fill = fill && pen.fill_cover() > 0.02;
            // A coloured page is no figure, nor is white on white.
            let back = !line && size(&seen) > 0.9 * size(&self.page);
            if !back && (line && !white(pen.line) || fill && !white(pen.fill)) {
                self.add(Item {
                    area: seen,
                    image: false,
                    lone: None,
                    fine: 0.0,
                });
            }
            for s in &path {
                if line {
                    let n = s.pts.len();
                    let sides = if s.closed { n } else { n.saturating_sub(1) };
                    for i in 0..sides {
                        self.rule(s.pts[i], s.pts[(i + 1) % n]);
                    }
                } else if s.pts.len() >= 4 {
                    // Word processors draw a line as a thin filled box.
                    let Some(b) = around(s.pts.iter().copied()) else {
                        continue;
                    };
                    let mid = [f64::midpoint(b[0], b[2]), f64::midpoint(b[1], b[3])];
                    if b[3] - b[1] <= 3.0 {
                        self.rule([b[0], mid[1]], [b[2], mid[1]]);
                    } else if b[2] - b[0] <= 3.0 {
                        self.rule([mid[0], b[1]], [mid[0], b[3]]);
                    }
                }
            }
        }
        if core::mem::take(&mut self.clip_next) {
            pen.clip = match shape {
                Some(s) => both(&pen.clip, &s),
                None => [0.0, 0.0, -1.0, -1.0],
            };
        }
        Ok(())
    }

    /// One character on the canvas; `m` takes its cell to the page.
    pub(super) fn letter(
        &mut self,
        c: char,
        m: &Mat,
        pen: &Pen,
        tick: &mut dyn FnMut() -> bool,
    ) -> Result<(), PdfError> {
        let Some((canvas, tools)) = &mut self.canvas else {
            return Ok(());
        };
        if c.is_whitespace() {
            return Ok(());
        }
        let (w, rows) = (tools.glyph)(c);
        let w = w.clamp(1, 16);
        let dots = rows
            .iter()
            .flat_map(|r| (0..w).map(move |i| if r >> i & 1 == 1 { 255 } else { 0 }));
        let pic = Pic {
            alpha: dots.collect(),
            alpha_size: (w, 16),
            ..Pic::default()
        };
        canvas.image(&pic, m, pen.fill, pen.fill_cover(), &pen.clip, tick)
    }

    pub(super) fn draws(&self) -> bool {
        self.canvas.is_some()
    }
}

impl Pdf<'_> {
    /// An operator that is not about text.
    pub(super) fn graphics(
        &mut self,
        op: &[u8],
        args: &[Obj],
        res: &Obj,
        st: &mut State,
        art: &mut Art,
    ) -> Result<(), PdfError> {
        let n = |i: usize| args.get(i).and_then(Obj::num).unwrap_or(0.0);
        if art.build(op, &n, &st.ctm).is_some() {
            return Ok(());
        }
        let pen = &mut st.pen;
        match op {
            b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"S" | b"s" | b"n" => {
                let [a, b, c, d, ..] = st.ctm.0;
                let scale = sqrt((a * d - b * c).abs());
                art.paint(op, pen, scale, self.tick)?;
            }
            b"W" | b"W*" => art.clip_next = true,
            b"w" => pen.width = n(0),
            b"g" | b"rg" | b"k" => {
                pen.fill = color(args, false);
                pen.fill_ink = false;
            }
            b"G" | b"RG" | b"K" => {
                pen.line = color(args, false);
                pen.line_ink = false;
            }
            b"sc" | b"scn" => pen.fill = color(args, pen.fill_ink),
            b"SC" | b"SCN" => pen.line = color(args, pen.line_ink),
            b"cs" | b"CS" => {
                let name = args.first().map(Obj::name).unwrap_or_default();
                let all = self.resolve(res.get(b"ColorSpace"))?;
                let space = self.resolve(all.get(name))?;
                let family = match space.arr().first() {
                    Some(f) => self.resolve(f)?,
                    None => Obj::Null,
                };
                let ink = matches!(family.name(), b"Separation" | b"DeviceN");
                if op == b"cs" {
                    (pen.fill, pen.fill_ink) = ([0; 3], ink);
                } else {
                    (pen.line, pen.line_ink) = ([0; 3], ink);
                }
            }
            b"gs" => {
                let name = args.first().map(Obj::name).unwrap_or_default();
                let all = self.resolve(res.get(b"ExtGState"))?;
                let gs = self.resolve(all.get(name))?;
                if let Some(v) = self.resolve(gs.get(b"ca"))?.num() {
                    pen.fill_alpha = v.clamp(0.0, 1.0);
                }
                if let Some(v) = self.resolve(gs.get(b"CA"))?.num() {
                    pen.line_alpha = v.clamp(0.0, 1.0);
                }
                if let Some(v) = self.resolve(gs.get(b"LW"))?.num() {
                    pen.width = v;
                }
            }
            b"sh" => {
                // A colour shading is not drawn; say so.
                let canvas = art.canvas.as_ref();
                if canvas.is_some_and(|(c, _)| c.shows(&pen.clip)) {
                    art.missing = art.missing.saturating_add(1);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// An image on the unit square; `num` = 0 for one inside the page itself.
    pub(super) fn place(
        &mut self,
        num: u32,
        head: &Obj,
        st: &State,
        art: &mut Art,
    ) -> Result<(), PdfError> {
        let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
        let all = around(corners.into_iter().map(|(x, y)| apply(&st.ctm, x, y)));
        let Some(all) = all.filter(|a| a.iter().all(|v| v.is_finite())) else {
            return Ok(());
        };
        let seen = both(&all, &st.pen.clip);
        if art.canvas.is_none() {
            let [a, b, c, d, ..] = st.ctm.0;
            let upright = a > 0.0 && d > 0.0 && b.abs() < 1e-3 && c.abs() < 1e-3;
            let same = seen.iter().zip(&all).all(|(p, q)| (p - q).abs() < 1.0);
            let w = self.resolve(head.get(b"Width"))?.num().unwrap_or(0.0);
            let whole = num != 0 && upright && same && head.get(b"ImageMask").is_null();
            art.add(Item {
                area: seen,
                image: true,
                lone: whole.then_some(num),
                fine: w / (all[2] - all[0]).max(1.0),
            });
            return Ok(());
        }
        if st.pen.fill_cover() <= 0.0 {
            return Ok(());
        }
        let shown = art.canvas.as_ref().is_some_and(|(c, _)| c.shows(&seen));
        if !shown {
            return Ok(());
        }
        let kept = art.pics.iter().find(|(n, _)| *n == num && num != 0);
        let pic = if let Some((_, p)) = kept {
            p.clone()
        } else {
            let Some((canvas, tools)) = &mut art.canvas else {
                return Ok(());
            };
            // Decoding is work too: a page may name one image many times.
            // So is its mask.  A JPEG larger than its dictionary says is refused.
            canvas.pay(decode_cost(head))?;
            for key in [&b"SMask"[..], b"Mask"] {
                if let under @ Obj::Ref(_) = head.get(key) {
                    canvas.pay(decode_cost(&self.resolve(under)?))?;
                }
            }
            let p = if num == 0 {
                None
            } else {
                self.picture(num, tools, false)?
            };
            let weight = |l: &[(u32, Option<Rc<Pic>>)]| {
                l.iter()
                    .flat_map(|(_, p)| p)
                    .map(|p| p.weight())
                    .sum::<usize>()
            };
            art.pics.push((num, p.clone()));
            while art.pics.len() > 1 && (weight(&art.pics) > MAX_PICS || art.pics.len() > 256) {
                art.pics.remove(0);
            }
            p
        };
        let Some(pic) = pic else {
            art.missing = art.missing.saturating_add(1);
            return Ok(());
        };
        art.missing = art.missing.saturating_add(u32::from(pic.partial));
        if let Some((canvas, _)) = &mut art.canvas {
            let pen = &st.pen;
            canvas.image(
                &pic,
                &st.ctm,
                pen.fill,
                pen.fill_cover(),
                &pen.clip,
                self.tick,
            )?;
        }
        Ok(())
    }

    /// A page attribute, its own or from a parent.
    fn inherited(&mut self, num: u32, key: &[u8]) -> Result<Obj, PdfError> {
        let mut node = self.get(num)?;
        for _ in 0..16 {
            let v = self.resolve(node.get(key))?;
            if !v.is_null() {
                return Ok(v);
            }
            node = self.resolve(node.get(b"Parent"))?;
        }
        Ok(Obj::Null)
    }

    /// Size of page `index` as it is read, and the matrix that puts its lower
    /// left corner at the origin, turned upright.
    fn frame(&mut self, index: usize) -> Result<(f64, f64, Mat), PdfError> {
        let num = self.pages.get(index).ok_or(PdfError::NoSuchPage)?.num;
        let mut area = [0.0, 0.0, 612.0, 792.0];
        for key in [&b"CropBox"[..], b"MediaBox"] {
            let b = self.inherited(num, key)?;
            let mut v = [0.0; 4];
            for (slot, o) in v.iter_mut().zip(b.arr()) {
                *slot = self.resolve(o)?.num().unwrap_or(0.0);
            }
            let b = [
                v[0].min(v[2]),
                v[1].min(v[3]),
                v[0].max(v[2]),
                v[1].max(v[3]),
            ];
            let sides = [b[2] - b[0], b[3] - b[1]];
            if sides.iter().all(|s| (1.0..=15_000.0).contains(s)) {
                area = b;
                break;
            }
        }
        let (w, h) = (area[2] - area[0], area[3] - area[1]);
        let zero = Mat::shift(-area[0], -area[1]);
        let turn = self.inherited(num, b"Rotate")?.num().unwrap_or(0.0);
        let quarter = floor((turn % 360.0 + 360.0) % 360.0 / 90.0);
        Ok(match quarter {
            1 => (h, w, zero.then(&Mat([0.0, -1.0, 1.0, 0.0, 0.0, w]))),
            2 => (w, h, zero.then(&Mat([-1.0, 0.0, 0.0, -1.0, w, h]))),
            3 => (h, w, zero.then(&Mat([0.0, 1.0, -1.0, 0.0, h, 0.0]))),
            _ => (w, h, zero),
        })
    }

    fn walk(&mut self, index: usize, art: Art) -> Result<Run, PdfError> {
        let (w, h, ctm) = self.frame(index)?;
        let (body, res) = self.page_body(index)?;
        let mut run = Run {
            art: Some(art),
            ..Run::default()
        };
        let mut st = State {
            ctm,
            ..State::default()
        };
        st.pen.clip = [0.0, 0.0, w, h];
        if let Some(a) = &mut run.art {
            a.page = st.pen.clip;
        }
        self.run(&body, &res, &mut run, st, 0)?;
        Ok(run)
    }

    /// The tables and figures of page `index` (from 0), top to bottom.
    pub fn page_parts(&mut self, index: usize) -> Result<PageParts, PdfError> {
        let mut run = self.walk(index, Art::default())?;
        let art = run.art.take().unwrap_or_default();
        let mut out = PageParts {
            cut: art.cut || run.cut,
            ..PageParts::default()
        };
        let mut words: Vec<&Frag> = Vec::new();
        words
            .try_reserve_exact(run.frags.len().min(MAX_FRAGS))
            .map_err(|_| PdfError::NoMemory)?;
        words.extend(run.frags.iter().filter(|f| f.dir == 0 && !run.blank(f)));
        let mut tables = run.lattice(&art, &words, self.tick, &mut out.cut)?;
        let mut groups = clusters(&art.items, self.tick)?;
        // A table's own lines are no figure; boxes inside a drawing with
        // pictures are no table.
        tables.retain(|t| {
            !groups.iter().any(|g| {
                g.images > 0
                    && size(&both(&g.area, &t.area)) > 0.9 * size(&t.area)
                    && size(&g.area) > 1.7 * size(&t.area)
                    && size(&g.area) < 0.8 * size(&art.page)
            })
        });
        groups.retain(|g| {
            let in_table = |t: &Table| size(&both(&g.area, &t.area)) > 0.6 * size(&g.area);
            let (w, h) = (g.area[2] - g.area[0], g.area[3] - g.area[1]);
            w >= MIN_FIGURE && h >= MIN_FIGURE && !tables.iter().any(in_table)
        });
        let captions = run.captions(&words)?;
        // Captions and running text are no labels of a figure.
        let mut text: Vec<Area> = captions.iter().map(|c| c.area).collect();
        for l in run.lines(&words, WIDE, &[])? {
            let long = l.segs.iter().filter(|s| s.text.chars().count() > 40);
            text.extend(long.map(|s| [s.x, l.y - 0.25 * l.size, s.end, l.y + 0.75 * l.size]));
        }
        for g in &mut groups {
            if g.lone.is_none() {
                run.labels(g, &text, &art.page, self.tick)?;
            }
        }
        // With their labels, the parts of one figure may touch.
        let parts: Vec<Item> = groups.iter().map(Group::as_item).collect();
        let groups = clusters(&parts, self.tick)?;
        let outside: Vec<&Frag> = words
            .iter()
            .copied()
            .filter(|f| {
                let (x, y) = (f64::midpoint(f.x, f.end), f.y + 0.25 * f.size);
                !tables.iter().any(|t| holds(&t.area, x, y))
                    && !groups.iter().any(|g| holds(&g.area, x, y))
            })
            .collect();
        // Addresses and names stand in columns too: a table has numbers, or
        // says that it is one.
        let mut guess = run.stream(&outside)?;
        guess.retain(|t| {
            let cells = || t.rows.iter().flatten().filter(|c| !c.is_empty());
            let digits = cells().filter(|c| c.chars().any(|c| c.is_ascii_digit()));
            digits.count() * 4 >= cells().count() || !near(&captions, &t.area, 50.0).is_empty()
        });
        tables.append(&mut guess);
        for t in &mut tables {
            t.caption = near(&captions, &t.area, 50.0);
        }
        tables.sort_by(|a, b| b.area[3].total_cmp(&a.area[3]));
        out.tables = tables;
        for g in groups {
            self.stop()?;
            let mut text = run.plain(&inside(&words, &g.area), '\n')?;
            for f in run.frags.iter().filter(|f| f.dir != 0 && !run.blank(f)) {
                let a = seat(f);
                if holds(
                    &g.area,
                    f64::midpoint(a[0], a[2]),
                    f64::midpoint(a[1], a[3]),
                ) {
                    let t = run.word(f);
                    room(&mut text, t.len() + 1)?;
                    text.push('\n');
                    text.push_str(t);
                }
            }
            let text = String::from(text.trim_start());
            out.figures.push(Figure {
                area: g.area,
                caption: near(&captions, &g.area, 80.0),
                lone: g.lone.filter(|_| text.is_empty()),
                words: text,
            });
        }
        out.figures.sort_by(|a, b| {
            b.area[3]
                .total_cmp(&a.area[3])
                .then(a.area[0].total_cmp(&b.area[0]))
        });
        Ok(out)
    }

    /// Figure `figure` of page `index`, as [`Self::page_parts`] found it.
    pub fn figure(
        &mut self,
        index: usize,
        figure: &Figure,
        tools: Tools,
    ) -> Result<Picture, PdfError> {
        if let Some(num) = figure.lone {
            if let Some(data) = self.jpeg_of(num)? {
                let head = self.get(num)?;
                let side = |o: Obj| o.uint().unwrap_or(0);
                return Ok(Picture {
                    kind: "jpg",
                    w: side(self.resolve(head.get(b"Width"))?),
                    h: side(self.resolve(head.get(b"Height"))?),
                    data,
                    missing: 0,
                });
            }
            // One image: its own pixels, not a drawing of them.
            if let Some(p) = self.picture(num, &tools, false)? {
                let (w, h) = (p.w, p.h);
                let mut c = Canvas::new(&[0.0, 0.0, 1.0, 1.0], w, h)?;
                c.image(&p, &Mat::ONE, [0; 3], 1.0, &[0.0, 0.0, 1.0, 1.0], self.tick)?;
                return self.encode(&c, u32::from(p.partial));
            }
        }
        self.region(index, &figure.area, tools)
    }

    /// The whole page as a picture.
    pub fn page_picture(&mut self, index: usize, tools: Tools) -> Result<Picture, PdfError> {
        let (w, h, _) = self.frame(index)?;
        self.region(index, &[0.0, 0.0, w, h], tools)
    }

    fn region(&mut self, index: usize, area: &Area, tools: Tools) -> Result<Picture, PdfError> {
        // As fine as its images, between 144 and 288 dots per inch.
        let first = self.walk(index, Art::default())?.art.unwrap_or_default();
        let fine = first
            .items
            .iter()
            .filter(|i| i.image && touch(&i.area, area, 0.0))
            .fold(2.0f64, |a, i| a.max(i.fine))
            .min(4.0);
        let (w, h) = (area[2] - area[0], area[3] - area[1]);
        let scale = fine.min(MAX_SIDE / w.max(h).max(1.0));
        let side = |v: f64| floor(v * scale + 0.5).max(1);
        let art = Art {
            canvas: Some((Canvas::new(area, side(w), side(h))?, tools)),
            ..Art::default()
        };
        let run = self.walk(index, art)?;
        let art = run.art.unwrap_or_default();
        let (canvas, _) = art.canvas.ok_or(PdfError::Damaged)?;
        // More on the page than was read counts as one missing piece.
        let cut = u32::from(run.cut || art.cut);
        self.encode(&canvas, art.missing.saturating_add(cut))
    }

    fn encode(&mut self, c: &Canvas, missing: u32) -> Result<Picture, PdfError> {
        let mut data = Vec::new();
        // The writer adds at most an eighth, and 32 bytes for a row.
        data.try_reserve_exact(c.rgb.len() / 8 * 9 + c.h * 32 + 1024)
            .map_err(|_| PdfError::NoMemory)?;
        let mut png = PngWriter::new(small(c.w), small(c.h));
        png.header(&mut data);
        for (i, row) in c.rgb.chunks_exact(c.w * 3).enumerate() {
            if i % 32 == 0 {
                self.stop()?;
            }
            png.push_row(row, &mut data)
                .map_err(|_| PdfError::Damaged)?;
        }
        png.finish(&mut data).map_err(|_| PdfError::Damaged)?;
        data.shrink_to_fit();
        Ok(Picture {
            kind: "png",
            w: c.w,
            h: c.h,
            data,
            missing,
        })
    }
}

// ── Figures: pictures and shapes that touch ─────────────────────────────────

struct Group {
    area: Area,
    images: u32,
    pieces: u32,
    lone: Option<u32>,
}

fn holds_all(a: &Area, b: &Area) -> bool {
    a[0] <= b[0] && a[1] <= b[1] && a[2] >= b[2] && a[3] >= b[3]
}

impl Group {
    fn as_item(&self) -> Item {
        Item {
            area: self.area,
            image: self.images > 0,
            lone: self.lone,
            fine: 0.0,
        }
    }
}

/// Where a word stands on the page, whichever way it is turned.
fn seat(f: &Frag) -> Area {
    let (low, high) = (f.y - 0.25 * f.size, f.y + 0.75 * f.size);
    match f.dir {
        0 => [f.x, low, f.end, high],
        1 => [-high, f.x, -low, f.end],
        2 => [-f.end, -high, -f.x, -low],
        _ => [low, -f.end, high, -f.x],
    }
}

fn clusters(items: &[Item], tick: &mut dyn FnMut() -> bool) -> Result<Vec<Group>, PdfError> {
    let mut out: Vec<Group> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        if i % 64 == 0 && tick() {
            return Err(PdfError::Cancelled);
        }
        let mut g = Group {
            area: item.area,
            images: u32::from(item.image),
            pieces: 1,
            lone: item.lone,
        };
        // Growing may reach a group that was out of reach before.
        while let Some(k) = out.iter().position(|o| touch(&o.area, &g.area, 1.0)) {
            let o = out.swap_remove(k);
            g.area = join(&g.area, &o.area);
            g.images += o.images;
            g.pieces += o.pieces;
        }
        if g.pieces > 1 {
            g.lone = None;
        }
        out.push(g);
    }
    Ok(out)
}

// ── Words: lines, captions, columns ─────────────────────────────────────────

/// Gap that ends a piece of a line, in letter sizes.
const WIDE: f64 = 1.2;
/// Letters in a cell, on average, from which on it is running text.
const PROSE: usize = 30;

/// Words on one line without a wide gap between them.
struct Seg {
    x: f64,
    end: f64,
    text: String,
}

struct Line {
    y: f64,
    size: f64,
    segs: Vec<Seg>,
}

struct Caption {
    area: Area,
    text: String,
}

/// The nearest caption right above or below.
fn near(all: &[Caption], a: &Area, reach: f64) -> String {
    let gap = |c: &Caption| (c.area[1] - a[3]).max(a[1] - c.area[3]).max(0.0);
    all.iter()
        .filter(|c| c.area[0] < a[2] && c.area[2] > a[0] && gap(c) < reach)
        .min_by(|p, q| gap(p).total_cmp(&gap(q)))
        .map_or_else(String::new, |c| c.text.clone())
}

fn is_caption(s: &str) -> bool {
    let mut words = s.split_whitespace();
    let first = words.next().unwrap_or("");
    let name = first.trim_end_matches(|c: char| !c.is_alphabetic());
    let known = [
        "table",
        "tab",
        "tabelle",
        "figure",
        "fig",
        "abbildung",
        "abb",
    ];
    known.iter().any(|k| name.eq_ignore_ascii_case(k))
        && (first.chars().any(|c| c.is_ascii_digit())
            || words
                .next()
                .is_some_and(|w| w.chars().any(|c| c.is_ascii_digit())))
}

impl Run {
    fn word(&self, f: &Frag) -> &str {
        self.pool[f.text.0..f.text.1].trim()
    }

    fn blank(&self, f: &Frag) -> bool {
        self.word(f).is_empty()
    }

    /// Words as lines, top to bottom.  A piece ends at a gap of `wide` times
    /// the letter size and at each of the places `walls`.
    fn lines(&self, words: &[&Frag], wide: f64, walls: &[f64]) -> Result<Vec<Line>, PdfError> {
        let mut order: Vec<&Frag> = Vec::new();
        order
            .try_reserve_exact(words.len())
            .map_err(|_| PdfError::NoMemory)?;
        order.extend(words);
        order.sort_by(|a, b| b.y.total_cmp(&a.y));
        let mut rows: Vec<Vec<&Frag>> = Vec::new();
        let mut i = 0;
        while i < order.len() {
            let head = order[i];
            let mut n = i + 1;
            while n < order.len()
                && head.y - order[n].y < 0.4 * head.size.min(order[n].size).max(0.1)
            {
                n += 1;
            }
            let mut row = order[i..n].to_vec();
            row.sort_by(|a, b| a.x.total_cmp(&b.x));
            rows.push(row);
            i = n;
        }
        // Raised and lowered figures join the word they stand at.
        for i in 0..rows.len() {
            let own = core::mem::take(&mut rows[i]);
            let mut stay = Vec::new();
            for f in own {
                let host = [i + 1, i + 2, i.wrapping_sub(1), i.wrapping_sub(2)];
                let host = host.into_iter().find(|k| {
                    let Some(row) = rows.get(*k) else {
                        return false;
                    };
                    let at = row.partition_point(|p| p.x < f.x);
                    let Some(p) = at.checked_sub(1).and_then(|p| row.get(p)) else {
                        return false;
                    };
                    let up = (f.y - p.y) / p.size.max(0.1);
                    f.size < 0.85 * p.size
                        && (-0.4..0.6).contains(&up)
                        && (-0.3..0.35).contains(&((f.x - p.end) / p.size.max(0.1)))
                });
                match host {
                    Some(k) => {
                        let at = rows[k].partition_point(|p| p.x < f.x);
                        rows[k].insert(at, f);
                    }
                    None => stay.push(f),
                }
            }
            rows[i] = stay;
        }
        let mut out = Vec::new();
        for row in rows.iter().filter(|r| !r.is_empty()) {
            let big = row
                .iter()
                .fold(row[0], |a, f| if f.size > a.size { f } else { a });
            let mut line = Line {
                y: big.y,
                size: big.size,
                segs: Vec::new(),
            };
            let mut raw_end = "";
            for f in row {
                let raw = &self.pool[f.text.0..f.text.1];
                let t = raw.trim();
                let raised = f.size < 0.85 * big.size && f.y - big.y > 0.2 * big.size;
                let wall = |end: f64| walls.iter().any(|w| end <= *w + 1.0 && *w <= f.x + 1.0);
                match line.segs.last_mut() {
                    Some(s) if f.x - s.end <= wide * f.size.max(1.0) && !wall(s.end) => {
                        let gap = f.x - s.end > WORD_GAP * f.size;
                        if raised && s.text.ends_with(char::is_alphanumeric) {
                            // 10 with a raised 20 is not 1020.
                            s.text.push('^');
                        } else if gap || raw.starts_with(' ') || raw_end.ends_with(' ') {
                            s.text.push(' ');
                        }
                        s.text.push_str(t);
                        s.end = s.end.max(f.end);
                    }
                    _ => line.segs.push(Seg {
                        x: f.x,
                        end: f.end,
                        text: String::from(t),
                    }),
                }
                raw_end = raw;
            }
            out.push(line);
        }
        Ok(out)
    }

    /// Words as text, one line after the other.
    fn plain(&self, words: &[&Frag], between: char) -> Result<String, PdfError> {
        let mut out = String::new();
        for l in self.lines(words, WIDE, &[])? {
            room(&mut out, l.segs.iter().map(|s| s.text.len() + 2).sum())?;
            if !out.is_empty() {
                out.push(between);
            }
            for (i, s) in l.segs.iter().enumerate() {
                if i > 0 {
                    out.push_str("  ");
                }
                out.push_str(&s.text);
            }
        }
        Ok(out)
    }

    fn captions(&self, words: &[&Frag]) -> Result<Vec<Caption>, PdfError> {
        let lines = self.lines(words, WIDE, &[])?;
        let mut out = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            for s in &l.segs {
                if out.len() >= 200 || !is_caption(&s.text) {
                    continue;
                }
                let mut c = Caption {
                    area: [s.x, l.y - 0.25 * l.size, s.end, l.y + 0.75 * l.size],
                    text: s.text.clone(),
                };
                // The lines right under it, as long as they start below it.
                let mut last = l;
                for n in lines.iter().skip(i + 1).take(8) {
                    let next = n.segs.iter().find(|t| (t.x - s.x).abs() < 1.5 * l.size);
                    let Some(t) = next.filter(|t| !is_caption(&t.text)) else {
                        continue;
                    };
                    if last.y - n.y > 1.35 * l.size || (n.size - l.size).abs() > 0.5 {
                        break;
                    }
                    c.text.push(' ');
                    c.text.push_str(&t.text);
                    c.area = join(&c.area, &[t.x, n.y - 0.25 * n.size, t.end, n.y]);
                    last = n;
                }
                c.text = c.text.chars().take(400).collect();
                out.push(c);
            }
        }
        Ok(out)
    }

    /// Take in the short words at the edge of a drawing: the names and
    /// numbers of an axis stand outside the lines.
    fn labels(
        &self,
        g: &mut Group,
        text: &[Area],
        page: &Area,
        tick: &mut dyn FnMut() -> bool,
    ) -> Result<(), PdfError> {
        let wide = 0.5 * (g.area[2] - g.area[0]).max(80.0);
        let tall = (g.area[3] - g.area[1]).max(80.0);
        // A row of turned words is taken in one by one.
        for round in 0..24 {
            if tick() {
                return Err(PdfError::Cancelled);
            }
            let before = g.area;
            for f in self.frags.iter().filter(|f| f.dir != 0 || round < 3) {
                let a = seat(f);
                if !touch(&a, &g.area, 0.7 * f.size) || holds_all(&g.area, &a) {
                    continue;
                }
                let long = f.end - f.x > if f.dir % 2 == 0 { wide } else { tall };
                let word = self.word(f);
                if long || word.is_empty() || word.chars().count() > 30 {
                    continue;
                }
                if !text.iter().any(|t| touch(t, &a, -0.1 * f.size)) {
                    g.area = join(&g.area, &a);
                }
            }
            if size(&g.area) <= size(&before) + 1.0 {
                break;
            }
        }
        g.area = both(&g.area, page);
        Ok(())
    }

    // ── Tables by their lines ───────────────────────────────────────────────

    fn lattice(
        &self,
        art: &Art,
        words: &[&Frag],
        tick: &mut dyn FnMut() -> bool,
        cut: &mut bool,
    ) -> Result<Vec<Table>, PdfError> {
        let (flat, tall) = (merge(&art.flat), merge(&art.tall));
        if flat.len() > MAX_RULES || tall.len() > MAX_RULES {
            *cut = true;
            return Ok(Vec::new());
        }
        // Lines that cross or meet belong to one table.
        let mut set: Vec<usize> = (0..flat.len() + tall.len()).collect();
        for (i, h) in flat.iter().enumerate() {
            if tick() {
                return Err(PdfError::Cancelled);
            }
            for (k, v) in tall.iter().enumerate() {
                let meet = (h.from - 2.0..=h.to + 2.0).contains(&v.at)
                    && (v.from - 2.0..=v.to + 2.0).contains(&h.at);
                if meet {
                    unite(&mut set, i, flat.len() + k);
                }
            }
        }
        let root: Vec<usize> = (0..set.len()).map(|i| top(&mut set, i)).collect();
        let mut out = Vec::new();
        for r in 0..set.len() {
            if root[r] != r {
                continue;
            }
            if tick() {
                return Err(PdfError::Cancelled);
            }
            let pick = |l: &[Rule], from: usize| -> Vec<Rule> {
                let mine = l.iter().enumerate().filter(|(i, _)| root[from + i] == r);
                mine.map(|(_, l)| *l).collect()
            };
            let (h, v) = (pick(&flat, 0), pick(&tall, flat.len()));
            if h.len() < 2 || v.is_empty() {
                continue;
            }
            let edge = |x: f64| v.iter().any(|l| (l.at - x).abs() <= 8.0);
            let left = h.iter().fold(f64::MAX, |a, l| a.min(l.from));
            let right = h.iter().fold(f64::MIN, |a, l| a.max(l.to));
            // Without lines at both sides the words say more than the lines.
            let mut found = None;
            if !edge(left) && !edge(right) {
                let ends = h
                    .iter()
                    .fold((f64::MAX, f64::MIN), |a, l| (a.0.min(l.at), a.1.max(l.at)));
                found = self.open_table([left, ends.0, right, ends.1], &places(&v), words, cut)?;
            }
            if found.is_none() {
                found = self.grid_table(&h, &v, words, cut)?;
            }
            out.extend(found);
        }
        // Lines above and below only: three or more of the same length.
        let mut alone: Vec<Rule> = (0..flat.len())
            .filter(|i| root[*i] == *i && root[*i + 1..].iter().all(|r| r != i))
            .map(|i| flat[i])
            .filter(|l| l.to - l.from >= 80.0)
            .collect();
        while let Some(head) = alone.pop() {
            if tick() {
                return Err(PdfError::Cancelled);
            }
            // `alone` is sorted from the bottom: the group runs downwards.
            let mut group = alloc::vec![head];
            alone.retain(|l| {
                let same = (l.from - head.from).abs() < 3.0 && (l.to - head.to).abs() < 3.0;
                if same {
                    group.push(*l);
                }
                !same
            });
            group.sort_by(|a, b| b.at.total_cmp(&a.at));
            let mut from = 0;
            for i in 1..=group.len() {
                if i < group.len() && !self.prose(&group[i - 1], &group[i], words)? {
                    continue;
                }
                if i - from >= 3 {
                    let area = [head.from, group[i - 1].at, head.to, group[from].at];
                    out.extend(self.open_table(area, &[], words, cut)?);
                }
                from = i;
            }
        }
        Ok(out)
    }

    /// Running text stands between these two lines.
    fn prose(&self, above: &Rule, below: &Rule, words: &[&Frag]) -> Result<bool, PdfError> {
        let area = [above.from, below.at, above.to, above.at];
        let lines = self.lines(&inside(words, &area), WIDE, &[])?;
        let long = |l: &&Line| {
            l.segs
                .iter()
                .any(|s| s.end - s.x > 0.7 * (area[2] - area[0]))
        };
        Ok(lines.iter().filter(long).count() * 2 > lines.len())
    }

    /// The words of `area`, known to be a table, by the columns they stand in.
    fn open_table(
        &self,
        area: Area,
        walls: &[f64],
        words: &[&Frag],
        cut: &mut bool,
    ) -> Result<Option<Table>, PdfError> {
        let lines = self.lines(&inside(words, &area), 0.6, walls)?;
        let mut segs: Vec<&Seg> = lines.iter().flat_map(|l| &l.segs).collect();
        // The narrow pieces show the columns; one over two of them spans them.
        segs.sort_by(|a, b| (a.end - a.x).total_cmp(&(b.end - b.x)));
        let mut cols: Vec<(f64, f64)> = Vec::new();
        let over = |c: &(f64, f64), s: &Seg| s.end.min(c.1) - s.x.max(c.0) > 0.5;
        for s in segs {
            let mut hit = (0..cols.len()).filter(|i| over(&cols[*i], s));
            match (hit.next(), hit.next()) {
                (None, _) if cols.len() < 100 => cols.push((s.x, s.end)),
                (Some(i), None) => {
                    cols[i] = (cols[i].0.min(s.x), cols[i].1.max(s.end));
                }
                _ => {}
            }
        }
        cols.sort_by(|a, b| a.0.total_cmp(&b.0));
        let large = lines.len() * cols.len() > MAX_CELLS;
        *cut |= large;
        if cols.len() < 2 || lines.len() < 2 || large {
            return Ok(None);
        }
        let mut rows = Vec::new();
        for l in &lines {
            let mut row: Vec<String> = Vec::new();
            row.resize_with(cols.len(), String::new);
            for s in &l.segs {
                let c = cols.iter().position(|c| over(c, s));
                let c = c.unwrap_or_else(|| cols.partition_point(|c| c.0 <= s.x).max(1) - 1);
                if !row[c].is_empty() {
                    row[c].push(' ');
                }
                row[c].push_str(&s.text);
            }
            rows.push(row);
        }
        let used = || rows.iter().flatten().filter(|c| !c.is_empty());
        let chars: usize = used().map(|c| c.chars().count()).sum();
        let count = used().count();
        // Text in two columns between the lines of a page head and foot.
        if count < 2 * rows.len().min(4) || chars > PROSE * count {
            return Ok(None);
        }
        Ok(Some(Table {
            area,
            // Lines show the table, the words its columns.
            ruled: false,
            caption: String::new(),
            rows,
        }))
    }

    fn grid_table(
        &self,
        h: &[Rule],
        v: &[Rule],
        words: &[&Frag],
        cut: &mut bool,
    ) -> Result<Option<Table>, PdfError> {
        let mut xs = places(v);
        let mut ys = places(h);
        // Many tables have no line at the left and right edge.
        let left = h.iter().fold(f64::MAX, |a, l| a.min(l.from));
        let right = h.iter().fold(f64::MIN, |a, l| a.max(l.to));
        if left < xs[0] - 8.0 {
            xs.insert(0, left);
        }
        if right > xs[xs.len() - 1] + 8.0 {
            xs.push(right);
        }
        ys.reverse();
        let (rows, cols) = (ys.len() - 1, xs.len() - 1);
        let large = rows * cols > MAX_CELLS;
        *cut |= large;
        if rows < 2 || cols < 2 || large {
            return Ok(None);
        }
        let area = [xs[0], ys[rows], xs[cols], ys[0]];
        // Cells without a line between them are one cell.
        let mut set: Vec<usize> = (0..rows * cols).collect();
        let covers = |l: &[Rule], at: f64, mid: f64| {
            l.iter()
                .any(|l| (l.at - at).abs() <= 3.0 && l.from <= mid && mid <= l.to)
        };
        for r in 0..rows {
            for c in 0..cols {
                let mid = (
                    f64::midpoint(xs[c], xs[c + 1]),
                    f64::midpoint(ys[r], ys[r + 1]),
                );
                if c + 1 < cols && !covers(v, xs[c + 1], mid.1) {
                    unite(&mut set, r * cols + c, r * cols + c + 1);
                }
                if r + 1 < rows && !covers(h, ys[r + 1], mid.0) {
                    unite(&mut set, r * cols + c, (r + 1) * cols + c);
                }
            }
        }
        let mut cells: Vec<Vec<&Frag>> = Vec::new();
        cells.resize_with(rows * cols, Vec::new);
        for f in words {
            let (x, y) = (f64::midpoint(f.x, f.end), f.y + 0.25 * f.size);
            if !holds(&area, x, y) {
                continue;
            }
            let c = xs.partition_point(|e| *e <= x).clamp(1, cols) - 1;
            let r = ys.partition_point(|e| *e >= y).clamp(1, rows) - 1;
            cells[top(&mut set, r * cols + c)].push(f);
        }
        let mut grid = Vec::new();
        for row in cells.chunks(cols) {
            let texts = row.iter().map(|c| self.plain(c, '\n'));
            grid.push(texts.collect::<Result<Vec<_>, _>>()?);
        }
        // Rows and columns between double lines hold nothing.
        let empty = |c: usize| grid.iter().all(|r| r[c].is_empty());
        let keep: Vec<bool> = (0..cols)
            .map(|c| xs[c + 1] - xs[c] > 6.0 || !empty(c))
            .collect();
        for r in &mut grid {
            let mut k = keep.iter();
            r.retain(|_| k.next().copied().unwrap_or(true));
        }
        let mut thin = ys.windows(2).map(|p| p[0] - p[1] <= 6.0);
        grid.retain(|r| !(thin.next().unwrap_or(false) && r.iter().all(String::is_empty)));
        // The squares behind a chart are a grid too: they hold few words.
        let used = grid.iter().flatten().filter(|c| !c.is_empty()).count();
        let lines = grid
            .iter()
            .filter(|r| r.iter().any(|c| !c.is_empty()))
            .count();
        let groups = (0..rows * cols).filter(|i| top(&mut set, *i) == *i).count();
        let wide = grid.first().map_or(0, Vec::len);
        if used * 10 < groups * 3 || lines < 2 || wide < 2 {
            return Ok(None);
        }
        Ok(Some(Table {
            area,
            ruled: true,
            caption: String::new(),
            rows: grid,
        }))
    }

    // ── Tables by the position of the words ─────────────────────────────────

    fn stream(&self, words: &[&Frag]) -> Result<Vec<Table>, PdfError> {
        let lines = self.lines(words, WIDE, &[])?;
        let mut out = Vec::new();
        let mut i = 0;
        while i < lines.len() {
            let mut n = i;
            while n < lines.len()
                && lines[n].segs.len() >= 2
                && (n == i || lines[n - 1].y - lines[n].y < 2.5 * lines[n].size)
            {
                n += 1;
            }
            if n - i >= 3 {
                if let Some(t) = columns(&lines[i..n]) {
                    out.push(t);
                }
            }
            i = n.max(i + 1);
        }
        Ok(out)
    }
}

fn inside<'a>(words: &[&'a Frag], a: &Area) -> Vec<&'a Frag> {
    let within = |f: &&&Frag| holds(a, f64::midpoint(f.x, f.end), f.y + 0.25 * f.size);
    words.iter().filter(within).copied().collect()
}

/// Lines of words whose pieces stand under each other.
fn columns(lines: &[Line]) -> Option<Table> {
    let mut spans: Vec<(f64, f64)> = Vec::new();
    let mut all: Vec<(f64, f64)> = lines
        .iter()
        .flat_map(|l| l.segs.iter().map(|s| (s.x, s.end)))
        .collect();
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (x, end) in all {
        match spans.last_mut() {
            Some(s) if x < s.1 => s.1 = s.1.max(end),
            _ => spans.push((x, end)),
        }
    }
    let cols = spans.len();
    if cols < 2 || lines.len() * cols > MAX_CELLS {
        return None;
    }
    let mut rows = Vec::new();
    for l in lines {
        let mut row: Vec<String> = Vec::new();
        row.resize_with(cols, String::new);
        for s in &l.segs {
            let c = spans.partition_point(|p| p.0 <= s.x).max(1) - 1;
            if !row[c].is_empty() {
                row[c].push(' ');
            }
            row[c].push_str(&s.text);
        }
        rows.push(row);
    }
    // Running text in two columns, and lists, are not tables.
    let cells = || rows.iter().flatten().filter(|c| !c.is_empty());
    let count = cells().count();
    let chars: usize = cells().map(|c| c.chars().count()).sum();
    let mark = |c: &String| {
        !c.chars().any(char::is_alphanumeric) || c.chars().count() <= 4 && c.ends_with(['.', ')'])
    };
    let marks = (0..cols).any(|c| rows.iter().all(|r| r[c].is_empty() || mark(&r[c])));
    let long = cells().any(|c| c.chars().count() > 80);
    if count * 10 < rows.len() * cols * 6 || chars > PROSE * count || long || marks {
        return None;
    }
    let (first, last) = (lines.first()?, lines.last()?);
    Some(Table {
        area: [
            spans[0].0,
            last.y - 0.25 * last.size,
            spans[cols - 1].1,
            first.y + 0.75 * first.size,
        ],
        ruled: false,
        caption: String::new(),
        rows,
    })
}

/// Lines on top of or right behind each other as one, sorted by place.
fn merge(rules: &[Rule]) -> Vec<Rule> {
    let mut all = rules.to_vec();
    all.sort_by(|a, b| a.at.total_cmp(&b.at));
    // Lines closer than 1.5 to the first of a group share its place.
    let mut head = f64::MIN;
    for r in &mut all {
        if r.at - head > 1.5 {
            head = r.at;
        }
        r.at = head;
    }
    all.sort_by(|a, b| a.at.total_cmp(&b.at).then(a.from.total_cmp(&b.from)));
    let mut out: Vec<Rule> = Vec::new();
    for r in all {
        match out.last_mut() {
            Some(o) if (o.at - r.at).abs() < 0.01 && r.from <= o.to + 2.0 => {
                o.to = o.to.max(r.to);
            }
            _ => out.push(r),
        }
    }
    out
}

/// Where lines stand, those within 3 points as one.
fn places(rules: &[Rule]) -> Vec<f64> {
    let mut v: Vec<f64> = rules.iter().map(|r| r.at).collect();
    v.sort_by(f64::total_cmp);
    v.dedup_by(|b, a| *b - *a <= 3.0);
    v
}

/// The first member of the set `i` is in.
fn top(set: &mut [usize], mut i: usize) -> usize {
    while set[i] != i {
        set[i] = set[set[i]];
        i = set[i];
    }
    i
}

fn unite(set: &mut [usize], a: usize, b: usize) {
    let (a, b) = (top(set, a), top(set, b));
    set[a.max(b)] = a.min(b);
}
