//! C ABI for the `MicroPython` `_pdf` natives (2026-12-28), used by
//! `micropython_port/pdf.py`.  They take the bytes of a file, never a path:
//! the script reads the file with `open()`, so the capability, the file ACL
//! and the gate on received patient data are asked there and only there.
//! `nexusai_pdf_fetch` alone goes elsewhere: to an `https://` address on the
//! outbound allow-list, with the capability `NetworkOut`.
//!
//! No Python object is made and no exception raised while Rust frames are on
//! the stack.  A call leaves its result in [`LAST`]; the C side copies it and
//! drops it.  The next call and the reset of the interpreter drop it too.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use spin::Mutex;

use crate::kernel::doc_text::DocError;
use crate::kernel::pdf_cli::Family;
use crate::kernel::pdf_fetch::wipe;
use crate::kernel::pdf_text::{Mode, PageText, Pdf, PdfError};
use crate::kernel::svc_policy::HookAction;

/// Text handed over by one call.  The caller asks again for the rest.
const MAX_BATCH: usize = 1024 * 1024;

const BAD_FILE: i32 = -1;
const NO_MEMORY: i32 = -2;
const INTERRUPT: i32 = -3;
const ABORT: i32 = -4;
const NO_FILE: i32 = -5;

pub struct Last {
    /// Title of the file, or why a call failed.
    pub note: String,
    pages: Vec<Result<PageText, PdfError>>,
    /// A picture, or a downloaded file.
    pub data: Vec<u8>,
}

impl Last {
    const NONE: Self = Self {
        note: String::new(),
        pages: Vec::new(),
        data: Vec::new(),
    };
}

static LAST: Mutex<Last> = Mutex::new(Last::NONE);

fn addr<T>(v: &T) -> usize {
    core::ptr::from_ref(v) as usize
}

/// Run `f` with a `tick` that does what the interpreter does between two
/// bytecodes: Ctrl-C, the script's time budget, the services.
pub fn with_tick(
    stack_used: usize,
    f: impl FnOnce(&mut dyn FnMut() -> bool, &mut Last) -> Result<i32, Fail>,
) -> i32 {
    nexusai_pdf_drop();
    let mut last = Last::NONE;
    let mut action = HookAction::Continue;
    let top = 0u8;
    let top = addr(&top);
    let mut tick = || {
        let here = 0u8;
        let deeper = top.saturating_sub(addr(&here));
        crate::kernel::fault::note_checkpoint(
            crate::kernel::fault_policy::ProgressSource::LongOperation,
            crate::arch::aarch64::counter_value(),
        );
        if action == HookAction::Continue {
            action = crate::kernel::svc::vm_hook(stack_used.saturating_add(deeper));
        }
        action != HookAction::Continue
    };
    let result = f(&mut tick, &mut last);
    let rc = match (action, result) {
        (HookAction::Interrupt, _) => INTERRUPT,
        (HookAction::Abort, _) => ABORT,
        (HookAction::Continue, Ok(n)) => n,
        (
            HookAction::Continue,
            Err(Fail::Pdf(PdfError::NoMemory) | Fail::Doc(DocError::NoMemory)),
        ) => NO_MEMORY,
        (HookAction::Continue, Err(Fail::Doc(e))) => {
            last.note = String::from(e.text());
            BAD_FILE
        }
        (HookAction::Continue, Err(Fail::Pdf(e))) => {
            last.note = String::from(e.text());
            BAD_FILE
        }
        (HookAction::Continue, Err(Fail::Bad(why))) => {
            last.note = why;
            BAD_FILE
        }
        (HookAction::Continue, Err(Fail::Net(why))) => {
            last.note = why;
            NO_FILE
        }
    };
    if matches!(rc, INTERRUPT | ABORT) {
        last.wipe();
        last = Last::NONE;
    }
    *LAST.lock() = last;
    rc
}

pub enum Fail {
    /// Something else that is wrong with the call.
    Bad(String),
    Pdf(PdfError),
    Doc(DocError),
    Net(String),
}

fn with_pdf(
    data: &[u8],
    stack_used: usize,
    f: impl FnOnce(&mut Pdf<'_>, &mut Last) -> Result<i32, PdfError>,
) -> i32 {
    with_tick(stack_used, |tick, last| {
        let mut pdf = Pdf::open(data, tick).map_err(Fail::Pdf)?;
        f(&mut pdf, last).map_err(Fail::Pdf)
    })
}

/// # Safety
/// `ptr` valid for `len` bytes of reads, or `len` 0.
pub unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: caller contract.
        unsafe { core::slice::from_raw_parts(ptr, len) }
    }
}

/// Number of pages; the title is left as the note.  Negative = refused.
///
/// # Safety
/// `data` valid for `len` bytes and unchanged during the call.
#[no_mangle]
pub unsafe extern "C" fn nexusai_pdf_info(data: *const u8, len: usize, stack_used: usize) -> i32 {
    // SAFETY: forwarded caller contract.
    let data = unsafe { bytes(data, len) };
    with_pdf(data, stack_used, |pdf, last| {
        last.note = pdf.title()?.unwrap_or_default();
        Ok(i32::try_from(pdf.page_count()).unwrap_or(i32::MAX))
    })
}

/// Read pages `first..first + count` (from 0), at least one, until about
/// 1 MiB of text is there.  Returns how many were read.
///
/// # Safety
/// As [`nexusai_pdf_info`].
#[no_mangle]
pub unsafe extern "C" fn nexusai_pdf_read(
    data: *const u8,
    len: usize,
    first: u32,
    count: u32,
    layout: bool,
    stack_used: usize,
) -> i32 {
    // SAFETY: forwarded caller contract.
    let data = unsafe { bytes(data, len) };
    let mode = if layout { Mode::Layout } else { Mode::Reading };
    with_pdf(data, stack_used, |pdf, last| {
        let mut size = 0;
        for i in (first as usize..pdf.page_count()).take(count as usize) {
            let page = match pdf.page_text(i, mode) {
                Err(e @ (PdfError::Cancelled | PdfError::NoMemory)) => return Err(e),
                // One page that cannot be read does not cost the others.
                other => other,
            };
            size += page.as_ref().map_or(0, |p| p.text.len());
            last.pages.try_reserve(1).map_err(|_| PdfError::NoMemory)?;
            last.pages.push(page);
            if size >= MAX_BATCH {
                break;
            }
        }
        if last.pages.is_empty() {
            return Err(PdfError::NoSuchPage);
        }
        Ok(i32::try_from(last.pages.len()).unwrap_or(i32::MAX))
    })
}

/// The note of the last call.  Valid until the next `_pdf` call.
///
/// # Safety
/// `len` is writable.
#[no_mangle]
pub unsafe extern "C" fn nexusai_pdf_note(len: *mut usize) -> *const u8 {
    let last = LAST.lock();
    // SAFETY: caller contract.
    unsafe { *len = last.note.len() };
    last.note.as_ptr()
}

/// Text of page `i` of the last read, or the reason it has none (returns 1).
/// `counts` = pictures, symbols without a character, text cut.  Valid until
/// the next `_pdf` call.  -1 = no such entry.
///
/// # Safety
/// `text` and `len` writable, `counts` writable for 3 values.
#[no_mangle]
pub unsafe extern "C" fn nexusai_pdf_page(
    i: u32,
    text: *mut *const u8,
    len: *mut usize,
    counts: *mut u32,
) -> i32 {
    let last = LAST.lock();
    let (words, numbers, rc) = match last.pages.get(i as usize) {
        None => return -1,
        Some(Ok(p)) => (p.text.as_str(), [p.images, p.unmapped, u32::from(p.cut)], 0),
        Some(Err(e)) => (e.text(), [0; 3], 1),
    };
    // SAFETY: caller contract.
    unsafe {
        *text = words.as_ptr();
        *len = words.len();
        core::ptr::copy_nonoverlapping(numbers.as_ptr(), counts, 3);
    }
    rc
}

/// Tables and figures of page `index` (from 0) as the note: records between
/// U+001E, fields between U+001F.
/// `T`, area (4), ruled, caption, columns, the cells row by row;
/// `F`, area (4), caption, words;  `C` = the page draws more than was read.
///
/// # Safety
/// As [`nexusai_pdf_info`].
#[no_mangle]
pub unsafe extern "C" fn nexusai_pdf_parts(
    data: *const u8,
    len: usize,
    index: u32,
    stack_used: usize,
) -> i32 {
    // SAFETY: forwarded caller contract.
    let data = unsafe { bytes(data, len) };
    with_pdf(data, stack_used, |pdf, last| {
        let parts = pdf.page_parts(index as usize)?;
        let out = &mut last.note;
        for t in &parts.tables {
            record(out, "T", &t.area)?;
            field(out, if t.ruled { "1" } else { "0" })?;
            field(out, &t.caption)?;
            field(out, &format!("{}", t.rows.first().map_or(0, Vec::len)))?;
            for c in t.rows.iter().flatten() {
                field(out, c)?;
            }
        }
        for f in &parts.figures {
            record(out, "F", &f.area)?;
            field(out, &f.caption)?;
            field(out, &f.words)?;
        }
        if parts.cut {
            record(out, "C", &[])?;
        }
        Ok(0)
    })
}

pub fn record(out: &mut String, kind: &str, area: &[f64]) -> Result<(), PdfError> {
    out.try_reserve(80).map_err(|_| PdfError::NoMemory)?;
    if !out.is_empty() {
        out.push('\x1e');
    }
    out.push_str(kind);
    for v in area {
        field(out, &format!("{v:.1}"))?;
    }
    Ok(())
}

pub fn field(out: &mut String, s: &str) -> Result<(), PdfError> {
    out.try_reserve(s.len() + 1)
        .map_err(|_| PdfError::NoMemory)?;
    out.push('\x1f');
    out.extend(s.chars().filter(|c| *c == '\n' || !c.is_control()));
    Ok(())
}

/// Figure `figure` of page `index`, or with -1 the whole page, as a picture:
/// its bytes with [`nexusai_pdf_data`], the note is `jpg` or `png`.  `counts`
/// = width, height, pieces that could not be drawn.
///
/// # Safety
/// As [`nexusai_pdf_info`]; `counts` writable for 3 values.
#[no_mangle]
pub unsafe extern "C" fn nexusai_pdf_picture(
    data: *const u8,
    len: usize,
    index: u32,
    figure: i32,
    counts: *mut u32,
    stack_used: usize,
) -> i32 {
    // SAFETY: forwarded caller contract.
    let data = unsafe { bytes(data, len) };
    let mut seen = [0u32; 3];
    let rc = with_pdf(data, stack_used, |pdf, last| {
        let (index, tools) = (index as usize, crate::kernel::pdf_cli::tools());
        let p = if let Ok(k) = usize::try_from(figure) {
            let parts = pdf.page_parts(index)?;
            let f = parts.figures.get(k).ok_or(PdfError::NoSuchPage)?;
            pdf.figure(index, f, tools)?
        } else {
            pdf.page_picture(index, tools)?
        };
        let side = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
        seen = [side(p.w), side(p.h), p.missing];
        last.note = String::from(p.kind);
        last.data = p.data;
        Ok(0)
    });
    // SAFETY: caller contract.
    unsafe { core::ptr::copy_nonoverlapping(seen.as_ptr(), counts, 3) };
    rc
}

/// Download the PDF file (`doc`: HTML, Word, PowerPoint) at an `https://`
/// address; the bytes are then with [`nexusai_pdf_data`].
///
/// # Safety
/// `url` valid for `len` bytes and unchanged during the call.
#[no_mangle]
pub unsafe extern "C" fn nexusai_pdf_fetch(
    url: *const u8,
    len: usize,
    doc: bool,
    stack_used: usize,
) -> i32 {
    use crate::kernel::sandbox::{check_or_audit, Capability};
    // SAFETY: forwarded caller contract.
    let url = core::str::from_utf8(unsafe { bytes(url, len) }).unwrap_or("");
    let family = if doc { Family::Doc } else { Family::Pdf };
    with_tick(stack_used, |tick, last| {
        if !check_or_audit(Capability::NetworkOut, "ffi_pdf_fetch") {
            return Err(Fail::Net(
                "this script has no right to use the network".into(),
            ));
        }
        // An address can carry what an app was just told about a patient.
        if crate::kernel::llm_engine::records_held() {
            return Err(Fail::Net("not while patient records are held".into()));
        }
        last.data =
            crate::kernel::pdf_fetch::fetch(url, false, family, false, tick).map_err(Fail::Net)?;
        Ok(0)
    })
}

/// The bytes of the last picture or download.  Valid until the next call.
///
/// # Safety
/// `len` is writable.
#[no_mangle]
pub unsafe extern "C" fn nexusai_pdf_data(len: *mut usize) -> *const u8 {
    let last = LAST.lock();
    // SAFETY: caller contract.
    unsafe { *len = last.data.len() };
    last.data.as_ptr()
}

/// Drop the result, overwriting it first: it may be patient data.
#[no_mangle]
pub extern "C" fn nexusai_pdf_drop() {
    let mut old = core::mem::replace(&mut *LAST.lock(), Last::NONE);
    old.wipe();
}

impl Last {
    fn wipe(&mut self) {
        wipe(core::mem::take(&mut self.note).into_bytes());
        for p in core::mem::take(&mut self.pages).into_iter().flatten() {
            wipe(p.text.into_bytes());
        }
        wipe(core::mem::take(&mut self.data));
    }
}
