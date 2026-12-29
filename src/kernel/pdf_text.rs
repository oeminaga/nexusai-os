//! Text of a PDF file (2026-12-28), pure leaf: no I/O, no clock.
//!
//! What it reads: classic and compressed cross-reference tables, object
//! streams, a damaged table (by scanning for objects), the page tree, content
//! streams and form `XObjects`, and the text of simple and composite fonts
//! through `/ToUnicode`, the named encodings and glyph names.
//!
//! What it does NOT read, and says so instead of guessing: encrypted files,
//! words inside pictures (scans; there is no OCR, `PageText::images` counts
//! the pictures), and glyphs a font gives no character for (U+FFFD, counted
//! in `PageText::unmapped`).
//!
//! The file is untrusted.  Offsets and lengths are checked, recursion, object
//! sizes, table sizes and the work per page have fixed limits, the large
//! buffers use `try_reserve`, and `tick` (true = stop) is asked throughout.
//! Control characters never reach the output: it goes to a terminal.
//! Tables, figures and pictures are the children `pdf_page.rs`,
//! `pdf_picture.rs` and `pdf_draw.rs`.
//! Host tests `tests/pdf_text_tests.rs`, fuzz target `pdf_text`.

use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::vec::Vec;

use super::inflate::{self, InflateError};

#[path = "pdf_draw.rs"]
mod draw;
#[path = "pdf_page.rs"]
mod page;
#[path = "pdf_picture.rs"]
mod picture;

use page::{Art, Pen};
#[allow(unused_imports)] // the fuzz target and the tests name fewer
pub use page::{Figure, PageParts, Picture, Table, Tools};

/// Largest decoded stream (a page's content, a font table).
const MAX_STREAM: usize = 16 * 1024 * 1024;
const MAX_OBJECTS: usize = 300_000;
const MAX_PAGES: usize = 5_000;
const MAX_DEPTH: u32 = 24;
/// Values in one parsed object.
const MAX_ITEMS: usize = 50_000;
const MAX_STRING: usize = 64 * 1024;
/// Operators run for one page, forms included.
const MAX_OPS: u32 = 2_000_000;
const MAX_FORMS: u32 = 2_000;
const MAX_FRAGS: usize = 100_000;
const MAX_CMAP: usize = 70_000;
const MAX_PAGE_TEXT: usize = 2 * 1024 * 1024;
/// Bytes of decoded object streams kept at a time.
const MAX_KEPT: usize = 16 * 1024 * 1024;
/// Bytes of character and width tables of fonts kept for the next use; twice
/// that with the ones saved graphics states still hold.
const MAX_FONTS: usize = 16 * 1024 * 1024;
/// A scan for objects may read this many times the file (plus 1 MiB): unclosed
/// strings behind many `obj` marks would each run to the end of the file.
const MAX_SCAN: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdfError {
    NotPdf,
    Encrypted,
    /// No page tree could be found.
    Damaged,
    NoSuchPage,
    /// A limit of this reader (stream size, work per page).
    TooBig,
    NoMemory,
    Cancelled,
}

impl PdfError {
    pub fn text(self) -> &'static str {
        match self {
            Self::NotPdf => "not a PDF file",
            Self::Encrypted => "the file is encrypted (password-protected); not supported",
            Self::Damaged => "the file is damaged: no pages found",
            Self::NoSuchPage => "no such page",
            Self::TooBig => "too large or too complex for this reader",
            Self::NoMemory => "not enough free memory",
            Self::Cancelled => "cancelled",
        }
    }
}

impl From<InflateError> for PdfError {
    fn from(e: InflateError) -> Self {
        match e {
            InflateError::Corrupt => Self::Damaged,
            InflateError::TooBig => Self::TooBig,
            InflateError::NoMemory => Self::NoMemory,
            InflateError::Cancelled => Self::Cancelled,
        }
    }
}

/// Errors that end the whole job; the others cost one object or stream.
fn is_fatal(e: PdfError) -> bool {
    matches!(
        e,
        PdfError::Cancelled | PdfError::NoMemory | PdfError::TooBig
    )
}

// ── Objects ─────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
enum Obj {
    Null,
    Num(f64),
    Str(Vec<u8>),
    Name(Vec<u8>),
    Arr(Vec<Obj>),
    Dict(Vec<(Vec<u8>, Obj)>),
    Ref(u32),
    /// A bare word: an operator, `true`, `obj`, ...
    Word(Vec<u8>),
}

impl Obj {
    fn num(&self) -> Option<f64> {
        match self {
            Self::Num(n) => Some(*n),
            _ => None,
        }
    }

    fn uint(&self) -> Option<usize> {
        self.num().filter(|n| (0.0..4e9).contains(n)).map(floor)
    }

    fn name(&self) -> &[u8] {
        match self {
            Self::Name(n) => n,
            _ => &[],
        }
    }

    fn arr(&self) -> &[Obj] {
        match self {
            Self::Arr(a) => a,
            _ => &[],
        }
    }

    fn get(&self, key: &[u8]) -> &Obj {
        match self {
            Self::Dict(d) => d
                .iter()
                .find(|(k, _)| k == key)
                .map_or(&Self::Null, |(_, v)| v),
            _ => &Self::Null,
        }
    }

    fn is_word(&self, w: &[u8]) -> bool {
        matches!(self, Self::Word(v) if v == w)
    }

    fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

/// Whole part of a number; 0 below zero, the largest value past the end.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn floor(n: f64) -> usize {
    // A float cast saturates in Rust, which is what is wanted here.
    n as usize
}

/// Offsets and numbers past 32 bits fit nothing in the file: the largest
/// value, which no lookup finds.
fn small(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn is_space(b: u8) -> bool {
    matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
}

fn is_delim(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d.to_le_bytes()[0])
}

fn find(data: &[u8], from: usize, what: &[u8]) -> Option<usize> {
    let hay = data.get(from..)?;
    hay.windows(what.len())
        .position(|w| w == what)
        .map(|i| i + from)
}

fn rfind(data: &[u8], what: &[u8]) -> Option<usize> {
    data.windows(what.len()).rposition(|w| w == what)
}

struct Lexer<'a> {
    d: &'a [u8],
    p: usize,
    items: usize,
}

impl<'a> Lexer<'a> {
    fn new(d: &'a [u8], p: usize) -> Self {
        Self { d, p, items: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.d.get(self.p).copied()
    }

    fn skip_space(&mut self) {
        while let Some(b) = self.peek() {
            if b == b'%' {
                while self.peek().is_some_and(|b| b != 10 && b != 13) {
                    self.p += 1;
                }
            } else if is_space(b) {
                self.p += 1;
            } else {
                break;
            }
        }
    }

    /// The next value; `None` at the end of the data, at a closing bracket or
    /// past a limit.
    fn next(&mut self, depth: u32) -> Option<Obj> {
        self.skip_space();
        let b = self.peek()?;
        self.items += 1;
        if depth > MAX_DEPTH || self.items > MAX_ITEMS {
            return None;
        }
        match b {
            b'/' => {
                self.p += 1;
                Some(Obj::Name(self.name()))
            }
            b'(' => Some(Obj::Str(self.literal())),
            b'<' if self.d.get(self.p + 1) == Some(&b'<') => {
                self.p += 2;
                Some(self.dict(depth))
            }
            b'<' => Some(Obj::Str(self.hex_string())),
            b'[' => {
                self.p += 1;
                let mut a = Vec::new();
                while let Some(o) = self.next(depth + 1) {
                    push_folded(&mut a, o);
                }
                if self.peek() == Some(b']') {
                    self.p += 1;
                }
                Some(Obj::Arr(a))
            }
            b']' | b'>' | b')' => None,
            b'{' | b'}' => {
                self.p += 1;
                Some(Obj::Word(alloc::vec![b]))
            }
            _ => Some(self.word()),
        }
    }

    fn dict(&mut self, depth: u32) -> Obj {
        let mut flat = Vec::new();
        loop {
            while let Some(o) = self.next(depth + 1) {
                push_folded(&mut flat, o);
            }
            if self.items > MAX_ITEMS || depth + 1 > MAX_DEPTH {
                break;
            }
            match self.peek() {
                Some(b'>') => {
                    self.p += 1;
                    if self.peek() == Some(b'>') {
                        self.p += 1;
                    }
                    break;
                }
                // A stray bracket: step over it.
                Some(_) => self.p += 1,
                None => break,
            }
        }
        let mut d = Vec::new();
        let mut it = flat.into_iter().peekable();
        while let Some(k) = it.next() {
            if let Obj::Name(k) = k {
                if let Some(v) = it.next() {
                    d.push((k, v));
                }
            }
        }
        Obj::Dict(d)
    }

    fn name(&mut self) -> Vec<u8> {
        let mut n = Vec::new();
        while let Some(b) = self.peek() {
            if is_space(b) || is_delim(b) {
                break;
            }
            self.p += 1;
            let pair = (
                self.d.get(self.p).and_then(|c| hex(*c)),
                self.d.get(self.p + 1).and_then(|c| hex(*c)),
            );
            let v = match (b, pair) {
                (b'#', (Some(h), Some(l))) => {
                    self.p += 2;
                    h * 16 + l
                }
                _ => b,
            };
            if n.len() < 256 {
                n.push(v);
            }
        }
        n
    }

    fn word(&mut self) -> Obj {
        let start = self.p;
        while self.peek().is_some_and(|b| !is_space(b) && !is_delim(b)) {
            self.p += 1;
        }
        let w = &self.d[start..self.p];
        if let Some(n) = number(w) {
            return Obj::Num(n);
        }
        if w == b"null" {
            return Obj::Null;
        }
        Obj::Word(w[..w.len().min(64)].to_vec())
    }

    fn literal(&mut self) -> Vec<u8> {
        self.p += 1;
        let mut out = Vec::new();
        let mut nest = 1u32;
        while let Some(b) = self.peek() {
            self.p += 1;
            let v = match b {
                b'(' => {
                    nest += 1;
                    b
                }
                b')' => {
                    nest -= 1;
                    if nest == 0 {
                        break;
                    }
                    b
                }
                b'\\' => {
                    let Some(e) = self.peek() else { break };
                    self.p += 1;
                    match e {
                        b'n' => b'\n',
                        b'r' => b'\r',
                        b't' => b'\t',
                        b'b' => 8,
                        b'f' => 12,
                        b'0'..=b'7' => {
                            let mut v = u32::from(e - b'0');
                            for _ in 0..2 {
                                match self.peek() {
                                    Some(c @ b'0'..=b'7') => {
                                        v = v * 8 + u32::from(c - b'0');
                                        self.p += 1;
                                    }
                                    _ => break,
                                }
                            }
                            v.to_le_bytes()[0]
                        }
                        // A line ended by a backslash goes on.
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.p += 1;
                            }
                            continue;
                        }
                        b'\n' => continue,
                        other => other,
                    }
                }
                _ => b,
            };
            if out.len() < MAX_STRING {
                out.push(v);
            }
        }
        out
    }

    fn hex_string(&mut self) -> Vec<u8> {
        self.p += 1;
        let mut out = Vec::new();
        let mut high = None;
        while let Some(b) = self.peek() {
            self.p += 1;
            if b == b'>' {
                break;
            }
            let Some(v) = hex(b) else { continue };
            match high.take() {
                None => high = Some(v),
                Some(h) if out.len() < MAX_STRING => out.push(h * 16 + v),
                Some(_) => {}
            }
        }
        if let Some(h) = high {
            out.push(h * 16);
        }
        out
    }
}

/// `12 0 R` arrives as three values: fold them.
fn push_folded(a: &mut Vec<Obj>, o: Obj) {
    if o.is_word(b"R") && a.len() >= 2 {
        if let (Some(n), Some(_)) = (a[a.len() - 2].uint(), a[a.len() - 1].uint()) {
            a.truncate(a.len() - 2);
            a.push(Obj::Ref(small(n)));
            return;
        }
    }
    a.push(o);
}

/// A PDF number: sign, digits, point; no exponent.
fn number(w: &[u8]) -> Option<f64> {
    let (neg, digits) = match w {
        [b'-', r @ ..] => (true, r),
        [b'+', r @ ..] => (false, r),
        _ => (false, w),
    };
    let (mut v, mut scale, mut seen, mut point) = (0.0f64, 1.0f64, false, false);
    for &b in digits {
        match b {
            b'0'..=b'9' => {
                seen = true;
                v = v * 10.0 + f64::from(b - b'0');
                if point {
                    scale *= 10.0;
                }
                if v > 1e15 {
                    return Some(0.0);
                }
            }
            b'.' if !point => point = true,
            _ => return None,
        }
    }
    let v = v / scale;
    seen.then_some(if neg { -v } else { v })
}

// ── The file: cross-reference table and objects ─────────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum Entry {
    Unknown,
    Free,
    At(u32),
    In { stream: u32, index: u32 },
}

struct ObjStream {
    num: u32,
    data: Vec<u8>,
    /// (object number, offset in `data`)
    dir: Vec<(u32, u32)>,
}

struct Page {
    num: u32,
    /// The node whose `/Resources` count (inherited from a parent).
    resources: u32,
}

pub struct Pdf<'a> {
    data: &'a [u8],
    tick: &'a mut dyn FnMut() -> bool,
    xref: Vec<Entry>,
    trailer: Obj,
    kept: Vec<Rc<ObjStream>>,
    /// An object stream is being decoded.  Its own dictionary may point into
    /// it (or into another one that points back): that must not nest.
    unpacking: bool,
    pages: Vec<Page>,
    fonts: Vec<(u32, Rc<Font>)>,
    /// Every font somebody still holds, in `fonts` or not.
    live: Vec<Weak<Font>>,
}

/// How the text of a page is put together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// In the order the file draws it: right for running text and columns.
    Reading,
    /// By position on the page: keeps tables and side-by-side text aligned.
    Layout,
}

#[derive(Debug, Default)]
pub struct PageText {
    pub text: String,
    /// Characters that are not spaces.
    pub chars: usize,
    /// Pictures drawn on the page.  Words in them are not in `text`.
    pub images: u32,
    /// Glyphs the file gives no character for (U+FFFD in `text`).
    pub unmapped: u32,
    /// The page has more text than this reader takes; `text` is its start.
    pub cut: bool,
}

impl<'a> Pdf<'a> {
    pub fn open(data: &'a [u8], tick: &'a mut dyn FnMut() -> bool) -> Result<Self, PdfError> {
        if find(&data[..data.len().min(1024)], 0, b"%PDF-").is_none() {
            return Err(PdfError::NotPdf);
        }
        let mut pdf = Self {
            data,
            tick,
            xref: Vec::new(),
            trailer: Obj::Null,
            kept: Vec::new(),
            unpacking: false,
            pages: Vec::new(),
            fonts: Vec::new(),
            live: Vec::new(),
        };
        if let Err(e) = pdf.read_xref() {
            if is_fatal(e) {
                return Err(e);
            }
        }
        if !pdf.trailer.get(b"Encrypt").is_null() {
            return Err(PdfError::Encrypted);
        }
        pdf.read_pages()?;
        if pdf.pages.is_empty() {
            // The table is damaged or missing: look for the objects themselves.
            pdf.scan()?;
            if !pdf.trailer.get(b"Encrypt").is_null() {
                return Err(PdfError::Encrypted);
            }
            pdf.read_pages()?;
        }
        if pdf.pages.is_empty() {
            return Err(PdfError::Damaged);
        }
        Ok(pdf)
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// `/Title` of the document information, when there is one.
    pub fn title(&mut self) -> Result<Option<String>, PdfError> {
        let info = self.trailer.get(b"Info").clone();
        let info = self.resolve(&info)?;
        let title = self.resolve(info.get(b"Title"))?;
        let Obj::Str(s) = title else { return Ok(None) };
        let mut out = String::new();
        if let [0xFE, 0xFF, rest @ ..] = s.as_slice() {
            push_utf16(&mut out, rest);
        } else {
            for b in s.iter().take(400) {
                push_clean(&mut out, win_ansi(*b));
            }
        }
        let t = out.trim();
        Ok((!t.is_empty()).then(|| t.chars().take(200).collect()))
    }

    /// Did the operator stop the job?
    pub fn stopped(&mut self) -> bool {
        (self.tick)()
    }

    fn stop(&mut self) -> Result<(), PdfError> {
        if (self.tick)() {
            return Err(PdfError::Cancelled);
        }
        Ok(())
    }

    fn set(&mut self, num: usize, e: Entry, replace: bool) -> Result<(), PdfError> {
        if num >= MAX_OBJECTS {
            return Ok(());
        }
        if num >= self.xref.len() {
            let more = num + 1 - self.xref.len();
            self.xref
                .try_reserve(more)
                .map_err(|_| PdfError::NoMemory)?;
            self.xref.resize(num + 1, Entry::Unknown);
        }
        if replace || self.xref[num] == Entry::Unknown {
            self.xref[num] = e;
        }
        Ok(())
    }

    fn read_xref(&mut self) -> Result<(), PdfError> {
        let tail = self.data.len().saturating_sub(2048);
        let at = rfind(&self.data[tail..], b"startxref").ok_or(PdfError::Damaged)? + tail + 9;
        let first = Lexer::new(self.data, at).next(0).and_then(|o| o.uint());
        let mut todo = alloc::vec![first.ok_or(PdfError::Damaged)?];
        let mut seen: Vec<usize> = Vec::new();
        while let Some(at) = todo.pop() {
            if seen.contains(&at) || seen.len() >= 256 {
                continue;
            }
            seen.push(at);
            self.stop()?;
            let t = self.xref_section(at)?;
            // `/XRefStm` belongs to this section and goes before `/Prev`.
            for key in [&b"Prev"[..], b"XRefStm"] {
                if let Some(n) = t.get(key).uint() {
                    todo.push(n);
                }
            }
            if self.trailer.is_null() {
                self.trailer = t;
            }
        }
        Ok(())
    }

    fn xref_section(&mut self, at: usize) -> Result<Obj, PdfError> {
        let mut lx = Lexer::new(self.data, at);
        if !lx.next(0).ok_or(PdfError::Damaged)?.is_word(b"xref") {
            let (dict, body) = self.stream_at(at, None)?.ok_or(PdfError::Damaged)?;
            self.xref_stream(&dict, &body)?;
            return Ok(dict);
        }
        loop {
            lx.items = 0;
            let first = lx.next(0).ok_or(PdfError::Damaged)?;
            if first.is_word(b"trailer") {
                return lx.next(0).ok_or(PdfError::Damaged);
            }
            let first = first.uint().ok_or(PdfError::Damaged)?;
            let count = lx.next(0).and_then(|o| o.uint());
            for i in 0..count.ok_or(PdfError::Damaged)? {
                lx.items = 0;
                let off = lx.next(0).and_then(|o| o.uint());
                let _gen = lx.next(0);
                let kind = lx.next(0).ok_or(PdfError::Damaged)?;
                let off = off.ok_or(PdfError::Damaged)?;
                let e = if kind.is_word(b"n") {
                    Entry::At(small(off))
                } else {
                    Entry::Free
                };
                self.set(first.saturating_add(i), e, false)?;
                if i % 4096 == 4095 {
                    self.stop()?;
                }
            }
        }
    }

    fn xref_stream(&mut self, dict: &Obj, body: &[u8]) -> Result<(), PdfError> {
        let widths: Vec<usize> = dict.get(b"W").arr().iter().filter_map(Obj::uint).collect();
        let [w0, w1, w2] = widths[..] else {
            return Err(PdfError::Damaged);
        };
        if w0 > 8 || w1 > 8 || w2 > 8 || w0 + w1 + w2 == 0 {
            return Err(PdfError::Damaged);
        }
        let mut index: Vec<usize> = dict
            .get(b"Index")
            .arr()
            .iter()
            .filter_map(Obj::uint)
            .collect();
        if index.is_empty() {
            index = alloc::vec![0, dict.get(b"Size").uint().unwrap_or(0)];
        }
        let be = |b: &[u8]| b.iter().fold(0u64, |a, v| a << 8 | u64::from(*v));
        let mut rows = body.chunks_exact(w0 + w1 + w2);
        for part in index.chunks_exact(2) {
            for i in 0..part[1] {
                let Some(row) = rows.next() else {
                    return Ok(());
                };
                let kind = if w0 == 0 { 1 } else { be(&row[..w0]) };
                let place = u32::try_from(be(&row[w0..w0 + w1])).unwrap_or(u32::MAX);
                let index = u32::try_from(be(&row[w0 + w1..])).unwrap_or(u32::MAX);
                let e = match kind {
                    0 => Entry::Free,
                    1 => Entry::At(place),
                    2 => Entry::In {
                        stream: place,
                        index,
                    },
                    _ => continue,
                };
                self.set(part[0].saturating_add(i), e, false)?;
            }
        }
        Ok(())
    }

    /// Rebuild the table from the `N G obj` marks in the file; the last
    /// definition of a number counts, as it does for an updated file.
    fn scan(&mut self) -> Result<(), PdfError> {
        self.xref.clear();
        self.kept.clear();
        self.trailer = Obj::Null;
        let d = self.data;
        let mut streams = Vec::new();
        let mut catalog = None;
        let mut p = 0;
        let mut steps = 0u32;
        let mut budget = d.len().saturating_mul(MAX_SCAN).saturating_add(1 << 20);
        while let Some(at) = find_any(d, p, &mut steps, self.tick)? {
            if d[at..].starts_with(b"trailer") {
                p = at + 7;
                if let Some(t @ Obj::Dict(_)) = self.scanned(p, &mut budget)? {
                    if !t.get(b"Root").is_null() {
                        self.trailer = t;
                    }
                }
                continue;
            }
            p = at + 3;
            let Some((num, start)) = number_before(d, at) else {
                continue;
            };
            self.set(num, Entry::At(small(start)), true)?;
            let Some(o @ Obj::Dict(_)) = self.scanned(p, &mut budget)? else {
                continue;
            };
            match o.get(b"Type").name() {
                b"ObjStm" if streams.len() < MAX_OBJECTS => streams.push(small(num)),
                b"Catalog" => catalog = Some(small(num)),
                b"XRef" if !o.get(b"Root").is_null() => self.trailer = o,
                _ => {}
            }
        }
        for num in streams {
            self.stop()?;
            let s = match self.object_stream(num) {
                Ok(s) => s,
                Err(e) if is_fatal(e) => return Err(e),
                Err(_) => continue,
            };
            for (index, (n, _)) in (0u32..).zip(&s.dir) {
                self.stop()?;
                let e = Entry::In { stream: num, index };
                self.set(*n as usize, e, false)?;
                if catalog.is_none() && self.get(*n)?.get(b"Type").name() == b"Catalog" {
                    catalog = Some(*n);
                }
            }
        }
        if self.trailer.is_null() {
            let root = catalog.ok_or(PdfError::Damaged)?;
            self.trailer = Obj::Dict(alloc::vec![(b"Root".to_vec(), Obj::Ref(root))]);
        }
        Ok(())
    }

    /// The value at `p`, paid for from the budget of the scan.
    fn scanned(&mut self, p: usize, budget: &mut usize) -> Result<Option<Obj>, PdfError> {
        self.stop()?;
        let mut lx = Lexer::new(self.data, p);
        let o = lx.next(0);
        *budget = budget.checked_sub(lx.p - p).ok_or(PdfError::TooBig)?;
        Ok(o)
    }

    /// Object `num`; `Null` when the file does not have it.
    fn get(&mut self, num: u32) -> Result<Obj, PdfError> {
        match self.xref.get(num as usize).copied() {
            Some(Entry::At(off)) => {
                let Some(mut lx) = object_at(self.data, off as usize, Some(num)) else {
                    return Ok(Obj::Null);
                };
                Ok(whole(&mut lx))
            }
            Some(Entry::In { stream, index }) => {
                let s = match self.object_stream(stream) {
                    Ok(s) => s,
                    Err(e) if is_fatal(e) => return Err(e),
                    Err(_) => return Ok(Obj::Null),
                };
                let hit = s.dir.get(index as usize).filter(|e| e.0 == num);
                let hit = hit.or_else(|| s.dir.iter().find(|e| e.0 == num));
                Ok(hit.map_or(Obj::Null, |(_, at)| {
                    whole(&mut Lexer::new(&s.data, *at as usize))
                }))
            }
            _ => Ok(Obj::Null),
        }
    }

    fn resolve(&mut self, o: &Obj) -> Result<Obj, PdfError> {
        // One object can take milliseconds to parse or copy.
        self.stop()?;
        let Obj::Ref(mut num) = o else {
            return Ok(o.clone());
        };
        for _ in 0..8 {
            match self.get(num)? {
                Obj::Ref(n) => num = n,
                other => return Ok(other),
            }
        }
        Ok(Obj::Null)
    }

    fn object_stream(&mut self, num: u32) -> Result<Rc<ObjStream>, PdfError> {
        if let Some(s) = self.kept.iter().find(|s| s.num == num) {
            return Ok(s.clone());
        }
        // Must lie in the file itself: an object stream inside another one
        // is not allowed, and would let two of them name each other.
        let Some(Entry::At(off)) = self.xref.get(num as usize).copied() else {
            return Err(PdfError::Damaged);
        };
        if self.unpacking {
            return Err(PdfError::Damaged);
        }
        self.unpacking = true;
        let unpacked = self.stream_at(off as usize, Some(num));
        self.unpacking = false;
        let (dict, data) = unpacked?.ok_or(PdfError::Damaged)?;
        let n = dict.get(b"N").uint().ok_or(PdfError::Damaged)?;
        let first = dict.get(b"First").uint().ok_or(PdfError::Damaged)?;
        let mut lx = Lexer::new(&data, 0);
        let mut dir = Vec::new();
        for _ in 0..n.min(MAX_OBJECTS) {
            lx.items = 0;
            let (Some(o), Some(at)) = (
                lx.next(0).and_then(|o| o.uint()),
                lx.next(0).and_then(|o| o.uint()),
            ) else {
                break;
            };
            dir.push((small(o), small(first.saturating_add(at).min(data.len()))));
        }
        let s = Rc::new(ObjStream { num, data, dir });
        while !self.kept.is_empty()
            && self.kept.iter().map(|k| k.data.len()).sum::<usize>() + s.data.len() > MAX_KEPT
        {
            self.kept.remove(0);
        }
        self.kept.push(s.clone());
        Ok(s)
    }

    /// The dictionary and decoded body of the stream object at `off`.
    fn stream_at(
        &mut self,
        off: usize,
        num: Option<u32>,
    ) -> Result<Option<(Obj, Vec<u8>)>, PdfError> {
        let Some((dict, raw)) = self.stream_body(off, num)? else {
            return Ok(None);
        };
        let body = self.decode(&dict, raw)?;
        Ok(Some((dict, body)))
    }

    /// The same, as it is in the file.
    fn stream_body(
        &mut self,
        off: usize,
        num: Option<u32>,
    ) -> Result<Option<(Obj, &'a [u8])>, PdfError> {
        let d = self.data;
        let Some(mut lx) = object_at(d, off, num) else {
            return Ok(None);
        };
        let Some(dict @ Obj::Dict(_)) = lx.next(0) else {
            return Ok(None);
        };
        lx.skip_space();
        if !d[lx.p..].starts_with(b"stream") {
            return Ok(None);
        }
        let mut start = lx.p + 6;
        if d.get(start) == Some(&b'\r') {
            start += 1;
        }
        if d.get(start) == Some(&b'\n') {
            start += 1;
        }
        // The length is believed only when `endstream` follows it.  One given
        // by reference is read only from the file itself (no way back here).
        let len = match dict.get(b"Length") {
            Obj::Ref(n) => match self.xref.get(*n as usize) {
                Some(Entry::At(_)) => self.get(*n)?.uint(),
                _ => None,
            },
            o => o.uint(),
        };
        let end = len
            .and_then(|l| start.checked_add(l))
            .filter(|e| {
                let mut lx = Lexer::new(d, *e);
                *e <= d.len() && {
                    lx.skip_space();
                    d[lx.p..].starts_with(b"endstream")
                }
            })
            .or_else(|| find(d, start, b"endstream"))
            .unwrap_or(d.len());
        Ok(Some((dict, &d[start.min(end)..end])))
    }

    /// The stream object `o` points at.
    fn stream(&mut self, o: &Obj) -> Result<Option<(Obj, Vec<u8>)>, PdfError> {
        let Obj::Ref(n) = o else { return Ok(None) };
        let Some(Entry::At(off)) = self.xref.get(*n as usize).copied() else {
            return Ok(None);
        };
        match self.stream_at(off as usize, Some(*n)) {
            Err(e) if !is_fatal(e) => Ok(None),
            r => r,
        }
    }

    fn decode(&mut self, dict: &Obj, raw: &[u8]) -> Result<Vec<u8>, PdfError> {
        match self.unfilter(dict, raw, MAX_STREAM)? {
            (data, None) => Ok(data),
            // A picture format: never text.
            _ => Err(PdfError::Damaged),
        }
    }

    /// Undo the filters up to a picture format, which is named.
    fn unfilter(
        &mut self,
        dict: &Obj,
        raw: &[u8],
        max: usize,
    ) -> Result<(Vec<u8>, Option<Vec<u8>>), PdfError> {
        let one_or_many = |o: Obj| match o {
            Obj::Arr(a) => a,
            Obj::Null => Vec::new(),
            o => alloc::vec![o],
        };
        // Filters of a cross-reference stream are never references, so this
        // resolves nothing while the table is still being read.
        let filters = one_or_many(self.resolve(dict.get(b"Filter"))?);
        let parms = one_or_many(self.resolve(dict.get(b"DecodeParms"))?);
        if filters.len() > 4 {
            return Err(PdfError::Damaged);
        }
        let mut cur: Option<Vec<u8>> = None;
        for (i, f) in filters.iter().enumerate() {
            self.stop()?;
            let input = cur.as_deref().unwrap_or(raw);
            let parm = match parms.get(i) {
                Some(p) => self.resolve(p)?,
                None => Obj::Null,
            };
            let out = match f.name() {
                b"FlateDecode" | b"Fl" => predict(inflate::zlib(input, max, self.tick)?, &parm),
                b"LZWDecode" | b"LZW" => {
                    let early = parm.get(b"EarlyChange").uint() != Some(0);
                    predict(lzw(input, early)?, &parm)
                }
                b"ASCIIHexDecode" | b"AHx" => ascii_hex(input)?,
                b"ASCII85Decode" | b"A85" => ascii85(input)?,
                b"RunLengthDecode" | b"RL" => run_length(input)?,
                name => {
                    let mut v = Vec::new();
                    append(&mut v, input)?;
                    return Ok((v, Some(name.to_vec())));
                }
            };
            cur = Some(out);
        }
        if let Some(v) = cur {
            return Ok((v, None));
        }
        let mut v = Vec::new();
        append(&mut v, raw)?;
        Ok((v, None))
    }

    fn read_pages(&mut self) -> Result<(), PdfError> {
        self.pages.clear();
        let root = self.trailer.get(b"Root").clone();
        let root = self.resolve(&root)?;
        let Obj::Ref(top) = *root.get(b"Pages") else {
            return Ok(());
        };
        let mut seen = alloc::vec![false; self.xref.len()];
        // (node, node with the resources that count here)
        let mut todo = alloc::vec![(top, top)];
        if let Some(s) = seen.get_mut(top as usize) {
            *s = true;
        }
        while let Some((num, inherited)) = todo.pop() {
            self.stop()?;
            let node = self.get(num)?;
            let resources = if node.get(b"Resources").is_null() {
                inherited
            } else {
                num
            };
            let kids = self.resolve(node.get(b"Kids"))?;
            if let Obj::Arr(kids) = kids {
                // Marked before it is listed: a node is listed once, however
                // often the file names it.
                let from = todo.len();
                todo.try_reserve(kids.len())
                    .map_err(|_| PdfError::NoMemory)?;
                for k in &kids {
                    let Obj::Ref(k) = k else { continue };
                    if let Some(s) = seen.get_mut(*k as usize).filter(|s| !**s) {
                        *s = true;
                        todo.push((*k, resources));
                    }
                }
                todo[from..].reverse();
            } else if matches!(node, Obj::Dict(_)) && self.pages.len() < MAX_PAGES {
                self.pages.push(Page { num, resources });
            }
        }
        Ok(())
    }

    /// Text of page `index` (from 0).
    pub fn page_text(&mut self, index: usize, mode: Mode) -> Result<PageText, PdfError> {
        let (body, res) = self.page_body(index)?;
        let mut run = Run::default();
        self.run(&body, &res, &mut run, State::default(), 0)?;
        run.finish(mode)
    }

    /// The drawing operators of a page and its resources.
    fn page_body(&mut self, index: usize) -> Result<(Vec<u8>, Obj), PdfError> {
        let page = self.pages.get(index).ok_or(PdfError::NoSuchPage)?;
        let (num, resources) = (page.num, page.resources);
        let node = self.get(num)?;
        let res = self.get(resources)?;
        let res = self.resolve(res.get(b"Resources"))?;
        let contents = match node.get(b"Contents") {
            r @ Obj::Ref(_) => match self.resolve(r)? {
                Obj::Arr(a) => a,
                _ => alloc::vec![r.clone()],
            },
            Obj::Arr(a) => a.clone(),
            _ => Vec::new(),
        };
        // The parts of a page are one stream: an operator may span two.
        let mut body = Vec::new();
        for c in &contents {
            if let Some((_, part)) = self.stream(c)? {
                if body.len() + part.len() > MAX_STREAM {
                    return Err(PdfError::TooBig);
                }
                append(&mut body, &part)?;
                append(&mut body, b"\n")?;
            }
        }
        Ok((body, res))
    }

    fn run(
        &mut self,
        body: &[u8],
        res: &Obj,
        run: &mut Run,
        start: State,
        depth: u32,
    ) -> Result<(), PdfError> {
        let font_dict = self.resolve(res.get(b"Font"))?;
        let mut st = start;
        let mut saved: Vec<State> = Vec::new();
        let (mut tm, mut line) = (Mat::ONE, Mat::ONE);
        let mut args: Vec<Obj> = Vec::new();
        let mut lx = Lexer::new(body, 0);
        loop {
            lx.items = 0;
            let Some(o) = lx.next(0) else {
                // The end, or a stray closing bracket to step over.
                if lx.p >= body.len() {
                    return Ok(());
                }
                lx.p += 1;
                run.op(self)?;
                continue;
            };
            let Obj::Word(op) = o else {
                if args.len() < 64 {
                    args.push(o);
                } else {
                    run.op(self)?;
                }
                continue;
            };
            run.op(self)?;
            let n = |i: usize| args.get(i).and_then(Obj::num).unwrap_or(0.0);
            match op.as_slice() {
                b"q" if saved.len() < 256 => saved.push(st.clone()),
                b"Q" => {
                    if let Some(s) = saved.pop() {
                        st = s;
                    }
                }
                b"cm" => st.ctm = Mat([n(0), n(1), n(2), n(3), n(4), n(5)]).then(&st.ctm),
                b"BT" => (tm, line) = (Mat::ONE, Mat::ONE),
                b"Tf" => {
                    st.size = n(1);
                    st.font = match args.first() {
                        Some(name) => self.font(font_dict.get(name.name()))?,
                        None => None,
                    };
                }
                b"Tc" => st.char_gap = n(0),
                b"Tw" => st.word_gap = n(0),
                b"Tz" => st.stretch = n(0) / 100.0,
                b"TL" => st.leading = n(0),
                b"Ts" => st.rise = n(0),
                b"Tr" => st.unseen = matches!(args.first().and_then(Obj::uint), Some(3 | 7)),
                b"Tm" => {
                    line = Mat([n(0), n(1), n(2), n(3), n(4), n(5)]);
                    tm = line;
                }
                b"Td" | b"TD" => {
                    if op == b"TD" {
                        st.leading = -n(1);
                    }
                    line = Mat::shift(n(0), n(1)).then(&line);
                    tm = line;
                }
                b"T*" => {
                    line = Mat::shift(0.0, -st.leading).then(&line);
                    tm = line;
                }
                b"Tj" | b"TJ" => {
                    if let Some(a) = args.last() {
                        run.show(a, &st, &mut tm, self.tick)?;
                    }
                }
                b"'" | b"\"" => {
                    if op == b"\"" {
                        st.word_gap = n(0);
                        st.char_gap = n(1);
                    }
                    line = Mat::shift(0.0, -st.leading).then(&line);
                    tm = line;
                    if let Some(a) = args.last() {
                        run.show(a, &st, &mut tm, self.tick)?;
                    }
                }
                b"BI" => {
                    run.images = run.images.saturating_add(1);
                    lx.p = inline_image_end(body, lx.p);
                    if let Some(art) = &mut run.art {
                        self.place(0, &Obj::Null, &st, art)?;
                    }
                }
                b"Do" => {
                    if let Some(name) = args.first() {
                        self.draw(name.name(), res, run, &st, depth)?;
                    }
                }
                op => {
                    if let Some(art) = &mut run.art {
                        self.graphics(op, &args, res, &mut st, art)?;
                    }
                }
            }
            args.clear();
        }
    }

    fn draw(
        &mut self,
        name: &[u8],
        res: &Obj,
        run: &mut Run,
        st: &State,
        depth: u32,
    ) -> Result<(), PdfError> {
        let all = self.resolve(res.get(b"XObject"))?;
        let target = all.get(name).clone();
        let head = self.resolve(&target)?;
        match head.get(b"Subtype").name() {
            b"Image" => {
                run.images = run.images.saturating_add(1);
                if let (Some(art), Obj::Ref(n)) = (&mut run.art, &target) {
                    self.place(*n, &head, st, art)?;
                }
            }
            // A form may draw itself: the depth and the count end that.
            b"Form" if depth < 8 && run.forms < MAX_FORMS => {
                run.forms += 1;
                let Some((dict, body)) = self.stream(&target)? else {
                    return Ok(());
                };
                let mut inner = st.clone();
                let m = self.resolve(dict.get(b"Matrix"))?;
                if let [a, b, c, d, e, f] = m.arr() {
                    let v = [a, b, c, d, e, f].map(|o| o.num().unwrap_or(0.0));
                    inner.ctm = Mat(v).then(&st.ctm);
                }
                if run.art.is_some() {
                    let mut v = [0.0; 4];
                    let edge = self.resolve(dict.get(b"BBox"))?;
                    for (slot, o) in v.iter_mut().zip(edge.arr()) {
                        *slot = self.resolve(o)?.num().unwrap_or(0.0);
                    }
                    let group = !dict.get(b"Group").is_null();
                    let edge = (edge.arr().len() == 4).then_some(v);
                    inner.pen.enter_form(edge, &inner.ctm, group);
                }
                let own = self.resolve(dict.get(b"Resources"))?;
                let own = if own.is_null() { res } else { &own };
                self.run(&body, own, run, inner, depth + 1)?;
            }
            _ => {}
        }
        Ok(())
    }

    // ── Fonts ───────────────────────────────────────────────────────────────

    fn font(&mut self, o: &Obj) -> Result<Option<Rc<Font>>, PdfError> {
        if let Obj::Ref(n) = o {
            if let Some((_, f)) = self.fonts.iter().find(|(k, _)| k == n) {
                return Ok(Some(f.clone()));
            }
        }
        let dict = self.resolve(o)?;
        if !matches!(dict, Obj::Dict(_)) {
            return Ok(None);
        }
        let f = Rc::new(self.load_font(&dict)?);
        if let Obj::Ref(n) = o {
            while !self.fonts.is_empty()
                && (self.fonts.len() >= 64
                    || self.fonts.iter().map(|(_, f)| f.weight()).sum::<usize>() + f.weight()
                        > MAX_FONTS)
            {
                self.fonts.remove(0);
            }
            self.fonts.push((*n, f.clone()));
        }
        self.live.retain(|w| w.strong_count() > 0);
        self.live.push(Rc::downgrade(&f));
        let held = self.live.iter().filter_map(Weak::upgrade);
        if held.map(|f| f.weight()).sum::<usize>() > 2 * MAX_FONTS {
            return Err(PdfError::TooBig);
        }
        Ok(Some(f))
    }

    fn load_font(&mut self, dict: &Obj) -> Result<Font, PdfError> {
        let mut font = Font::default();
        if let Some((_, body)) = self.stream(dict.get(b"ToUnicode"))? {
            font.to_unicode = read_cmap(&body, self.tick)?;
        }
        let enc = self.resolve(dict.get(b"Encoding"))?;
        if dict.get(b"Subtype").name() == b"Type0" {
            font.two_byte = true;
            let name = enc.name();
            font.code_is_utf16 =
                find(name, 0, b"UTF16").is_some() || find(name, 0, b"UCS2").is_some();
            let kids = self.resolve(dict.get(b"DescendantFonts"))?;
            let cid = match kids.arr().first() {
                Some(k) => self.resolve(k)?,
                None => Obj::Null,
            };
            font.default_width = self.resolve(cid.get(b"DW"))?.num().unwrap_or(1000.0);
            let w = self.resolve(cid.get(b"W"))?;
            self.cid_widths(w.arr(), &mut font)?;
            return Ok(font);
        }
        // Simple font: a base encoding, then the differences.
        let base = if enc.name().is_empty() {
            self.resolve(enc.get(b"BaseEncoding"))?
        } else {
            enc.clone()
        };
        let true_type = dict.get(b"Subtype").name() == b"TrueType";
        for (b, c) in (0u8..=255).zip(font.simple.iter_mut()) {
            *c = match base.name() {
                b"MacRomanEncoding" => mac_roman(b),
                b"WinAnsiEncoding" => win_ansi(b),
                _ if true_type => win_ansi(b),
                _ => standard(b),
            };
        }
        if base.name().is_empty() && !true_type {
            // No encoding named: the font program brings its own (TeX fonts).
            let desc = self.resolve(dict.get(b"FontDescriptor"))?;
            if let Some((_, body)) = self.stream(desc.get(b"FontFile"))? {
                type1_encoding(&body, &mut font.simple);
            } else if let Some((_, body)) = self.stream(desc.get(b"FontFile3"))? {
                let _ = cff_encoding(&body, &mut font.simple);
            }
        }
        let diff = self.resolve(enc.get(b"Differences"))?;
        let mut code = 0usize;
        for d in diff.arr() {
            if let Some(n) = d.uint() {
                code = n;
            } else if let Obj::Name(n) = d {
                if let Some(slot) = font.simple.get_mut(code) {
                    *slot = glyph_char(n);
                }
                code = code.saturating_add(1);
            }
        }
        let first = self.resolve(dict.get(b"FirstChar"))?.uint().unwrap_or(0);
        let widths = self.resolve(dict.get(b"Widths"))?;
        // Type 3 fonts measure in their own unit.
        let unit = if dict.get(b"Subtype").name() == b"Type3" {
            let m = self.resolve(dict.get(b"FontMatrix"))?;
            m.arr().first().and_then(Obj::num).unwrap_or(0.001) * 1000.0
        } else {
            1.0
        };
        for (i, slot) in font.widths.iter_mut().enumerate() {
            let given = i.checked_sub(first).and_then(|k| widths.arr().get(k));
            *slot = match given {
                Some(w) => self.resolve(w)?.num().unwrap_or(0.0) * unit,
                None => guess_width(font.simple[i]),
            };
        }
        Ok(font)
    }

    /// `c [w w ..]` and `first last w` groups.
    fn cid_widths(&mut self, w: &[Obj], font: &mut Font) -> Result<(), PdfError> {
        let mut i = 0;
        while let (Some(first), Some(second)) = (w.get(i).and_then(Obj::uint), w.get(i + 1)) {
            let first = small(first);
            if font.cid_widths.len() >= MAX_CMAP {
                break;
            }
            if let (Some(last), Some(width)) = (second.uint(), w.get(i + 2).and_then(Obj::num)) {
                font.add_width(first, small(last), width)?;
                i += 3;
                continue;
            }
            // `resolve` asks `tick`: one long list may be named many times.
            for (k, v) in (0u32..).zip(self.resolve(second)?.arr()) {
                let c = first.saturating_add(k);
                font.add_width(c, c, v.num().unwrap_or(1000.0))?;
            }
            i += 2;
        }
        font.cid_widths.sort_by_key(|e| e.0);
        Ok(())
    }
}

fn append(v: &mut Vec<u8>, more: &[u8]) -> Result<(), PdfError> {
    v.try_reserve(more.len()).map_err(|_| PdfError::NoMemory)?;
    v.extend_from_slice(more);
    Ok(())
}

/// One value, with `12 0 R` read as a reference.
fn whole(lx: &mut Lexer<'_>) -> Obj {
    let Some(first) = lx.next(0) else {
        return Obj::Null;
    };
    if let Some(n) = first.uint() {
        let is_ref = lx.next(0).is_some_and(|o| o.uint().is_some())
            && lx.next(0).is_some_and(|o| o.is_word(b"R"));
        if is_ref {
            return Obj::Ref(small(n));
        }
    }
    first
}

/// A lexer just behind `N G obj` at `off`, if that object is there.
fn object_at(d: &[u8], off: usize, num: Option<u32>) -> Option<Lexer<'_>> {
    if off >= d.len() {
        return None;
    }
    let mut lx = Lexer::new(d, off);
    let n = lx.next(0)?.uint()?;
    lx.next(0)?.uint()?;
    lx.skip_space();
    // `obj` may touch what follows it (`obj<<`, `obj12`).
    if !d[lx.p..].starts_with(b"obj") || num.is_some_and(|want| want as usize != n) {
        return None;
    }
    lx.p += 3;
    Some(lx)
}

/// The next `obj` (not `endobj`) or `trailer` from `p` on.
fn find_any(
    d: &[u8],
    mut p: usize,
    steps: &mut u32,
    tick: &mut dyn FnMut() -> bool,
) -> Result<Option<usize>, PdfError> {
    while p < d.len() {
        *steps = steps.wrapping_add(1);
        if steps.is_multiple_of(65_536) && tick() {
            return Err(PdfError::Cancelled);
        }
        match d[p] {
            b'o' if d[p..].starts_with(b"obj") && p > 0 && is_space(d[p - 1]) => {
                return Ok(Some(p))
            }
            b't' if d[p..].starts_with(b"trailer") => return Ok(Some(p)),
            _ => p += 1,
        }
    }
    Ok(None)
}

/// `N G ` before the `obj` at `at`: the number and where it starts.
fn number_before(d: &[u8], at: usize) -> Option<(usize, usize)> {
    let back = |mut p: usize| {
        while p > 0 && is_space(d[p - 1]) {
            p -= 1;
        }
        let end = p;
        while p > 0 && d[p - 1].is_ascii_digit() && end - p < 10 {
            p -= 1;
        }
        (p, end)
    };
    let (gen, end) = back(at);
    let (num, num_end) = back(gen);
    if gen == end || num == num_end || num_end == gen {
        return None;
    }
    let n = floor(number(&d[num..num_end])?);
    (n < MAX_OBJECTS).then_some((n, num))
}

/// Behind the `EI` of an inline image that starts at `p` (after `BI`).
fn inline_image_end(d: &[u8], p: usize) -> usize {
    let mut at = find(d, p, b"ID").map_or(d.len(), |i| i + 2);
    while let Some(i) = find(d, at, b"EI") {
        let before = i.checked_sub(1).is_some_and(|k| is_space(d[k]));
        let rest = &d[i + 2..];
        // Picture data can hold " EI " by chance: what follows must be text.
        let after = rest.first().is_none_or(|b| is_space(*b))
            && rest
                .iter()
                .take(12)
                .all(|b| is_space(*b) || (0x20..0x7f).contains(b));
        if before && after {
            return i + 2;
        }
        at = i + 2;
    }
    d.len()
}

// ── Stream filters besides DEFLATE ──────────────────────────────────────────

fn predict(data: Vec<u8>, parm: &Obj) -> Vec<u8> {
    let kind = parm.get(b"Predictor").uint().unwrap_or(1);
    if kind < 2 {
        return data;
    }
    let get = |k: &[u8], or: usize| parm.get(k).uint().unwrap_or(or).clamp(1, 1 << 16);
    let bits = get(b"Colors", 1).min(32) * get(b"BitsPerComponent", 8).min(16);
    let bpp = bits.div_ceil(8);
    let row = (bits * get(b"Columns", 1)).div_ceil(8);
    let mut out = data;
    if kind == 2 {
        // TIFF, 8 bits per component; the others only occur in pictures.
        for r in out.chunks_mut(row) {
            for i in bpp..r.len() {
                r[i] = r[i].wrapping_add(r[i - bpp]);
            }
        }
        return out;
    }
    // PNG: each row has its filter in front.  Undone in place.
    let (mut from, mut to) = (0, 0);
    while from < out.len() {
        let filter = out[from];
        from += 1;
        let n = row.min(out.len() - from);
        for i in 0..n {
            let left = if i >= bpp { out[to + i - bpp] } else { 0 };
            let up = if to >= row { out[to + i - row] } else { 0 };
            let corner = if i >= bpp && to >= row {
                out[to + i - row - bpp]
            } else {
                0
            };
            let add = match filter {
                1 => left,
                2 => up,
                3 => u8::midpoint(left, up),
                4 => {
                    let guess = i16::from(left) + i16::from(up) - i16::from(corner);
                    let off = |v: u8| (guess - i16::from(v)).abs();
                    let (pa, pb, pc) = (off(left), off(up), off(corner));
                    if pa <= pb && pa <= pc {
                        left
                    } else if pb <= pc {
                        up
                    } else {
                        corner
                    }
                }
                _ => 0,
            };
            out[to + i] = out[from + i].wrapping_add(add);
        }
        from += n;
        to += n;
    }
    out.truncate(to);
    out
}

fn lzw(d: &[u8], early: bool) -> Result<Vec<u8>, PdfError> {
    let mut out: Vec<u8> = Vec::new();
    // Entry 258 + i = (start, length) of a string already in `out`.
    let mut table: Vec<(u32, u16)> = Vec::new();
    let mut prev: Option<(usize, usize)> = None;
    let (mut acc, mut have, mut width) = (0u32, 0u32, 9u32);
    for &b in d {
        acc = acc << 8 | u32::from(b);
        have += 8;
        if have < width {
            continue;
        }
        have -= width;
        let code = (acc >> have) as usize & ((1 << width) - 1);
        acc &= (1 << have) - 1;
        if code == 257 {
            break;
        }
        if code == 256 {
            table.clear();
            prev = None;
            width = 9;
            continue;
        }
        let at = out.len();
        let len = if code < 256 {
            append(&mut out, &code.to_le_bytes()[..1])?;
            1
        } else {
            let (from, len) = match (table.get(code - 258), prev) {
                (Some(e), _) => (e.0 as usize, usize::from(e.1)),
                // The one code that names the string being made now.
                (None, Some((s, l))) if code - 258 == table.len() => (s, l + 1),
                _ => return Err(PdfError::Damaged),
            };
            if at + len > MAX_STREAM {
                return Err(PdfError::TooBig);
            }
            out.try_reserve(len).map_err(|_| PdfError::NoMemory)?;
            for k in from..from + len {
                let v = out[k];
                out.push(v);
            }
            len
        };
        if let Some((s, l)) = prev {
            // The previous string plus the first byte of this one, which
            // stands right behind it in the output.
            if table.len() < 4096 - 258 {
                table.push((small(s), u16::try_from(l + 1).unwrap_or(u16::MAX)));
            }
        }
        prev = Some((at, len));
        // The entry this code will complete counts for the width.
        let next = 258 + table.len() + usize::from(early);
        width = match next {
            0..=510 => 9,
            511..=1022 => 10,
            1023..=2046 => 11,
            _ => 12,
        };
        if !early {
            width = match next {
                0..=511 => 9,
                512..=1023 => 10,
                1024..=2047 => 11,
                _ => 12,
            };
        }
    }
    Ok(out)
}

fn ascii_hex(d: &[u8]) -> Result<Vec<u8>, PdfError> {
    let mut out = Vec::new();
    out.try_reserve(d.len() / 2 + 1)
        .map_err(|_| PdfError::NoMemory)?;
    let mut high = None;
    for v in d.iter().take_while(|b| **b != b'>').filter_map(|b| hex(*b)) {
        match high.take() {
            None => high = Some(v),
            Some(h) => out.push(h * 16 + v),
        }
    }
    out.extend(high.map(|h| h * 16));
    Ok(out)
}

fn ascii85(d: &[u8]) -> Result<Vec<u8>, PdfError> {
    let mut out = Vec::new();
    let (mut v, mut n) = (0u32, 0usize);
    for &b in d {
        if out.len() > MAX_STREAM {
            return Err(PdfError::TooBig);
        }
        match b {
            b'z' if n == 0 => append(&mut out, &[0; 4])?,
            b'!'..=b'u' => {
                v = v.wrapping_mul(85).wrapping_add(u32::from(b - b'!'));
                n += 1;
                if n == 5 {
                    append(&mut out, &v.to_be_bytes())?;
                    (v, n) = (0, 0);
                }
            }
            b'~' => break,
            _ => {}
        }
    }
    if n > 1 {
        for _ in n..5 {
            v = v.wrapping_mul(85).wrapping_add(84);
        }
        append(&mut out, &v.to_be_bytes()[..n - 1])?;
    }
    Ok(out)
}

fn run_length(d: &[u8]) -> Result<Vec<u8>, PdfError> {
    let mut out = Vec::new();
    let mut p = 0;
    while let Some(&n) = d.get(p) {
        p += 1;
        if n == 128 {
            break;
        }
        if out.len() > MAX_STREAM {
            return Err(PdfError::TooBig);
        }
        if n < 128 {
            let end = (p + usize::from(n) + 1).min(d.len());
            append(&mut out, &d[p..end])?;
            p = end;
        } else if let Some(&b) = d.get(p) {
            append(&mut out, &[b; 128][..257 - usize::from(n)])?;
            p += 1;
        }
    }
    Ok(out)
}

// ── Characters ──────────────────────────────────────────────────────────────

const UNKNOWN: char = '\u{FFFD}';

struct Font {
    two_byte: bool,
    code_is_utf16: bool,
    to_unicode: CMap,
    simple: [char; 256],
    widths: [f64; 256],
    default_width: f64,
    cid_widths: Vec<(u32, u32, f64)>,
}

impl Default for Font {
    fn default() -> Self {
        Self {
            two_byte: false,
            code_is_utf16: false,
            to_unicode: CMap::default(),
            simple: [UNKNOWN; 256],
            widths: [500.0; 256],
            default_width: 1000.0,
            cid_widths: Vec::new(),
        }
    }
}

impl Font {
    /// Bytes of its tables.
    fn weight(&self) -> usize {
        size_of::<Self>()
            + self.cid_widths.capacity() * 16
            + self.to_unicode.ranges.capacity() * 16
            + self.to_unicode.pool.capacity() * 4
    }

    /// Widths past the limit are left out: they only move spaces.
    fn add_width(&mut self, first: u32, last: u32, width: f64) -> Result<(), PdfError> {
        if self.cid_widths.len() < MAX_CMAP {
            self.cid_widths
                .try_reserve(1)
                .map_err(|_| PdfError::NoMemory)?;
            self.cid_widths.push((first, last, width));
        }
        Ok(())
    }

    fn width(&self, code: u32) -> f64 {
        if !self.two_byte {
            return self.widths[code as usize & 0xff];
        }
        let i = self.cid_widths.partition_point(|e| e.0 <= code);
        i.checked_sub(1)
            .map(|i| self.cid_widths[i])
            .filter(|e| code <= e.1)
            .map_or(self.default_width, |e| e.2)
    }

    /// Append the characters of `code`; false when the font names none.
    fn push(&self, code: u32, out: &mut String) -> bool {
        if self.to_unicode.push(code, out) {
            return true;
        }
        let c = if !self.two_byte {
            self.simple[code as usize & 0xff]
        } else if self.code_is_utf16 {
            char::from_u32(code)
                .filter(|c| !matches!(c, '\u{E000}'..='\u{F8FF}'))
                .unwrap_or(UNKNOWN)
        } else {
            UNKNOWN
        };
        push_clean(out, c);
        c != UNKNOWN
    }
}

/// A `/ToUnicode` table: ranges of codes, each with the text of its first
/// code; the last character counts up along the range.
#[derive(Default)]
struct CMap {
    ranges: Vec<(u32, u32, u32, u8)>,
    pool: Vec<char>,
}

impl CMap {
    fn add(&mut self, lo: u32, hi: u32, dst: &[u8]) -> Result<(), PdfError> {
        if self.ranges.len() >= MAX_CMAP
            || self.pool.len() >= 2 * MAX_CMAP
            || dst.is_empty()
            || hi < lo
        {
            return Ok(());
        }
        self.pool.try_reserve(16).map_err(|_| PdfError::NoMemory)?;
        self.ranges.try_reserve(1).map_err(|_| PdfError::NoMemory)?;
        let at = self.pool.len();
        if let [b] = dst {
            self.pool.push(char::from(*b));
        } else {
            self.pool.extend(utf16(dst).take(16));
        }
        let n = (self.pool.len() - at).to_le_bytes()[0];
        self.ranges.push((lo, hi, small(at), n));
        Ok(())
    }

    fn push(&self, code: u32, out: &mut String) -> bool {
        let i = self.ranges.partition_point(|r| r.0 <= code);
        let Some(&(lo, hi, at, n)) = i.checked_sub(1).map(|i| &self.ranges[i]) else {
            return false;
        };
        let text = &self.pool[at as usize..at as usize + usize::from(n)];
        let (true, Some((last, head))) = (code <= hi, text.split_last()) else {
            return false;
        };
        let last = char::from_u32((*last as u32).saturating_add(code - lo)).unwrap_or(UNKNOWN);
        // Private codes mean something only inside the font (two are bullets).
        let private = matches!(last, '\u{E000}'..='\u{F8FF}');
        if last == UNKNOWN || last == '\0' || (private && !matches!(last, '\u{F0B7}' | '\u{F0A7}'))
        {
            return false;
        }
        for c in head {
            push_clean(out, *c);
        }
        push_clean(out, last);
        true
    }
}

fn read_cmap(body: &[u8], tick: &mut dyn FnMut() -> bool) -> Result<CMap, PdfError> {
    let code = |s: &[u8]| s.iter().take(4).fold(0u32, |a, b| a << 8 | u32::from(*b));
    let mut map = CMap::default();
    let mut lx = Lexer::new(body, 0);
    // 0 = outside, 2 = bfchar pairs, 3 = bfrange triples
    let mut group = 0;
    let mut args: Vec<Obj> = Vec::new();
    let mut steps = 0u32;
    while lx.p < body.len() {
        steps += 1;
        if steps.is_multiple_of(4096) && tick() {
            return Err(PdfError::Cancelled);
        }
        lx.items = 0;
        match lx.next(0) {
            Some(Obj::Word(w)) => {
                group = match w.as_slice() {
                    b"beginbfchar" => 2,
                    b"beginbfrange" => 3,
                    _ => 0,
                };
                args.clear();
            }
            Some(o) if group > 0 => {
                args.push(o);
                if args.len() < group {
                    continue;
                }
                match args.as_slice() {
                    [Obj::Str(a), Obj::Str(d)] => map.add(code(a), code(a), d)?,
                    [Obj::Str(a), Obj::Str(b), Obj::Str(d)] => map.add(code(a), code(b), d)?,
                    [Obj::Str(a), Obj::Str(_), Obj::Arr(list)] => {
                        for (i, d) in (0u32..).zip(list) {
                            if let Obj::Str(d) = d {
                                let c = code(a).saturating_add(i);
                                map.add(c, c, d)?;
                            }
                        }
                    }
                    _ => {}
                }
                args.clear();
            }
            Some(_) => {}
            None => lx.p += 1,
        }
    }
    map.ranges.sort_by_key(|r| r.0);
    Ok(map)
}

fn utf16(b: &[u8]) -> impl Iterator<Item = char> + '_ {
    char::decode_utf16(b.chunks_exact(2).map(|p| u16::from_be_bytes([p[0], p[1]])))
        .map(|r| r.unwrap_or(UNKNOWN))
}

fn push_utf16(out: &mut String, b: &[u8]) {
    for c in utf16(b).take(400) {
        push_clean(out, c);
    }
}

/// One character as it may stand in the output: no control characters (the
/// text goes to a terminal), no direction overrides, ligatures spelled out so
/// a search finds the word.
fn push_clean(out: &mut String, c: char) {
    match c {
        '\u{FB00}' => out.push_str("ff"),
        '\u{FB01}' => out.push_str("fi"),
        '\u{FB02}' => out.push_str("fl"),
        '\u{FB03}' => out.push_str("ffi"),
        '\u{FB04}' => out.push_str("ffl"),
        '\u{FB05}' | '\u{FB06}' => out.push_str("st"),
        '\u{F0B7}' | '\u{F0A7}' => out.push('\u{2022}'),
        '\u{A0}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{3000}' | '\t' | '\n' | '\r' => {
            out.push(' ');
        }
        '\u{AD}' => out.push('-'),
        '\u{200B}'..='\u{200F}'
        | '\u{2028}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}'
        | '\u{FEFF}' => {}
        c if c.is_control() => {}
        c => out.push(c),
    }
}

/// Windows code page 1252.
fn win_ansi(b: u8) -> char {
    const HIGH: [char; 32] = [
        '€', '•', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '•', 'Ž', '•', '•', '‘',
        '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '•', 'ž', 'Ÿ',
    ];
    match b {
        0..=31 => UNKNOWN,
        127 => '•',
        128..=159 => HIGH[usize::from(b) - 128],
        _ => char::from(b),
    }
}

fn mac_roman(b: u8) -> char {
    const HIGH: &str = "ÄÅÇÉÑÖÜáàâäãåçéèêëíìîïñóòôöõúùûü†°¢£§•¶ß®©™´¨≠ÆØ∞±≤≥¥µ∂∑∏π∫ªºΩæø¿¡¬√ƒ≈∆«»…\u{A0}ÀÃÕŒœ–—“”‘’÷◊ÿŸ⁄€‹›\u{FB01}\u{FB02}‡·‚„‰ÂÊÁËÈÍÎÏÌÓÔ\u{F8FF}ÒÚÛÙıˆ˜¯˘˙˚¸˝˛ˇ";
    match b {
        0..=127 => win_ansi(b),
        _ => HIGH.chars().nth(usize::from(b) - 128).unwrap_or(UNKNOWN),
    }
}

/// Adobe's standard encoding (Type 1 fonts that name none).
fn standard(b: u8) -> char {
    match b {
        b'\'' => '’',
        b'`' => '‘',
        32..=126 => char::from(b),
        161..=255 => {
            const HIGH: &str = "¡¢£⁄¥ƒ§¤'“«‹›\u{FB01}\u{FB02}\0–†‡·\0¶•‚„”»…‰\0¿\0`´ˆ˜¯˘˙¨\0˚¸\0˝˛ˇ—\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0Æ\0ª\0\0\0\0ŁØŒº\0\0\0\0\0æ\0\0\0ı\0\0łøœß\0\0\0\0";
            match HIGH.chars().nth(usize::from(b) - 161) {
                None | Some('\0') => UNKNOWN,
                Some(c) => c,
            }
        }
        _ => UNKNOWN,
    }
}

/// The character of a glyph name (Adobe Glyph List names that occur in text).
fn glyph_char(name: &[u8]) -> char {
    let Ok(name) = core::str::from_utf8(name) else {
        return UNKNOWN;
    };
    // `a.sc`, `one.tab`: a form of the letter in front.
    let name = match name.split_once('.') {
        Some((n, _)) if !n.is_empty() => n,
        _ => name,
    };
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return c;
    }
    let code = |h: &str| {
        u32::from_str_radix(h, 16)
            .ok()
            .and_then(char::from_u32)
            .unwrap_or(UNKNOWN)
    };
    if let Some(h) = name.strip_prefix("uni") {
        if let Some(h) = h.get(..4) {
            return code(h);
        }
    }
    if let Some(h) = name.strip_prefix('u') {
        if (4..=6).contains(&h.len()) && h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return code(h);
        }
    }
    for (n, c) in GLYPHS {
        if *n == name {
            return *c;
        }
    }
    // A letter and its accent: `eacute`, `Scaron`.
    let mut it = name.chars();
    let (Some(letter), accent) = (it.next(), it.as_str()) else {
        return UNKNOWN;
    };
    ACCENTS
        .iter()
        .find(|(n, _)| *n == accent)
        .and_then(|(_, pairs)| {
            let mut p = pairs.chars();
            while let (Some(l), Some(c)) = (p.next(), p.next()) {
                if l == letter {
                    return Some(c);
                }
            }
            None
        })
        .unwrap_or(UNKNOWN)
}

/// The `dup <code> /<glyph> put` lines of a Type 1 font program.
fn type1_encoding(d: &[u8], simple: &mut [char; 256]) {
    let clear = find(d, 0, b"eexec").unwrap_or(d.len()).min(256 * 1024);
    let Some(at) = find(&d[..clear], 0, b"/Encoding") else {
        return;
    };
    let mut lx = Lexer::new(&d[..clear], at + 9);
    let (mut code, mut dup) = (None, false);
    while lx.p < clear {
        lx.items = 0;
        match lx.next(0) {
            Some(Obj::Word(w)) if w == b"StandardEncoding" || w == b"def" => return,
            Some(Obj::Word(w)) => {
                // The table is filled with `.notdef` first.
                if w == b"dup" && !dup {
                    dup = true;
                    simple.fill(UNKNOWN);
                }
            }
            Some(Obj::Num(n)) => code = Some(floor(n)),
            Some(Obj::Name(n)) if dup => {
                if let Some(slot) = code.take().and_then(|c| simple.get_mut(c)) {
                    *slot = glyph_char(&n);
                }
            }
            Some(_) => {}
            None => lx.p += 1,
        }
    }
}

fn be(d: &[u8], at: usize, n: usize) -> Option<usize> {
    let b = d.get(at..at.checked_add(n)?)?;
    Some(b.iter().fold(0, |a, v| a << 8 | usize::from(*v)))
}

/// Entry `want` of the CFF INDEX at `at`, and where the INDEX ends.
fn cff_index(d: &[u8], at: usize, want: usize) -> Option<(&[u8], usize)> {
    let count = be(d, at, 2)?;
    if count == 0 {
        return Some((&[], at + 2));
    }
    let size = be(d, at + 2, 1).filter(|s| (1..=4).contains(s))?;
    let base = at + 2 + (count + 1) * size;
    let offset = |i: usize| be(d, at + 3 + i * size, size).map(|o| o + base);
    let end = offset(count)?;
    let item = if want < count {
        d.get(offset(want)?..offset(want + 1)?)?
    } else {
        &[]
    };
    Some((item, end))
}

/// The built-in encoding of a compact (CFF) font.  `None` = left as it is.
fn cff_encoding(d: &[u8], simple: &mut [char; 256]) -> Option<()> {
    let (_, tops) = cff_index(d, be(d, 2, 1)?, 0)?;
    let (top, strings) = cff_index(d, tops, 0)?;
    // Top DICT: numbers, then the operator they belong to.
    let (mut charset, mut encoding, mut last) = (0usize, 0usize, 0usize);
    let mut p = 0;
    while let Some(&b) = top.get(p) {
        p += 1;
        match b {
            28 => {
                last = be(top, p, 2)?;
                p += 2;
            }
            29 => {
                last = be(top, p, 4)?;
                p += 4;
            }
            // A real number: pairs of digits up to a nibble of 15.
            30 => {
                while top.get(p).is_some_and(|v| v & 15 != 15) {
                    p += 1;
                }
                p += 1;
            }
            32..=246 => last = usize::from(b).saturating_sub(139),
            247..=250 => {
                last = (usize::from(b) - 247) * 256 + be(top, p, 1)? + 108;
                p += 1;
            }
            12 | 251..=254 => p += 1,
            15 => charset = last,
            16 => encoding = last,
            _ => {}
        }
    }
    if encoding < 2 {
        return None;
    }
    let sid_of = |glyph: usize| -> Option<usize> {
        if charset < 3 {
            return Some(glyph);
        }
        let format = be(d, charset, 1)?;
        if format == 0 {
            return be(d, charset + 1 + (glyph - 1) * 2, 2);
        }
        let n = if format == 1 { 1 } else { 2 };
        let (mut at, mut g) = (charset + 1, 1);
        loop {
            let (first, left) = (be(d, at, 2)?, be(d, at + 2, n)?);
            if glyph <= g + left {
                return Some(first + glyph - g);
            }
            g += left + 1;
            at += 2 + n;
        }
    };
    let char_of = |glyph: usize| {
        let sid = sid_of(glyph)?;
        Some(match sid.checked_sub(391) {
            Some(own) => glyph_char(cff_index(d, strings, own)?.0),
            None => cff_standard(sid),
        })
    };
    simple.fill(UNKNOWN);
    let count = be(d, encoding + 1, 1)?;
    let mut glyph = 1;
    for i in 0..count {
        let (first, left) = if matches!(be(d, encoding, 1)?, 0 | 0x80) {
            (be(d, encoding + 2 + i, 1)?, 0)
        } else {
            let at = encoding + 2 + i * 2;
            (be(d, at, 1)?, be(d, at + 1, 1)?)
        };
        for code in first..=first + left {
            if glyph > 256 {
                return Some(());
            }
            if let Some(slot) = simple.get_mut(code) {
                *slot = char_of(glyph).unwrap_or(UNKNOWN);
            }
            glyph += 1;
        }
    }
    Some(())
}

/// The standard strings of CFF that are characters.
fn cff_standard(sid: usize) -> char {
    const MORE: &str =
        "¹¬µ™Ð½±Þ¼÷¦°þ¾²®−ð×³©ÁÂÄÀÅÃÇÉÊËÈÍÎÏÌÑÓÔÖÒÕŠÚÛÜÙÝŸŽáâäàåãçéêëèíîïìñóôöòõšúûüùýÿž";
    match sid {
        1..=95 => standard(sid.to_le_bytes()[0] + 31),
        96..=149 => (161..=251)
            .map(standard)
            .filter(|c| *c != UNKNOWN)
            .nth(sid - 96)
            .unwrap_or(UNKNOWN),
        150..=228 => MORE.chars().nth(sid - 150).unwrap_or(UNKNOWN),
        _ => UNKNOWN,
    }
}

const ACCENTS: &[(&str, &str)] = &[
    ("acute", "AÁEÉIÍOÓUÚYÝaáeéiíoóuúyýCĆcćNŃnńSŚsśZŹzźLĹlĺRŔrŕ"),
    ("grave", "AÀEÈIÌOÒUÙaàeèiìoòuù"),
    ("circumflex", "AÂEÊIÎOÔUÛaâeêiîoôuûWŴwŵYŶyŷ"),
    ("dieresis", "AÄEËIÏOÖUÜYŸaäeëiïoöuüyÿ"),
    ("tilde", "AÃNÑOÕaãnñoõ"),
    ("ring", "AÅaåUŮuů"),
    ("cedilla", "CÇcçSŞsşTŢtţ"),
    ("caron", "CČcčDĎdďEĚeěNŇnňRŘrřSŠsšTŤtťZŽzžLĽlľ"),
    ("ogonek", "AĄaąEĘeęIĮiįUŲuų"),
    ("breve", "AĂaăGĞgğ"),
    ("macron", "AĀaāEĒeēIĪiīUŪuūOŌoō"),
    ("dotaccent", "ZŻzżIİEĖeė"),
    ("hungarumlaut", "OŐoőUŰuű"),
    ("slash", "OØoøLŁlł"),
];

const GLYPHS: &[(&str, char)] = &[
    ("space", ' '),
    ("nbspace", ' '),
    ("exclam", '!'),
    ("quotedbl", '"'),
    ("numbersign", '#'),
    ("dollar", '$'),
    ("percent", '%'),
    ("ampersand", '&'),
    ("quotesingle", '\''),
    ("parenleft", '('),
    ("parenright", ')'),
    ("asterisk", '*'),
    ("plus", '+'),
    ("comma", ','),
    ("hyphen", '-'),
    ("sfthyphen", '-'),
    ("minus", '−'),
    ("period", '.'),
    ("slash", '/'),
    ("zero", '0'),
    ("one", '1'),
    ("two", '2'),
    ("three", '3'),
    ("four", '4'),
    ("five", '5'),
    ("six", '6'),
    ("seven", '7'),
    ("eight", '8'),
    ("nine", '9'),
    ("colon", ':'),
    ("semicolon", ';'),
    ("less", '<'),
    ("equal", '='),
    ("greater", '>'),
    ("question", '?'),
    ("at", '@'),
    ("bracketleft", '['),
    ("backslash", '\\'),
    ("bracketright", ']'),
    ("asciicircum", '^'),
    ("underscore", '_'),
    ("grave", '`'),
    ("braceleft", '{'),
    ("bar", '|'),
    ("braceright", '}'),
    ("asciitilde", '~'),
    ("quoteleft", '‘'),
    ("quoteright", '’'),
    ("quotedblleft", '“'),
    ("quotedblright", '”'),
    ("quotesinglbase", '‚'),
    ("quotedblbase", '„'),
    ("guillemotleft", '«'),
    ("guillemotright", '»'),
    ("guilsinglleft", '‹'),
    ("guilsinglright", '›'),
    ("endash", '–'),
    ("emdash", '—'),
    ("bullet", '•'),
    ("periodcentered", '·'),
    ("middot", '·'),
    ("ellipsis", '…'),
    ("dagger", '†'),
    ("daggerdbl", '‡'),
    ("section", '§'),
    ("paragraph", '¶'),
    ("copyright", '©'),
    ("registered", '®'),
    ("trademark", '™'),
    ("degree", '°'),
    ("plusminus", '±'),
    ("multiply", '×'),
    ("divide", '÷'),
    ("fraction", '⁄'),
    ("onehalf", '½'),
    ("onequarter", '¼'),
    ("threequarters", '¾'),
    ("onesuperior", '¹'),
    ("twosuperior", '²'),
    ("threesuperior", '³'),
    ("ordfeminine", 'ª'),
    ("ordmasculine", 'º'),
    ("cent", '¢'),
    ("sterling", '£'),
    ("yen", '¥'),
    ("Euro", '€'),
    ("currency", '¤'),
    ("florin", 'ƒ'),
    ("brokenbar", '¦'),
    ("logicalnot", '¬'),
    ("exclamdown", '¡'),
    ("questiondown", '¿'),
    ("perthousand", '‰'),
    ("germandbls", 'ß'),
    ("AE", 'Æ'),
    ("ae", 'æ'),
    ("OE", 'Œ'),
    ("oe", 'œ'),
    ("Eth", 'Ð'),
    ("eth", 'ð'),
    ("Thorn", 'Þ'),
    ("thorn", 'þ'),
    ("Dcroat", 'Đ'),
    ("dcroat", 'đ'),
    ("dotlessi", 'ı'),
    ("ff", '\u{FB00}'),
    ("fi", '\u{FB01}'),
    ("fl", '\u{FB02}'),
    ("ffi", '\u{FB03}'),
    ("ffl", '\u{FB04}'),
    ("mu", 'µ'),
    ("Alpha", 'Α'),
    ("Beta", 'Β'),
    ("Gamma", 'Γ'),
    ("Delta", 'Δ'),
    ("Theta", 'Θ'),
    ("Lambda", 'Λ'),
    ("Pi", 'Π'),
    ("Sigma", 'Σ'),
    ("Phi", 'Φ'),
    ("Psi", 'Ψ'),
    ("Omega", 'Ω'),
    ("alpha", 'α'),
    ("beta", 'β'),
    ("gamma", 'γ'),
    ("delta", 'δ'),
    ("epsilon", 'ε'),
    ("epsilon1", 'ϵ'),
    ("zeta", 'ζ'),
    ("eta", 'η'),
    ("theta", 'θ'),
    ("iota", 'ι'),
    ("kappa", 'κ'),
    ("lambda", 'λ'),
    ("nu", 'ν'),
    ("xi", 'ξ'),
    ("pi", 'π'),
    ("rho", 'ρ'),
    ("sigma", 'σ'),
    ("tau", 'τ'),
    ("phi", 'φ'),
    ("phi1", 'ϕ'),
    ("chi", 'χ'),
    ("psi", 'ψ'),
    ("omega", 'ω'),
    ("lessequal", '≤'),
    ("greaterequal", '≥'),
    ("notequal", '≠'),
    ("approxequal", '≈'),
    ("equivalence", '≡'),
    ("infinity", '∞'),
    ("element", '∈'),
    ("summation", '∑'),
    ("product", '∏'),
    ("integral", '∫'),
    ("radical", '√'),
    ("partialdiff", '∂'),
    ("arrowleft", '←'),
    ("arrowup", '↑'),
    ("arrowright", '→'),
    ("arrowdown", '↓'),
    ("arrowboth", '↔'),
];

/// Width of a character in a font that gives none (the 14 standard fonts):
/// near enough to tell a gap between words from one between letters.
fn guess_width(c: char) -> f64 {
    match c {
        'i' | 'j' | 'l' | 'I' | '|' | '\'' | '.' | ',' | ':' | ';' | '!' | ' ' | 'f' | 't' => 278.0,
        'm' | 'M' | 'W' | '@' | '%' | '—' => 860.0,
        'A'..='Z' | 'w' => 690.0,
        _ => 545.0,
    }
}

// ── Drawing: where each piece of text lands ─────────────────────────────────

/// `[a b 0; c d 0; e f 1]`
#[derive(Clone, Copy)]
struct Mat([f64; 6]);

impl Mat {
    const ONE: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    fn shift(x: f64, y: f64) -> Self {
        Self([1.0, 0.0, 0.0, 1.0, x, y])
    }

    /// This matrix first, then `o`.
    fn then(&self, o: &Self) -> Self {
        let (m, n) = (&self.0, &o.0);
        Self([
            m[0] * n[0] + m[1] * n[2],
            m[0] * n[1] + m[1] * n[3],
            m[2] * n[0] + m[3] * n[2],
            m[2] * n[1] + m[3] * n[3],
            m[4] * n[0] + m[5] * n[2] + n[4],
            m[4] * n[1] + m[5] * n[3] + n[5],
        ])
    }
}

#[derive(Clone)]
struct State {
    ctm: Mat,
    font: Option<Rc<Font>>,
    size: f64,
    char_gap: f64,
    word_gap: f64,
    stretch: f64,
    leading: f64,
    rise: f64,
    /// Not painted (`Tr` 3 and 7), as the words behind a scan.
    unseen: bool,
    pen: Pen,
}

impl Default for State {
    fn default() -> Self {
        Self {
            ctm: Mat::ONE,
            font: None,
            size: 0.0,
            char_gap: 0.0,
            word_gap: 0.0,
            stretch: 1.0,
            leading: 0.0,
            rise: 0.0,
            unseen: false,
            pen: Pen::default(),
        }
    }
}

/// A piece of text on one baseline.  `x` runs along the writing direction and
/// `y` across it (larger = higher), so turned text is handled like any other.
struct Frag {
    dir: u8,
    x: f64,
    end: f64,
    y: f64,
    size: f64,
    text: (usize, usize),
}

#[derive(Default)]
struct Run {
    ops: u32,
    forms: u32,
    images: u32,
    unmapped: u32,
    cut: bool,
    pool: String,
    frags: Vec<Frag>,
    /// Shapes and pictures too: only for tables and figures.
    art: Option<Art>,
}

/// Gap, in parts of the font size, that separates two words.
const WORD_GAP: f64 = 0.17;

impl Run {
    fn op(&mut self, pdf: &mut Pdf<'_>) -> Result<(), PdfError> {
        self.ops += 1;
        if self.ops > MAX_OPS {
            return Err(PdfError::TooBig);
        }
        if self.ops.is_multiple_of(512) {
            pdf.stop()?;
        }
        Ok(())
    }

    /// `Tj` (a string) or `TJ` (strings and shifts).
    fn show(
        &mut self,
        o: &Obj,
        st: &State,
        tm: &mut Mat,
        tick: &mut dyn FnMut() -> bool,
    ) -> Result<(), PdfError> {
        let Some(font) = st.font.clone() else {
            return Ok(());
        };
        let parts = match o {
            Obj::Arr(a) => a.as_slice(),
            o => core::slice::from_ref(o),
        };
        let mut open: Option<Frag> = None;
        for p in parts {
            match p {
                Obj::Num(n) => {
                    let move_by = -n / 1000.0 * st.size * st.stretch;
                    *tm = Mat::shift(move_by, 0.0).then(tm);
                }
                Obj::Str(s) => {
                    if font.two_byte {
                        for c in s.chunks_exact(2) {
                            let code = u32::from(c[0]) << 8 | u32::from(c[1]);
                            self.glyph(code, &font, st, tm, &mut open, tick)?;
                        }
                    } else {
                        for b in s {
                            self.glyph(u32::from(*b), &font, st, tm, &mut open, tick)?;
                        }
                    }
                }
                _ => {}
            }
        }
        self.close(open);
        Ok(())
    }

    fn glyph(
        &mut self,
        code: u32,
        font: &Font,
        st: &State,
        tm: &mut Mat,
        open: &mut Option<Frag>,
        tick: &mut dyn FnMut() -> bool,
    ) -> Result<(), PdfError> {
        if self.pool.len() >= MAX_PAGE_TEXT || self.frags.len() >= MAX_FRAGS {
            self.cut = true;
            return Ok(());
        }
        let m = Mat::shift(0.0, st.rise).then(tm).then(&st.ctm);
        // Where one unit along the text, one unit up and the origin go.
        let [ax, ay, ux, uy, ox, oy] = m.0;
        // Quarter turns only; a slant keeps the direction it is nearest to.
        let (dir, x, y) = if ax.abs() >= ay.abs() {
            if ax >= 0.0 {
                (0, ox, oy)
            } else {
                (2, -ox, -oy)
            }
        } else if ay >= 0.0 {
            (1, oy, -ox)
        } else {
            (3, -oy, ox)
        };
        let along = ax.abs().max(ay.abs());
        let size = st.size.abs() * ux.abs().max(uy.abs());
        let glyph_w = font.width(code) / 1000.0 * st.size;
        let end = x + glyph_w.abs() * along * st.stretch.abs();
        if !(x.is_finite() && y.is_finite() && end.is_finite() && size.is_finite()) {
            return Ok(());
        }

        // Go on with the open piece, or start another one.  A table needs its
        // pieces apart, and not what the page hides.
        let table = self.art.is_some();
        let reach = if table { 0.55 } else { 1.5 };
        let hidden = table && !st.pen.shows(ox, oy + 0.1 * size);
        let fits = open.as_ref().is_some_and(|o| {
            o.dir == dir && (o.y - y).abs() < 0.1 * size && (x - o.end).abs() < reach * size
        });
        if !fits {
            let done = open.take();
            self.close(done);
        }
        let piece = open.get_or_insert(Frag {
            dir,
            x,
            end: x,
            y,
            size,
            text: (self.pool.len(), 0),
        });
        let started = self.pool.len() > piece.text.0;
        if started && x - piece.end > WORD_GAP * size && !self.pool.ends_with(' ') {
            self.pool.push(' ');
        }
        let before = self.pool.len();
        if hidden {
            // Only the place of the next letter counts.
        } else if !font.push(code, &mut self.pool) {
            self.unmapped = self.unmapped.saturating_add(1);
        }
        if let Some(art) = self.art.as_mut().filter(|a| a.draws() && !st.unseen) {
            // The cell of a letter: a quarter below the line, the rest above.
            let new = &self.pool[before..];
            let each = glyph_w * st.stretch / f64::from(small(new.chars().count().max(1)));
            for (k, c) in (0u32..).zip(new.chars()) {
                let x = f64::from(k) * each;
                let cell = Mat([each, 0.0, 0.0, st.size, x, -0.25 * st.size]);
                art.letter(c, &cell.then(&m), &st.pen, tick)?;
            }
        }
        // Space around words is no part of them.
        let blank = self.pool[before..].trim().is_empty();
        if !(table && blank) {
            piece.end = end.max(piece.end);
        } else if piece.end <= piece.x {
            // Nothing seen yet: the piece begins with the next letter.
            self.pool.truncate(piece.text.0);
            *open = None;
        }

        let is_word_space = !font.two_byte && code == 32;
        let extra = st.char_gap + if is_word_space { st.word_gap } else { 0.0 };
        *tm = Mat::shift((glyph_w + extra) * st.stretch, 0.0).then(tm);
        Ok(())
    }

    fn close(&mut self, piece: Option<Frag>) {
        let Some(mut p) = piece else { return };
        p.text.1 = self.pool.len();
        if p.text.0 == p.text.1 {
            return;
        }
        // Bold is sometimes made by drawing the words twice, a hair apart.
        let twice = self.frags.iter().rev().take(4).any(|q| {
            q.dir == p.dir
                && (q.x - p.x).abs() < 0.1 * p.size
                && (q.y - p.y).abs() < 0.1 * p.size
                && self.pool[q.text.0..q.text.1] == self.pool[p.text.0..p.text.1]
        });
        if twice {
            self.pool.truncate(p.text.0);
        } else {
            self.frags.push(p);
        }
    }

    fn finish(mut self, mode: Mode) -> Result<PageText, PdfError> {
        let text = match mode {
            Mode::Reading => self.reading()?,
            Mode::Layout => {
                let (text, cut) = self.layout()?;
                self.cut |= cut;
                text
            }
        };
        Ok(PageText {
            chars: text.chars().filter(|c| !c.is_whitespace()).count(),
            text,
            images: self.images,
            unmapped: self.unmapped,
            cut: self.cut,
        })
    }

    fn reading(&self) -> Result<String, PdfError> {
        let mut out = String::new();
        // A piece adds at most two line ends to its text.
        room(&mut out, self.pool.len() + 2 * self.frags.len() + 1)?;
        let mut last: Option<&Frag> = None;
        for f in &self.frags {
            let t = &self.pool[f.text.0..f.text.1];
            let same = last.is_some_and(|l| {
                let size = l.size.max(f.size);
                l.dir == f.dir
                    && (l.y - f.y).abs() < 0.45 * size
                    && f.x > l.end - 0.6 * size
                    && f.x < l.end + 12.0 * size
            });
            if t.trim().is_empty() && !same {
                // Blank pieces stand all over a page made by a word processor.
                continue;
            }
            if let Some(l) = last {
                if same {
                    let gap = f.x - l.end > WORD_GAP * l.size.min(f.size);
                    if gap && !out.ends_with(' ') && !t.starts_with(' ') {
                        out.push(' ');
                    }
                } else {
                    trim_line(&mut out);
                    out.push('\n');
                    let down = l.y - f.y;
                    if l.dir != f.dir || down > 2.2 * l.size.max(f.size) || down < 0.0 {
                        out.push('\n');
                    }
                }
            }
            out.push_str(if out.ends_with(' ') || out.ends_with('\n') {
                t.trim_start()
            } else {
                t
            });
            last = Some(f);
        }
        trim_line(&mut out);
        if !out.is_empty() {
            out.push('\n');
        }
        Ok(out)
    }

    /// The text, and whether it was cut: blanks can make it far longer than
    /// what the page draws.
    fn layout(&self) -> Result<(String, bool), PdfError> {
        let mut order: Vec<&Frag> = Vec::new();
        order
            .try_reserve_exact(self.frags.len())
            .map_err(|_| PdfError::NoMemory)?;
        order.extend(&self.frags);
        order.sort_by(|a, b| a.dir.cmp(&b.dir).then(b.y.total_cmp(&a.y)));
        let mut out = String::new();
        let mut i = 0;
        let mut above: Option<(u8, f64)> = None;
        // Once per direction: per line it is quadratic (0.5 s on a hostile page).
        let grids = [0, 1, 2, 3].map(|d| self.grid(&order, d));
        while i < order.len() {
            if out.len() >= MAX_PAGE_TEXT {
                return Ok((out, true));
            }
            let dir = order[i].dir;
            // One column is the mean width of a character in this direction.
            if above.is_none_or(|(d, _)| d != dir) && i > 0 {
                out.push('\n');
                above = None;
            }
            let (left, cell) = grids[usize::from(dir)];
            let mut n = i + 1;
            while n < order.len()
                && order[n].dir == dir
                && order[i].y - order[n].y < 0.4 * order[i].size.min(order[n].size)
            {
                n += 1;
            }
            let line = &mut order[i..n];
            line.sort_by(|a, b| a.x.total_cmp(&b.x));
            let blank = |f: &Frag| self.pool[f.text.0..f.text.1].trim().is_empty();
            if line.iter().all(|f| blank(f)) {
                i = n;
                continue;
            }
            if above.is_some_and(|(_, y)| y - line[0].y > 2.2 * line[0].size) {
                out.push('\n');
            }
            // Blanks up to column 400, then two at most before each piece.
            let words: usize = line.iter().map(|f| f.text.1 - f.text.0).sum();
            room(&mut out, words + 2 * line.len() + 404)?;
            let mut col = 0usize;
            let mut end = f64::MIN;
            // The file drew a space here, however narrow the gap.
            let mut space = false;
            for f in line.iter() {
                let raw = &self.pool[f.text.0..f.text.1];
                let t = raw.trim();
                if t.is_empty() {
                    space = true;
                    continue;
                }
                space |= raw.starts_with(' ');
                let gap = f.x - end;
                if col == 0 || gap > 1.2 * f.size {
                    let want = floor((f.x - left) / cell).min(400);
                    let pad = want.saturating_sub(col).max(if col == 0 { 0 } else { 2 });
                    out.extend(core::iter::repeat_n(' ', pad));
                    col += pad;
                } else if space || gap > WORD_GAP * f.size {
                    out.push(' ');
                    col += 1;
                }
                out.push_str(t);
                col += t.chars().count();
                end = end.max(f.end);
                space = raw.ends_with(' ');
            }
            out.push('\n');
            above = Some((dir, line[0].y));
            i = n;
        }
        Ok((out, false))
    }

    /// Left edge and width of one character cell for text in direction `dir`.
    fn grid(&self, all: &[&Frag], dir: u8) -> (f64, f64) {
        let (mut left, mut width, mut chars) = (f64::MAX, 0.0, 0u32);
        for f in all.iter().filter(|f| f.dir == dir) {
            if self.pool[f.text.0..f.text.1].trim().is_empty() {
                continue;
            }
            left = left.min(f.x);
            width += f.end - f.x;
            chars += small(self.pool[f.text.0..f.text.1].chars().count());
        }
        let cell = width / f64::from(chars.max(1));
        (left, if cell > 0.1 { cell } else { 5.0 })
    }
}

fn room(out: &mut String, more: usize) -> Result<(), PdfError> {
    out.try_reserve(more).map_err(|_| PdfError::NoMemory)
}

fn trim_line(out: &mut String) {
    out.truncate(out.trim_end_matches(' ').len());
}
