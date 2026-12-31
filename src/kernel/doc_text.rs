//! Text, tables and pictures of HTML, Word (`.docx`) and `PowerPoint` (`.pptx`)
//! files (2026-12-29), pure leaf: no I/O, no clock.  Sibling of `pdf_text.rs`.
//!
//! An HTML page and a Word file are one part; a presentation has one part for
//! each slide.  (A Word file holds no pages: they are made when it is drawn.)
//!
//! What it does NOT read, and says so: the old binary `.doc` / `.ppt` and
//! password-protected files (refused by name), charts, diagrams and embedded
//! objects (counted in `Part::objects`), words inside pictures.  Scripts and
//! styles are never run or looked at; nothing a file links to is loaded.
//! Headers, footers and comments of a Word file are left out, and so is text
//! a tracked change deleted.
//!
//! The file is untrusted.  Names and sizes in it are claims: every offset is
//! checked, every buffer has a limit and `try_reserve`, tables inside tables
//! go [`MAX_DEPTH`] deep, nothing recurses, and `tick` (true = stop) is asked
//! throughout.  No control character reaches the output: it goes to a
//! terminal.  Entities a document declares itself are not expanded.
//! Host tests `tests/doc_text_tests.rs`, fuzz target `doc_text`.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;

use super::inflate::InflateError;

#[path = "doc_html.rs"]
mod html;
#[path = "doc_markup.rs"]
mod markup;
#[path = "doc_office.rs"]
mod office;
#[path = "doc_zip.rs"]
mod zip;

/// Text of one part.
const MAX_TEXT: usize = 4 * 1024 * 1024;
/// Cells of all tables of one part, the empty ones included.
const MAX_CELLS: usize = 100_000;
/// Tables inside tables; one further in is read as plain text.
const MAX_DEPTH: usize = 4;
const MAX_SPAN: usize = 1000;
const MAX_TITLE: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocError {
    Unknown,
    /// `.doc`, `.ppt`, or an encrypted new file: all in the same container.
    OldFormat,
    Pdf,
    /// A character set this reader has no table for.
    Charset,
    Damaged,
    NoSuchPart,
    TooBig,
    NoMemory,
    Cancelled,
}

impl DocError {
    pub fn text(self) -> &'static str {
        match self {
            Self::Unknown => "not an HTML, Word (.docx) or PowerPoint (.pptx) file",
            Self::OldFormat => {
                "an old .doc/.ppt file or one with a password: save it as .docx or .pptx, without a password"
            }
            Self::Pdf => "this is a PDF file: use pdf",
            Self::Charset => "the character set of this page is not supported: save it as UTF-8",
            Self::Damaged => "the file is damaged",
            Self::NoSuchPart => "no such part",
            Self::TooBig => "too large or too complex for this reader",
            Self::NoMemory => "not enough free memory",
            Self::Cancelled => "cancelled",
        }
    }
}

impl From<InflateError> for DocError {
    fn from(e: InflateError) -> Self {
        match e {
            InflateError::Corrupt => Self::Damaged,
            InflateError::TooBig => Self::TooBig,
            InflateError::NoMemory => Self::NoMemory,
            InflateError::Cancelled => Self::Cancelled,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Html,
    Word,
    Slides,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Word => "docx",
            Self::Slides => "pptx",
        }
    }
}

#[derive(Debug, Default)]
pub struct Table {
    pub caption: String,
    /// Every row has the same number of cells.  A cell over several rows or
    /// columns stands in its first one, the others are empty.
    pub rows: Vec<Vec<String>>,
}

#[derive(Debug, Default)]
pub struct Part {
    /// The title of a slide; empty for the other kinds.
    pub title: String,
    pub text: String,
    pub tables: Vec<Table>,
    /// Pictures shown in it.
    pub images: u32,
    /// Charts, diagrams and embedded objects: their words are not read.
    pub objects: u32,
    /// Symbols without a known character, shown as U+FFFD.
    pub unmapped: u32,
    /// The part holds more than this reader takes, or a piece is damaged.
    pub cut: bool,
    /// A slide the presentation does not show.
    pub hidden: bool,
}

/// A picture file inside the document.
pub struct Image {
    /// The ending of its name: `png`, `jpeg`, `emf`, ...
    pub kind: &'static str,
    pub size: usize,
    entry: usize,
}

enum Body<'a> {
    Html(Cow<'a, str>),
    Office(zip::Zip<'a>, Vec<String>),
}

pub struct Doc<'a> {
    kind: Kind,
    title: Option<String>,
    body: Body<'a>,
    tick: &'a mut dyn FnMut() -> bool,
}

/// For the page renderer (`html_page.rs`), which reads the same markup.
#[allow(unused_imports)] // not in every crate that mounts this file
pub use markup::{attr, decode, plain, short, Token, Tokens};

/// Does this begin like an HTML page?
#[must_use]
pub fn is_page(data: &[u8]) -> bool {
    html::is_html(&data[..data.len().min(4096)])
}

/// What a download must begin like.
#[must_use]
pub fn looks_like(data: &[u8]) -> bool {
    data.starts_with(b"PK\x03\x04") || html::is_html(&data[..data.len().min(4096)])
}

impl<'a> Doc<'a> {
    pub fn open(data: &'a [u8], tick: &'a mut dyn FnMut() -> bool) -> Result<Self, DocError> {
        if data.starts_with(&[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]) {
            return Err(DocError::OldFormat);
        }
        if data.starts_with(b"%PDF-") {
            return Err(DocError::Pdf);
        }
        if data.starts_with(b"PK\x03\x04") {
            let zip = zip::Zip::open(data)?;
            let (kind, title, parts) = office::open(&zip, tick)?;
            return Ok(Self {
                kind,
                title,
                body: Body::Office(zip, parts),
                tick,
            });
        }
        if !html::is_html(&data[..data.len().min(4096)]) {
            return Err(DocError::Unknown);
        }
        let page = markup::decode(data)?;
        let title = html::title(&page, tick)?;
        Ok(Self {
            kind: Kind::Html,
            title,
            body: Body::Html(page),
            tick,
        })
    }

    #[must_use]
    pub fn kind(&self) -> Kind {
        self.kind
    }

    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Slides, or 1.
    #[must_use]
    pub fn part_count(&self) -> usize {
        match &self.body {
            Body::Html(_) => 1,
            Body::Office(_, parts) => parts.len(),
        }
    }

    /// For loops of the caller: true = stop.
    pub fn stopped(&mut self) -> bool {
        (self.tick)()
    }

    /// Part `index`, from 0.
    pub fn part(&mut self, index: usize) -> Result<Part, DocError> {
        match &self.body {
            Body::Html(page) if index == 0 => html::part(page, self.tick),
            Body::Html(_) => Err(DocError::NoSuchPart),
            Body::Office(zip, parts) => {
                let name = parts.get(index).ok_or(DocError::NoSuchPart)?;
                office::part(zip, self.kind, name, self.tick)
            }
        }
    }

    /// Picture files in a Word or `PowerPoint` file.  An HTML page only links
    /// to its pictures.
    pub fn images(&self) -> Result<Vec<Image>, DocError> {
        match &self.body {
            Body::Html(_) => Ok(Vec::new()),
            Body::Office(zip, _) => office::images(zip, self.kind),
        }
    }

    /// The bytes of one, as they are in the file.
    pub fn image(&mut self, image: &Image) -> Result<Vec<u8>, DocError> {
        match &self.body {
            Body::Html(_) => Err(DocError::NoSuchPart),
            Body::Office(zip, _) => zip.read_at(image.entry, self.tick),
        }
    }
}

// ── Output ──────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Space {
    /// Runs of white space are one space (HTML).
    Fold,
    /// Every space and line end counts.
    Keep,
}

/// Text under way: the part itself, or one table cell.
#[derive(Default)]
struct Flow {
    text: String,
    /// Line ends due before the next character.
    lines: u8,
    space: bool,
    /// Goes in front of the next text (a list mark).
    prefix: String,
}

impl Flow {
    fn due(&mut self) {
        if !self.text.is_empty() {
            if self.lines > 0 {
                let end = self.text.trim_end_matches(' ').len();
                self.text.truncate(end);
                for _ in 0..self.lines {
                    self.text.push('\n');
                }
            } else if self.space {
                self.text.push(' ');
            }
        }
        self.lines = 0;
        self.space = false;
        self.text.push_str(&self.prefix);
        self.prefix.clear();
    }
}

struct Open {
    table: Table,
    /// Rows still covered from above, by column.
    down: Vec<usize>,
    row: bool,
    /// Columns and rows of the open cell.
    cell: Option<(usize, usize)>,
    /// It only places things on the page.
    layout: bool,
}

struct Out {
    part: Part,
    /// The first is the part; one more for every open cell or caption.
    flows: Vec<Flow>,
    open: Vec<Open>,
    in_caption: bool,
    /// Tables too deep to be told apart.
    deep: usize,
    text_left: usize,
    cells_left: usize,
}

fn add(s: &mut String, more: &str) -> Result<(), DocError> {
    s.try_reserve(more.len()).map_err(|_| DocError::NoMemory)?;
    s.push_str(more);
    Ok(())
}

/// The first words of `s`, for a title.
fn one_line(s: &str) -> Result<String, DocError> {
    let mut out = String::new();
    for w in s.split_whitespace() {
        if out.len() + w.len() > MAX_TITLE {
            break;
        }
        if !out.is_empty() {
            add(&mut out, " ")?;
        }
        add(&mut out, w)?;
    }
    Ok(out)
}

fn push<T>(v: &mut Vec<T>, item: T) -> Result<(), DocError> {
    v.try_reserve(1).map_err(|_| DocError::NoMemory)?;
    v.push(item);
    Ok(())
}

impl Out {
    fn new() -> Self {
        Self {
            part: Part::default(),
            flows: alloc::vec![Flow::default()],
            open: Vec::new(),
            in_caption: false,
            deep: 0,
            text_left: MAX_TEXT,
            cells_left: MAX_CELLS,
        }
    }

    fn put(&mut self, s: &str, mode: Space) -> Result<(), DocError> {
        let Some(f) = self.flows.last_mut() else {
            return Ok(());
        };
        // A tab becomes two spaces.
        let tabs = s.bytes().filter(|b| *b == b'\t').count();
        let need = (s.len() + tabs).min(self.text_left) + f.prefix.len() + 8;
        f.text.try_reserve(need).map_err(|_| DocError::NoMemory)?;
        for c in s.chars() {
            match c {
                '\n' if mode == Space::Keep => {
                    f.lines = (f.lines + 1).min(3);
                    continue;
                }
                ' ' | '\n' | '\t' | '\r' | '\x0c' if mode == Space::Fold => {
                    f.space = true;
                    continue;
                }
                // A soft hyphen shows only where a line is broken.
                '\u{ad}' => continue,
                '\t' => {}
                c if c.is_control() => continue,
                _ => {}
            }
            let size = if c == '\t' { 2 } else { c.len_utf8() };
            let cost = size + f.prefix.len() + 3;
            if self.text_left < cost {
                self.part.cut = true;
                return Ok(());
            }
            if f.lines > 0 || f.space || !f.prefix.is_empty() {
                self.text_left -= cost;
                f.text
                    .try_reserve(cost + (s.len() + tabs).min(self.text_left))
                    .map_err(|_| DocError::NoMemory)?;
                f.due();
            } else {
                self.text_left -= size;
            }
            self.part.unmapped += u32::from(c == '\u{fffd}');
            match c {
                '\t' => f.text.push_str("  "),
                '\u{a0}' => f.text.push(' '),
                c => f.text.push(c),
            }
        }
        Ok(())
    }

    /// The next text starts `lines` line ends further on (2 = a blank line).
    fn line(&mut self, lines: u8) {
        let nested = self.flows.len() > 1;
        if let Some(f) = self.flows.last_mut() {
            f.lines = f.lines.max(if nested { 1 } else { lines });
            f.space = false;
        }
    }

    fn prefix(&mut self, s: &str) {
        if let Some(f) = self.flows.last_mut() {
            f.prefix.clear();
            f.prefix.push_str(s);
        }
    }

    fn table(&mut self) -> Result<(), DocError> {
        if self.open.len() >= MAX_DEPTH {
            self.deep += 1;
            return Ok(());
        }
        self.line(2);
        push(
            &mut self.open,
            Open {
                table: Table::default(),
                down: Vec::new(),
                row: false,
                cell: None,
                layout: false,
            },
        )
    }

    /// The table that rows and cells belong to; `None`: treat them as lines.
    fn top(&mut self) -> Option<&mut Open> {
        if self.deep > 0 {
            None
        } else {
            self.open.last_mut()
        }
    }

    fn row(&mut self) -> Result<(), DocError> {
        self.row_end()?;
        // A row costs memory without any cell.
        if self.top().is_some() && self.charge() {
            if let Some(t) = self.top() {
                push(&mut t.table.rows, Vec::new())?;
                t.row = true;
            }
        }
        Ok(())
    }

    /// True while there is room for one more cell.
    fn charge(&mut self) -> bool {
        if self.cells_left == 0 {
            self.part.cut = true;
            return false;
        }
        self.cells_left -= 1;
        true
    }

    fn cell(&mut self, columns: usize, rows: usize) -> Result<(), DocError> {
        self.cell_end()?;
        if self.top().is_none() {
            self.line(1);
            return Ok(());
        }
        if self.top().is_some_and(|t| !t.row) {
            self.row()?;
        }
        self.covered()?;
        // Without room the cell's text still goes into the page.
        if self.charge() {
            if let Some(t) = self.top() {
                t.cell = Some((columns.clamp(1, MAX_SPAN), rows.clamp(1, MAX_SPAN)));
                push(&mut self.flows, Flow::default())?;
            }
        } else {
            self.line(1);
        }
        Ok(())
    }

    /// Empty cells where one from a row above reaches down.
    fn covered(&mut self) -> Result<(), DocError> {
        while let Some(t) = self.top() {
            let Some(row) = t.table.rows.last_mut() else {
                break;
            };
            let Some(n) = t.down.get_mut(row.len()).filter(|n| **n > 0) else {
                break;
            };
            *n -= 1;
            push(row, String::new())?;
            if !self.charge() {
                break;
            }
        }
        Ok(())
    }

    /// The open cell is `columns` wide (Word says so inside the cell).
    fn widen(&mut self, columns: usize) {
        if let Some(c) = self.top().and_then(|t| t.cell.as_mut()) {
            c.0 = columns.clamp(1, MAX_SPAN);
        }
    }

    /// `n` empty cells.
    fn blank(&mut self, n: usize) -> Result<(), DocError> {
        for _ in 0..n.min(MAX_SPAN) {
            if !self.charge() {
                break;
            }
            if let Some(row) = self.top().and_then(|t| t.table.rows.last_mut()) {
                push(row, String::new())?;
            }
        }
        Ok(())
    }

    fn cell_end(&mut self) -> Result<(), DocError> {
        self.caption_end()?;
        let Some((columns, rows)) = self.top().and_then(|t| t.cell.take()) else {
            return Ok(());
        };
        let text = self.flows.pop().unwrap_or_default().text;
        if let Some(t) = self.top() {
            if let Some(row) = t.table.rows.last_mut() {
                let at = row.len();
                push(row, text)?;
                if rows > 1 {
                    if t.down.len() < at + columns {
                        let more = at + columns - t.down.len();
                        t.down.try_reserve(more).map_err(|_| DocError::NoMemory)?;
                        t.down.resize(at + columns, 0);
                    }
                    t.down[at..at + columns].fill(rows - 1);
                }
            }
        }
        self.blank(columns - 1)
    }

    fn row_end(&mut self) -> Result<(), DocError> {
        self.cell_end()?;
        self.covered()?;
        if let Some(t) = self.top() {
            t.row = false;
        }
        self.line(1);
        Ok(())
    }

    fn caption(&mut self) -> Result<(), DocError> {
        self.cell_end()?;
        if self.top().is_some() {
            push(&mut self.flows, Flow::default())?;
            self.in_caption = true;
        }
        Ok(())
    }

    fn caption_end(&mut self) -> Result<(), DocError> {
        if core::mem::take(&mut self.in_caption) {
            let text = self.flows.pop().unwrap_or_default().text;
            self.raw(&text)?;
            self.line(1);
            if let Some(t) = self.open.last_mut() {
                t.table.caption = one_line(&text)?;
            }
        }
        Ok(())
    }

    /// Text that went through [`Self::put`] before.
    fn raw(&mut self, s: &str) -> Result<(), DocError> {
        let Some(f) = self.flows.last_mut().filter(|_| !s.is_empty()) else {
            return Ok(());
        };
        let need = s.len() + f.prefix.len() + 4;
        f.text.try_reserve(need).map_err(|_| DocError::NoMemory)?;
        f.due();
        f.text.push_str(s);
        Ok(())
    }

    fn table_end(&mut self) -> Result<(), DocError> {
        if self.deep > 0 {
            self.deep -= 1;
            self.line(1);
            return Ok(());
        }
        self.row_end()?;
        let Some(Open {
            mut table, layout, ..
        }) = self.open.pop()
        else {
            return Ok(());
        };
        for row in &table.rows {
            self.line(1);
            // Cells of several lines are paragraphs, not columns of a line.
            let lines = row.iter().any(|c| c.contains('\n'));
            let filled = row.iter().filter(|c| !c.is_empty()).count();
            // A lone first cell is a heading over the row.
            let lone = filled == 1 && !row[0].is_empty();
            for (i, c) in row.iter().enumerate() {
                if filled == 0 || ((lines || lone) && c.is_empty()) {
                    continue;
                }
                if i > 0 && !lines && !lone {
                    self.raw(" | ")?;
                }
                self.raw(c)?;
                if lines {
                    self.line(1);
                }
            }
        }
        self.line(2);
        table.rows.retain(|r| r.iter().any(|c| !c.is_empty()));
        // The last columns may be empty all the way down.
        let used = |r: &Vec<String>| r.iter().rposition(|c| !c.is_empty()).map_or(0, |i| i + 1);
        let wide = table.rows.iter().map(used).max().unwrap_or(0);
        if layout || wide < 2 {
            return Ok(());
        }
        let mut keep = 0;
        for r in &mut table.rows {
            r.truncate(wide);
            let more = wide - r.len();
            if more > self.cells_left {
                self.part.cut = true;
                break;
            }
            self.cells_left -= more;
            r.try_reserve(more).map_err(|_| DocError::NoMemory)?;
            r.resize(wide, String::new());
            keep += 1;
        }
        table.rows.truncate(keep);
        if keep > 0 {
            push(&mut self.part.tables, table)?;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Part, DocError> {
        self.deep = 0;
        while !self.open.is_empty() {
            self.table_end()?;
        }
        let mut text = core::mem::take(&mut self.flows[0].text);
        text.truncate(text.trim_end().len());
        if !text.is_empty() {
            add(&mut text, "\n")?;
        }
        self.part.text = text;
        Ok(self.part)
    }
}
