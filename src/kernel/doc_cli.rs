//! `doc` console verb (2026-12-29): text, tables and pictures of HTML, Word
//! and `PowerPoint` files.
//!
//!   doc info     <file>                         kind, title, slides
//!   doc text     <file> [slide|a-b]             print the text
//!   doc tables   <file> [slides] [to <out.csv>] print the tables, or save them
//!   doc pictures <file> [to <folder>]           list the pictures, or save them
//!   doc find     <file> <words>                the lines that hold them
//!   doc save     <file> <out.txt> [slides]
//!   doc index    <file> [slides]                into the `rag` store
//!   doc fetch    <https://..> <out>             download a file
//!
//! The line, the paths, the download and the write rules are those of `pdf`
//! (`pdf_cli.rs`); the reading is the pure leaf `doc_text.rs`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::drivers::uart::Uart;
use crate::kernel::doc_text::{Doc, DocError, Kind, Part};
use crate::kernel::pdf_cli::{
    found, indexed, label, write, Family, Finder, Request, Verb, MAX_SAVE,
};
use crate::kernel::{fs, pdf_text, rag};

/// What the text does not hold.
fn remarks(at: &str, p: &Part, uart: &mut Uart) {
    if p.objects > 0 {
        uart.write_line(&format!(
            "doc: {at}{} chart(s), diagram(s) or embedded object(s): not read",
            p.objects
        ));
    }
    if p.unmapped > 0 {
        uart.write_line(&format!(
            "doc: {at}{} symbol(s) without a known character, shown as \u{FFFD}",
            p.unmapped
        ));
    }
    if p.cut {
        uart.write_line(&format!(
            "doc: {at}not all of it was read (too large, or a piece is damaged)"
        ));
    }
}

fn about(doc: &Doc<'_>, uart: &mut Uart) {
    uart.write_line(&format!("kind: {}", doc.kind().name()));
    if let Some(t) = doc.title() {
        uart.write_line(&format!("title: {t}"));
    }
    if doc.kind() == Kind::Slides {
        uart.write_line(&format!("slides: {}", doc.part_count()));
    }
}

fn info(at: &str, p: &Part, uart: &mut Uart) {
    uart.write_line(&format!(
        "{at}{} characters, {} table(s), {} picture(s){}{}",
        p.text.chars().count(),
        p.tables.len(),
        p.images,
        if p.title.is_empty() { "" } else { ". " },
        p.title
    ));
}

fn is_fatal(e: DocError) -> bool {
    matches!(e, DocError::Cancelled | DocError::NoMemory)
}

/// What went into the store.
fn slide_count(slides: bool, n: usize) -> String {
    if slides {
        format!("{n} slide(s)")
    } else {
        String::from("the file")
    }
}

pub fn work(
    req: &Request<'_>,
    path: &str,
    out: Option<&str>,
    data: &[u8],
    tick: &mut dyn FnMut() -> bool,
    uart: &mut Uart,
) -> Result<(), &'static str> {
    let mut doc = Doc::open(data, tick).map_err(DocError::text)?;
    let slides = doc.kind() == Kind::Slides;
    if req.verb == Verb::Figures {
        return pictures(&mut doc, out, uart);
    }
    let count = doc.part_count();
    if req.pages != (1, usize::MAX) && !slides {
        return Err("only a presentation has parts to choose (slides)");
    }
    if req.verb == Verb::Info {
        about(&doc, uart);
    }
    if req.pages.0 > count {
        uart.write_line(&format!("doc: the file has {count} slide(s)"));
        return Err("no such slide");
    }
    let mut finder = Finder::new(req.words);
    let mut saved = String::new();
    let before = rag::chunk_count();
    let (mut done, mut failed, mut tables) = (0usize, 0usize, 0usize);
    for n in req.pages.0..=req.pages.1.min(count) {
        let slide = |s: String| if slides { s } else { String::new() };
        let at = slide(format!("slide {n}: "));
        let part = match doc.part(n - 1) {
            Ok(p) => p,
            // One slide that cannot be read does not cost the others.
            Err(e) if slides && !is_fatal(e) => {
                failed += 1;
                uart.write_line(&format!("doc: {at}{}", e.text()));
                continue;
            }
            Err(e) => return Err(e.text()),
        };
        done += 1;
        let hidden = if part.hidden { " (hidden)" } else { "" };
        let head = slide(format!("--- slide {n} of {count}{hidden} ---\n"));
        match req.verb {
            Verb::Info => info(&at, &part, uart),
            Verb::Text => {
                for line in head.lines().chain(part.text.lines()) {
                    if doc.stopped() {
                        return Err(DocError::Cancelled.text());
                    }
                    uart.write_line(line);
                }
            }
            Verb::Save => {
                if saved.len() + part.text.len() > MAX_SAVE {
                    return Err(DocError::TooBig.text());
                }
                saved
                    .try_reserve(part.text.len() + head.len())
                    .map_err(|_| DocError::NoMemory.text())?;
                saved.push_str(&head);
                saved.push_str(&part.text);
            }
            Verb::Tables => {
                tables = print_tables(&mut doc, part, &at, tables, out, &mut saved, uart)?;
                continue;
            }
            Verb::Index => {
                let name = label(path, if slides { 's' } else { 'p' }, n);
                rag::index_bytes(name.as_bytes(), part.text.as_bytes());
            }
            Verb::Find => part.text.lines().for_each(|l| finder.line(n, l)),
            Verb::Figures | Verb::Fetch => {}
        }
        remarks(&at, &part, uart);
    }
    if done == 0 {
        return Err(if count == 0 {
            "the presentation has no slides"
        } else {
            "no slide could be read"
        });
    }
    if req.verb == Verb::Index {
        let what = slide_count(slides, done);
        indexed(Family::Doc, &what, before, uart)?;
    }
    if req.verb == Verb::Find {
        let unit = if slides { "slide " } else { "" };
        found(Family::Doc, &finder, unit, uart);
    }
    if failed > 0 {
        uart.write_line(&format!("doc: {failed} slide(s) could not be read"));
    }
    if req.verb == Verb::Tables && tables == 0 {
        uart.write_line("doc: no table found");
        return Ok(());
    }
    let Some(out) = out else { return Ok(()) };
    write(Family::Doc, out, saved.as_bytes())?;
    let what = match req.verb {
        Verb::Tables => format!("{tables} table(s)"),
        _ => format!("{} bytes", saved.len()),
    };
    uart.write_line(&format!("doc: {what} written to {out}"));
    Ok(())
}

/// Print the tables of one part, or add them to `csv`; the new count.
fn print_tables(
    doc: &mut Doc<'_>,
    part: Part,
    at: &str,
    mut found: usize,
    out: Option<&str>,
    csv: &mut String,
    uart: &mut Uart,
) -> Result<usize, &'static str> {
    if part.cut {
        remarks(at, &part, uart);
    }
    for t in part.tables {
        found += 1;
        let wide = t.rows.first().map_or(0, Vec::len);
        uart.write_line(&format!(
            "{at}table {found}: {} rows, {wide} columns. {}",
            t.rows.len(),
            t.caption
        ));
        if out.is_some() {
            if csv.len() > MAX_SAVE {
                return Err(DocError::TooBig.text());
            }
            // The CSV rules (quotes, formulas) are in one place.
            let t = pdf_text::Table {
                area: [0.0; 4],
                ruled: true,
                caption: t.caption,
                rows: t.rows,
            };
            t.to_csv(csv).map_err(pdf_text::PdfError::text)?;
            continue;
        }
        for row in &t.rows {
            if doc.stopped() {
                return Err(DocError::Cancelled.text());
            }
            uart.write_line(&format!("  {}", row.join(" | ").replace('\n', " / ")));
        }
    }
    Ok(found)
}

fn pictures(doc: &mut Doc<'_>, out: Option<&str>, uart: &mut Uart) -> Result<(), &'static str> {
    if doc.kind() == Kind::Html {
        return Err("an HTML page only links to its pictures, they are not in the file");
    }
    let list = doc.images().map_err(DocError::text)?;
    if list.is_empty() {
        uart.write_line("doc: no picture found");
        return Ok(());
    }
    if let Some(out) = out {
        // There already, or not possible: the first write tells.
        let _ = fs::create_dir_path(out);
    }
    let mut saved = 0;
    for (n, p) in (1..).zip(&list) {
        if doc.stopped() {
            return Err(DocError::Cancelled.text());
        }
        uart.write_line(&format!("picture {n}: {}, {} bytes", p.kind, p.size));
        let Some(out) = out else { continue };
        let data = match doc.image(p) {
            Ok(d) => d,
            Err(e) if is_fatal(e) => return Err(e.text()),
            Err(e) => {
                uart.write_line(&format!("doc: picture {n}: {}", e.text()));
                continue;
            }
        };
        let name = format!("{}/p{n}.{}", out.trim_end_matches('/'), p.kind);
        write(Family::Doc, &name, &data)?;
        uart.write_line(&format!("  {name}"));
        saved += 1;
    }
    if out.is_some() {
        uart.write_line(&format!(
            "doc: {saved} of {} picture(s) written",
            list.len()
        ));
    }
    Ok(())
}
