//! Word and `PowerPoint` files (Office Open XML): child of `doc_text.rs`
//! (2026-12-29).  Elements are known by their local names: the prefixes are
//! the writer's choice, and Word and `PowerPoint` use the same names for
//! paragraphs, runs and tables.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::markup::{self, local, relation, value, Token, Tokens};
use super::zip::Zip;
use super::{one_line, push, DocError, Image, Kind, Out, Part, Space, MAX_TITLE};

const MAX_SLIDES: usize = 2_000;
const MAX_RELATIONS: usize = 5_000;
const MAX_PATH: usize = 1024;

const PICTURES: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "svg", "webp", "emf", "wmf",
];

type Tick<'t> = &'t mut dyn FnMut() -> bool;

struct Relation {
    id: String,
    kind: String,
    target: String,
}

/// What the file `name` points to; nothing when it has no such list.
fn relations(zip: &Zip<'_>, name: &str, tick: Tick<'_>) -> Result<Vec<Relation>, DocError> {
    let (dir, file) = name.rsplit_once('/').unwrap_or(("", name));
    let slash = if dir.is_empty() { "" } else { "/" };
    let list = format!("{dir}{slash}_rels/{file}.rels");
    let mut out = Vec::new();
    let Some(data) = zip.read(&list, tick)? else {
        return Ok(out);
    };
    let xml = markup::decode_xml(&data)?;
    let mut tokens = Tokens::new(&xml, true);
    while let Some(t) = tokens.next(tick)? {
        let Token::Open(name, a, _) = t else { continue };
        if local(name) != "Relationship" || value(a, "TargetMode") == Some("External") {
            continue;
        }
        if out.len() >= MAX_RELATIONS {
            return Err(DocError::TooBig);
        }
        let get = |key| markup::short(value(a, key).unwrap_or(""), MAX_PATH);
        let to = get("Target");
        push(
            &mut out,
            Relation {
                id: get("Id"),
                kind: get("Type"),
                target: resolve(dir, &to),
            },
        )?;
    }
    Ok(out)
}

/// `ppt/slides` + `../notes/n1.xml` -> `ppt/notes/n1.xml`.
fn resolve(dir: &str, target: &str) -> String {
    let base = if target.starts_with('/') { "" } else { dir };
    let mut path: Vec<&str> = Vec::new();
    for s in base.split('/').chain(target.split('/')) {
        match s {
            "" | "." => {}
            ".." => {
                path.pop();
            }
            s => path.push(s),
        }
    }
    path.join("/")
}

fn of_kind<'r>(list: &'r [Relation], kind: &str) -> Option<&'r str> {
    let same = |r: &&Relation| r.kind.rsplit('/').next() == Some(kind);
    list.iter().find(same).map(|r| r.target.as_str())
}

/// Kind, title, and the files the parts are in.
pub fn open(
    zip: &Zip<'_>,
    tick: Tick<'_>,
) -> Result<(Kind, Option<String>, Vec<String>), DocError> {
    let top = relations(zip, "", tick)?;
    let main = of_kind(&top, "officeDocument").ok_or(DocError::Unknown)?;
    let data = zip.read(main, tick)?.ok_or(DocError::Damaged)?;
    let xml = markup::decode_xml(&data)?;
    let mut tokens = Tokens::new(&xml, true);
    let root = loop {
        match tokens.next(tick)? {
            Some(Token::Open(name, ..)) => break local(name),
            Some(_) => {}
            None => return Err(DocError::Damaged),
        }
    };
    let mut parts = Vec::new();
    let kind = match root {
        "document" => {
            parts.push(String::from(main));
            Kind::Word
        }
        "presentation" => {
            let list = relations(zip, main, tick)?;
            while let Some(t) = tokens.next(tick)? {
                let Token::Open(name, a, _) = t else { continue };
                if local(name) != "sldId" {
                    continue;
                }
                if parts.len() >= MAX_SLIDES {
                    return Err(DocError::TooBig);
                }
                let id = relation(a, "id").ok_or(DocError::Damaged)?;
                let to = list.iter().find(|r| r.id == id);
                push(&mut parts, to.ok_or(DocError::Damaged)?.target.clone())?;
            }
            Kind::Slides
        }
        _ => return Err(DocError::Unknown),
    };
    let title = match of_kind(&top, "core-properties") {
        // Broken properties do not cost the document.
        Some(name) => match zip.read(name, tick) {
            Ok(Some(d)) => core_title(&d, tick)?,
            Ok(None) | Err(DocError::Damaged | DocError::TooBig) => None,
            Err(e) => return Err(e),
        },
        None => None,
    };
    Ok((kind, title, parts))
}

fn core_title(data: &[u8], tick: Tick<'_>) -> Result<Option<String>, DocError> {
    let xml = markup::decode_xml(data)?;
    let mut tokens = Tokens::new(&xml, true);
    while let Some(t) = tokens.next(tick)? {
        if matches!(t, Token::Open(n, _, false) if local(n) == "title") {
            if let Some(Token::Text(s, _)) = tokens.next(tick)? {
                return Ok(Some(markup::short(s, MAX_TITLE)).filter(|t| !t.is_empty()));
            }
            break;
        }
    }
    Ok(None)
}

pub fn images(zip: &Zip<'_>, kind: Kind) -> Result<Vec<Image>, DocError> {
    let dir: &[u8] = if kind == Kind::Word {
        b"word/media/"
    } else {
        b"ppt/media/"
    };
    let mut out = Vec::new();
    for (entry, e) in zip.entries.iter().enumerate() {
        let inside = e.name.get(..dir.len());
        if !inside.is_some_and(|d| d.eq_ignore_ascii_case(dir)) {
            continue;
        }
        let end = e.name.rsplit(|b| *b == b'.').next().unwrap_or(&[]);
        let known = |k: &&&str| k.as_bytes().eq_ignore_ascii_case(end);
        if let Some(kind) = PICTURES.iter().find(known) {
            let size = e.size;
            push(&mut out, Image { kind, size, entry })?;
        }
    }
    Ok(out)
}

pub fn part(zip: &Zip<'_>, kind: Kind, name: &str, tick: Tick<'_>) -> Result<Part, DocError> {
    let mut out = Out::new();
    let data = zip.read(name, tick)?.ok_or(DocError::Damaged)?;
    Body::new(kind, false).read(&mut out, &data, tick)?;
    drop(data);
    let more: &[&str] = if kind == Kind::Slides {
        &["notesSlide"]
    } else {
        &["footnotes", "endnotes"]
    };
    let list = match relations(zip, name, tick) {
        Err(DocError::Damaged | DocError::TooBig) => {
            out.part.cut = true;
            Vec::new()
        }
        other => other?,
    };
    for what in more {
        let Some(name) = of_kind(&list, what) else {
            continue;
        };
        // Notes that cannot be read do not cost the text.
        match zip.read(name, tick) {
            Ok(Some(d)) => notes(&mut out, kind, &d, tick)?,
            Ok(None) | Err(DocError::Damaged | DocError::TooBig) => out.part.cut = true,
            Err(e) => return Err(e),
        }
    }
    out.finish()
}

fn notes(out: &mut Out, kind: Kind, data: &[u8], tick: Tick<'_>) -> Result<(), DocError> {
    // Whatever the body left open ends here.
    out.deep = 0;
    while !out.open.is_empty() {
        out.table_end()?;
    }
    out.prefix("");
    out.line(2);
    if kind == Kind::Slides {
        // Printed only when notes follow.
        out.prefix("Notes: ");
    }
    Body::new(kind, true).read(out, data, tick)?;
    out.prefix("");
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Run {
    Outside,
    Shown,
    /// Hidden text.
    Hidden,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Plain,
    Picture,
    /// Slide number, date, footer: not what the slide says.
    Furniture,
}

/// Where the reader is in the body of a document or slide.
struct Body {
    kind: Kind,
    /// Foot notes, or the notes of a slide.
    notes: bool,
    run: Run,
    text: bool,
    shape: Shape,
    /// The shape is the title, and where it starts in the text.
    title: Option<usize>,
    level: usize,
}

fn on(attrs: &str) -> bool {
    !matches!(value(attrs, "val"), Some("0" | "false" | "off" | "none"))
}

fn count(attrs: &str, name: &str) -> usize {
    value(attrs, name).and_then(|v| v.parse().ok()).unwrap_or(0)
}

impl Body {
    fn new(kind: Kind, notes: bool) -> Self {
        Self {
            kind,
            notes,
            run: Run::Outside,
            text: false,
            shape: Shape::Plain,
            title: None,
            level: 0,
        }
    }

    fn slides(&self) -> bool {
        self.kind == Kind::Slides
    }

    fn read(&mut self, out: &mut Out, data: &[u8], tick: Tick<'_>) -> Result<(), DocError> {
        let xml = markup::decode_xml(data)?;
        let mut tokens = Tokens::new(&xml, true);
        // An element left out, and how many of its name are open inside it.
        let mut skip: Option<(&str, usize)> = None;
        while let Some(t) = tokens.next(tick)? {
            match t {
                Token::Open(name, attrs, closed) => {
                    let n = local(name);
                    if let Some((s, depth)) = &mut skip {
                        *depth += usize::from(*s == n && !closed);
                    } else if self.left_out(n, attrs) {
                        if !closed {
                            skip = Some((n, 1));
                        }
                    } else {
                        self.open(out, n, attrs)?;
                        if closed {
                            self.close(out, n)?;
                        }
                    }
                }
                Token::Close(name) => {
                    let n = local(name);
                    if let Some((s, depth)) = &mut skip {
                        *depth -= usize::from(*s == n);
                        if *depth == 0 {
                            skip = None;
                        }
                    } else {
                        self.close(out, n)?;
                    }
                }
                Token::Text(s, entities) => {
                    if skip.is_none()
                        && self.text
                        && self.run != Run::Hidden
                        && self.shape != Shape::Furniture
                    {
                        // A line end in the XML is a space, not a new line.
                        for (i, line) in s.split(['\n', '\r']).enumerate() {
                            if i > 0 {
                                out.put(" ", Space::Keep)?;
                            }
                            markup::put(out, line, entities, Space::Keep)?;
                        }
                    }
                }
            }
            if out.part.cut && out.text_left < 64 {
                break;
            }
        }
        Ok(())
    }

    fn left_out(&self, n: &str, attrs: &str) -> bool {
        match n {
            // The same content again, for older programs.
            "Fallback" => true,
            // Tracked changes: text moved away, and the formats of before.
            "moveFrom" | "rt" => !self.slides(),
            "footnote" | "endnote" => value(attrs, "type").is_some_and(|t| t != "normal"),
            _ => n.ends_with("PrChange"),
        }
    }

    fn open(&mut self, out: &mut Out, n: &str, attrs: &str) -> Result<(), DocError> {
        match n {
            "p" => {
                out.line(1);
                self.level = 0;
                if !self.notes {
                    out.prefix("");
                }
            }
            "r" => self.run = Run::Shown,
            "vanish" if self.run != Run::Outside && on(attrs) => self.run = Run::Hidden,
            "t" => self.text = true,
            // The same name sets tab stops outside a run.
            "tab" if self.run == Run::Shown => out.put("\t", Space::Keep)?,
            "br" if self.run == Run::Shown || self.slides() => out.put("\n", Space::Keep)?,
            "cr" if self.run == Run::Shown => out.put("\n", Space::Keep)?,
            "noBreakHyphen" if self.run == Run::Shown => out.put("-", Space::Keep)?,
            // A character of a symbol font: which one, only the font knows.
            "sym" if self.run == Run::Shown => out.put("\u{fffd}", Space::Keep)?,
            "ilvl" => self.level = count(attrs, "val").min(8),
            "numId" if on(attrs) => {
                let indent = 2 * self.level;
                out.prefix(&format!("{:indent$}- ", ""));
            }
            "pPr" if self.slides() && !self.notes => {
                let indent = 2 * count(attrs, "lvl").min(8);
                out.prefix(&format!("{:indent$}", ""));
            }
            "tbl" => out.table()?,
            "tr" => out.row()?,
            "tc" => out.cell(1, 1)?,
            // PowerPoint writes the covered cells, Word leaves them out.
            "gridSpan" => out.widen(count(attrs, "val")),
            "gridBefore" => out.blank(count(attrs, "val"))?,
            "footnoteReference" | "footnote" => note_mark(out, "", n, attrs)?,
            "endnoteReference" | "endnote" => note_mark(out, "e", n, attrs)?,
            "blip" | "imagedata" => out.part.images += 1,
            "pic" => self.shape = Shape::Picture,
            "docPr" => describe(out, attrs)?,
            "cNvPr" if self.slides() && self.shape == Shape::Picture => describe(out, attrs)?,
            "chart" | "relIds" | "oleObj" | "OLEObject" => out.part.objects += 1,
            "sld" => out.part.hidden = matches!(value(attrs, "show"), Some("0" | "false")),
            "sp" => {
                out.line(1);
                (self.shape, self.title) = (Shape::Plain, None);
            }
            "ph" => match value(attrs, "type").unwrap_or("") {
                "title" | "ctrTitle" if !self.notes => {
                    let end = |t: &String| t.trim_end_matches(' ').len();
                    self.title = out.flows.first().map(|f| end(&f.text));
                }
                "sldNum" | "dt" | "ftr" | "hdr" => self.shape = Shape::Furniture,
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }

    fn close(&mut self, out: &mut Out, n: &str) -> Result<(), DocError> {
        match n {
            "p" => out.line(1),
            "r" => self.run = Run::Outside,
            "t" => self.text = false,
            "tbl" => out.table_end()?,
            "tr" => out.row_end()?,
            "tc" => out.cell_end()?,
            "pic" => self.shape = Shape::Plain,
            "sp" => {
                if let Some(from) = self.title.take() {
                    let text = out.flows.first().and_then(|f| f.text.get(from..));
                    if out.part.title.is_empty() {
                        out.part.title = one_line(text.unwrap_or(""))?;
                    }
                }
                self.shape = Shape::Plain;
                out.line(1);
            }
            _ => {}
        }
        Ok(())
    }
}

/// `[3]` where a note is named and in front of the note itself.
fn note_mark(out: &mut Out, letter: &str, n: &str, attrs: &str) -> Result<(), DocError> {
    let id = count(attrs, "id");
    if n.ends_with("Reference") {
        out.put(&format!("[{letter}{id}]"), Space::Keep)
    } else {
        out.line(1);
        out.prefix(&format!("[{letter}{id}] "));
        Ok(())
    }
}

/// The words a writer gave a picture for people who cannot see it.
fn describe(out: &mut Out, attrs: &str) -> Result<(), DocError> {
    let words = markup::short(value(attrs, "descr").unwrap_or(""), MAX_TITLE);
    if words.is_empty() {
        return Ok(());
    }
    out.put(&format!("[picture: {words}]"), Space::Keep)
}
