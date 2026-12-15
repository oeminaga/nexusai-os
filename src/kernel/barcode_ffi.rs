//! C ABI for the `MicroPython` `_gui` barcode natives (2026-11-03):
//! `_gui.draw_barcode`, `_gui.barcode_matrix` and their error text.  The
//! Python `barcode` module (`micropython_port/barcode.py`) is built on these.
//! Errors return `-DrawError::number()`; `nexusai_barcode_error` turns that
//! back into `"<code>: <message>"` for the `ValueError` the C side raises.

use crate::kernel::barcode_draw::{self, DrawError};

/// # Safety
/// `ptr` is null or valid for `len` bytes.
unsafe fn bytes<'a>(ptr: *const u8, len: u32) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: caller contract.
        unsafe { core::slice::from_raw_parts(ptr, len as usize) }
    }
}

/// # Safety
/// As [`bytes`].
unsafe fn name<'a>(ptr: *const u8, len: u32) -> &'a str {
    // SAFETY: caller contract.
    core::str::from_utf8(unsafe { bytes(ptr, len) }).unwrap_or("")
}

fn err(e: DrawError) -> i32 {
    -e.number()
}

/// Draw `data` as format `fmt` centred in the box.  0 = drawn.
///
/// # Safety
/// `fmt`/`data` valid for their lengths (or null with length 0).
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn nexusai_barcode_draw(
    left: u32,
    top: u32,
    width: u32,
    height: u32,
    fmt: *const u8,
    fmt_len: u32,
    data: *const u8,
    data_len: u32,
) -> i32 {
    // SAFETY: forwarded caller contract.
    let (format, payload) = unsafe { (name(fmt, fmt_len), bytes(data, data_len)) };
    match barcode_draw::draw(
        format,
        payload,
        left as usize,
        top as usize,
        width as usize,
        height as usize,
    ) {
        Ok(()) => 0,
        Err(e) => err(e),
    }
}

/// Encode without drawing: module matrix as `width*height` bytes of 0/1
/// (row-major) into `out`, dimensions into `dims[0..3]` = width, height,
/// quiet; the human-readable text into `text`.  Returns the module count,
/// or a negative error (`-8` when `out` is too small).
///
/// # Safety
/// Buffers valid for their capacities; `dims` writable for 3 u32s;
/// `text_len` writable.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn nexusai_barcode_matrix(
    fmt: *const u8,
    fmt_len: u32,
    data: *const u8,
    data_len: u32,
    out: *mut u8,
    out_cap: u32,
    dims: *mut u32,
    text: *mut u8,
    text_cap: u32,
    text_len: *mut u32,
) -> i32 {
    // SAFETY: forwarded caller contract.
    let (format, payload) = unsafe { (name(fmt, fmt_len), bytes(data, data_len)) };
    let sym = match barcode_draw::encode_named(format, payload) {
        Ok(s) => s,
        Err(e) => return err(e),
    };
    let n = sym.width * sym.height;
    if out.is_null() || n > out_cap as usize || dims.is_null() {
        return -8;
    }
    // SAFETY: capacity checked above; caller contract for the rest.
    unsafe {
        for y in 0..sym.height {
            for x in 0..sym.width {
                *out.add(y * sym.width + x) = u8::from(sym.get(x, y));
            }
        }
        let small = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
        *dims = small(sym.width);
        *dims.add(1) = small(sym.height);
        *dims.add(2) = small(sym.quiet);
        let t = sym.text.as_bytes();
        let tn = t.len().min(text_cap as usize);
        if !text.is_null() {
            core::ptr::copy_nonoverlapping(t.as_ptr(), text, tn);
        }
        if !text_len.is_null() {
            *text_len = u32::try_from(tn).unwrap_or(0);
        }
    }
    i32::try_from(n).unwrap_or(i32::MAX)
}

/// `"<code>: <message>"` for a negative return of the calls above.
///
/// # Safety
/// `out` valid for `cap` bytes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_barcode_error(num: i32, out: *mut u8, cap: u32) -> u32 {
    let msg = match num {
        -1 => "unknown-format: unknown barcode format (qr|code128|ean13|upca|datamatrix)",
        -2 => "empty: nothing to encode",
        -3 => "too-long: data does not fit this format",
        -4 => "bad-char: character not allowed in this format",
        -5 => "bad-length: wrong number of digits for this format",
        -6 => "bad-check-digit: check digit does not match",
        -7 => "too-small: box too small for this barcode",
        _ => "internal: barcode buffer too small",
    };
    let n = msg.len().min(cap as usize);
    if !out.is_null() {
        // SAFETY: caller contract; n <= cap.
        unsafe { core::ptr::copy_nonoverlapping(msg.as_ptr(), out, n) };
    }
    u32::try_from(n).unwrap_or(0)
}

/// Read a code from a frame.  `bpp` 1 = gray, 3 = packed RGB888.  On a read,
/// the text goes to `out` (at most `cap` bytes), `*fmt_out` is the format
/// (1 code128, 2 ean13, 3 upca, 4 qr) and the text length is returned; 0 = nothing
/// found in this frame (normal, call again with the next frame); negative =
/// the frame arguments are unusable.
///
/// # Safety
/// `frame` valid for `len` bytes, `out` for `cap`, `fmt_out` writable.
#[no_mangle]
pub unsafe extern "C" fn nexusai_barcode_scan(
    frame: *const u8,
    len: u32,
    w: u32,
    h: u32,
    bpp: u32,
    out: *mut u8,
    cap: u32,
    fmt_out: *mut u32,
) -> i32 {
    use crate::kernel::barcode::Format;
    use crate::kernel::barcode_scan::{scan_gray, scan_rgb};
    if frame.is_null() || out.is_null() || fmt_out.is_null() {
        return -1;
    }
    // SAFETY: forwarded caller contract.
    let data = unsafe { bytes(frame, len) };
    let (w, h) = (w as usize, h as usize);
    let res = match bpp {
        1 => scan_gray(data, w, h),
        3 => scan_rgb(data, w, h),
        _ => return -1,
    };
    match res {
        Err(_) => -1,
        Ok(None) => 0,
        Ok(Some(s)) => {
            let n = s.text.len().min(cap as usize);
            // SAFETY: n <= cap; `fmt_out` writable per the contract.
            unsafe {
                core::ptr::copy_nonoverlapping(s.text.as_ptr(), out, n);
                *fmt_out = match s.format {
                    Format::Code128 => 1,
                    Format::Ean13 => 2,
                    Format::UpcA => 3,
                    _ => 4,
                };
            }
            i32::try_from(n).unwrap_or(0)
        }
    }
}
