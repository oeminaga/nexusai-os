//! Lays out and draws an HTML page (2026-12-29): pure leaf behind the
//! `gui.Browser` widget (`html_ffi.rs`, `micropython_port/gui.py`).
//!
//! The page comes from anywhere, so all of it is untrusted: every size has a
//! limit, large buffers are asked for with `try_reserve`, nothing recurses on
//! the page's nesting, and `tick` (true = stop) runs throughout.  Past a limit
//! the page is cut and `cut` says so.  Nothing in here loads anything: the
//! caller asks `wanted` for addresses and hands over what it got.
//!
//! `html_tree.rs` reads the elements, `html_css.rs` gives them their styles,
//! `html_layout.rs` their places, `html_glyph.rs` and `html_paint.rs` draw.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;

use super::doc_text::{attr, decode, plain, short, Token, Tokens};
use super::html_url;
use super::png_dec::Picture;

pub use super::doc_text::DocError;

#[path = "html_css.rs"]
mod css;
#[path = "html_glyph.rs"]
mod glyph;
#[path = "html_layout.rs"]
mod layout;
#[path = "html_paint.rs"]
mod paint;
#[path = "html_tree.rs"]
mod tree;

pub use glyph::{Glyphs, Raw};

pub const MAX_HTML: usize = 4 * 1024 * 1024;
pub const MAX_CSS: usize = 1024 * 1024;
pub const MAX_PICTURES: usize = 64;
/// Decoded pixels of all pictures of a page: 64 MiB.
pub const MAX_PAGE_PIXELS: usize = 16 * 1024 * 1024;
pub const MAX_WIDTH: i32 = 4096;
const MAX_ELEMENTS: usize = 50_000;
const MAX_DEPTH: usize = 64;
const MAX_RULES: usize = 10_000;
const MAX_HEIGHT: i32 = 200_000;
const MAX_ITEMS: usize = 400_000;
const MAX_SHEETS: usize = 32;
/// Steps for one layout: about ten times what a full page needs.
const MAX_WORK: u64 = 400_000_000;
/// Steps for drawing the window once: 24 times a whole 4K screen.
const MAX_DRAW: u64 = 200_000_000;

fn push<T>(v: &mut Vec<T>, x: T) -> Result<(), DocError> {
    v.try_reserve(1).map_err(|_| DocError::NoMemory)?;
    v.push(x);
    Ok(())
}

/// An empty text with room for `n` bytes.
fn room(n: usize) -> Result<String, DocError> {
    let mut s = String::new();
    s.try_reserve_exact(n).map_err(|_| DocError::NoMemory)?;
    Ok(s)
}

/// Overwrite pixels.
fn erase(px: &mut [u32]) {
    px.fill(0);
    core::hint::black_box(px);
}

/// Overwrite a text and give its memory back.
fn forget(s: &mut String) {
    let mut b = core::mem::take(s).into_bytes();
    b.fill(0);
    core::hint::black_box(&b);
}

/// Counts the steps of a layout or a drawing, so that a page cannot make it endless.
pub struct Work<'a> {
    left: u64,
    since: u64,
    tick: &'a mut dyn FnMut() -> bool,
}

impl<'a> Work<'a> {
    fn new(left: u64, tick: &'a mut dyn FnMut() -> bool) -> Self {
        Self {
            left,
            since: 0,
            tick,
        }
    }

    fn pay(&mut self, n: u64) -> Result<(), DocError> {
        self.left = self.left.checked_sub(n).ok_or(DocError::TooBig)?;
        self.since += n + 1;
        if self.since > 8192 {
            self.since = 0;
            if (self.tick)() {
                return Err(DocError::Cancelled);
            }
        }
        Ok(())
    }
}

enum Pic {
    Waiting,
    Failed,
    Ready(Picture),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Sheet,
    Picture,
}

/// Something the page needs that is not in it.
#[derive(Debug)]
pub struct Wanted {
    pub kind: Kind,
    /// Number for `set_sheet` or `set_picture`.
    pub number: usize,
    pub address: String,
}

/// Where a link can be clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    /// Number of the link, from 0.
    pub link: u32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

pub struct Page {
    html: String,
    base: String,
    tree: tree::Tree,
    /// Number of the link each node starts, from 1.
    starts: Vec<u32>,
    /// The attributes of every link.
    links: Vec<tree::Span>,
    /// One for each entry of `tree.styles`; `None` inside = not loaded.
    sheets: Vec<Option<String>>,
    css_bytes: usize,
    pics: Vec<Pic>,
    /// `<img>` nodes and their pictures.
    pic_of: Vec<(u32, u32)>,
    pixels: usize,
    wanted: Vec<Wanted>,
    styles: Vec<css::Style>,
    /// Width the styles are for; 0 = they must be made again.
    /// Width and zoom the styles are for.
    styled: (i32, i32),
    layout: layout::Layout,
    areas: Vec<Area>,
    cache: glyph::Cache,
    scaled: paint::Scaled,
    cut: bool,
}

impl Page {
    /// Read a page.  `base` is its address or file path; empty = none.
    pub fn open(html: &[u8], base: &str, tick: &mut dyn FnMut() -> bool) -> Result<Self, DocError> {
        let mut cut = html.len() > MAX_HTML;
        let text = decode(&html[..html.len().min(MAX_HTML)])?;
        // Another character set can make it longer.
        let mut end = text.len().min(MAX_HTML);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        cut |= end < text.len();
        let mut html = room(end)?;
        html.push_str(&text[..end]);
        if let Cow::Owned(mut t) = text {
            forget(&mut t);
        }

        let tree = tree::build(&html, tick)?;
        let mut base = String::from(html_url::split_fragment(base).0);
        let given = tree.base.and_then(|b| attr(tree::text(&html, b), "href"));
        if let Some(b) = given.and_then(|h| html_url::join(&base, &short(h, 4096))) {
            base = String::from(html_url::split_fragment(&b).0);
        }
        cut |= tree.cut;
        let mut page = Self {
            html,
            base,
            tree,
            starts: Vec::new(),
            links: Vec::new(),
            sheets: Vec::new(),
            css_bytes: 0,
            pics: Vec::new(),
            pic_of: Vec::new(),
            pixels: 0,
            wanted: Vec::new(),
            styles: Vec::new(),
            styled: (0, 0),
            layout: layout::Layout::default(),
            areas: Vec::new(),
            cache: glyph::Cache::default(),
            scaled: paint::Scaled::default(),
            cut,
        };
        page.resources(&mut Work::new(MAX_WORK, tick))?;
        Ok(page)
    }

    fn address(&self, attrs: &str, name: &str) -> Option<String> {
        // One more than `join` takes, so that a cut one is refused.
        let raw = short(attr(attrs, name)?, 4096);
        html_url::join(&self.base, &raw)
    }

    /// Find the links, sheets and pictures.
    fn resources(&mut self, work: &mut Work<'_>) -> Result<(), DocError> {
        // An address is worked out from the one of the page.
        let one = 64 + self.base.len() as u64;
        for i in 0..self.tree.styles.len() {
            work.pay(one)?;
            push(&mut self.sheets, None)?;
            match self.tree.styles[i] {
                tree::Style::Inside(s) => {
                    self.css_bytes += (s.1 - s.0) as usize;
                }
                tree::Style::Linked(a) => {
                    let to = self.address(tree::text(&self.html, a), "href");
                    let Some(address) = to else { continue };
                    if self.wanted.len() >= MAX_SHEETS {
                        self.cut = true;
                        break;
                    }
                    push(
                        &mut self.wanted,
                        Wanted {
                            kind: Kind::Sheet,
                            number: i,
                            address,
                        },
                    )?;
                }
            }
        }
        let n = self.tree.nodes.len();
        self.starts
            .try_reserve_exact(n)
            .map_err(|_| DocError::NoMemory)?;
        self.starts.resize(n, 0);
        let first = self.wanted.len();
        for i in 0..n {
            let tree::Body::Element(name, at) = self.tree.nodes[i].body else {
                continue;
            };
            let attrs = tree::text(&self.html, at);
            match name.as_str() {
                "a" if attr(attrs, "href").is_some() => {
                    push(&mut self.links, at)?;
                    self.starts[i] = self.links.len() as u32;
                }
                "img" => {
                    work.pay(one)?;
                    let to = self.address(attrs, "src");
                    let known = self.wanted[first..]
                        .iter()
                        .find(|w| Some(&w.address) == to.as_ref())
                        .map(|w| w.number);
                    let number = match (known, to) {
                        (Some(k), _) => k,
                        (None, Some(address)) if self.wanted.len() - first < MAX_PICTURES => {
                            let number = self.pics.len();
                            push(&mut self.pics, Pic::Waiting)?;
                            push(
                                &mut self.wanted,
                                Wanted {
                                    kind: Kind::Picture,
                                    number,
                                    address,
                                },
                            )?;
                            number
                        }
                        (None, to) => {
                            self.cut |= to.is_some();
                            // Its words are shown.
                            continue;
                        }
                    };
                    push(&mut self.pic_of, (i as u32, number as u32))?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// What to load, in order: sheets first.
    pub fn wanted(&self) -> &[Wanted] {
        &self.wanted
    }

    pub fn set_sheet(&mut self, number: usize, css: &[u8]) -> Result<(), DocError> {
        let Some(slot) = self.sheets.get_mut(number) else {
            return Err(DocError::NoSuchPart);
        };
        if let Some(mut old) = slot.take() {
            self.css_bytes -= old.len();
            forget(&mut old);
        }
        self.styled = (0, 0);
        if self.css_bytes + css.len() > MAX_CSS {
            self.cut = true;
            return Ok(());
        }
        // A sheet in another character set is still ASCII where it counts.
        let mut text = room(css.len())?;
        for c in css.utf8_chunks() {
            text.try_reserve(c.valid().len() + 3)
                .map_err(|_| DocError::NoMemory)?;
            text.push_str(c.valid());
            if !c.invalid().is_empty() {
                text.push(char::REPLACEMENT_CHARACTER);
            }
        }
        self.css_bytes += text.len();
        *slot = Some(text);
        Ok(())
    }

    /// Pixels a picture may still have.
    pub fn pixels_left(&self) -> usize {
        MAX_PAGE_PIXELS - self.pixels
    }

    /// `None` = it could not be loaded.
    pub fn set_picture(&mut self, number: usize, p: Option<Picture>) -> Result<(), DocError> {
        let left = self.pixels_left();
        let slot = self.pics.get_mut(number).ok_or(DocError::NoSuchPart)?;
        if matches!(slot, Pic::Ready(_)) {
            return Ok(());
        }
        *slot = match p {
            Some(p) if p.w > 0 && p.h > 0 && p.px.len() == p.w * p.h => {
                if p.px.len() > left || p.w > 32_768 || p.h > 32_768 {
                    self.cut = true;
                    Pic::Failed
                } else {
                    self.pixels += p.px.len();
                    Pic::Ready(p)
                }
            }
            _ => Pic::Failed,
        };
        Ok(())
    }

    /// Give everything its place for a window `width` wide, where a pixel of
    /// the page is `zoom` (1 to 4) pixels of the window.
    pub fn layout(
        &mut self,
        width: i32,
        zoom: i32,
        fonts: &mut dyn Glyphs,
        tick: &mut dyn FnMut() -> bool,
    ) -> Result<(), DocError> {
        let width = width.clamp(16, MAX_WIDTH);
        let mut work = Work::new(MAX_WORK, tick);
        let zoom = zoom.clamp(1, 4);
        if self.styled != (width, zoom) {
            self.style(width, zoom, &mut work)?;
        }
        let flow = layout::Flow::new(
            &self.tree,
            &self.html,
            &self.styles,
            &self.pics,
            &self.pic_of,
            &mut self.cache,
            fonts,
            &mut work,
        );
        let new = flow.run(width, zoom)?;
        self.areas = areas(&new, &self.styles)?;
        self.cut |= new.cut;
        forget(&mut self.layout.text);
        self.layout = new;
        Ok(())
    }

    fn style(&mut self, width: i32, zoom: i32, work: &mut Work<'_>) -> Result<(), DocError> {
        let mut sheets = css::Sheets::builtin()?;
        for (style, loaded) in self.tree.styles.iter().zip(&self.sheets) {
            let css = match (style, loaded) {
                (tree::Style::Inside(s), _) => tree::text(&self.html, *s),
                (_, Some(s)) => s.as_str(),
                _ => continue,
            };
            sheets.add(css, work.tick)?;
        }
        self.cut |= sheets.cut;
        self.styles = css::cascade(
            &self.tree,
            &self.html,
            &sheets,
            width / zoom,
            &self.starts,
            work,
        )?;
        if zoom > 1 {
            self.styles.iter_mut().for_each(|s| s.enlarge(zoom));
        }
        self.choices();
        self.styled = (width, zoom);
        Ok(())
    }

    /// Of a list to choose from only the chosen line is shown.
    fn choices(&mut self) {
        let nodes = &self.tree.nodes;
        let mut i = 0;
        while i < nodes.len() {
            let tree::Body::Element(name, _) = nodes[i].body else {
                i += 1;
                continue;
            };
            if name.as_str() != "select" {
                i += 1;
                continue;
            }
            let end = nodes[i].end as usize;
            let (mut first, mut chosen) = (None, None);
            for j in i + 1..end {
                if let tree::Body::Element(n, a) = nodes[j].body {
                    if n.as_str() == "option" {
                        self.styles[j].display = css::Display::None;
                        first = first.or(Some(j));
                        if attr(tree::text(&self.html, a), "selected").is_some() {
                            chosen = chosen.or(Some(j));
                        }
                    }
                }
            }
            if let Some(j) = chosen.or(first) {
                self.styles[j].display = css::Display::Inline;
            }
            i = end.max(i + 1);
        }
    }

    /// The window `w` x `h` at `y` of the page, as opaque 0xAARRGGBB.
    /// `focus`: a link to mark.  What would take too long to draw is left out,
    /// and `cut` says so.
    pub fn paint(
        &mut self,
        y: i32,
        w: i32,
        h: i32,
        focus: Option<u32>,
        fonts: &mut dyn Glyphs,
        tick: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<u32>, DocError> {
        let (w, h) = (w.clamp(1, MAX_WIDTH), h.clamp(1, MAX_WIDTH));
        let y = y.clamp(0, MAX_HEIGHT * 2);
        let mut band = paint::Band::new(y, w, h, self.background())?;
        let mut parts = paint::Parts {
            layout: &self.layout,
            styles: &self.styles,
            pics: &self.pics,
            scaled: &mut self.scaled,
            cache: &mut self.cache,
            fonts,
        };
        let areas = self.areas.iter().filter(|a| Some(a.link) == focus);
        match paint::draw(&mut parts, &mut band, areas, &mut Work::new(MAX_DRAW, tick)) {
            Err(DocError::TooBig) => self.cut = true,
            r => r?,
        }
        Ok(band.px)
    }

    /// The colour of `<html>` or `<body>` is behind the whole window.
    fn background(&self) -> u32 {
        // These two are always the first nodes.
        let mut both = self.styles.iter().take(2).map(|s| s.back);
        both.find(|b| b >> 24 != 0).unwrap_or(0xFFFF_FFFF)
    }

    /// The link at a place of the page.
    pub fn hit(&self, x: i32, y: i32) -> Option<u32> {
        let inside = |a: &&Area| (a.x..a.x + a.w).contains(&x) && (a.y..a.y + a.h).contains(&y);
        self.areas.iter().rev().find(inside).map(|a| a.link)
    }

    pub fn areas(&self) -> &[Area] {
        &self.areas
    }

    pub fn link_count(&self) -> usize {
        self.links.len()
    }

    /// Where a link leads; `None` = nowhere this widget can go.
    pub fn link(&self, number: u32) -> Option<String> {
        let at = *self.links.get(number as usize)?;
        self.address(tree::text(&self.html, at), "href")
    }

    /// Where the section `name` starts.
    pub fn anchor(&self, name: &str) -> Option<i32> {
        if name.is_empty() || name == "top" {
            return Some(0);
        }
        let is = |node: u32| {
            let tree::Body::Element(_, a) = self.tree.nodes[node as usize].body else {
                return false;
            };
            let a = tree::text(&self.html, a);
            ["id", "name"]
                .iter()
                .any(|n| attr(a, n).is_some_and(|v| short(v, 512) == name))
        };
        let found = self.layout.anchors.iter().find(|(n, _)| is(*n));
        found.map(|a| a.1)
    }

    pub fn height(&self) -> i32 {
        self.layout.height
    }

    pub fn title(&self) -> String {
        let t = self.tree.title.map(|t| tree::text(&self.html, t));
        short(t.unwrap_or(""), 200)
    }

    pub fn cut(&self) -> bool {
        self.cut
    }

    /// Overwrite what is kept of the page: its text, addresses, stylesheets
    /// and pictures.  Working copies that lived for one call (a text that grew,
    /// one paragraph, one address) were given back as they were.
    pub fn wipe(&mut self) {
        forget(&mut self.html);
        forget(&mut self.base);
        forget(&mut self.layout.text);
        self.sheets.iter_mut().flatten().for_each(forget);
        self.wanted.iter_mut().for_each(|w| forget(&mut w.address));
        self.scaled.wipe();
        for p in &mut self.pics {
            if let Pic::Ready(p) = p {
                erase(&mut p.px);
            }
        }
    }
}

fn areas(l: &layout::Layout, styles: &[css::Style]) -> Result<Vec<Area>, DocError> {
    let mut out: Vec<Area> = Vec::new();
    for it in &l.items {
        let Some(s) = styles.get(it.node as usize).filter(|s| s.link != 0) else {
            continue;
        };
        let (x, y, w, h) = match it.what {
            layout::What::Box { w, h, .. } => (it.x, it.y, w, h),
            layout::What::Picture { w, h, .. } => (it.x, it.y, w, h),
            layout::What::Text { w, .. } => {
                (it.x >> 6, it.y - s.size, (w >> 6) + 1, s.size * 13 / 10)
            }
        };
        let link = s.link - 1;
        push(&mut out, Area { link, x, y, w, h })?;
    }
    Ok(out)
}
