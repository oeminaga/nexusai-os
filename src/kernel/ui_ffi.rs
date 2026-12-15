//! C ABI for the `_gui.ui_*` natives (2026-11-03, NXUI phase 2).
//!
//! `micropython_port/nexusai_mp.c` wraps these into Python callables.  The
//! C side owns object construction; strings come back through
//! caller-provided buffers (cut on a char boundary when too small) so no
//! allocation crosses the boundary.  All behaviour lives in `ui_engine`.
//!
//! Return conventions: `-1` = bad or stale handle, `-2` = argument not
//! UTF-8; the per-function docs give the rest.

use super::ui_engine;

/// Borrow a UTF-8 argument.
///
/// # Safety
/// `p` must point to `len` readable bytes (or be null with `len == 0`).
unsafe fn arg<'a>(p: *const u8, len: u32) -> Option<&'a str> {
    if p.is_null() {
        return (len == 0).then_some("");
    }
    let len = usize::try_from(len).ok()?;
    // SAFETY: the caller guarantees `len` readable bytes at `p`.
    core::str::from_utf8(unsafe { core::slice::from_raw_parts(p, len) }).ok()
}

/// Copy `s` into `dst[..cap]`, cut on a char boundary; store the length.
///
/// # Safety
/// `dst` must be writable for `cap` bytes and `out_len` writable (either
/// may be null, in which case nothing is written there).
unsafe fn put(dst: *mut u8, cap: u32, out_len: *mut u32, s: &str) {
    let cap = usize::try_from(cap).unwrap_or(0);
    let mut n = s.len().min(cap);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    if !dst.is_null() && n > 0 {
        // SAFETY: `n <= cap` bytes into a buffer the caller sized at `cap`.
        unsafe { core::ptr::copy_nonoverlapping(s.as_ptr(), dst, n) };
    }
    if !out_len.is_null() {
        // SAFETY: caller-provided out-pointer.
        unsafe { *out_len = u32::try_from(n).unwrap_or(0) };
    }
}

/// `ui_load`: handle (≥ 0), or -1 with the parser message in `err`.
///
/// # Safety
/// Pointer/length pairs as for [`arg`] and [`put`].
#[no_mangle]
pub unsafe extern "C" fn nexusai_ui_load(
    src: *const u8,
    src_len: u32,
    native_draw: u32,
    err: *mut u8,
    err_cap: u32,
    err_len: *mut u32,
) -> i64 {
    // SAFETY: forwarded caller contract.
    let Some(text) = (unsafe { arg(src, src_len) }) else {
        unsafe { put(err, err_cap, err_len, "line 0: not-utf8") };
        return -1;
    };
    match ui_engine::load(text, native_draw != 0) {
        Ok(h) => i64::from(h),
        Err(message) => {
            // SAFETY: forwarded caller contract.
            unsafe { put(err, err_cap, err_len, &message) };
            -1
        }
    }
}

/// `ui_poll`: 1 = an event was written, 0 = nothing happened, -1 = bad handle.
///
/// # Safety
/// Each buffer/length triple as for [`put`].
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn nexusai_ui_poll(
    h: u32,
    kind: *mut u8,
    kind_cap: u32,
    kind_len: *mut u32,
    id: *mut u8,
    id_cap: u32,
    id_len: *mut u32,
    handler: *mut u8,
    handler_cap: u32,
    handler_len: *mut u32,
) -> i32 {
    match ui_engine::poll(h) {
        Err(()) => -1,
        Ok(None) => 0,
        Ok(Some(ev)) => {
            // SAFETY: forwarded caller contract.
            unsafe {
                put(kind, kind_cap, kind_len, ev.kind);
                put(id, id_cap, id_len, &ev.id);
                put(handler, handler_cap, handler_len, &ev.handler);
            }
            1
        }
    }
}

/// `ui_get`: 1 = value written, 0 = no such id, -1 / -2 as usual.
///
/// # Safety
/// As for [`arg`] and [`put`].
#[no_mangle]
pub unsafe extern "C" fn nexusai_ui_get(
    h: u32,
    id: *const u8,
    id_len: u32,
    out: *mut u8,
    out_cap: u32,
    out_len: *mut u32,
) -> i32 {
    // SAFETY: forwarded caller contract.
    let Some(id) = (unsafe { arg(id, id_len) }) else {
        return -2;
    };
    match ui_engine::get(h, id) {
        Err(()) => -1,
        Ok(None) => 0,
        Ok(Some(v)) => {
            // SAFETY: forwarded caller contract.
            unsafe { put(out, out_cap, out_len, &v) };
            1
        }
    }
}

/// `ui_set`: 0 ok, 1 no-such-id, 2 read-only, 3 bad-value, -1 / -2 as usual.
///
/// # Safety
/// As for [`arg`].
#[no_mangle]
pub unsafe extern "C" fn nexusai_ui_set(
    h: u32,
    id: *const u8,
    id_len: u32,
    value: *const u8,
    value_len: u32,
) -> i32 {
    // SAFETY: forwarded caller contract.
    let (Some(id), Some(value)) = (unsafe { arg(id, id_len) }, unsafe { arg(value, value_len) })
    else {
        return -2;
    };
    match ui_engine::set(h, id, value) {
        Err(()) => -1,
        Ok(Ok(())) => 0,
        Ok(Err("no-such-id")) => 1,
        Ok(Err("read-only")) => 2,
        Ok(Err(_)) => 3,
    }
}

/// `ui_set_frame`: push camera pixels into `camera` widget `id`.  0 ok,
/// 1 no-such-id, 2 not a camera widget, 3 bad frame (size / channels / byte
/// count), -1 / -2 as usual.  The kernel copies the bytes; the caller keeps
/// its buffer.
///
/// # Safety
/// `id` valid for `id_len` bytes, `data` for `data_len`.
#[no_mangle]
pub unsafe extern "C" fn nexusai_ui_set_frame(
    h: u32,
    id: *const u8,
    id_len: u32,
    data: *const u8,
    data_len: u32,
    w: u32,
    hgt: u32,
    channels: u32,
) -> i32 {
    if data.is_null() {
        return -2;
    }
    // SAFETY: forwarded caller contract.
    let Some(id) = (unsafe { arg(id, id_len) }) else {
        return -2;
    };
    // SAFETY: `data` is non-null and valid for `data_len` bytes (caller).
    let bytes = unsafe { core::slice::from_raw_parts(data, data_len as usize) };
    match ui_engine::set_frame(h, id, bytes, w as usize, hgt as usize, channels as usize) {
        Err(()) => -1,
        Ok(Ok(())) => 0,
        Ok(Err("no-such-id")) => 1,
        Ok(Err("bad-kind")) => 2,
        Ok(Err(_)) => 3,
    }
}

/// `ui_focus`: 0 ok, 1 no-such-id, 2 not focusable, -1 / -2 as usual.
///
/// # Safety
/// As for [`arg`].
#[no_mangle]
pub unsafe extern "C" fn nexusai_ui_focus(h: u32, id: *const u8, id_len: u32) -> i32 {
    // SAFETY: forwarded caller contract.
    let Some(id) = (unsafe { arg(id, id_len) }) else {
        return -2;
    };
    match ui_engine::focus(h, id) {
        Err(()) => -1,
        Ok(Ok(())) => 0,
        Ok(Err("no-such-id")) => 1,
        Ok(Err(_)) => 2,
    }
}

/// `ui_close`: idempotent.
#[no_mangle]
pub extern "C" fn nexusai_ui_close(h: u32) {
    ui_engine::close(h);
}

/// `ui_dirty`: number of node indices written to `out` (≤ `cap`), or -1.
///
/// # Safety
/// `out` writable for `cap` u32s.
#[no_mangle]
pub unsafe extern "C" fn nexusai_ui_dirty(h: u32, out: *mut u32, cap: u32) -> i32 {
    let Ok(list) = ui_engine::dirty(h) else {
        return -1;
    };
    let cap = usize::try_from(cap).unwrap_or(0);
    let n = list.len().min(cap);
    if !out.is_null() {
        for (i, idx) in list.iter().take(n).enumerate() {
            // SAFETY: `i < n <= cap` into a caller buffer of `cap` u32s.
            unsafe { *out.add(i) = u32::try_from(*idx).unwrap_or(u32::MAX) };
        }
    }
    i32::try_from(n).unwrap_or(0)
}

/// `ui_node`: 1 = written, 0 = no such node, -1 = bad handle.  `rect`
/// receives x, y, w, h; `flags` bit 0 = focused, bit 1 = on.
///
/// # Safety
/// Buffer triples as for [`put`]; `rect` writable for 4 i32s; `flags`
/// writable.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn nexusai_ui_node(
    h: u32,
    idx: u32,
    kind: *mut u8,
    kind_cap: u32,
    kind_len: *mut u32,
    id: *mut u8,
    id_cap: u32,
    id_len: *mut u32,
    text: *mut u8,
    text_cap: u32,
    text_len: *mut u32,
    value: *mut u8,
    value_cap: u32,
    value_len: *mut u32,
    rect: *mut i32,
    flags: *mut u32,
) -> i32 {
    let Ok(view) = ui_engine::node(h, usize::try_from(idx).unwrap_or(usize::MAX)) else {
        return -1;
    };
    let Some(v) = view else {
        return 0;
    };
    // SAFETY: forwarded caller contract.
    unsafe {
        put(kind, kind_cap, kind_len, v.kind);
        put(id, id_cap, id_len, &v.id);
        put(text, text_cap, text_len, &v.text);
        put(value, value_cap, value_len, &v.value);
        if !rect.is_null() {
            *rect = v.rect.x;
            *rect.add(1) = v.rect.y;
            *rect.add(2) = v.rect.w;
            *rect.add(3) = v.rect.h;
        }
        if !flags.is_null() {
            *flags = u32::from(v.focused) | (u32::from(v.on) << 1);
        }
    }
    1
}

/// `_gui.ui_draw_barcode(h, id)`: draw barcode widget `id` natively (the
/// Python renderer's path; the node tuple carries no `format=`).  1 drawn,
/// 0 no barcode with that id, -1 bad handle.
///
/// # Safety
/// `id` valid for `id_len` bytes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_ui_draw_barcode(h: u32, id: *const u8, id_len: u32) -> i32 {
    if id.is_null() {
        return 0;
    }
    // SAFETY: caller contract.
    let bytes = unsafe { core::slice::from_raw_parts(id, id_len as usize) };
    let Ok(id) = core::str::from_utf8(bytes) else {
        return 0;
    };
    match ui_engine::draw_barcode(h, id) {
        Ok(true) => 1,
        Ok(false) => 0,
        Err(()) => -1,
    }
}
