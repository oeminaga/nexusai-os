//! C ABI for the `MicroPython` `_doc` natives (2026-12-29), used by
//! `micropython_port/doc.py`.  Everything `pdf_ffi.rs` says holds here too:
//! they take the bytes of a file, never a path, and leave their result where
//! `nexusai_pdf_note` / `nexusai_pdf_data` hand it out and
//! `nexusai_pdf_drop` overwrites it.

use alloc::format;

use crate::kernel::doc_text::{Doc, DocError};
use crate::kernel::pdf_ffi::{bytes, field, record, with_tick, Fail, Last};
use crate::kernel::pdf_text::PdfError;

fn with_doc(
    data: &[u8],
    stack_used: usize,
    f: impl FnOnce(&mut Doc<'_>, &mut Last) -> Result<(), Fail>,
) -> i32 {
    with_tick(stack_used, |tick, last| {
        let mut doc = Doc::open(data, tick).map_err(Fail::Doc)?;
        f(&mut doc, last).map(|()| 0)
    })
}

fn flag(on: bool) -> &'static str {
    if on {
        "1"
    } else {
        "0"
    }
}

/// The note: records between U+001E, fields between U+001F.
/// `D`, kind, parts, title;  for each picture file `I`, kind, size.
///
/// # Safety
/// `data` valid for `len` bytes and unchanged during the call.
#[no_mangle]
pub unsafe extern "C" fn nexusai_doc_info(data: *const u8, len: usize, stack_used: usize) -> i32 {
    // SAFETY: forwarded caller contract.
    let data = unsafe { bytes(data, len) };
    with_doc(data, stack_used, |doc, last| {
        let out = &mut last.note;
        let images = doc.images().map_err(Fail::Doc)?;
        let mut write = || -> Result<(), PdfError> {
            record(out, "D", &[])?;
            field(out, doc.kind().name())?;
            field(out, &format!("{}", doc.part_count()))?;
            field(out, doc.title().unwrap_or(""))?;
            for i in &images {
                record(out, "I", &[])?;
                field(out, i.kind)?;
                field(out, &format!("{}", i.size))?;
            }
            Ok(())
        };
        write().map_err(Fail::Pdf)
    })
}

/// Part `index` (from 0) as the note.
/// `P`, pictures, objects, unmapped, cut, hidden, title, text;
/// for each table `T`, caption, columns, the cells row by row.
///
/// # Safety
/// As [`nexusai_doc_info`].
#[no_mangle]
pub unsafe extern "C" fn nexusai_doc_part(
    data: *const u8,
    len: usize,
    index: u32,
    stack_used: usize,
) -> i32 {
    // SAFETY: forwarded caller contract.
    let data = unsafe { bytes(data, len) };
    with_doc(data, stack_used, |doc, last| {
        let p = doc.part(index as usize).map_err(Fail::Doc)?;
        let out = &mut last.note;
        let mut write = || -> Result<(), PdfError> {
            record(out, "P", &[])?;
            for n in [p.images, p.objects, p.unmapped] {
                field(out, &format!("{n}"))?;
            }
            field(out, flag(p.cut))?;
            field(out, flag(p.hidden))?;
            field(out, &p.title)?;
            field(out, &p.text)?;
            for t in &p.tables {
                record(out, "T", &[])?;
                field(out, &t.caption)?;
                field(out, &format!("{}", t.rows.first().map_or(0, |r| r.len())))?;
                for c in t.rows.iter().flatten() {
                    field(out, c)?;
                }
            }
            Ok(())
        };
        write().map_err(Fail::Pdf)
    })
}

/// The bytes of picture file `index` (from 0), with `nexusai_pdf_data`.
///
/// # Safety
/// As [`nexusai_doc_info`].
#[no_mangle]
pub unsafe extern "C" fn nexusai_doc_picture(
    data: *const u8,
    len: usize,
    index: u32,
    stack_used: usize,
) -> i32 {
    // SAFETY: forwarded caller contract.
    let data = unsafe { bytes(data, len) };
    with_doc(data, stack_used, |doc, last| {
        let images = doc.images().map_err(Fail::Doc)?;
        let image = images
            .get(index as usize)
            .ok_or(Fail::Doc(DocError::NoSuchPart))?;
        last.data = doc.image(image).map_err(Fail::Doc)?;
        Ok(())
    })
}
