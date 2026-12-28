//! C ABI for the `MicroPython` `_pdf` natives (2026-12-28), used by
//! `micropython_port/pdf.py`.  They take the bytes of a file, never a path:
//! the script reads the file with `open()`, so the capability, the file ACL
//! and the gate on received patient data are asked there and only there.
//!
//! No Python object is made and no exception raised while Rust frames are on
//! the stack.  A call leaves its result in [`LAST`]; the C side copies it and
//! drops it.  The next call and the reset of the interpreter drop it too.

use alloc::string::String;
use alloc::vec::Vec;

use spin::Mutex;

use crate::kernel::pdf_text::{Mode, PageText, Pdf, PdfError};
use crate::kernel::svc_policy::HookAction;

/// Text handed over by one call.  The caller asks again for the rest.
const MAX_BATCH: usize = 1024 * 1024;

const BAD_FILE: i32 = -1;
const NO_MEMORY: i32 = -2;
const INTERRUPT: i32 = -3;
const ABORT: i32 = -4;

struct Last {
    /// Title of the file, or why a call failed.
    note: String,
    pages: Vec<Result<PageText, PdfError>>,
}

static LAST: Mutex<Last> = Mutex::new(Last {
    note: String::new(),
    pages: Vec::new(),
});

fn addr<T>(v: &T) -> usize {
    core::ptr::from_ref(v) as usize
}

/// Run `f` on the file with a `tick` that does what the interpreter does
/// between two bytecodes: Ctrl-C, the script's time budget, the services.
fn with_pdf(
    data: &[u8],
    stack_used: usize,
    f: impl FnOnce(&mut Pdf<'_>, &mut Last) -> Result<i32, PdfError>,
) -> i32 {
    let mut last = Last {
        note: String::new(),
        pages: Vec::new(),
    };
    let mut action = HookAction::Continue;
    let top = 0u8;
    let top = addr(&top);
    let result = {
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
        Pdf::open(data, &mut tick).and_then(|mut pdf| f(&mut pdf, &mut last))
    };
    let rc = match (action, result) {
        (HookAction::Interrupt, _) => INTERRUPT,
        (HookAction::Abort, _) => ABORT,
        (HookAction::Continue, Ok(n)) => n,
        (HookAction::Continue, Err(PdfError::NoMemory)) => NO_MEMORY,
        (HookAction::Continue, Err(e)) => {
            last.note = String::from(e.text());
            BAD_FILE
        }
    };
    if matches!(rc, INTERRUPT | ABORT) {
        last.pages.clear();
    }
    *LAST.lock() = last;
    rc
}

/// # Safety
/// `ptr` valid for `len` bytes of reads, or `len` 0.
unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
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

/// Drop the result, overwriting the text first: it may be patient data.
#[no_mangle]
pub extern "C" fn nexusai_pdf_drop() {
    let mut last = LAST.lock();
    let old = core::mem::replace(
        &mut *last,
        Last {
            note: String::new(),
            pages: Vec::new(),
        },
    );
    drop(last);
    wipe(old.note);
    for p in old.pages.into_iter().flatten() {
        wipe(p.text);
    }
}

fn wipe(s: String) {
    let mut b = s.into_bytes();
    b.fill(0);
    // The compiler must not drop the stores as dead.
    core::hint::black_box(&b);
}
