//! HTML pages: child of `doc_text.rs` (2026-12-29).
//!
//! The text as a browser without scripts would show it, in the order of the
//! file: blocks on lines of their own, list marks, table rows.  What a page
//! hides with `hidden` or `style="display:none"` is left out; what it hides
//! by a style sheet cannot be told and is read.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::markup::{self, attr, Token, Tokens};
use super::{push, DocError, Out, Part, Space, MAX_TITLE};

const MAX_LISTS: usize = 16;

/// Their content is not markup and not for a reader.
const RAW: &[&str] = &["script", "style", "iframe", "noembed", "noframes"];
/// Elements whose end tag may be missing: one hidden would hide the rest.
const OPEN_ENDED: &[&str] = &[
    "area", "base", "body", "br", "col", "colgroup", "dd", "dt", "embed", "head", "hr", "html",
    "img", "input", "li", "link", "meta", "optgroup", "option", "p", "param", "rp", "rt", "source",
    "tbody", "td", "tfoot", "th", "thead", "tr", "track", "wbr",
];

pub fn is_html(head: &[u8]) -> bool {
    // UTF-16 has a zero in every such character.
    let mut b: Vec<u8> = head.iter().copied().filter(|b| *b != 0).collect();
    b.make_ascii_lowercase();
    let b = [&b"\xef\xbb\xbf"[..], b"\xff\xfe", b"\xfe\xff"]
        .iter()
        .find_map(|m| b.strip_prefix(*m))
        .unwrap_or(&b)
        .trim_ascii_start();
    let has = |w: &[u8]| b.windows(w.len()).any(|v| v == w);
    if b.starts_with(b"<?xml") {
        return has(b"<html");
    }
    let tag = matches!(b, [b'<', c, ..] if c.is_ascii_lowercase());
    tag || b.starts_with(b"<!--")
        || b.starts_with(b"<!doctype html")
        || has(b"<html")
        || has(b"<body")
}

/// The name in lower case; "" for one longer than any this reader knows.
fn low<'b>(name: &str, buf: &'b mut [u8; 12]) -> &'b str {
    let Some(b) = buf.get_mut(..name.len()) else {
        return "";
    };
    b.copy_from_slice(name.as_bytes());
    b.make_ascii_lowercase();
    core::str::from_utf8(b).unwrap_or("")
}

pub fn title(page: &str, tick: &mut dyn FnMut() -> bool) -> Result<Option<String>, DocError> {
    let mut tokens = Tokens::new(page, false);
    let mut buf = [0; 12];
    while let Some(t) = tokens.next(tick)? {
        let Token::Open(name, ..) = t else { continue };
        match low(name, &mut buf) {
            "title" => {
                let text = match tokens.next(tick)? {
                    Some(Token::Text(s, _)) => markup::short(s, MAX_TITLE),
                    _ => String::new(),
                };
                return Ok(Some(text).filter(|t| !t.is_empty()));
            }
            "body" => break,
            n if RAW.contains(&n) => tokens.skip_raw(n),
            _ => {}
        }
    }
    Ok(None)
}

fn hidden(attrs: &str) -> bool {
    if attr(attrs, "hidden").is_some() {
        return true;
    }
    let Some(style) = attr(attrs, "style") else {
        return false;
    };
    style.split(';').any(|rule| {
        rule.split_once(':').is_some_and(|(k, v)| {
            let v = v.split('!').next().unwrap_or("");
            k.trim().eq_ignore_ascii_case("display") && v.trim().eq_ignore_ascii_case("none")
        })
    })
}

fn span(attrs: &str, name: &str) -> usize {
    attr(attrs, name)
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(1)
}

struct Page {
    out: Out,
    /// Number of the next item, or none for a list with dots.
    lists: Vec<Option<u32>>,
    pre: usize,
}

pub fn part(page: &str, tick: &mut dyn FnMut() -> bool) -> Result<Part, DocError> {
    let mut p = Page {
        out: Out::new(),
        lists: Vec::new(),
        pre: 0,
    };
    let mut tokens = Tokens::new(page, false);
    // An element left out, and how many of its name are open inside it.
    let mut skip: Option<(&str, usize)> = None;
    let mut buf = [0; 12];
    while let Some(t) = tokens.next(tick)? {
        match t {
            Token::Open(name, attrs, closed) => {
                let n = low(name, &mut buf);
                if RAW.contains(&n) {
                    tokens.skip_raw(n);
                } else if let Some((s, depth)) = &mut skip {
                    if s.eq_ignore_ascii_case(name) {
                        *depth += 1;
                    }
                } else if matches!(n, "template" | "title" | "svg" | "datalist")
                    || (hidden(attrs) && !OPEN_ENDED.contains(&n))
                {
                    if !(closed && n == "svg") {
                        skip = Some((name, 1));
                    }
                } else {
                    p.open(n, attrs)?;
                }
            }
            Token::Close(name) => {
                if let Some((s, depth)) = &mut skip {
                    if s.eq_ignore_ascii_case(name) {
                        *depth -= 1;
                        if *depth == 0 {
                            skip = None;
                        }
                    }
                } else {
                    p.close(low(name, &mut buf))?;
                }
            }
            Token::Text(s, entities) if skip.is_none() => {
                let mode = if p.pre > 0 { Space::Keep } else { Space::Fold };
                markup::put(&mut p.out, s, entities, mode)?;
            }
            Token::Text(..) => {}
        }
        if p.out.part.cut && p.out.text_left < 64 {
            break;
        }
    }
    p.out.finish()
}

impl Page {
    fn open(&mut self, name: &str, attrs: &str) -> Result<(), DocError> {
        match name {
            "br" => self.out.put("\n", Space::Keep)?,
            "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => self.out.line(2),
            "pre" | "textarea" => {
                self.out.line(1);
                self.pre += 1;
            }
            "ul" | "ol" | "menu" => {
                self.out.line(1);
                if self.lists.len() < MAX_LISTS {
                    let first = attr(attrs, "start").and_then(|v| v.trim().parse().ok());
                    let number = (name == "ol").then(|| first.unwrap_or(1));
                    push(&mut self.lists, number)?;
                }
            }
            "li" => {
                self.out.line(1);
                let indent = 2 * self.lists.len().saturating_sub(1);
                let mark = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let mark = format!("{:indent$}{n}. ", "");
                        *n = n.saturating_add(1);
                        mark
                    }
                    _ => format!("{:indent$}- ", ""),
                };
                self.out.prefix(&mark);
            }
            "table" => {
                self.out.table()?;
                let role = attr(attrs, "role").unwrap_or("");
                if let Some(t) = self.out.top() {
                    t.layout = matches!(role, "presentation" | "none");
                }
            }
            "tr" => self.out.row()?,
            "td" | "th" => self
                .out
                .cell(span(attrs, "colspan"), span(attrs, "rowspan"))?,
            "caption" => self.out.caption()?,
            "img" => {
                self.out.part.images += 1;
                let alt = markup::short(attr(attrs, "alt").unwrap_or(""), MAX_TITLE);
                if !alt.is_empty() {
                    self.out.put("[picture: ", Space::Fold)?;
                    self.out.put(&alt, Space::Fold)?;
                    self.out.put("]", Space::Fold)?;
                }
            }
            "canvas" | "object" | "embed" | "video" | "audio" => self.out.part.objects += 1,
            n if is_block(n) => self.out.line(1),
            _ => {}
        }
        Ok(())
    }

    fn close(&mut self, name: &str) -> Result<(), DocError> {
        match name {
            "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => self.out.line(2),
            "pre" | "textarea" => {
                self.pre = self.pre.saturating_sub(1);
                self.out.line(1);
            }
            "ul" | "ol" | "menu" => {
                self.lists.pop();
                self.out.line(1);
            }
            "li" => {
                self.out.line(1);
                self.out.prefix("");
            }
            "table" => {
                self.out.table_end()?;
                // A table around a table places things on the page.
                if let Some(t) = self.out.top() {
                    t.layout = true;
                }
            }
            "tr" => self.out.row_end()?,
            "td" | "th" => self.out.cell_end()?,
            "caption" => self.out.caption_end()?,
            n if is_block(n) => self.out.line(1),
            _ => {}
        }
        Ok(())
    }
}

fn is_block(n: &str) -> bool {
    matches!(
        n,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "body"
            | "button"
            | "center"
            | "dd"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "header"
            | "hr"
            | "legend"
            | "main"
            | "nav"
            | "option"
            | "section"
            | "select"
            | "summary"
    )
}
