//! The elements of an HTML page: child of `html_page.rs` (2026-12-29).
//!
//! Nodes stand in the order of the file and the inside of an element is the
//! range behind it, so every later step is a loop over a list and nothing
//! recurses.  End tags that are missing are added and stray ones ignored: the
//! text of a damaged page stays visible.

use alloc::vec::Vec;

use super::{attr, push, DocError, Token, Tokens, MAX_DEPTH, MAX_ELEMENTS};

/// An element name in lower case; empty for one longer than any known here.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Name([u8; 10]);

impl Name {
    pub fn new(s: &str) -> Self {
        let mut n = [0; 10];
        if let Some(b) = n.get_mut(..s.len()) {
            b.copy_from_slice(s.as_bytes());
            b.make_ascii_lowercase();
        }
        Self(n)
    }

    pub fn as_str(&self) -> &str {
        let n = self.0.iter().position(|b| *b == 0).unwrap_or(10);
        core::str::from_utf8(&self.0[..n]).unwrap_or("")
    }
}

/// A piece of the page, in bytes.
pub type Span = (u32, u32);

#[derive(Clone, Copy, Debug)]
pub enum Body {
    /// Name and attributes.
    Element(Name, Span),
    /// Characters; the flag: entities in it stand for others.
    Text(Span, bool),
}

#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub parent: u32,
    /// The first node behind this one that is not inside it.
    pub end: u32,
    pub body: Body,
}

/// A stylesheet of the page, in order.
#[derive(Clone, Copy, Debug)]
pub enum Style {
    Inside(Span),
    /// The attributes of its `<link>`.
    Linked(Span),
}

#[derive(Default)]
pub struct Tree {
    pub nodes: Vec<Node>,
    pub styles: Vec<Style>,
    pub title: Option<Span>,
    /// Attributes of the first `<base>`.
    pub base: Option<Span>,
    pub cut: bool,
}

/// Elements without an inside.
const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
/// Left out with all that is in them.
const DROPPED: &[&str] = &["template", "svg", "math", "datalist"];
const RAW: &[&str] = &["script", "iframe", "noembed", "noframes"];
/// Left out as well, with a word in their place (`html_layout.rs`).
pub const NAMED: &[&str] = &["object", "audio", "video", "canvas", "iframe"];
/// A `<p>` ends where one of these starts.
const ENDS_P: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "center",
    "details",
    "dialog",
    "div",
    "dl",
    "fieldset",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "table",
    "ul",
];
const SECTIONS: &[&str] = &["thead", "tbody", "tfoot"];

pub fn is_cell(n: &str) -> bool {
    matches!(n, "td" | "th")
}

pub fn is_section(n: &str) -> bool {
    SECTIONS.contains(&n)
}

/// An open element; `node` is `None` for one nested too deep to be kept.
struct Open {
    name: Name,
    node: Option<u32>,
}

struct Builder<'a> {
    page: &'a str,
    tree: Tree,
    open: Vec<Open>,
    /// Kept elements in `open`.
    depth: usize,
}

/// Open tags remembered at once; more only happen in hostile pages.
const MAX_OPEN: usize = 512;

fn span(page: &str, part: &str) -> Span {
    let at = part.as_ptr() as usize - page.as_ptr() as usize;
    // A page is at most 4 MiB.
    (at as u32, (at + part.len()) as u32)
}

pub fn text(page: &str, s: Span) -> &str {
    page.get(s.0 as usize..s.1 as usize).unwrap_or("")
}

pub fn build(page: &str, tick: &mut dyn FnMut() -> bool) -> Result<Tree, DocError> {
    let mut b = Builder {
        page,
        tree: Tree::default(),
        open: Vec::new(),
        depth: 0,
    };
    let mut tokens = Tokens::new(page, false);
    // An element left out, and how many of its name are open inside it.
    let mut skip: Option<(Name, usize)> = None;
    while let Some(t) = tokens.next(tick)? {
        if b.tree.nodes.len() >= MAX_ELEMENTS {
            b.tree.cut = true;
            break;
        }
        match t {
            Token::Open(name, attrs, closed) => {
                let name = Name::new(name);
                let n = name.as_str();
                if RAW.contains(&n) {
                    tokens.skip_raw(n);
                    if n == "iframe" && skip.is_none() {
                        b.make_cell()?;
                        b.node(Body::Element(name, span(page, attrs)))?;
                    }
                } else if matches!(n, "style" | "title") && skip.is_none() {
                    let from = tokens.at();
                    tokens.skip_raw(n);
                    let inside = (from as u32, tokens.at() as u32);
                    if n == "title" {
                        b.tree.title.get_or_insert(inside);
                    } else if super::css::media_fits_screen(attr(attrs, "media").unwrap_or("")) {
                        push(&mut b.tree.styles, Style::Inside(inside))?;
                    }
                } else if let Some((s, depth)) = &mut skip {
                    *depth += usize::from(*s == name && !closed);
                } else if DROPPED.contains(&n) || NAMED.contains(&n) {
                    if NAMED.contains(&n) {
                        b.make_cell()?;
                        b.node(Body::Element(name, span(page, attrs)))?;
                    }
                    if !(closed && matches!(n, "svg" | "math")) {
                        skip = Some((name, 1));
                    }
                } else {
                    b.start(name, attrs)?;
                }
            }
            Token::Close(name) => {
                let name = Name::new(name);
                if let Some((s, depth)) = &mut skip {
                    if *s == name {
                        *depth -= 1;
                        if *depth == 0 {
                            skip = None;
                        }
                    }
                } else {
                    b.end(name);
                }
            }
            Token::Text(s, entities) if skip.is_none() => b.text(s, entities)?,
            Token::Text(..) => {}
        }
    }
    b.close_to(0);
    Ok(b.tree)
}

impl Builder<'_> {
    fn top(&self) -> &str {
        self.open.last().map_or("", |o| o.name.as_str())
    }

    /// Close open elements until `n` are left.
    fn close_to(&mut self, n: usize) {
        let end = self.tree.nodes.len() as u32;
        while self.open.len() > n {
            if let Some(Open { node: Some(i), .. }) = self.open.pop() {
                self.tree.nodes[i as usize].end = end;
                self.depth -= 1;
            }
        }
    }

    /// Close the nearest open element that `which` names, looking no further
    /// than the first that `wall` names.
    fn close_near(&mut self, which: &[&str], wall: &[&str]) {
        for i in (0..self.open.len()).rev() {
            let n = self.open[i].name.as_str();
            if which.contains(&n) {
                self.close_to(i);
                return;
            }
            if wall.contains(&n) {
                return;
            }
        }
    }

    fn node(&mut self, body: Body) -> Result<u32, DocError> {
        let i = self.tree.nodes.len() as u32;
        let parent = self.open.iter().rev().find_map(|o| o.node);
        push(
            &mut self.tree.nodes,
            Node {
                parent: parent.unwrap_or(u32::MAX),
                end: i + 1,
                body,
            },
        )?;
        Ok(i)
    }

    fn open(&mut self, name: Name, attrs: Span) -> Result<(), DocError> {
        if self.open.len() >= MAX_OPEN {
            self.tree.cut = true;
            return Ok(());
        }
        let node = if self.depth < MAX_DEPTH {
            self.depth += 1;
            Some(self.node(Body::Element(name, attrs))?)
        } else {
            self.tree.cut = true;
            None
        };
        push(&mut self.open, Open { name, node })
    }

    /// `<html>` and `<body>` may be left out of a page; its styles name them.
    fn make_body(&mut self) -> Result<(), DocError> {
        for n in ["html", "body"].map(Name::new) {
            if !self.open.iter().take(2).any(|o| o.name == n) {
                self.open(n, (0, 0))?;
            }
        }
        Ok(())
    }

    /// Something that is not a row or a cell stands right in a table: give it
    /// a cell, so that it is shown.
    fn make_cell(&mut self) -> Result<(), DocError> {
        self.make_body()?;
        if self.top() == "table" || is_section(self.top()) {
            self.open(Name::new("tr"), (0, 0))?;
        }
        if self.top() == "tr" {
            self.open(Name::new("td"), (0, 0))?;
        }
        Ok(())
    }

    fn text(&mut self, s: &str, entities: bool) -> Result<(), DocError> {
        if matches!(self.top(), "table" | "tr" | "select" | "colgroup") || is_section(self.top()) {
            if s.trim().is_empty() || matches!(self.top(), "select" | "colgroup") {
                return Ok(());
            }
            self.make_cell()?;
        }
        if self.open.len() < 2 {
            if s.trim().is_empty() {
                return Ok(());
            }
            self.make_body()?;
        }
        self.node(Body::Text(span(self.page, s), entities))?;
        Ok(())
    }

    fn start(&mut self, name: Name, attrs: &str) -> Result<(), DocError> {
        let at = span(self.page, attrs);
        let n = name.as_str();
        match n {
            "html" if self.open.is_empty() => return self.open(name, at),
            "body" if self.open.len() < 2 => {
                if self.open.is_empty() {
                    self.open(Name::new("html"), (0, 0))?;
                }
                return self.open(name, at);
            }
            "html" | "body" => return Ok(()),
            "head" => return Ok(()),
            "base" => {
                self.tree.base.get_or_insert(at);
                return Ok(());
            }
            "link" => {
                let rel = attr(attrs, "rel").unwrap_or("");
                let has = |w: &str| {
                    rel.split_ascii_whitespace()
                        .any(|r| r.eq_ignore_ascii_case(w))
                };
                if has("stylesheet")
                    && !has("alternate")
                    && super::css::media_fits_screen(attr(attrs, "media").unwrap_or(""))
                {
                    push(&mut self.tree.styles, Style::Linked(at))?;
                }
                return Ok(());
            }
            "meta" | "param" | "source" | "track" | "area" | "embed" | "colgroup" | "col" => {
                return Ok(());
            }
            // In a table it only groups rows.
            "form" if matches!(self.top(), "table" | "tr") || is_section(self.top()) => {
                return Ok(());
            }
            "li" => self.close_near(&["li"], &["ul", "ol", "menu", "td", "th", "table"]),
            "dt" | "dd" => self.close_near(&["dt", "dd"], &["dl", "td", "th", "table"]),
            "option" | "optgroup" => self.close_near(&["option"], &["select"]),
            "tr" => self.close_near(&["tr", "caption"], &["table"]),
            "td" | "th" => self.close_near(&["td", "th", "caption"], &["tr", "table"]),
            "thead" | "tbody" | "tfoot" => {
                self.close_near(&["thead", "tbody", "tfoot", "tr", "caption"], &["table"]);
                self.close_near(SECTIONS, &["table"]);
            }
            _ => {}
        }
        if ENDS_P.contains(&n) {
            self.close_near(&["p"], &["td", "th", "table", "button", "li"]);
        }
        self.make_body()?;
        let top_is = |s: &Self, w: &[&str]| w.contains(&s.top());
        match n {
            "tr" | "thead" | "tbody" | "tfoot" | "td" | "th" | "caption"
                if !self.open.iter().any(|o| o.name.as_str() == "table") =>
            {
                // Table parts without a table: their text stays, as blocks.
                return self.open(Name::new("div"), at);
            }
            "td" | "th" if top_is(self, &["table"]) || is_section(self.top()) => {
                self.open(Name::new("tr"), (0, 0))?;
            }
            "tr" | "thead" | "tbody" | "tfoot" | "td" | "th" | "caption" => {}
            _ => self.make_cell()?,
        }
        if VOID.contains(&n) {
            self.node(Body::Element(name, at))?;
            return Ok(());
        }
        self.open(name, at)
    }

    fn end(&mut self, name: Name) {
        let n = name.as_str();
        if n.is_empty() || matches!(n, "html" | "body") {
            return;
        }
        // An end tag inside a cell never closes what is around the table.
        let wall: &[&str] = match n {
            "table" => &[],
            "tr" | "thead" | "tbody" | "tfoot" | "td" | "th" | "caption" => &["table"],
            _ => &["td", "th", "table"],
        };
        self.close_near(&[n], wall);
    }
}
