//! `pdf` console verb (2026-12-28): text out of a PDF file.
//!
//!   pdf info  <file>                          pages, characters, pictures
//!   pdf text  <file> [page|a-b] [layout]      print the text
//!   pdf save  <file> <out.txt> [pages] [layout]
//!   pdf index <file> [pages]                  into the `rag` store
//!
//! Paths and the read / write rules are `cli.rs handle_pdf_command`'s; the
//! reading is the pure leaf `pdf_text.rs`.  Pictures are counted and named in
//! the output: a scanned page must not look like an empty one.  Text of a
//! page is printed like `cat` prints a file, so it is in the console log too.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use crate::drivers::uart::Uart;
use crate::kernel::pdf_text::{Mode, PageText, Pdf, PdfError};
use crate::kernel::{fs, rag};

const USAGE: &str = "pdf: usage pdf info|text|index <file.pdf> [page|a-b] [layout] | pdf save <file.pdf> <out.txt> [page|a-b] [layout]";
const MAX_FILE: u64 = 32 * 1024 * 1024;
const MAX_SAVE: usize = 8 * 1024 * 1024;
/// Fewer characters than this beside pictures: the words are likely in them.
const SPARSE: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Info,
    Text,
    Save,
    Index,
}

pub struct Request<'a> {
    pub verb: Verb,
    pub file: &'a [u8],
    pub out: &'a [u8],
    /// First and last page, from 1.
    pages: (usize, usize),
    mode: Mode,
}

fn word(s: &[u8]) -> (&[u8], &[u8]) {
    let s = s.trim_ascii();
    let end = s.iter().position(|b| *b == b' ').unwrap_or(s.len());
    (&s[..end], s[end..].trim_ascii())
}

/// A file name at the start of `s`.  Names of PDFs often hold spaces: one in
/// quotes is taken whole, else it goes on to the first word ending in `.pdf`.
fn file_name(s: &[u8]) -> (&[u8], &[u8]) {
    let s = s.trim_ascii();
    if let [b'"', rest @ ..] = s {
        if let Some(q) = rest.iter().position(|b| *b == b'"') {
            return (&rest[..q], rest[q + 1..].trim_ascii());
        }
    }
    for i in 4..=s.len() {
        if s[i - 4..i].eq_ignore_ascii_case(b".pdf") && s.get(i).is_none_or(|b| *b == b' ') {
            return (&s[..i], s[i..].trim_ascii());
        }
    }
    word(s)
}

fn page_range(s: &[u8]) -> Option<(usize, usize)> {
    let s = core::str::from_utf8(s).ok()?;
    let (a, b) = s.split_once('-').unwrap_or((s, s));
    let (a, b) = (a.parse().ok()?, b.parse().ok()?);
    (a >= 1 && a <= b).then_some((a, b))
}

pub fn parse(args: &[u8]) -> Result<Request<'_>, &'static str> {
    let (sub, rest) = word(args);
    let verb = match sub {
        b"info" => Verb::Info,
        b"text" => Verb::Text,
        b"save" => Verb::Save,
        b"index" => Verb::Index,
        _ => return Err(USAGE),
    };
    let (file, mut rest) = file_name(rest);
    if file.is_empty() {
        return Err(USAGE);
    }
    let mut out: &[u8] = &[];
    if verb == Verb::Save {
        (out, rest) = word(rest);
        if out.is_empty() {
            return Err(USAGE);
        }
        if out.to_ascii_lowercase().ends_with(b".pdf") {
            return Err("pdf: the output is a text file; its name may not end in .pdf");
        }
    }
    let mut req = Request {
        verb,
        file,
        out,
        pages: (1, usize::MAX),
        mode: Mode::Reading,
    };
    while !rest.is_empty() {
        let (w, more) = word(rest);
        if w == b"layout" {
            req.mode = Mode::Layout;
        } else {
            req.pages = page_range(w).ok_or(USAGE)?;
        }
        rest = more;
    }
    Ok(req)
}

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

/// True when the work was done.
pub fn run(req: &Request<'_>, path: &str, out: Option<&str>, uart: &mut Uart) -> bool {
    let result = load(path).and_then(|data| {
        work(req, path, out, &data, uart).map_err(|e| match e {
            Fail::Pdf(e) => e.text(),
            Fail::Other(s) => s,
        })
    });
    if let Err(why) = result {
        uart.write_line(&format!("pdf: {why}"));
    }
    result.is_ok()
}

enum Fail {
    Pdf(PdfError),
    Other(&'static str),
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
    uart: &mut Uart,
) -> Result<(), Fail> {
    let mut keys = Uart::new();
    let mut tick = move || {
        // A long file is progress, not a hang: the watchdog asks for it.
        crate::kernel::fault::note_checkpoint(
            crate::kernel::fault_policy::ProgressSource::LongOperation,
            crate::arch::aarch64::counter_value(),
        );
        crate::kernel::cli::cooperative_busy_check_cancel(&mut keys)
    };
    let mut pdf = Pdf::open(data, &mut tick)?;
    let count = pdf.page_count();
    if req.pages.0 > count {
        uart.write_line(&format!("pdf: the file has {count} page(s)"));
        return Err(PdfError::NoSuchPage.into());
    }
    let pages = req.pages.0..=req.pages.1.min(count);
    if req.verb == Verb::Info {
        if let Some(t) = pdf.title()? {
            uart.write_line(&format!("title: {t}"));
        }
        uart.write_line(&format!("pages: {count}"));
    }
    let mut saved = String::new();
    let before = rag::chunk_count();
    // One page that cannot be read does not cost the others.
    let (mut done, mut failed) = (0usize, 0usize);
    for n in pages {
        let page = match pdf.page_text(n - 1, req.mode) {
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
            Verb::Index => rag::index_bytes(label(path, n).as_bytes(), page.text.as_bytes()),
        }
        remarks(n, &page, uart);
    }
    if done == 0 {
        return Err(Fail::Other("no page could be read"));
    }
    if let Some(out) = out {
        fs::upsert_file_path(out, saved.as_bytes()).map_err(|_| Fail::Other("write failed"))?;
        uart.write_line(&format!(
            "pdf: {done} page(s), {} bytes written to {out}",
            saved.len()
        ));
    }
    if req.verb == Verb::Index {
        let added = rag::chunk_count().saturating_sub(before);
        if added == 0 {
            return Err(Fail::Other(
                "nothing indexed (no text, or the rag store is full)",
            ));
        }
        rag::kg_rebuild();
        uart.write_line(&format!(
            "pdf: {done} page(s), {added} chunk(s) indexed; ask with rag query, keep with rag save"
        ));
        if rag::chunk_count() >= rag::MAX_CHUNKS {
            uart.write_line("pdf: the rag store is full: the end of the text may be missing");
        }
    }
    if failed > 0 {
        uart.write_line(&format!("pdf: {failed} page(s) could not be read"));
    }
    Ok(())
}

/// `/docs/x.pdf#p3` in the 64 bytes a chunk has for its path.
fn label(path: &str, page: usize) -> String {
    let tail = format!("#p{page}");
    let mut from = (path.len() + tail.len()).saturating_sub(64);
    while !path.is_char_boundary(from) {
        from += 1;
    }
    format!("{}{tail}", &path[from..])
}
