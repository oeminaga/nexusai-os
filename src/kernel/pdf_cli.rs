//! `pdf` console verb (2026-12-28): text, tables and figures of a PDF file.
//!
//!   pdf info    <file>                        pages, characters, pictures
//!   pdf text    <file> [page|a-b] [layout]    print the text
//!   pdf tables  <file> [pages] [to <out.csv>] print the tables, or save them
//!   pdf figures <file> [pages] [to <folder>]  list the figures, or save them
//!   pdf find    <file> <words>                the lines that hold them
//!   pdf save    <file> <out.txt> [pages] [layout]
//!   pdf index   <file> [pages]                into the `rag` store
//!   pdf fetch   <https://..> <out.pdf>        download a file
//!
//! `<file>` may be an `https://` address (`pdf_fetch.rs`).  Paths and the read
//! rules are `cli.rs handle_pdf_command`'s (the verb `doc` for HTML, Word and
//! `PowerPoint` shares them and this file's plumbing, `doc_cli.rs`); the reading is the pure leaf
//! `pdf_text.rs`.  Pictures are counted and named in
//! the output: a scanned page must not look like an empty one.  Text of a
//! page is printed like `cat` prints a file, so it is in the console log too.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::ops::RangeInclusive;

use crate::drivers::uart::Uart;
use crate::kernel::pdf_text::{Mode, PageParts, PageText, Pdf, PdfError, Tools};
use crate::kernel::{doc_cli, fs, pdf_fetch, rag};

use crate::kernel::doc_line::NOT_THERE;
pub use crate::kernel::doc_line::{is_url, parse, Family, Finder, Request, Verb};

const MAX_FILE: u64 = 32 * 1024 * 1024;
pub const MAX_SAVE: usize = 8 * 1024 * 1024;
/// Fewer characters than this beside pictures: the words are likely in them.
const SPARSE: usize = 200;
/// Millimetres of a point.
const MM: f64 = 25.4 / 72.0;

fn load(path: &str) -> Result<Vec<u8>, &'static str> {
    let size = match fs::stat_path(path) {
        Ok((fs::NodeType::File, n)) => n,
        Ok(_) => return Err("not a file"),
        Err(_) => return Err("file not found"),
    };
    if size > MAX_FILE {
        return Err("larger than 32 MiB");
    }
    let size = usize::try_from(size).map_err(|_| "larger than 32 MiB")?;
    let mut data = Vec::new();
    data.try_reserve_exact(size)
        .map_err(|_| "not enough free memory")?;
    data.resize(size, 0);
    let n = fs::read_file_path(path, &mut data).map_err(|_| "read failed")?;
    data.truncate(n);
    Ok(data)
}

/// What the text of this page does not hold.
fn remarks(n: usize, p: &PageText, uart: &mut Uart) {
    if p.images > 0 && p.chars < SPARSE {
        uart.write_line(&format!(
            "pdf: page {n}: {} picture(s), only {} characters of text - words in pictures are not read (no OCR)",
            p.images, p.chars
        ));
    }
    if p.unmapped > 0 {
        uart.write_line(&format!(
            "pdf: page {n}: {} symbol(s) without a known character, shown as \u{FFFD}",
            p.unmapped
        ));
    }
    if p.cut {
        uart.write_line(&format!("pdf: page {n}: text cut, the page is too large"));
    }
}

/// Where the file comes from.
#[derive(Clone, Copy)]
pub enum Source<'a> {
    Path(&'a str),
    /// The flag: in a line a person typed.
    Url(&'a str, bool),
}

/// True when the work was done.
pub fn run(req: &Request<'_>, from: Source<'_>, out: Option<&str>, uart: &mut Uart) -> bool {
    let mut keys = Uart::new();
    let mut tick = move || {
        // A long file is progress, not a hang: the watchdog asks for it.
        crate::kernel::fault::note_checkpoint(
            crate::kernel::fault_policy::ProgressSource::LongOperation,
            crate::arch::aarch64::counter_value(),
        );
        crate::kernel::cli::cooperative_busy_check_cancel(&mut keys)
    };
    let verb = req.family.name();
    let (name, data) = match from {
        Source::Path(p) => (p, load(p).map_err(String::from)),
        Source::Url(u, person) => {
            let reads = req.verb != Verb::Fetch;
            (u, pdf_fetch::fetch(u, person, req.family, reads, &mut tick))
        }
    };
    let result = data.and_then(|data| {
        if let (Verb::Fetch, Some(out)) = (req.verb, out) {
            write(req.family, out, &data)?;
            uart.write_line(&format!("{verb}: {} bytes written to {out}", data.len()));
            return Ok(());
        }
        // An address need not say what it leads to.
        let pdf = matches!(from, Source::Url(..)) && pdf_fetch::is_pdf(&data);
        if req.family == Family::Doc && !pdf {
            return doc_cli::work(req, name, out, &data, &mut tick, uart).map_err(String::from);
        }
        work(req, name, out, &data, &mut tick, uart).map_err(|e| match e {
            Fail::Pdf(e) => String::from(e.text()),
            Fail::Other(s) => String::from(s),
        })
    });
    if let Err(why) = &result {
        uart.write_line(&format!("{verb}: {why}"));
    }
    result.is_ok()
}

/// Every file this verb writes: the write rules asked, and one audit row.
pub fn write(family: Family, path: &str, data: &[u8]) -> Result<(), &'static str> {
    if !crate::kernel::fs_acl::write_allowed(path) {
        return Err("denied by write policy (read-only path; see fs acl list)");
    }
    fs::upsert_file_path(path, data).map_err(|_| "write failed (is the folder there?)")?;
    crate::kernel::cli::audit_fs_mutation(family.name().as_bytes(), path, false);
    Ok(())
}

/// What `pdf_page.rs` cannot do itself.
pub fn tools() -> Tools {
    Tools {
        jpeg: |d, most| crate::kernel::jpeg::decode_whole(d, most).ok(),
        glyph: |c| {
            let (mut rows, mut width) = ([0u16; 16], 0);
            let mut text = [0u8; 4];
            crate::kernel::font::for_each_text_pixel(0, 0, c.encode_utf8(&mut text), 1, |x, y| {
                if let Some(r) = rows.get_mut(y).filter(|_| x < 16) {
                    *r |= 1 << x;
                    width = width.max(x + 1);
                }
            });
            (if width > 8 { 16 } else { 8 }, rows)
        },
    }
}

enum Fail {
    Pdf(PdfError),
    Other(&'static str),
}

impl From<&'static str> for Fail {
    fn from(e: &'static str) -> Self {
        Self::Other(e)
    }
}

impl From<PdfError> for Fail {
    fn from(e: PdfError) -> Self {
        Self::Pdf(e)
    }
}

fn work(
    req: &Request<'_>,
    path: &str,
    out: Option<&str>,
    data: &[u8],
    tick: &mut dyn FnMut() -> bool,
    uart: &mut Uart,
) -> Result<(), Fail> {
    let mut pdf = Pdf::open(data, tick)?;
    let count = pdf.page_count();
    if req.pages.0 > count {
        uart.write_line(&format!("pdf: the file has {count} page(s)"));
        return Err(PdfError::NoSuchPage.into());
    }
    let pages = req.pages.0..=req.pages.1.min(count);
    match req.verb {
        Verb::Tables => return tables(&mut pdf, pages, out, uart),
        Verb::Figures => return figures(&mut pdf, pages, out, uart),
        _ => {}
    }
    if req.verb == Verb::Info {
        if let Some(t) = pdf.title()? {
            uart.write_line(&format!("title: {t}"));
        }
        uart.write_line(&format!("pages: {count}"));
    }
    let mode = if req.layout {
        Mode::Layout
    } else {
        Mode::Reading
    };
    let mut finder = Finder::new(req.words);
    let mut saved = String::new();
    let before = rag::chunk_count();
    // One page that cannot be read does not cost the others.
    let (mut done, mut failed) = (0usize, 0usize);
    for n in pages {
        let page = match pdf.page_text(n - 1, mode) {
            Ok(p) => p,
            Err(e @ (PdfError::Cancelled | PdfError::NoMemory)) => return Err(e.into()),
            Err(e) => {
                failed += 1;
                uart.write_line(&format!("pdf: page {n}: {}", e.text()));
                continue;
            }
        };
        done += 1;
        match req.verb {
            Verb::Info => uart.write_line(&format!(
                "page {n}: {} characters, {} picture(s)",
                page.chars, page.images
            )),
            Verb::Text => {
                uart.write_line(&format!("--- page {n} of {count} ---"));
                for line in page.text.lines() {
                    if pdf.stopped() {
                        return Err(PdfError::Cancelled.into());
                    }
                    uart.write_line(line);
                }
            }
            Verb::Save => {
                if saved.len() + page.text.len() > MAX_SAVE {
                    return Err(PdfError::TooBig.into());
                }
                saved
                    .try_reserve(page.text.len() + 64)
                    .map_err(|_| PdfError::NoMemory)?;
                let _ = writeln!(saved, "--- page {n} of {count} ---");
                saved.push_str(&page.text);
            }
            Verb::Index => rag::index_bytes(label(path, 'p', n).as_bytes(), page.text.as_bytes()),
            Verb::Find => {
                for line in page.text.lines() {
                    finder.line(n, line);
                }
            }
            Verb::Tables | Verb::Figures | Verb::Fetch => {}
        }
        remarks(n, &page, uart);
    }
    if done == 0 {
        return Err(Fail::Other("no page could be read"));
    }
    if let Some(out) = out {
        write(Family::Pdf, out, saved.as_bytes())?;
        uart.write_line(&format!(
            "pdf: {done} page(s), {} bytes written to {out}",
            saved.len()
        ));
    }
    if req.verb == Verb::Index {
        indexed(Family::Pdf, &format!("{done} page(s)"), before, uart)?;
    }
    if req.verb == Verb::Find {
        found(Family::Pdf, &finder, "page ", uart);
    }
    if failed > 0 {
        uart.write_line(&format!("pdf: {failed} page(s) could not be read"));
    }
    Ok(())
}

/// What `find` found, the best first; `part` = "page ", or empty when the
/// document has no parts.
pub fn found(family: Family, finder: &Finder, part: &str, uart: &mut Uart) {
    let verb = family.name();
    if finder.lines == 0 {
        uart.write_line(&format!("{verb}: {NOT_THERE}"));
        return;
    }
    for p in finder.passages() {
        if part.is_empty() {
            uart.write_line(&p.text);
        } else {
            uart.write_line(&format!("{part}{}: {}", p.part, p.text));
        }
    }
    let shown = finder.passages().len();
    if finder.lines > shown {
        uart.write_line(&format!(
            "{verb}: the best {shown} of {} lines with these words",
            finder.lines
        ));
    }
}

/// Close an indexing run that began with `before` chunks in the store.
pub fn indexed(
    family: Family,
    what: &str,
    before: usize,
    uart: &mut Uart,
) -> Result<(), &'static str> {
    let verb = family.name();
    let added = rag::chunk_count().saturating_sub(before);
    if added == 0 {
        return Err("nothing indexed (no text, or the rag store is full)");
    }
    rag::kg_rebuild();
    uart.write_line(&format!(
        "{verb}: {what}, {added} chunk(s) indexed; ask with rag query, keep with rag save"
    ));
    if rag::chunk_count() >= rag::MAX_CHUNKS {
        uart.write_line(&format!(
            "{verb}: the rag store is full: the end of the text may be missing"
        ));
    }
    Ok(())
}

/// Parts of a page; `None` after a line that says why there are none.
fn parts(pdf: &mut Pdf<'_>, n: usize, uart: &mut Uart) -> Result<Option<PageParts>, Fail> {
    match pdf.page_parts(n - 1) {
        Ok(p) => {
            if p.cut {
                uart.write_line(&format!(
                    "pdf: page {n}: drawn with more pieces than are looked at"
                ));
            }
            Ok(Some(p))
        }
        Err(e @ (PdfError::Cancelled | PdfError::NoMemory)) => Err(e.into()),
        Err(e) => {
            uart.write_line(&format!("pdf: page {n}: {}", e.text()));
            Ok(None)
        }
    }
}

fn tables(
    pdf: &mut Pdf<'_>,
    pages: RangeInclusive<usize>,
    out: Option<&str>,
    uart: &mut Uart,
) -> Result<(), Fail> {
    let mut found = 0;
    let mut csv = String::new();
    for n in pages {
        let Some(parts) = parts(pdf, n, uart)? else {
            continue;
        };
        for (k, t) in (1..).zip(&parts.tables) {
            found += 1;
            let wide = t.rows.first().map_or(0, Vec::len);
            let guess = if t.ruled {
                ""
            } else {
                ", no lines between them: columns are a guess"
            };
            uart.write_line(&format!(
                "page {n} table {k}: {} rows, {wide} columns{guess}. {}",
                t.rows.len(),
                t.caption
            ));
            if out.is_some() {
                if csv.len() > MAX_SAVE {
                    return Err(PdfError::TooBig.into());
                }
                t.to_csv(&mut csv)?;
                continue;
            }
            for row in &t.rows {
                if pdf.stopped() {
                    return Err(PdfError::Cancelled.into());
                }
                uart.write_line(&format!("  {}", row.join(" | ").replace('\n', " / ")));
            }
        }
    }
    if found == 0 {
        uart.write_line("pdf: no table found (a table inside a picture is not read)");
    } else if let Some(out) = out {
        write(Family::Pdf, out, csv.as_bytes())?;
        uart.write_line(&format!("pdf: {found} table(s) written to {out}"));
    }
    Ok(())
}

fn figures(
    pdf: &mut Pdf<'_>,
    pages: RangeInclusive<usize>,
    out: Option<&str>,
    uart: &mut Uart,
) -> Result<(), Fail> {
    let (mut found, mut saved) = (0, 0);
    if let Some(out) = out {
        // There already, or not possible: the first write tells.
        let _ = fs::create_dir_path(out);
    }
    for n in pages {
        let Some(parts) = parts(pdf, n, uart)? else {
            continue;
        };
        for (k, f) in (1..).zip(&parts.figures) {
            found += 1;
            let [left, bottom, right, top] = f.area;
            uart.write_line(&format!(
                "page {n} figure {k}: {:.0} x {:.0} mm. {}",
                (right - left) * MM,
                (top - bottom) * MM,
                f.caption
            ));
            let Some(out) = out else { continue };
            let p = match pdf.figure(n - 1, f, tools()) {
                Ok(p) => p,
                Err(e @ (PdfError::Cancelled | PdfError::NoMemory)) => return Err(e.into()),
                Err(e) => {
                    uart.write_line(&format!("pdf: page {n} figure {k}: {}", e.text()));
                    continue;
                }
            };
            let path = format!("{}/p{n}-{k}.{}", out.trim_end_matches('/'), p.kind);
            write(Family::Pdf, &path, &p.data)?;
            saved += 1;
            uart.write_line(&format!("  {path}: {} x {} pixels", p.w, p.h));
            if p.missing > 0 {
                uart.write_line(&format!(
                    "pdf: page {n} figure {k}: {} piece(s) of it could not be drawn and are missing",
                    p.missing
                ));
            }
        }
    }
    if found == 0 {
        uart.write_line("pdf: no figure found");
    } else if out.is_some() {
        uart.write_line(&format!("pdf: {saved} of {found} figure(s) written"));
    }
    Ok(())
}

/// `/docs/x.pdf#p3` (or `#s3`) in the 64 bytes a chunk has for its path.
pub fn label(path: &str, mark: char, page: usize) -> String {
    let tail = format!("#{mark}{page}");
    let mut from = (path.len() + tail.len()).saturating_sub(64);
    while !path.is_char_boundary(from) {
        from += 1;
    }
    format!("{}{tail}", &path[from..])
}
