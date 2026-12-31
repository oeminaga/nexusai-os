//! Where everything of an HTML page goes: child of `html_page.rs` (2026-12-29).
//!
//! One walk over the nodes with a stack of open boxes; nothing recurses.  The
//! result is a flat list of items with places, in the order they are drawn.
//! Nothing is wider than the window: long words are broken and wide pictures
//! made smaller, because the page scrolls up and down only.
//!
//! Lengths across a line are in 1/64 pixel, all others in pixels.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use super::css::{Align, Display, Mark, Style, Valign, White};
use super::glyph::{Cache, Font, Glyphs};
use super::tree::{self, Body, Tree};
use super::{attr, push, DocError, Pic, Work, MAX_HEIGHT, MAX_ITEMS};

const COLS: usize = 1000;
const NONE: u32 = u32::MAX;
const FIELD: u32 = 0xFFF4_F4F4;
const EDGE: u32 = 0xFF9A_9A9A;

#[derive(Clone, Debug)]
pub enum What {
    /// Background and border (widths top, right, bottom, left).
    Box {
        w: i32,
        h: i32,
        back: u32,
        border: [u8; 4],
        edge: [u32; 4],
    },
    /// Words; `x` of the item is in 1/64 pixel and `y` the line they stand on.
    Text { from: u32, to: u32, w: i32 },
    /// A picture by its number.
    Picture { pic: u32, w: i32, h: i32 },
}

#[derive(Clone, Debug)]
pub struct Item {
    pub x: i32,
    pub y: i32,
    /// Whose style and link it has.
    pub node: u32,
    pub what: What,
}

/// The finished page.
#[derive(Default)]
pub struct Layout {
    pub items: Vec<Item>,
    pub text: String,
    pub height: i32,
    /// Nodes with an `id` or `name`, and where they start.
    pub anchors: Vec<(u32, i32)>,
    pub cut: bool,
}

/// Something on the line being filled.
#[derive(Clone, Debug)]
enum Piece {
    Text(u32, u32),
    /// White space around an inline element with a background.
    Gap,
    Picture(u32, i32),
    /// Items laid out from (0, 0), to be moved into place.
    Items(Range<usize>),
}

#[derive(Clone, Debug)]
struct Frag {
    piece: Piece,
    node: u32,
    w: i32,
    /// White space at its end, not counted at the end of a line.
    trail: i32,
    up: i32,
    down: i32,
}

#[derive(Default)]
struct Line {
    frags: Vec<Frag>,
    w: i32,
    /// Pieces before the last place where the line may end.
    brk: usize,
    /// `trail` of the last piece that is no gap; `None` = there is none.
    last: Option<i32>,
}

impl Line {
    fn put(&mut self, f: Frag) -> Result<(), DocError> {
        if !matches!(f.piece, Piece::Gap) {
            self.last = Some(f.trail);
        }
        self.w = self.w.saturating_add(f.w);
        push(&mut self.frags, f)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Block,
    Inline,
    InlineBlock,
    Table,
    Row,
    Cell,
}

struct Frame {
    node: u32,
    end: u32,
    kind: Kind,
    /// Inside padding.
    x: i32,
    w: i32,
    y: i32,
    /// Of the border box.
    top: i32,
    item: Option<usize>,
    first_item: usize,
    /// Its place is not fixed yet: margins may still move it down.
    loose: bool,
    line: Line,
    /// Line of the last words, for things that stand on it.
    base: i32,
    /// Padding and border at its end: right of an inline element, under what
    /// is in a cell.
    after: i32,
    /// Number of the next list item.
    count: i32,
}

struct Placed {
    node: u32,
    row: usize,
    col: usize,
    cols: usize,
    rows: usize,
}

/// A cell whose height is not known before its last row is.
struct Tall {
    last: usize,
    top: i32,
    h: i32,
    items: Range<usize>,
    item: Option<usize>,
    valign: Valign,
}

struct Table {
    cells: Vec<Placed>,
    next: usize,
    /// Left edge of each column, and the right end.
    x: Vec<i32>,
    gap: i32,
    row: usize,
    rows: usize,
    tall: Vec<Tall>,
}

/// Width of a line that does not wrap, in 1/64 pixel.
const MAX_LINE: i32 = MAX_HEIGHT * 64;
/// No place or size of an item is further from 0, in pixels: two of them can
/// be added, also in 1/64 pixel.
const FAR: i32 = 1 << 23;

impl Item {
    /// Move it, and keep it where it can be calculated with.
    fn shift(&mut self, dx: i32, dy: i32) {
        let near = |v: i32| v.clamp(-FAR, FAR);
        let wide = |v: i32| v.clamp(-FAR * 64, FAR * 64);
        self.y = near(self.y.saturating_add(dy));
        if let What::Text { w, .. } = &mut self.what {
            *w = wide(*w);
            self.x = wide(self.x.saturating_add(dx.saturating_mul(64)));
        } else {
            self.x = near(self.x.saturating_add(dx));
        }
        if let What::Box { w, h, .. } | What::Picture { w, h, .. } = &mut self.what {
            (*w, *h) = (near(*w), near(*h));
        }
    }
}

pub struct Flow<'a, 'w> {
    pub tree: &'a Tree,
    pub page: &'a str,
    pub styles: &'a [Style],
    /// The picture of an `<img>` node.
    pub pics: &'a [Pic],
    pub pic_of: &'a [(u32, u32)],
    pub cache: &'a mut Cache,
    pub fonts: &'a mut dyn Glyphs,
    pub work: &'a mut Work<'w>,
    pub out: Layout,
    frames: Vec<Frame>,
    tables: Vec<Table>,
    /// The margin between the last block and the next.
    margin: i32,
    /// A list mark waiting for its line: node, right edge, text.
    mark: Option<(u32, i32, String)>,
    /// Widths inside cells and the like that were measured already.
    known: Vec<(u32, i32, i32)>,
    /// Pixels for one pixel of a picture.
    zoom: i32,
}

pub fn font(s: &Style) -> Font {
    Font {
        size: s.size,
        bold: s.bold,
        italic: s.italic,
        mono: s.mono,
    }
}

struct Edges {
    margin: [Option<i32>; 4],
    /// Border and padding.
    pad: [i32; 4],
}

fn edges(s: &Style, whole: i32) -> Edges {
    let mut e = Edges {
        margin: [Some(0); 4],
        pad: [0; 4],
    };
    for i in 0..4 {
        // Negative margins would lay things over each other.
        e.margin[i] = s.margin[i].px(whole, s.size).map(|m| m.max(0));
        let p = s.padding[i].px(whole, s.size).unwrap_or(0).max(0);
        e.pad[i] = p + i32::from(s.border[i]);
    }
    e
}

/// Width inside padding that a style asks for, in a space `whole` wide.
fn wanted(s: &Style, whole: i32, pad: i32) -> Option<i32> {
    let less = if s.border_box { pad } else { 0 };
    let w = s.width.px(whole, s.size).map(|w| w - less);
    let most = s.max_width.px(whole, s.size).map(|w| w - less);
    match (w, most) {
        (Some(w), Some(m)) => Some(w.min(m)),
        (w, _) => w,
    }
}

/// A height in the style is the least one: nothing is cut off.
fn fixed_height(s: &Style) -> Option<i32> {
    match s.height {
        super::css::Len::Pct(_) => None,
        l => l.px(0, s.size).filter(|h| *h > 0),
    }
}

fn cjk(c: char) -> bool {
    matches!(u32::from(c), 0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF)
}

/// Words, spaces and line ends of a text, one after the other.
fn pieces(s: &str) -> impl Iterator<Item = &str> {
    let mut rest = s;
    core::iter::from_fn(move || {
        let first = rest.chars().next()?;
        let mut end = first.len_utf8();
        if first != '\n' && !cjk(first) {
            let space = matches!(first, ' ' | '\t');
            let mut last = first;
            for c in rest[end..].chars() {
                let more = c != '\n'
                    && !cjk(c)
                    && matches!(c, ' ' | '\t') == space
                    // A word may be broken behind its hyphen.
                    && !(last == '-' && c.is_alphabetic() && end > 1);
                if !more {
                    break;
                }
                end += c.len_utf8();
                last = c;
            }
        }
        let (w, more) = rest.split_at(end);
        rest = more;
        Some(w)
    })
}

fn roman(mut n: i32) -> String {
    let all = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut out = String::new();
    for (v, s) in all {
        while n >= v {
            out.push_str(s);
            n -= v;
        }
    }
    out
}

fn mark_text(m: Mark, n: i32) -> String {
    let upper = |s: String, up: bool| if up { s.to_ascii_uppercase() } else { s };
    match m {
        Mark::None => String::new(),
        Mark::Disc => "\u{2022}".into(),
        Mark::Circle => "\u{25e6}".into(),
        Mark::Square => "\u{25aa}".into(),
        Mark::Alpha(up) if (1..=26).contains(&n) => {
            upper(format!("{}.", char::from(b'a' + n as u8 - 1)), up)
        }
        Mark::Roman(up) if (1..4000).contains(&n) => upper(format!("{}.", roman(n)), up),
        _ => format!("{n}."),
    }
}

impl<'a, 'w> Flow<'a, 'w> {
    #[allow(clippy::too_many_arguments)] // the parts of the page, borrowed one by one
    pub fn new(
        tree: &'a Tree,
        page: &'a str,
        styles: &'a [Style],
        pics: &'a [Pic],
        pic_of: &'a [(u32, u32)],
        cache: &'a mut Cache,
        fonts: &'a mut dyn Glyphs,
        work: &'a mut Work<'w>,
    ) -> Self {
        Self {
            tree,
            page,
            styles,
            pics,
            pic_of,
            cache,
            fonts,
            work,
            out: Layout::default(),
            frames: Vec::new(),
            tables: Vec::new(),
            margin: 0,
            mark: None,
            known: Vec::new(),
            zoom: 1,
        }
    }

    fn style(&self, node: u32) -> &'a Style {
        self.styles.get(node as usize).unwrap_or(&Style::FIRST)
    }

    fn element(&self, node: u32) -> (tree::Name, &'a str) {
        match self.tree.nodes[node as usize].body {
            Body::Element(n, a) => (n, tree::text(self.page, a)),
            Body::Text(..) => (tree::Name::default(), ""),
        }
    }

    /// Lay the page out for a window `width` wide.
    pub fn run(mut self, width: i32, zoom: i32) -> Result<Layout, DocError> {
        self.zoom = zoom;
        let n = self.tree.nodes.len() as u32;
        push(&mut self.frames, frame(NONE, n, Kind::Block, 0, width, 0))?;
        let mut i = 0;
        while i < n {
            self.leave(i)?;
            if self.out.items.len() >= MAX_ITEMS || self.top().y > MAX_HEIGHT {
                self.out.cut = true;
                break;
            }
            self.work.pay(1)?;
            i = self.enter(i)?;
        }
        self.leave(n)?;
        while self.frames.len() > 1 {
            self.close()?;
        }
        self.line_end(true)?;
        self.settle();
        self.out.height = self.top().y.max(1);
        Ok(self.out)
    }

    fn top(&mut self) -> &mut Frame {
        // The first frame is only taken off after the last step.
        let i = self.frames.len() - 1;
        &mut self.frames[i]
    }

    /// The innermost box that holds lines: not an inline element.
    fn holder(&self) -> usize {
        let at = self.frames.iter().rposition(|f| f.kind != Kind::Inline);
        at.unwrap_or(0)
    }

    fn leave(&mut self, i: u32) -> Result<(), DocError> {
        while self.frames.len() > 1 && self.top().end <= i {
            self.close()?;
        }
        Ok(())
    }

    /// Fix the margin above what comes now.
    fn settle(&mut self) {
        let at = self.holder();
        let y = self.frames[at].y + self.margin;
        self.margin = 0;
        for f in self.frames[..=at].iter_mut().rev() {
            if f.kind == Kind::Inline {
                continue;
            }
            f.y = y;
            if !f.loose {
                break;
            }
            f.loose = false;
            f.top = y;
            if let Some(i) = f.item {
                self.out.items[i].y = y;
            }
        }
    }

    /// Nothing more fits on the page.  Asked inside a text too: a single one
    /// can hold millions of lines.
    fn full(&mut self) -> bool {
        let f = &self.frames[self.holder()];
        let full = self.out.items.len() >= MAX_ITEMS
            || f.y > MAX_HEIGHT
            || f.line.w > MAX_LINE
            || f.line.frags.len() >= MAX_ITEMS;
        self.out.cut |= full;
        full
    }

    /// Append to the letters of the page.
    fn say(&mut self, s: &str) -> Result<(), DocError> {
        let text = &mut self.out.text;
        text.try_reserve(s.len()).map_err(|_| DocError::NoMemory)?;
        text.push_str(s);
        Ok(())
    }

    /// Pay for `n` steps and for the letters drawn since the last time.
    fn pay(&mut self, n: usize) -> Result<(), DocError> {
        let made = core::mem::take(&mut self.cache.made);
        self.work.pay((n + made) as u64)
    }

    fn item(&mut self, mut item: Item) -> Result<usize, DocError> {
        item.shift(0, 0);
        push(&mut self.out.items, item)?;
        Ok(self.out.items.len() - 1)
    }

    // ── Boxes ───────────────────────────────────────────────────────────────

    /// Take node `i`; returns the next one to look at.
    fn enter(&mut self, i: u32) -> Result<u32, DocError> {
        let node = self.tree.nodes[i as usize];
        let Body::Element(name, attrs) = node.body else {
            self.text(i)?;
            return Ok(i + 1);
        };
        let s = *self.style(i);
        if s.display == Display::None {
            return Ok(node.end);
        }
        let attrs = tree::text(self.page, attrs);
        if attr(attrs, "id").is_some() || attr(attrs, "name").is_some() {
            if s.display == Display::Block {
                self.line_end(true)?;
            }
            // Inside an inline block places are not final: take the line it is on.
            let inner = self.frames.iter().position(|f| f.kind == Kind::InlineBlock);
            let before = &self.frames[..inner.unwrap_or(self.frames.len()).max(1)];
            let y = before
                .iter()
                .rev()
                .find(|f| f.kind != Kind::Inline)
                .map_or(0, |f| f.y);
            push(&mut self.out.anchors, (i, y + self.margin))?;
        }
        let n = name.as_str();
        match n {
            "br" => {
                if self.frames[self.holder()].line.frags.is_empty() {
                    self.empty_line(i)?;
                } else {
                    self.line_end(true)?;
                }
                return Ok(node.end);
            }
            "img" => {
                self.picture(i)?;
                return Ok(node.end);
            }
            "input" => {
                self.field(i, attrs)?;
                return Ok(node.end);
            }
            "wbr" => {
                let at = self.holder();
                let line = &mut self.frames[at].line;
                line.brk = line.frags.len();
                return Ok(node.end);
            }
            _ if tree::NAMED.contains(&n) => {
                let words = format!("[{n}]");
                self.words(i, &words, White::Normal)?;
                return Ok(node.end);
            }
            _ => {}
        }
        if self.frames.last().is_some_and(|f| f.kind == Kind::Table) {
            if tree::is_section(n) {
                return Ok(i + 1);
            }
            if n == "tr" {
                return self.row(i, node.end);
            }
        }
        if tree::is_cell(n) && self.top().kind == Kind::Row {
            return self.cell(i, node.end, &s);
        }
        match s.display {
            Display::Inline => self.inline(i, node.end, &s)?,
            Display::InlineBlock if n != "table" => self.inline_block(i, node.end, &s)?,
            _ if n == "table" => self.table(i, node.end, &s)?,
            _ => self.block(i, node.end, &s, n, attrs)?,
        }
        Ok(i + 1)
    }

    fn background(&mut self, i: u32, s: &Style, x: i32, w: i32) -> Result<Option<usize>, DocError> {
        if s.back >> 24 == 0 && s.border == [0; 4] {
            return Ok(None);
        }
        let item = Item {
            x,
            y: 0,
            node: i,
            what: What::Box {
                w,
                h: 0,
                back: s.back,
                border: s.border,
                edge: s.edge.map(|e| e.unwrap_or(s.color)),
            },
        };
        self.item(item).map(Some)
    }

    fn block(
        &mut self,
        i: u32,
        end: u32,
        s: &Style,
        name: &str,
        attrs: &str,
    ) -> Result<(), DocError> {
        self.line_end(true)?;
        let at = self.holder();
        let (px, pw) = (self.frames[at].x, self.frames[at].w);
        let e = edges(s, pw);
        let pad = e.pad[1] + e.pad[3];
        let (left, right) = (e.margin[3].unwrap_or(0), e.margin[1].unwrap_or(0));
        let room = (pw - left - right - pad).max(1);
        let mut w = room;
        if let Some(l) = wanted(s, pw, pad) {
            w = l.clamp(1, room);
        } else if let Some(m) = s.max_width.px(pw, s.size) {
            let less = if s.border_box { pad } else { 0 };
            w = (m - less).clamp(1, room);
        }
        let free = room - w;
        let x = px
            + left
            + match (e.margin[3], e.margin[1]) {
                (None, None) => free / 2,
                (None, Some(_)) => free,
                _ => 0,
            };
        self.margin = self.margin.max(e.margin[0].unwrap_or(0));
        let first_item = self.out.items.len();
        let item = self.background(i, s, x, w + pad)?;
        if e.pad[0] > 0 {
            self.settle();
        }
        let y = self.frames[at].y;
        if let Some(k) = item {
            self.out.items[k].y = y;
        }
        let mut f = frame(i, end, Kind::Block, x + e.pad[3], w, y + e.pad[0]);
        f.top = y;
        f.item = item;
        f.first_item = first_item;
        f.loose = e.pad[0] == 0;
        if name == "ol" {
            f.count = attr(attrs, "start")
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(1);
        }
        push(&mut self.frames, f)?;
        if name == "li" {
            let given = attr(attrs, "value").and_then(|v| v.trim().parse::<i32>().ok());
            let around = self.frames.len() - 1;
            let list = self.frames[..around]
                .iter_mut()
                .rev()
                .find(|f| f.kind != Kind::Inline);
            let n = list.map_or(1, |l| {
                let n = given.unwrap_or(l.count);
                l.count = n.saturating_add(1);
                n
            });
            let words = mark_text(s.mark, n);
            if !words.is_empty() {
                self.mark = Some((i, x + e.pad[3], words));
            }
        }
        Ok(())
    }

    fn inline(&mut self, i: u32, end: u32, s: &Style) -> Result<(), DocError> {
        let at = self.holder();
        let e = edges(s, self.frames[at].w);
        let left = e.pad[3] + e.margin[3].unwrap_or(0);
        if left > 0 {
            self.gap(i, left)?;
        }
        let mut f = frame(i, end, Kind::Inline, 0, 0, 0);
        f.after = e.pad[1] + e.margin[1].unwrap_or(0);
        push(&mut self.frames, f)
    }

    fn gap(&mut self, node: u32, w: i32) -> Result<(), DocError> {
        self.add(Frag {
            piece: Piece::Gap,
            node,
            w: w * 64,
            trail: 0,
            up: 0,
            down: 0,
        })
    }

    fn inline_block(&mut self, i: u32, end: u32, s: &Style) -> Result<(), DocError> {
        let at = self.holder();
        let room = self.frames[at].w;
        let e = edges(s, room);
        let pad = e.pad[1] + e.pad[3];
        let sides = pad + e.margin[1].unwrap_or(0) + e.margin[3].unwrap_or(0);
        let most = (room - sides).max(1);
        let w = match wanted(s, room, pad) {
            Some(w) => w,
            None => self.measure(i)?.1,
        };
        let w = w.clamp(1, most);
        // What is on the line goes on when this is done; margins inside stay
        // inside, so the one outside is fixed first.
        self.settle();
        let first_item = self.out.items.len();
        let x = e.margin[3].unwrap_or(0);
        let item = self.background(i, s, x, w + pad)?;
        let y = e.margin[0].unwrap_or(0);
        if let Some(k) = item {
            self.out.items[k].y = y;
        }
        let mut f = frame(i, end, Kind::InlineBlock, x + e.pad[3], w, y + e.pad[0]);
        f.top = y;
        f.item = item;
        f.first_item = first_item;
        push(&mut self.frames, f)
    }

    /// The innermost open box ends.
    fn close(&mut self) -> Result<(), DocError> {
        let kind = self.top().kind;
        if kind == Kind::Inline {
            let (node, right) = (self.top().node, self.top().after);
            if right > 0 {
                self.gap(node, right)?;
            }
            self.frames.pop();
            return Ok(());
        }
        self.line_end(true)?;
        let node = self.top().node;
        if self.mark.as_ref().is_some_and(|m| m.0 == node) {
            // An empty list item still has its mark.
            self.empty_line(node)?;
        }
        let s = *self.style(node);
        let outer = self.frames.len().checked_sub(2).map_or(0, |n| {
            let at = self.frames[..=n]
                .iter()
                .rposition(|f| f.kind != Kind::Inline);
            self.frames[at.unwrap_or(0)].w
        });
        let e = edges(&s, outer);
        match kind {
            Kind::Row => return self.row_end(),
            Kind::Cell => return self.cell_end(&s),
            Kind::Table => self.table_end(),
            _ => {}
        }
        let inside = kind == Kind::InlineBlock;
        if let (true, Some(h)) = (kind != Kind::Table, fixed_height(&s)) {
            let least = self.top().top + h + if s.border_box { 0 } else { e.pad[0] + e.pad[2] };
            if self.top().y + self.margin + e.pad[2] < least {
                self.settle();
                self.top().y = least - e.pad[2];
            }
        }
        if e.pad[2] > 0 || inside || kind == Kind::Table {
            self.settle();
        }
        let Some(f) = self.frames.pop() else {
            return Ok(());
        };
        let bottom = f.y + e.pad[2];
        if let Some(Item {
            what: What::Box { h, .. },
            ..
        }) = f.item.and_then(|i| self.out.items.get_mut(i))
        {
            *h = bottom - f.top;
        }
        if inside {
            let h = bottom + e.margin[2].unwrap_or(0);
            let base = if f.base > 0 { f.base } else { bottom };
            let w = f.w + e.pad[1] + e.pad[3] + e.margin[1].unwrap_or(0) + e.margin[3].unwrap_or(0);
            return self.add(Frag {
                piece: Piece::Items(f.first_item..self.out.items.len()),
                node: f.node,
                w: w * 64,
                trail: 0,
                up: base,
                down: h - base,
            });
        }
        let at = self.holder();
        self.frames[at].y = bottom;
        self.frames[at].loose &= f.loose;
        self.margin = self.margin.max(e.margin[2].unwrap_or(0));
        Ok(())
    }

    // ── Lines ───────────────────────────────────────────────────────────────

    fn text(&mut self, i: u32) -> Result<(), DocError> {
        let Body::Text(span, entities) = self.tree.nodes[i as usize].body else {
            return Ok(());
        };
        let raw = tree::text(self.page, span);
        let mut plain = super::room(raw.len())?;
        super::plain(raw, entities, &mut plain);
        let white = self.style(i).white;
        let mut s = plain.as_str();
        if white == White::Pre {
            // The line end right behind `<pre>` does not count.
            let parent = self.tree.nodes[i as usize].parent;
            let first = parent != NONE && i == parent + 1;
            if first && matches!(self.element(parent).0.as_str(), "pre" | "textarea") {
                s = s.strip_prefix('\n').unwrap_or(s);
            }
        }
        self.words(i, s, white)
    }

    fn words(&mut self, node: u32, s: &str, white: White) -> Result<(), DocError> {
        let font = font(self.style(node));
        self.out
            .text
            .try_reserve(s.len())
            .map_err(|_| DocError::NoMemory)?;
        for p in pieces(s) {
            self.pay(p.len())?;
            if self.full() {
                return Ok(());
            }
            let first = p.chars().next().unwrap_or(' ');
            let pre = white == White::Pre;
            if first == '\n' && pre {
                if self.frames[self.holder()].line.frags.is_empty() {
                    self.empty_line(node)?;
                } else {
                    self.line_end(true)?;
                }
                continue;
            }
            let at = self.holder();
            if !matches!(first, ' ' | '\t' | '\n') {
                self.word(node, p, font)?;
                let line = &mut self.frames[at].line;
                if cjk(first) || p.ends_with('-') {
                    line.brk = line.frags.len();
                }
                continue;
            }
            let line = &self.frames[at].line;
            let spaces = if pre {
                p.chars().map(|c| if c == '\t' { 8 } else { 1 }).sum()
            } else {
                // Not at the start of a line, and one for a whole run.
                usize::from(line.last == Some(0))
            };
            if spaces == 0 {
                continue;
            }
            let one = self.cache.get(' ', font, self.fonts).advance;
            let from = self.out.text.len() as u32;
            self.pay(spaces)?;
            let text = &mut self.out.text;
            text.try_reserve(spaces).map_err(|_| DocError::NoMemory)?;
            text.extend(core::iter::repeat_n(' ', spaces));
            let w = one.saturating_mul(spaces as i32).min(MAX_LINE);
            let (up, down) = self.reach(node, font);
            // A space never starts a line: it hangs at the end of the last.
            let line = &mut self.frames[at].line;
            line.put(Frag {
                piece: Piece::Text(from, self.out.text.len() as u32),
                node,
                w,
                trail: w,
                up,
                down,
            })?;
            if white != White::NoWrap || line.w > self.frames[at].w.saturating_mul(64) {
                let line = &mut self.frames[at].line;
                line.brk = line.frags.len();
            }
        }
        Ok(())
    }

    /// How far the line of this style reaches over and under its letters.
    fn reach(&mut self, node: u32, font: Font) -> (i32, i32) {
        let m = self.cache.get('x', font, self.fonts);
        let h = self
            .styles
            .get(node as usize)
            .unwrap_or(&Style::FIRST)
            .line_height();
        let up = m.up + (h - m.up - m.down).div_euclid(2);
        (up, h - up)
    }

    fn word(&mut self, node: u32, s: &str, font: Font) -> Result<(), DocError> {
        let at = self.holder();
        let room = self.frames[at].w.saturating_mul(64);
        let (up, down) = self.reach(node, font);
        let mut rest = s;
        while !rest.is_empty() && !self.full() {
            // As much as fits on a line of its own.
            let (mut end, mut w) = (0, 0i32);
            for c in rest.chars() {
                let a = self.cache.get(c, font, self.fonts).advance;
                self.pay(1)?;
                if end > 0 && w + a > room {
                    break;
                }
                w += a;
                end += c.len_utf8();
            }
            let broken = end < rest.len();
            let from = self.out.text.len() as u32;
            self.say(&rest[..end])?;
            self.add(Frag {
                piece: Piece::Text(from, self.out.text.len() as u32),
                node,
                w,
                trail: 0,
                up,
                down,
            })?;
            if broken {
                self.line_end(false)?;
            }
            rest = &rest[end..];
        }
        Ok(())
    }

    /// Put a piece on the line, ending the line before it when it is full.
    fn add(&mut self, f: Frag) -> Result<(), DocError> {
        let at = self.holder();
        let room = self.frames[at].w.saturating_mul(64);
        let own_break = matches!(f.piece, Piece::Picture(..) | Piece::Items(_));
        let line = &mut self.frames[at].line;
        if own_break && self.styles[f.node as usize].white != White::NoWrap {
            line.brk = line.frags.len();
        }
        if line.w.saturating_add(f.w) > room {
            if line.brk > 0 {
                self.line_out(self.frames[at].line.brk)?;
            }
            // A row of pieces without a space between them is still too long.
            let line = &self.frames[at].line;
            if line.last.is_some() && line.w.saturating_add(f.w) > room {
                self.line_out(self.frames[at].line.frags.len())?;
            }
        }
        let line = &mut self.frames[at].line;
        line.put(f)?;
        if own_break {
            line.brk = line.frags.len();
        }
        Ok(())
    }

    /// `all`: the paragraph ends too, so nothing that is only space stays.
    fn line_end(&mut self, all: bool) -> Result<(), DocError> {
        let at = self.holder();
        let n = self.frames[at].line.frags.len();
        if n == 0 {
            // A second `<br>`, or a block behind a block.
            return Ok(());
        }
        if all && self.frames[at].line.last.is_none() {
            self.frames[at].line = Line::default();
            return Ok(());
        }
        self.line_out(n)
    }

    fn empty_line(&mut self, node: u32) -> Result<(), DocError> {
        let font = font(self.style(node));
        let (up, down) = self.reach(node, font);
        let end = self.out.text.len() as u32;
        let at = self.holder();
        self.frames[at].line.put(Frag {
            piece: Piece::Text(end, end),
            node,
            w: 0,
            trail: 0,
            up,
            down,
        })?;
        self.line_out(1)
    }

    /// Place the first `n` pieces of the line; the others start the next.
    fn line_out(&mut self, n: usize) -> Result<(), DocError> {
        self.settle();
        let at = self.holder();
        let line = core::mem::take(&mut self.frames[at].line);
        let mut frags = line.frags;
        self.pay(frags.len())?;
        let rest = frags.split_off(n.min(frags.len()));
        self.frames[at].line.w = rest.iter().fold(0i32, |a, f| a.saturating_add(f.w));
        let mut real = rest.iter().rev().filter(|f| !matches!(f.piece, Piece::Gap));
        self.frames[at].line.last = real.next().map(|f| f.trail);
        self.frames[at].line.frags = rest;

        let up = frags.iter().map(|f| f.up).max().unwrap_or(0);
        let down = frags.iter().map(|f| f.down).max().unwrap_or(0);
        let used: i32 = frags.iter().fold(0i32, |a, f| a.saturating_add(f.w));
        let trail = frags.last().map_or(0, |f| f.trail);
        let f = &self.frames[at];
        let (left, top) = (f.x, f.y);
        let base = top + up;
        let free = (f.w.saturating_mul(64) - (used - trail)).max(0);
        let block = f.node;
        let x0 = left * 64
            + match self.style(block).align {
                Align::Left => 0,
                Align::Center => free / 2,
                Align::Right => free,
            };
        // An inline block is moved later; the mark waits for the line it is on.
        let inside = self.frames.iter().any(|f| f.kind == Kind::InlineBlock);
        if let Some((node, right, words)) = self.mark.take_if(|_| !inside) {
            let font = font(self.style(node));
            let w = self.cache.width(&words, font, self.fonts);
            let from = self.out.text.len() as u32;
            self.say(&words)?;
            let to = self.out.text.len() as u32;
            self.item(Item {
                x: (right * 64 - w - font.size * 32).max(0),
                y: base,
                node,
                what: What::Text { from, to, w },
            })?;
        }
        self.backs(&frags, x0, base)?;

        let mut x = x0;
        // Words of one style that follow each other are one item.
        let mut run: Option<(u32, u32, u32, i32, i32)> = None;
        for f in frags {
            let next = match (&f.piece, &mut run) {
                (Piece::Text(a, b), Some(r)) if r.0 == f.node && r.2 == *a => {
                    r.2 = *b;
                    r.4 = r.4.saturating_add(f.w);
                    x = x.saturating_add(f.w);
                    continue;
                }
                (Piece::Text(a, b), _) if a < b => Some((f.node, *a, *b, x, f.w)),
                _ => None,
            };
            if let Some(r) = core::mem::replace(&mut run, next) {
                self.run_out(r, base)?;
            }
            match f.piece {
                Piece::Picture(pic, h) => {
                    let e = edges(self.style(f.node), 0);
                    let side = e.pad[3] + e.margin[3].unwrap_or(0);
                    let sides = side + e.pad[1] + e.margin[1].unwrap_or(0);
                    self.item(Item {
                        x: x / 64 + side,
                        y: base - f.up + e.pad[0] + e.margin[0].unwrap_or(0),
                        node: f.node,
                        what: What::Picture {
                            pic,
                            w: f.w / 64 - sides,
                            h,
                        },
                    })?;
                }
                Piece::Items(r) => self.shift(r, x / 64, base - f.up),
                _ => {}
            }
            x = x.saturating_add(f.w);
        }
        if let Some(r) = run {
            self.run_out(r, base)?;
        }
        let f = &mut self.frames[at];
        f.y = top + up + down;
        f.base = base;
        Ok(())
    }

    fn run_out(&mut self, r: (u32, u32, u32, i32, i32), y: i32) -> Result<(), DocError> {
        let (node, from, to, x, w) = r;
        self.item(Item {
            x,
            y,
            node,
            what: What::Text { from, to, w },
        })?;
        Ok(())
    }

    /// Backgrounds and borders of inline elements on one line.
    fn backs(&mut self, frags: &[Frag], x0: i32, base: i32) -> Result<(), DocError> {
        let mut x = x0;
        let mut open: Option<(u32, i32)> = None;
        let mut i = 0;
        while i <= frags.len() {
            let deco = frags.get(i).map_or(NONE, |f| self.style(f.node).deco);
            if let Some((node, from)) = open.filter(|o| o.0 != deco) {
                let s = *self.style(node);
                let font = font(&s);
                let (up, down) = {
                    let m = self.cache.get('x', font, self.fonts);
                    (m.up, m.down)
                };
                let e = edges(&s, 0);
                if let Some(k) = self.background(node, &s, from / 64, (x - from) / 64)? {
                    let it = &mut self.out.items[k];
                    it.y = base - up - e.pad[0];
                    if let What::Box { h, .. } = &mut it.what {
                        *h = up + down + e.pad[0] + e.pad[2];
                    }
                }
                open = None;
            }
            if deco != NONE && open.is_none() {
                open = Some((deco, x));
            }
            x = x.saturating_add(frags.get(i).map_or(0, |f| f.w));
            i += 1;
        }
        Ok(())
    }

    fn shift(&mut self, r: Range<usize>, dx: i32, dy: i32) {
        for it in self.out.items.get_mut(r).into_iter().flatten() {
            it.shift(dx, dy);
        }
    }

    // ── Pictures and fields ─────────────────────────────────────────────────

    /// Size of a picture in a space `room` wide; `None` = show words instead.
    fn size_of(&self, i: u32, room: i32) -> Option<(u32, i32, i32)> {
        let pic = self
            .pic_of
            .binary_search_by_key(&i, |p| p.0)
            .ok()
            .map(|k| self.pic_of[k].1)?;
        let s = self.style(i);
        let real = match &self.pics[pic as usize] {
            Pic::Failed => return None,
            Pic::Waiting => None,
            Pic::Ready(p) => Some((p.w as i32 * self.zoom, p.h as i32 * self.zoom)),
        };
        let e = edges(s, room);
        let pad = e.pad[1] + e.pad[3];
        let less = if s.border_box { pad } else { 0 };
        let mut w = s.width.px(room, s.size).map(|w| w - less);
        let mut h = match s.height {
            super::css::Len::Pct(_) => None,
            l => l.px(room, s.size),
        };
        let (rw, rh) = real.unwrap_or((32, 32));
        let part =
            |a: i32, b: i32, c: i32| (i64::from(a) * i64::from(b) / i64::from(c.max(1))) as i32;
        match (w, h) {
            (None, None) => (w, h) = (Some(rw), Some(rh)),
            (Some(x), None) => h = Some(part(x, rh, rw)),
            (None, Some(y)) => w = Some(part(y, rw, rh)),
            _ => {}
        }
        let (mut w, mut h) = (w.unwrap_or(1).max(1), h.unwrap_or(1).max(1));
        let sides = pad + e.margin[1].unwrap_or(0) + e.margin[3].unwrap_or(0);
        let mut most = (room - sides).max(1);
        if let Some(m) = s.max_width.px(room, s.size) {
            most = most.min((m - less).max(1));
        }
        if w > most {
            h = part(h, most, w).max(1);
            w = most;
        }
        Some((pic, w, h.min(MAX_HEIGHT)))
    }

    /// What stands for a picture that cannot be shown.
    fn alt(&self, i: u32) -> Option<String> {
        let (_, attrs) = self.element(i);
        match attr(attrs, "alt").map(|a| super::short(a, 512)) {
            // Said to be decoration.
            Some(a) if a.is_empty() => None,
            Some(a) => Some(format!("[{a}]")),
            None => Some("[picture]".into()),
        }
    }

    fn picture(&mut self, i: u32) -> Result<(), DocError> {
        let room = self.frames[self.holder()].w;
        let Some((pic, w, h)) = self.size_of(i, room) else {
            return match self.alt(i) {
                Some(words) => self.words(i, &words, White::Normal),
                None => Ok(()),
            };
        };
        let s = *self.style(i);
        let block = s.display == Display::Block;
        if block {
            self.line_end(true)?;
        }
        let e = edges(&s, 0);
        let m = |k: usize| e.margin[k].unwrap_or(0);
        let up = h + e.pad[0] + e.pad[2] + m(0) + m(2);
        if block && e.margin[3].is_none() {
            let free = (room - w - e.pad[1] - e.pad[3] - m(1)).max(0);
            self.gap(
                i,
                if e.margin[1].is_none() {
                    free / 2
                } else {
                    free
                },
            )?;
        }
        self.add(Frag {
            piece: Piece::Picture(pic, h),
            node: i,
            w: (w + e.pad[1] + e.pad[3] + m(1) + m(3)) * 64,
            trail: 0,
            up,
            down: 0,
        })?;
        if block {
            self.line_end(true)?;
        }
        Ok(())
    }

    /// Words, width and height of a form field.
    fn field_size(&mut self, i: u32, attrs: &str) -> (String, i32, i32) {
        let kind = attr(attrs, "type").unwrap_or("text").to_ascii_lowercase();
        let s = *self.style(i);
        let font = font(&s);
        if matches!(kind.as_str(), "checkbox" | "radio") {
            return (String::new(), s.size * 4 / 5, s.size * 4 / 5);
        }
        let get = |n: &str| {
            attr(attrs, n)
                .map(|v| super::short(v, 200))
                .filter(|v| !v.is_empty())
        };
        let (words, w) = match kind.as_str() {
            "submit" | "reset" | "button" | "image" => {
                let words = get("value").or_else(|| get("alt"));
                let words = words
                    .unwrap_or_else(|| if kind == "reset" { "Reset" } else { "Submit" }.into());
                let w = self.cache.width(&words, font, self.fonts) / 64 + s.size;
                (words, w)
            }
            // Never the characters of a password.
            "password" => (String::new(), s.size * 10),
            _ => {
                let words = get("value").or_else(|| get("placeholder"));
                (words.unwrap_or_default(), s.size * 10)
            }
        };
        (words, w, s.size * 7 / 4)
    }

    /// A field nobody can fill in: this page is for reading.
    fn field(&mut self, i: u32, attrs: &str) -> Result<(), DocError> {
        let room = self.frames[self.holder()].w;
        let (words, w, h) = self.field_size(i, attrs);
        let s = *self.style(i);
        let w = s.width.px(room, s.size).unwrap_or(w).clamp(4, room.max(4));
        let font = font(&s);
        let first = self.item(Item {
            x: 0,
            y: 0,
            node: i,
            what: What::Box {
                w,
                h,
                back: FIELD,
                border: [1; 4],
                edge: [EDGE; 4],
            },
        })?;
        let (up, down) = {
            let m = self.cache.get('x', font, self.fonts);
            (m.up, m.down)
        };
        let base = (h - up - down) / 2 + up;
        let pad = (s.size / 2).min(w / 4);
        let (mut end, mut tw) = (0, 0);
        for c in words.chars() {
            let a = self.cache.get(c, font, self.fonts).advance;
            if tw + a > (w - 2 * pad) * 64 {
                break;
            }
            tw += a;
            end += c.len_utf8();
        }
        if end > 0 {
            let from = self.out.text.len() as u32;
            self.say(&words[..end])?;
            let to = self.out.text.len() as u32;
            self.item(Item {
                x: pad * 64,
                y: base,
                node: i,
                what: What::Text { from, to, w: tw },
            })?;
        }
        self.add(Frag {
            piece: Piece::Items(first..self.out.items.len()),
            node: i,
            w: (w + 4) * 64,
            trail: 0,
            up: base,
            down: h - base + 2,
        })
    }

    // ── Widths before the layout ────────────────────────────────────────────

    /// Smallest and natural width of what is inside node `i`, without its own
    /// padding.  Remembered, so tables in tables are measured once.
    fn measure(&mut self, i: u32) -> Result<(i32, i32), DocError> {
        struct M {
            node: u32,
            end: u32,
            row: bool,
            min: i32,
            max: i32,
            line: i32,
        }
        let find = |k: &Vec<(u32, i32, i32)>, i: u32| {
            k.binary_search_by_key(&i, |m| m.0)
                .ok()
                .map(|p| (k[p].1, k[p].2))
        };
        if let Some(m) = find(&self.known, i) {
            return Ok(m);
        }
        let new = |node: u32, end: u32, row: bool| M {
            node,
            end,
            row,
            min: 0,
            max: 0,
            line: 0,
        };
        let end = self.tree.nodes[i as usize].end;
        let mut open = Vec::new();
        push(&mut open, new(i, end, false))?;
        let mut done = (0, 0);
        let mut j = i + 1;
        loop {
            while open.last().is_some_and(|m| m.end <= j) {
                let Some(m) = open.pop() else { break };
                let (mut min, mut max) = (m.min, m.max.max(m.line).max(m.min));
                let s = *self.style(m.node);
                let (name, _) = self.element(m.node);
                let table = name.as_str() == "table";
                if table && m.end > m.node + 1 && find(&self.known, m.node).is_none() {
                    // Its cells are known by now: this goes no deeper.
                    let end = self.tree.nodes[m.node as usize].end;
                    let (cells, _, n) = self.cells(m.node, end)?;
                    let gap = if s.collapse { 0 } else { s.spacing };
                    let (a, b) = self.needs(&cells, n, 0, gap)?;
                    let sum = |v: Vec<i32>| {
                        v.iter()
                            .fold(gap * (n as i32 + 1), |a, w| a.saturating_add(*w))
                    };
                    (min, max) = (min.max(sum(a)), max.max(sum(b)));
                }
                let keep =
                    table || tree::is_cell(name.as_str()) || s.display == Display::InlineBlock;
                if keep || open.is_empty() {
                    if let Err(p) = self.known.binary_search_by_key(&m.node, |k| k.0) {
                        self.known.try_reserve(1).map_err(|_| DocError::NoMemory)?;
                        self.known.insert(p, (m.node, min, max));
                    }
                }
                let Some(out) = open.last_mut() else {
                    done = (min, max);
                    break;
                };
                let e = edges(&s, 0);
                let mut sides = e.pad[1] + e.pad[3];
                if !tree::is_cell(name.as_str()) {
                    sides += e.margin[1].unwrap_or(0) + e.margin[3].unwrap_or(0);
                }
                let (mut min, mut max) = (min, max);
                if let Some(w) = wanted(&s, 0, e.pad[1] + e.pad[3]).filter(|w| *w > 0) {
                    max = w.max(min);
                    min = min.max(w.min(max));
                }
                (min, max) = (min.saturating_add(sides), max.saturating_add(sides));
                if out.row {
                    out.min = out.min.saturating_add(min);
                    out.max = out.max.saturating_add(max).saturating_add(s.spacing);
                } else if s.display == Display::InlineBlock {
                    out.min = out.min.max(min);
                    out.line = out.line.saturating_add(max);
                } else {
                    out.min = out.min.max(min);
                    out.max = out.max.max(max);
                }
            }
            if open.is_empty() {
                return Ok(done);
            }
            self.work.pay(1)?;
            let node = self.tree.nodes[j as usize];
            let s = *self.style(j);
            let font = font(&s);
            let words = match node.body {
                Body::Text(span, entities) => {
                    let raw = tree::text(self.page, span);
                    let mut plain = super::room(raw.len())?;
                    super::plain(raw, entities, &mut plain);
                    Some(plain)
                }
                Body::Element(..) if s.display == Display::None => None,
                Body::Element(n, _) if tree::NAMED.contains(&n.as_str()) => {
                    Some(format!("[{}]", n.as_str()))
                }
                Body::Element(n, _) if n.as_str() == "img" && self.size_of(j, 1).is_none() => {
                    Some(self.alt(j).unwrap_or_default())
                }
                Body::Element(..) => None,
            };
            let Some(top) = open.last_mut() else {
                return Ok(done);
            };
            if let Some(plain) = words {
                let longest = s.size * 12;
                for p in pieces(&plain) {
                    self.pay(p.len())?;
                    if p == "\n" && s.white == White::Pre {
                        top.max = top.max.max(top.line);
                        top.line = 0;
                        continue;
                    }
                    let space = p.starts_with([' ', '\n', '\t']);
                    let word = if space && s.white != White::Pre {
                        " "
                    } else {
                        p
                    };
                    let mut w = 0i32;
                    for c in word.chars() {
                        w = w.saturating_add(self.cache.get(c, font, self.fonts).advance);
                        self.pay(1)?;
                        // Longer than any column.
                        if w > MAX_LINE {
                            break;
                        }
                    }
                    let w = w.div_euclid(64) + 1;
                    if space && top.line == 0 && s.white != White::Pre {
                        continue;
                    }
                    top.line = top.line.saturating_add(w);
                    if s.white == White::NoWrap {
                        top.min = top.min.max(top.line);
                    } else if !space {
                        top.min = top.min.max(w.min(longest));
                    }
                }
                j = node.end;
                continue;
            }
            let (name, attrs) = self.element(j);
            let n = name.as_str();
            if s.display == Display::None {
                j = node.end;
                continue;
            }
            if s.display == Display::Block || n == "br" || n == "tr" {
                top.max = top.max.max(top.line);
                top.line = 0;
            }
            if matches!(n, "img" | "input") {
                let w = if n == "img" {
                    self.size_of(j, 100_000).map_or(0, |p| p.1)
                } else {
                    let (_, w, _) = self.field_size(j, attrs);
                    s.width.px(0, s.size).filter(|w| *w > 0).unwrap_or(w) + 4
                };
                top.line = top.line.saturating_add(w);
                top.min = top.min.max(w.min(s.size * 6));
                j = node.end;
                continue;
            }
            if let Some((min, max)) = find(&self.known, j) {
                // Its end adds the padding, so it is opened as an empty box.
                let mut m = new(j, j + 1, false);
                (m.min, m.max) = (min, max);
                push(&mut open, m)?;
                // `end` is checked against the next node that is looked at.
                j = node.end;
                continue;
            }
            let boxed = s.display != Display::Inline || tree::is_cell(n) || n == "tr";
            if boxed && !tree::is_section(n) {
                push(&mut open, new(j, node.end, n == "tr"))?;
            }
            j += 1;
        }
    }

    // ── Tables ──────────────────────────────────────────────────────────────

    /// The cells of table `i` and the columns they stand in.
    fn cells(&mut self, i: u32, end: u32) -> Result<(Vec<Placed>, usize, usize), DocError> {
        let mut cells: Vec<Placed> = Vec::new();
        // Rows each column is still covered for, from above.
        let mut down: Vec<usize> = Vec::new();
        let (mut row, mut rows, mut col) = (0usize, 0usize, 0usize);
        let mut j = i + 1;
        while j < end {
            self.work.pay(1)?;
            let node = self.tree.nodes[j as usize];
            let (name, attrs) = self.element(j);
            let n = name.as_str();
            let hidden = self.style(j).display == Display::None;
            if hidden || !(n == "tr" || tree::is_cell(n) || tree::is_section(n)) {
                j = node.end;
                continue;
            }
            if n == "tr" {
                if rows > 0 {
                    down.iter_mut().for_each(|d| *d = d.saturating_sub(1));
                    self.work.pay(down.len() as u64)?;
                }
                row = rows;
                rows += 1;
                col = 0;
            }
            if !tree::is_cell(n) {
                j += 1;
                continue;
            }
            while down.get(col).is_some_and(|d| *d > 0) {
                col += 1;
            }
            let get = |w: &str| attr(attrs, w).and_then(|v| v.trim().parse::<usize>().ok());
            col = col.min(COLS - 1);
            let cols = get("colspan").unwrap_or(1).clamp(1, COLS - col);
            // 0 = to the end of the table.
            let high = match get("rowspan") {
                Some(0) => 65_534,
                n => n.unwrap_or(1).min(65_534),
            };
            if down.len() < col + cols {
                down.resize(col + cols, 0);
            }
            down[col..col + cols].fill(high);
            self.work.pay(cols as u64)?;
            push(
                &mut cells,
                Placed {
                    node: j,
                    row,
                    col,
                    cols,
                    rows: high,
                },
            )?;
            col += cols;
            j = node.end;
        }
        Ok((cells, rows, down.len()))
    }

    /// Smallest and natural width of every column; widths in per cent are of
    /// `whole`, 0 = not known yet.
    fn needs(
        &mut self,
        cells: &[Placed],
        n: usize,
        whole: i32,
        gap: i32,
    ) -> Result<(Vec<i32>, Vec<i32>), DocError> {
        let mut min = alloc::vec![0i32; n];
        let mut max = alloc::vec![0i32; n];
        for single in [true, false] {
            for c in cells.iter().filter(|c| (c.cols == 1) == single) {
                let (mut lo, mut hi) = self.measure(c.node)?;
                let s = *self.style(c.node);
                let e = edges(&s, whole);
                let pad = e.pad[1] + e.pad[3];
                if let Some(w) = wanted(&s, whole, pad).filter(|w| *w > 0) {
                    hi = w.max(lo);
                    if whole > 0 {
                        lo = lo.max(w.min(whole / n as i32));
                    }
                }
                let r = c.col..c.col + c.cols;
                self.work.pay(c.cols as u64)?;
                for (v, want) in [
                    (&mut min, lo.saturating_add(pad)),
                    (&mut max, hi.saturating_add(pad)),
                ] {
                    let have: i32 = v[r.clone()].iter().fold(0, |a, b| a.saturating_add(*b));
                    let more = want
                        .saturating_sub(have)
                        .saturating_sub(gap * (c.cols as i32 - 1));
                    if more > 0 {
                        let k = c.cols as i32;
                        for (i, w) in (0..k).zip(&mut v[r.clone()]) {
                            *w = w.saturating_add(more / k + i32::from(i < more % k));
                        }
                    }
                }
            }
        }
        for (a, b) in max.iter_mut().zip(&min) {
            *a = (*a).max(*b);
        }
        Ok((min, max))
    }

    /// Widths of the columns for a table that may be `room` wide.
    fn columns(
        &mut self,
        cells: &[Placed],
        n: usize,
        room: i32,
        fixed: Option<i32>,
        gap: i32,
    ) -> Result<Vec<i32>, DocError> {
        let room = (room - gap * (n as i32 + 1)).max(n as i32);
        let fixed = fixed.map(|f| (f - gap * (n as i32 + 1)).clamp(n as i32, room));
        let (min, max) = self.needs(cells, n, fixed.unwrap_or(room), gap)?;
        let sum = |v: &[i32]| v.iter().map(|w| i64::from(*w)).sum::<i64>();
        let (lo, hi) = (sum(&min), sum(&max));
        let whole = i64::from(fixed.unwrap_or(room)).min(hi.max(i64::from(fixed.unwrap_or(0))));
        // Share `whole` out: by need, or by size when there is too little or
        // too much.
        let mut out: Vec<i32> = Vec::with_capacity(n);
        for (a, b) in min.iter().zip(&max) {
            let (a, b) = (i64::from(*a), i64::from(*b));
            let w = if whole >= hi {
                if hi == 0 {
                    whole / n as i64
                } else {
                    b * whole / hi
                }
            } else if whole >= lo {
                a + (b - a) * (whole - lo) / (hi - lo).max(1)
            } else {
                a * whole / lo.max(1)
            };
            out.push(w.max(1) as i32);
        }
        // Rounding leaves some pixels over.
        let mut left = whole - sum(&out);
        for w in &mut out {
            if left <= 0 {
                break;
            }
            *w += 1;
            left -= 1;
        }
        Ok(out)
    }

    fn table(&mut self, i: u32, end: u32, s: &Style) -> Result<(), DocError> {
        self.line_end(true)?;
        let at = self.holder();
        let (px, pw) = (self.frames[at].x, self.frames[at].w);
        let e = edges(s, pw);
        let pad = e.pad[1] + e.pad[3];
        let (left, right) = (e.margin[3].unwrap_or(0), e.margin[1].unwrap_or(0));
        let room = (pw - left - right - pad).max(1);
        // The width of a table counts its border.
        let fixed = s.width.px(pw, s.size).map(|w| (w - pad).clamp(1, room));
        let gap = if s.collapse { 0 } else { s.spacing };
        let (cells, rows, cols) = self.cells(i, end)?;
        // So many columns that the gaps alone fill the room.
        let gap = gap.min(room / (2 * cols as i32 + 2));
        let widths = self.columns(&cells, cols, room, fixed, gap)?;
        let w = widths.iter().sum::<i32>() + gap * (cols as i32 + 1);
        let w = if cols == 0 { fixed.unwrap_or(room) } else { w };
        self.margin = self.margin.max(e.margin[0].unwrap_or(0));
        self.settle();
        let free = (room - w).max(0);
        // `<center>` and `text-align: center` move old tables too.
        let around = self.styles.get(self.frames[at].node as usize);
        let centered = around.is_some_and(|a| a.align == Align::Center);
        let x = px
            + left
            + match (e.margin[3], e.margin[1]) {
                (None, None) => free / 2,
                (None, _) => free,
                _ if centered => free / 2,
                _ => 0,
            };
        let first_item = self.out.items.len();
        let item = self.background(i, s, x, w + pad)?;
        let y = self.frames[at].y;
        if let Some(k) = item {
            self.out.items[k].y = y;
        }
        let mut f = frame(i, end, Kind::Table, x + e.pad[3], w, y + e.pad[0]);
        f.top = y;
        f.item = item;
        f.first_item = first_item;
        if rows > 0 {
            f.y += gap;
        }
        let mut edge = x + e.pad[3] + gap;
        let mut xs = Vec::with_capacity(cols + 1);
        for w in widths {
            xs.push(edge);
            edge += w + gap;
        }
        xs.push(edge);
        push(&mut self.frames, f)?;
        push(
            &mut self.tables,
            Table {
                cells,
                next: 0,
                x: xs,
                gap,
                row: 0,
                rows,
                tall: Vec::new(),
            },
        )
    }

    fn table_end(&mut self) {
        self.tables.pop();
    }

    fn row(&mut self, i: u32, end: u32) -> Result<u32, DocError> {
        self.settle();
        let at = self.frames.len() - 1;
        let (x, w, y) = (self.frames[at].x, self.frames[at].w, self.frames[at].y);
        let mut f = frame(i, end, Kind::Row, x, w, y);
        f.first_item = self.out.items.len();
        push(&mut self.frames, f)?;
        Ok(i + 1)
    }

    fn cell(&mut self, i: u32, end: u32, s: &Style) -> Result<u32, DocError> {
        let Some(t) = self.tables.last_mut() else {
            return Ok(end);
        };
        while t.cells.get(t.next).is_some_and(|c| c.node < i) {
            t.next += 1;
        }
        let Some(c) = t.cells.get(t.next).filter(|c| c.node == i) else {
            return Ok(end);
        };
        let x = t.x[c.col];
        let w = t.x[c.col + c.cols] - t.gap - x;
        let ends = [
            c.row == 0,
            c.col + c.cols + 1 == t.x.len(),
            c.row.saturating_add(c.rows) >= t.rows,
            c.col == 0,
        ];
        let at = self.frames.iter().rposition(|f| f.kind == Kind::Table);
        let around = at.map_or(0, |f| self.frames[f].node);
        let around = self.styles.get(around as usize).unwrap_or(&Style::FIRST);
        let mut s = *s;
        if s.collapse {
            // The border between two cells is drawn once.
            if c.col > 0 {
                s.border[3] = 0;
            }
            if c.row > 0 {
                s.border[0] = 0;
            }
            // As is one between a cell and its table.
            for i in (0..4).filter(|i| ends[*i] && around.border[*i] > 0) {
                s.border[i] = 0;
            }
        }
        // A row and a group of rows have no box: their colour is behind each cell.
        let mut up = self.tree.nodes[i as usize].parent;
        while s.back >> 24 == 0 && up != NONE {
            let (n, _) = self.element(up);
            if n.as_str() == "table" {
                break;
            }
            s.back = self.style(up).back;
            up = self.tree.nodes[up as usize].parent;
        }
        let y = self.top().y;
        let e = edges(&s, w);
        let first_item = self.out.items.len();
        let item = self.background(i, &s, x, w)?;
        if let Some(k) = item {
            self.out.items[k].y = y;
        }
        let inside = (w - e.pad[1] - e.pad[3]).max(1);
        let mut f = frame(i, end, Kind::Cell, x + e.pad[3], inside, y + e.pad[0]);
        f.top = y;
        f.item = item;
        f.first_item = first_item;
        f.after = e.pad[2];
        self.margin = 0;
        push(&mut self.frames, f)?;
        Ok(i + 1)
    }

    fn cell_end(&mut self, s: &Style) -> Result<(), DocError> {
        self.settle();
        let Some(f) = self.frames.pop() else {
            return Ok(());
        };
        let Some(t) = self.tables.last_mut() else {
            return Ok(());
        };
        let Some(c) = t.cells.get(t.next) else {
            return Ok(());
        };
        let last = c.row.saturating_add(c.rows).min(t.rows) - 1;
        let from = f.first_item + usize::from(f.item.is_some());
        push(
            &mut t.tall,
            Tall {
                last,
                top: f.top,
                h: f.y + f.after - f.top,
                items: from..self.out.items.len(),
                item: f.item,
                valign: s.valign,
            },
        )
    }

    fn row_end(&mut self) -> Result<(), DocError> {
        let Some(row) = self.frames.pop() else {
            return Ok(());
        };
        self.margin = 0;
        let Some(t) = self.tables.last_mut() else {
            return Ok(());
        };
        let now = t.row;
        t.row += 1;
        let gap = t.gap;
        let ending = |c: &Tall| c.last <= now;
        self.work.pay(t.tall.len() as u64)?;
        let bottom = t.tall.iter().filter(|c| ending(c)).map(|c| c.top + c.h);
        let bottom = bottom.max().unwrap_or(row.y).max(row.y);
        let (done, tall): (Vec<_>, Vec<_>) =
            core::mem::take(&mut t.tall).into_iter().partition(ending);
        t.tall = tall;
        for c in done {
            let whole = bottom - c.top;
            if let Some(Item {
                what: What::Box { h, .. },
                ..
            }) = c.item.and_then(|i| self.out.items.get_mut(i))
            {
                *h = whole;
            }
            let dy = match c.valign {
                Valign::Top => 0,
                Valign::Middle => (whole - c.h) / 2,
                Valign::Bottom => whole - c.h,
            };
            if dy > 0 {
                self.work.pay(c.items.len() as u64)?;
                self.shift(c.items, 0, dy);
            }
        }
        self.top().y = bottom + gap;
        Ok(())
    }
}

fn frame(node: u32, end: u32, kind: Kind, x: i32, w: i32, y: i32) -> Frame {
    Frame {
        node,
        end,
        kind,
        x,
        w,
        y,
        top: y,
        item: None,
        first_item: 0,
        loose: false,
        line: Line::default(),
        base: 0,
        after: 0,
        count: 1,
    }
}
