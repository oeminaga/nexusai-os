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

/// `_gui.draw_live(x, y, w, h, shapes, flags)` (2026-12-18): the open
/// camera's newest frame fitted into the box with `shapes` (the
/// `ui_overlay` text form) drawn over it - the `gui` toolkit's `LiveView`.
/// `flags` bit 0 = cover (fill the box, crop), bit 1 = mirror.  1 a picture
/// was drawn, 0 no camera or no picture yet (box black), -1 `shapes` is not
/// a drawing or not UTF-8.
///
/// # Safety
/// `shapes` valid for `shapes_len` bytes (may be null when the length is 0).
#[no_mangle]
pub unsafe extern "C" fn nexusai_gui_draw_live(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shapes: *const u8,
    shapes_len: u32,
    flags: u32,
) -> i32 {
    // An empty box = the widget is gone: give the screen back to the GUI.
    if w <= 0 || h <= 0 {
        ui_engine::live_camera_closed();
        return 0;
    }
    let bytes: &[u8] = if shapes.is_null() || shapes_len == 0 {
        &[]
    } else {
        // SAFETY: caller contract.
        unsafe { core::slice::from_raw_parts(shapes, shapes_len as usize) }
    };
    let Ok(text) = core::str::from_utf8(bytes) else {
        return -1;
    };
    match ui_engine::draw_live_camera(x, y, w, h, text, flags & 1 != 0, flags & 2 != 0) {
        Ok(true) => 1,
        Ok(false) => 0,
        Err(()) => -1,
    }
}

/// `_gui.live_run(x, y, w, h, shapes, flags, budget_ms, seen_x, seen_y,
/// seen_btns)` (2026-12-19, owner: "camera stream does great, I want the
/// same experience" - the toolkit's loop ran a whole-scene redraw around
/// every frame: a 4K clear and a 4K scene copy).  The frame loop of
/// `camera stream`, here: frames of the open camera are shown one after
/// another, with the drawing, WITHOUT returning to Python, until
/// `budget_ms` passed (the app's next timer), a key is waiting or a mouse
/// button changed.  Pure pointer motion moves the hardware pointer and
/// stays in the loop, as `_gui.idle_wait` does.  The source sets the pace:
/// the frame read waits for the next frame.
///
/// Returns the frames shown; 0 = no camera or no picture (the caller waits
/// its own way, this never spins); -1 = `shapes` is not a drawing.
/// BOARD-UNVERIFIED.
///
/// # Safety
/// `shapes` valid for `shapes_len` bytes (may be null when the length is 0).
#[no_mangle]
pub unsafe extern "C" fn nexusai_gui_live_run(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    shapes: *const u8,
    shapes_len: u32,
    flags: u32,
    budget_ms: u32,
    seen_x: u32,
    seen_y: u32,
    seen_btns: u32,
) -> i32 {
    let bytes: &[u8] = if shapes.is_null() || shapes_len == 0 {
        &[]
    } else {
        // SAFETY: caller contract.
        unsafe { core::slice::from_raw_parts(shapes, shapes_len as usize) }
    };
    let Ok(text) = core::str::from_utf8(bytes) else {
        return -1;
    };
    let Ok(overlay) = ui_engine::live_overlay(text) else {
        return -1;
    };
    let inner = ui_engine::live_rect(x, y, w, h);
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let deadline = crate::arch::aarch64::counter_value()
        .wrapping_add((freq / 1000).saturating_mul(u64::from(budget_ms.min(100))));
    let mut seen = ui_engine::live_input_pack(seen_x, seen_y, seen_btns);
    // Once per call (the app's timer rate), not per frame: SSH and the
    // listeners stay served while the picture runs.
    // The script's time is over: this loop shows the frames again.
    ui_engine::live_keep_off();
    // The service pump, at most every 50 ms and AFTER a frame was shown
    // (2026-12-20: at entry it stood in the same gap as the script's own
    // time; here it uses the wait for the next source frame).
    let pump = || {
        use core::sync::atomic::{AtomicU64, Ordering};
        static LAST_PUMP: AtomicU64 = AtomicU64::new(0);
        let now = crate::arch::aarch64::counter_value();
        if now.wrapping_sub(LAST_PUMP.load(Ordering::Relaxed)) >= freq / 20 {
            LAST_PUMP.store(now, Ordering::Relaxed);
            crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::GuiEventLoop);
        }
    };
    let mut frames = 0;
    loop {
        let t0 = crate::arch::aarch64::counter_value();
        // A picture that goes through the window's pixel buffer (every
        // route but the direct one): rows and words as ONE present.
        // Without the batch the rows were flushed first and the words
        // after them, and with a slow step in between (2026-12-19: a model
        // run inline in the pump) the screen showed the picture without
        // its words most of the time.
        let batch = !ui_engine::live_direct();
        if batch {
            crate::drivers::vga::begin_frame();
        }
        let shown =
            ui_engine::draw_live_parsed(inner, overlay.as_ref(), flags & 1 != 0, flags & 2 != 0);
        if batch {
            crate::drivers::vga::end_frame();
        }
        if !shown {
            pump();
            return frames;
        }
        frames += 1;
        if frames == 1 {
            pump();
        }
        // A draw that came back within 2 ms neither waited for a frame nor
        // moved one (a source with no new frame yet): sleep to the next
        // tick instead of drawing the same picture in a tight loop.
        if crate::arch::aarch64::counter_value().wrapping_sub(t0) < freq / 500 {
            crate::arch::aarch64::wait_for_event();
        }
        if ui_engine::live_input_wake(&mut seen)
            || crate::arch::aarch64::counter_value() >= deadline
        {
            // While the script runs, the VM hook shows the frames of a
            // whole-screen direct picture (un-mirrored: the direct route).
            if ui_engine::live_direct() && flags & 2 == 0 {
                ui_engine::live_keep(inner, overlay.as_ref(), flags & 1 != 0);
            }
            return frames;
        }
    }
}
