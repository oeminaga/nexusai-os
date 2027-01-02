//! C ABI for the `MicroPython` `_img` natives (2026-12-08): the image
//! operations of `img_ops.rs` run as row bands on the `llm_workers` pool, so
//! one Python call (`cv2.resize`, `cv2.blur`, ...) uses every core. Python
//! on the device is single-threaded; this is where frame processing gets its
//! parallelism.
//!
//! The pool is shared with the LLM. The kernel is cooperative, so a call
//! from Python never overlaps a generation on the calling core; when the
//! pool refuses a job (single-core build, `npu pool off`, pool busy) the
//! same bands run serially here and give the same bytes.
//!
//! Return values: 0 (or a byte count) = done, -1 = bad arguments, -2 = no
//! memory for a temporary. Outputs are caller-allocated and sized exactly.
//!
//! BOARD-UNVERIFIED: no QEMU gate runs the pool (`qemu-hvf` is single-core),
//! so the parallel path has only been compiled; the band arithmetic is
//! host-tested in `img_ops_tests`.

use crate::kernel::img_ops as ops;

/// # Safety
/// `ptr` valid for `len` bytes of reads, or `len` 0.
unsafe fn rd<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: caller contract.
        unsafe { core::slice::from_raw_parts(ptr, len) }
    }
}

/// # Safety
/// `ptr` valid for `len` bytes of writes, or `len` 0, and not aliased.
unsafe fn wr<'a>(ptr: *mut u8, len: usize) -> &'a mut [u8] {
    if ptr.is_null() || len == 0 {
        &mut []
    } else {
        // SAFETY: caller contract.
        unsafe { core::slice::from_raw_parts_mut(ptr, len) }
    }
}

type BandFn<'a> = &'a (dyn Fn(usize, usize, &mut [u8]) + Sync);

struct Bands<'a> {
    f: BandFn<'a>,
    out: usize,
    unit_bytes: usize,
    units: usize,
    per_tile: usize,
}

fn tile(b: &Bands, i: usize) {
    let u0 = i * b.per_tile;
    let u1 = (u0 + b.per_tile).min(b.units);
    if u0 >= u1 {
        return;
    }
    // SAFETY: tiles are disjoint unit ranges of the one output buffer
    // `bands` was given, which outlives the dispatch.
    let band = unsafe {
        core::slice::from_raw_parts_mut(
            (b.out + u0 * b.unit_bytes) as *mut u8,
            (u1 - u0) * b.unit_bytes,
        )
    };
    (b.f)(u0, u1, band);
}

/// Run `f(u0, u1, band)` over `out` cut into `per_tile`-unit bands, each
/// unit `unit_bytes` of output. `out.len()` is a whole number of units.
fn bands(out: &mut [u8], unit_bytes: usize, per_tile: usize, f: BandFn) {
    if unit_bytes == 0 || per_tile == 0 {
        return;
    }
    let units = out.len() / unit_bytes;
    let b = Bands {
        f,
        out: out.as_mut_ptr() as usize,
        unit_bytes,
        units,
        per_tile,
    };
    let tiles = units.div_ceil(per_tile);
    if crate::kernel::llm_workers::parallel_for_each(tiles, 1, 2, &b, tile).is_err() {
        f(0, units, out);
    }
}

/// `out` = the `w` x `h` B,G,R frame `src` (rows `pitch` bytes apart)
/// scaled to `dw` x `dh` packed R,G,B (`img_ops::resize_bgr_to_rgb_rows`),
/// as row bands on the worker pool (serial when the pool refuses). False
/// when the sizes do not fit. For the HDMI camera at an operator-chosen
/// size (2026-12-17).
#[allow(clippy::too_many_arguments)]
pub fn resize_bgr_to_rgb_into(
    src: &[u8],
    pitch: usize,
    w: usize,
    h: usize,
    dw: usize,
    dh: usize,
    out: &mut [u8],
) -> bool {
    let Some(n) = ops::frame_len(dw, dh, 3) else {
        return false;
    };
    if w == 0 || h == 0 || pitch < w * 3 || src.len() < pitch * (h - 1) + w * 3 || out.len() < n {
        return false;
    }
    let out = &mut out[..n];
    let f = |y0: usize, y1: usize, band: &mut [u8]| {
        ops::resize_bgr_to_rgb_rows(src, pitch, w, h, dw, dh, y0, y1, band);
    };
    bands(out, dw * 3, ops::BAND_ROWS, &f);
    true
}

/// `out` = the `w` x `h` RGB888 frame `src` in display orientation `mode`
/// (`img_ops::orient_rows`), as row bands on the worker pool.  False when
/// the sizes do not match.  For the camera view's display copy only.
pub fn orient_into(src: &[u8], w: usize, h: usize, mode: u8, out: &mut [u8]) -> bool {
    let Some(n) = ops::frame_len(w, h, 3) else {
        return false;
    };
    if !ops::orient_ok(mode) || src.len() < n || out.len() < n {
        return false;
    }
    let out = &mut out[..n];
    let f = |y0: usize, y1: usize, band: &mut [u8]| {
        ops::orient_rows(src, w, h, 3, mode, y0, y1, band);
    };
    bands(out, w * 3, 64, &f);
    true
}

/// Colour conversion. `code`: 0 = swap red and blue, 1 = RGB to grey,
/// 2 = BGR to grey, 3 = grey to three channels. `out_len` must be the exact
/// result size.
///
/// # Safety
/// `src` valid for `len` reads, `out` for `out_len` writes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_img_convert(
    src: *const u8,
    len: u32,
    code: u32,
    out: *mut u8,
    out_len: u32,
) -> i32 {
    let (len, out_len) = (len as usize, out_len as usize);
    // (input bytes, output bytes) per pixel.
    let (ib, ob) = match code {
        0 => (3, 3),
        1 | 2 => (3, 1),
        3 => (1, 3),
        _ => return -1,
    };
    if len == 0 || len % ib != 0 || out_len != len / ib * ob {
        return -1;
    }
    // SAFETY: caller contract.
    let (s, o) = unsafe { (rd(src, len), wr(out, out_len)) };
    let px = ops::BAND_BYTES / 3;
    bands(o, ob, px, &|p0, p1, band| {
        let part = &s[p0 * ib..p1 * ib];
        match code {
            0 => ops::swap_rb(part, band),
            1 => ops::to_gray(part, band, false),
            2 => ops::to_gray(part, band, true),
            _ => ops::gray_to_rgb(part, band),
        }
    });
    0
}

/// Per-byte threshold (`img_ops::THRESH_*`); `out` holds `len` bytes.
///
/// # Safety
/// `src` valid for `len` reads, `out` for `len` writes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_img_threshold(
    src: *const u8,
    len: u32,
    thresh: u32,
    maxval: u32,
    kind: u32,
    out: *mut u8,
) -> i32 {
    let len = len as usize;
    if len == 0 || kind > ops::THRESH_TOZERO_INV {
        return -1;
    }
    let (t, m) = (thresh.min(255) as u8, maxval.min(255) as u8);
    // SAFETY: caller contract.
    let (s, o) = unsafe { (rd(src, len), wr(out, len)) };
    bands(o, 1, ops::BAND_BYTES, &|b0, b1, band| {
        let _ = ops::threshold(&s[b0..b1], band, t, m, kind);
    });
    0
}

/// Per-byte absolute difference of two equal-sized buffers.
///
/// # Safety
/// `a`, `b` valid for `len` reads, `out` for `len` writes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_img_absdiff(
    a: *const u8,
    b: *const u8,
    len: u32,
    out: *mut u8,
) -> i32 {
    let len = len as usize;
    if len == 0 {
        return -1;
    }
    // SAFETY: caller contract.
    let (x, y, o) = unsafe { (rd(a, len), rd(b, len), wr(out, len)) };
    bands(o, 1, ops::BAND_BYTES, &|b0, b1, band| {
        ops::absdiff(&x[b0..b1], &y[b0..b1], band);
    });
    0
}

/// Copy the `cw` x `chh` window at (`x`, `y`); `out` holds `cw*chh*ch`.
///
/// # Safety
/// `src` valid for `len` reads, `out` for `cw*chh*ch` writes.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn nexusai_img_crop(
    src: *const u8,
    len: u32,
    w: u32,
    h: u32,
    ch: u32,
    x: u32,
    y: u32,
    cw: u32,
    chh: u32,
    out: *mut u8,
) -> i32 {
    let (w, h, ch) = (w as usize, h as usize, ch as usize);
    let (x, y, cw, chh) = (x as usize, y as usize, cw as usize, chh as usize);
    if ops::frame_len(w, h, ch) != Some(len as usize)
        || cw == 0
        || chh == 0
        || x.saturating_add(cw) > w
        || y.saturating_add(chh) > h
    {
        return -1;
    }
    // SAFETY: caller contract.
    let (s, o) = unsafe { (rd(src, len as usize), wr(out, cw * chh * ch)) };
    bands(o, cw * ch, ops::BAND_ROWS, &|y0, y1, band| {
        ops::crop_rows(s, w, ch, x, y, cw, y0, y1, band);
    });
    0
}

#[allow(clippy::too_many_arguments)]
fn resize_into(
    s: &[u8],
    w: usize,
    h: usize,
    ch: usize,
    dw: usize,
    dh: usize,
    bil: bool,
    o: &mut [u8],
) {
    bands(o, dw * ch, ops::BAND_ROWS, &|y0, y1, band| {
        ops::resize_rows(s, w, h, ch, dw, dh, bil, y0, y1, band);
    });
}

/// Resize to `dw` x `dh` (`bilinear` 0 = nearest); `out` holds `dw*dh*ch`.
///
/// # Safety
/// `src` valid for `len` reads, `out` for `dw*dh*ch` writes.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn nexusai_img_resize(
    src: *const u8,
    len: u32,
    w: u32,
    h: u32,
    ch: u32,
    dw: u32,
    dh: u32,
    bilinear: u32,
    out: *mut u8,
) -> i32 {
    let (w, h, ch, dw, dh) = (
        w as usize,
        h as usize,
        ch as usize,
        dw as usize,
        dh as usize,
    );
    let Some(olen) = ops::frame_len(dw, dh, ch) else {
        return -1;
    };
    if ops::frame_len(w, h, ch) != Some(len as usize) {
        return -1;
    }
    // SAFETY: caller contract.
    let (s, o) = unsafe { (rd(src, len as usize), wr(out, olen)) };
    resize_into(s, w, h, ch, dw, dh, bilinear != 0, o);
    0
}

/// `k` x `k` box blur (odd `k` up to `img_ops::BLUR_MAX`), edges repeated;
/// `out` holds `len` bytes. Needs one frame-sized temporary.
///
/// # Safety
/// `src` valid for `len` reads, `out` for `len` writes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_img_blur(
    src: *const u8,
    len: u32,
    w: u32,
    h: u32,
    ch: u32,
    k: u32,
    out: *mut u8,
) -> i32 {
    let (len, w, h, ch, k) = (
        len as usize,
        w as usize,
        h as usize,
        ch as usize,
        k as usize,
    );
    if ops::frame_len(w, h, ch) != Some(len) || !ops::blur_k_ok(k) {
        return -1;
    }
    // SAFETY: caller contract.
    let (s, o) = unsafe { (rd(src, len), wr(out, len)) };
    let mut tmp: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    if tmp.try_reserve_exact(len).is_err() {
        return -2;
    }
    tmp.resize(len, 0);
    bands(&mut tmp, w * ch, ops::BAND_ROWS, &|y0, y1, band| {
        ops::blur_h_rows(s, w, ch, k, y0, y1, band);
    });
    let t = &tmp[..];
    bands(o, w * ch, ops::BAND_ROWS, &|y0, y1, band| {
        ops::blur_v_rows(t, w, h, ch, k, y0, y1, band);
    });
    0
}

/// 256-bin histogram of channel `channel` (`ch` bytes per pixel) into
/// `out[0..256]`.
///
/// # Safety
/// `src` valid for `len` reads, `out` for 256 `u32` writes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_img_hist(
    src: *const u8,
    len: u32,
    ch: u32,
    channel: u32,
    out: *mut u32,
) -> i32 {
    let (len, ch, channel) = (len as usize, ch as usize, channel as usize);
    if !(ch == 1 || ch == 3) || channel >= ch || len == 0 || len % ch != 0 || out.is_null() {
        return -1;
    }
    // SAFETY: caller contract.
    let s = unsafe { rd(src, len) };
    // One private 256-bin table per band (1 KiB each), summed afterwards.
    const PARTS: usize = 32;
    const BIN_BYTES: usize = 256 * 4;
    let px = len / ch;
    let per = px.div_ceil(PARTS).max(1);
    let parts = px.div_ceil(per);
    let mut tables = [0u8; PARTS * BIN_BYTES];
    bands(
        &mut tables[..parts * BIN_BYTES],
        BIN_BYTES,
        1,
        &|p0, p1, band| {
            for (i, p) in (p0..p1).enumerate() {
                let mut hist = [0u32; 256];
                let end = ((p + 1) * per).min(px);
                ops::histogram(&s[p * per * ch..end * ch], ch, channel, &mut hist);
                for (j, v) in hist.iter().enumerate() {
                    let at = i * BIN_BYTES + j * 4;
                    band[at..at + 4].copy_from_slice(&v.to_ne_bytes());
                }
            }
        },
    );
    let mut total = [0u32; 256];
    for part in tables[..parts * BIN_BYTES].chunks_exact(BIN_BYTES) {
        for (j, b) in part.chunks_exact(4).enumerate() {
            total[j] += u32::from_ne_bytes([b[0], b[1], b[2], b[3]]);
        }
    }
    // SAFETY: caller contract (256 u32).
    unsafe { core::ptr::copy_nonoverlapping(total.as_ptr(), out, 256) };
    0
}

/// A FRESH frame of USB camera `k`, resized (bilinear) to `dw` x `dh` RGB888
/// straight from the camera buffer into `out` (`dw*dh*3` bytes) - the
/// two-camera helper's per-camera step: no full-size copy into Python.
/// Returns 1 = written, 0 = no new frame yet, -1 = camera absent or bad
/// size.
///
/// # Safety
/// `out` valid for `dw*dh*3` writes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_img_usb_resized(k: u32, dw: u32, dh: u32, out: *mut u8) -> i32 {
    #[cfg(feature = "usb-uvc")]
    {
        let (k, dw, dh) = (k as usize, dw as usize, dh as usize);
        let Some(olen) = ops::frame_len(dw, dh, 3) else {
            return -1;
        };
        if !crate::drivers::usb_uvc::present(k) {
            return -1;
        }
        #[cfg(feature = "usb-host")]
        crate::drivers::usb_xhci::poll();
        let Some((frame, w, h)) = crate::drivers::camera::read_usb_frame_of(k) else {
            return 0;
        };
        crate::kernel::live_content::mark(crate::kernel::live_content::Kind::Video);
        // SAFETY: caller contract.
        let o = unsafe { wr(out, olen) };
        resize_into(frame, w, h, 3, dw, dh, true, o);
        return 1;
    }
    #[allow(unreachable_code)]
    {
        let _ = (k, dw, dh, out);
        -1
    }
}

// ---------------------------------------------------------------------------
// Detections for Python (2026-12-09, real-time detection M1 task 6).  The
// readers below are READ ONLY; starting and stopping are the two natives at
// the end of this file (`nexusai_det_on|off`, 2027-01-01).  `try_lock` throughout, so the
// VM never blocks on the pipeline; on contention the previous copy is served
// while it is younger than `det_svc::STALE_MS`.  No heap: the caller owns the
// output buffers.  Detection aid only; never a diagnosis.

use crate::kernel::det_pipeline::Detections;
use crate::kernel::det_svc;

/// (session, result): a copy from another `detect on/off` session is never served.
static DET_CACHE: spin::Mutex<Option<(u64, Detections)>> = spin::Mutex::new(None);

/// Newest detections. `hdr` = [seq, age_ms, n]; `boxes` = n x 6 u16
/// (x, y, w, h, class, score x 1000), room for 100 boxes. Returns n (>= 0),
/// or -1 when detection is off or the result is withdrawn / absent.
///
/// # Safety
/// `hdr` valid for 3 u64 writes, `boxes` for 600 u16 writes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_det_latest(hdr: *mut u64, boxes: *mut u16) -> i32 {
    if hdr.is_null() || boxes.is_null() {
        return -1;
    }
    let now = crate::kernel::wallclock::monotonic_ms();
    let sess = det_svc::session();
    let d = match det_svc::latest() {
        Some(d) => {
            if det_svc::session() != sess {
                return -1;
            }
            if let Some(mut c) = DET_CACHE.try_lock() {
                *c = Some((sess, d));
            }
            d
        }
        None => {
            if !det_svc::is_on() {
                if let Some(mut c) = DET_CACHE.try_lock() {
                    *c = None;
                }
                return -1;
            }
            // Contended read: serve the previous copy while it is fresh.
            match DET_CACHE.try_lock().and_then(|c| *c) {
                Some((cs, c)) if cs == sess && now.saturating_sub(c.t_ms) <= det_svc::STALE_MS => c,
                _ => return -1,
            }
        }
    };
    let age = now.saturating_sub(d.t_ms);
    if age > det_svc::STALE_MS {
        return -1;
    }
    let n = d.n.min(d.boxes.len());
    // SAFETY: caller contract.
    unsafe {
        *hdr = d.seq;
        *hdr.add(1) = age;
        *hdr.add(2) = n as u64;
        for (i, b) in d.boxes[..n].iter().enumerate() {
            let o = boxes.add(i * 6);
            *o = b.x;
            *o.add(1) = b.y;
            *o.add(2) = b.w;
            *o.add(3) = b.h;
            *o.add(4) = b.class;
            *o.add(5) = b.score_x1000;
        }
    }
    n as i32
}

/// `out` = [state, reason, captured, detected, dropped, failed]; state 0 off,
/// 1 running, 2 ai_paused, 3 unknown; reason 0 none, 1 off, 2 busy, 3/4 stale.
///
/// # Safety
/// `out` valid for 6 u64 writes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_det_status(out: *mut u64) -> i32 {
    if out.is_null() {
        return -1;
    }
    let (st, why, s) = det_svc::py_snapshot();
    // SAFETY: caller contract.
    unsafe {
        *out = u64::from(st);
        *out.add(1) = u64::from(why);
        *out.add(2) = s.captured;
        *out.add(3) = s.detected;
        *out.add(4) = s.dropped;
        *out.add(5) = s.failed;
    }
    0
}

// Segmentation for Python (2026-12-09, real-time detection M1 task 8).  Same
// rules as `nexusai_det_latest`: READ ONLY, try_lock, a copy from another
// session never served, withdrawn after `det_svc::STALE_MS`; on contention
// the previous copy of the same session is served while it is fresh.  No
// heap: the cache is static and the caller owns the output buffer.

use crate::kernel::det_seg::{MaskSet, MAP_LEN};

/// (session, valid, copy) of the last class map served.
static SEG_CACHE: spin::Mutex<(u64, bool, MaskSet)> =
    spin::Mutex::new((0, false, MaskSet::empty()));

/// Newest class map.  `hdr` = [seq, age_ms, w, h]; `classes` = w x h class
/// bytes, row-major (room for `MAP_LEN`).  Returns 0, or -1 when detection
/// is off, seg is not enabled, or the result is absent / withdrawn.
///
/// # Safety
/// `hdr` valid for 4 u64 writes, `classes` for `MAP_LEN` u8 writes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_seg_latest(hdr: *mut u64, classes: *mut u8) -> i32 {
    if hdr.is_null() || classes.is_null() {
        return -1;
    }
    let sess = det_svc::session();
    let Some(mut c) = SEG_CACHE.try_lock() else {
        return -1; // another reader holds the cache this instant
    };
    match det_svc::seg_latest_into(&mut c.2) {
        Ok(_) if det_svc::session() == sess => {
            c.0 = sess;
            c.1 = true;
        }
        Ok(_) => {
            c.1 = false;
            return -1;
        }
        Err("busy") => {
            if !(c.1 && c.0 == sess) {
                return -1;
            }
        }
        Err(_) => {
            c.1 = false;
            return -1;
        }
    }
    let age = crate::kernel::wallclock::monotonic_ms().saturating_sub(c.2.t_ms);
    if age > det_svc::STALE_MS {
        return -1;
    }
    // SAFETY: caller contract.
    unsafe {
        *hdr = c.2.seq;
        *hdr.add(1) = age;
        *hdr.add(2) = u64::from(c.2.w);
        *hdr.add(3) = u64::from(c.2.h);
        core::ptr::copy_nonoverlapping(c.2.classes.as_ptr(), classes, MAP_LEN);
    }
    0
}

// Generated text for Python (2026-12-09, real-time detection M1 task 9).
// Same rules as `nexusai_det_latest`: READ ONLY, try_lock, a copy from
// another session never served; withdrawn after the caption's own limit
// `det_caption::stale_ms(every)` = max(500 ms, 3 x txtevery_ms); on
// contention the previous copy of the same session is served while fresh.
// The text is handed to the script only - never logged here.

use crate::kernel::det_caption::{Caption, TEXT_CAP};

/// (session, freshness limit ms, copy) of the last caption served.
static CAP_CACHE: spin::Mutex<Option<(u64, u64, Caption)>> = spin::Mutex::new(None);

/// Newest caption.  `hdr` = [seq, age_ms, len]; `text` = len ASCII bytes
/// (room for `TEXT_CAP`).  Returns len (> 0), or -1 when detection is off,
/// txt is not enabled, or the caption is absent / withdrawn.
///
/// # Safety
/// `hdr` valid for 3 u64 writes, `text` for `TEXT_CAP` u8 writes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_det_caption(hdr: *mut u64, text: *mut u8) -> i32 {
    if hdr.is_null() || text.is_null() {
        return -1;
    }
    let sess = det_svc::session();
    let (c, limit) = match det_svc::caption_latest() {
        Ok((c, _age, limit)) if det_svc::session() == sess => {
            if let Some(mut g) = CAP_CACHE.try_lock() {
                *g = Some((sess, limit, c));
            }
            (c, limit)
        }
        Err("busy") => match CAP_CACHE.try_lock().and_then(|g| *g) {
            Some((cs, limit, c)) if cs == sess => (c, limit),
            _ => return -1,
        },
        _ => {
            if let Some(mut g) = CAP_CACHE.try_lock() {
                *g = None;
            }
            return -1;
        }
    };
    let age = crate::kernel::wallclock::monotonic_ms().saturating_sub(c.t_ms);
    if age > limit || c.len == 0 {
        return -1;
    }
    let n = usize::from(c.len).min(TEXT_CAP);
    // SAFETY: caller contract.
    unsafe {
        *hdr = c.seq;
        *hdr.add(1) = age;
        *hdr.add(2) = n as u64;
        core::ptr::copy_nonoverlapping(c.text.as_ptr(), text, n);
    }
    n as i32
}

// ---------------------------------------------------------------------------
// Start / stop from an app (2027-01-01, owner decision: "make them part of
// python (in the same app)").  Until this date only a person at the local
// console started detection.  Rules:
//   * the right `Capability::Detect` (console script set, or a signed app's
//     grant `detect`); a refusal is a CapabilityDeny row;
//   * agent-origin scripts are refused whatever they hold (denied DETECT row);
//   * the models are files of an app or of the model store: `/sandbox/...` or
//     `/opt/nxmodels/...`, no `..` - the fs ACL read gate of `det_svc` still
//     decides, this only keeps a script from probing other folders by the
//     two different answers "not found" / "not a model";
//   * the arguments are the console's, parsed by the same pure `det_args`;
//   * an app stops only the session IT started (`SCRIPT_SESSION`), and that
//     session ends with the script (`script_detect_stop`, called where the
//     `machine` handles are closed) - a detector left running by an app
//     that ended would analyse frames nobody asked for;
//   * a person's `detect off` at the console stops an app's session too.
// Detection aid only; never a diagnosis.  QEMU-tested, board-untested.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering as DetOrdering};

/// `det_svc::session()` of the detection a script started; 0 = none.
static SCRIPT_SESSION: AtomicU64 = AtomicU64::new(0);
/// Started by a script that ran beside a background GUI app (not by the app).
static SCRIPT_BESIDE_BG: AtomicBool = AtomicBool::new(false);
/// The sandbox identity that started it: only that one stops it by hand.
static SCRIPT_OWNER: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Copy `text` into the caller's buffer; the length written (at least 1).
///
/// # Safety
/// `msg` valid for `cap` byte writes, `cap` > 0.
unsafe fn det_msg(msg: *mut u8, cap: usize, text: &str) -> i32 {
    let n = text.len().min(cap);
    // SAFETY: caller contract; `n` <= `cap`.
    unsafe { core::ptr::copy_nonoverlapping(text.as_ptr(), msg, n) };
    n.max(1) as i32
}

/// A model path a script may name.
fn script_model_path(p: &str) -> bool {
    (p.starts_with("/sandbox/") || p.starts_with("/opt/nxmodels/"))
        && !p.split('/').any(|c| c == "..")
        && !p.contains("//")
}

/// `_img.detect_on(args)`: start the detector with what would follow
/// `detect on`.  Returns 0 when it runs, else the length of the reason
/// written to `msg` (fixed texts).
///
/// # Safety
/// `args` valid for `len` bytes, `msg` for `cap` byte writes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_det_on(
    args: *const u8,
    len: usize,
    msg: *mut u8,
    cap: usize,
) -> i32 {
    use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
    if args.is_null() || msg.is_null() || cap == 0 {
        return -1;
    }
    if crate::kernel::python::script_origin_is_agent() {
        audit_log(
            u32::MAX,
            AuditAction::Detect,
            "detect/on",
            AuditResult::Denied,
            0,
        );
        // SAFETY: caller contract.
        return unsafe { det_msg(msg, cap, "detect on: refused - not for the agent") };
    }
    if !crate::kernel::sandbox::check_or_audit(
        crate::kernel::sandbox::Capability::Detect,
        "ffi_detect",
    ) {
        // SAFETY: caller contract.
        return unsafe {
            det_msg(
                msg,
                cap,
                "detect on: refused - this app lacks the right `detect`",
            )
        };
    }
    if !script_at_local_console() {
        audit_log(
            u32::MAX,
            AuditAction::Detect,
            "detect/on",
            AuditResult::Denied,
            0,
        );
        // SAFETY: caller contract.
        return unsafe {
            det_msg(
                msg,
                cap,
                "detect on: refused - local console only (or a signed app with the right `detect`)",
            )
        };
    }
    if len > crate::kernel::det_args::MAX_LINE {
        // SAFETY: caller contract.
        return unsafe { det_msg(msg, cap, crate::kernel::det_args::USAGE) };
    }
    // SAFETY: caller contract.
    let bytes = unsafe { core::slice::from_raw_parts(args, len) };
    let Ok(line) = core::str::from_utf8(bytes) else {
        // SAFETY: caller contract.
        return unsafe { det_msg(msg, cap, crate::kernel::det_args::USAGE) };
    };
    // The signed-in user the script runs for, when there is one.
    let principal = crate::kernel::python::sandbox_active_user_id();
    match crate::kernel::det_args::parse(line) {
        Ok(a) => {
            if !script_model_path(a.model) || !a.segmodel.is_none_or(script_model_path) {
                // SAFETY: caller contract.
                return unsafe {
                    det_msg(
                        msg,
                        cap,
                        "detect on: refused - an app's models are files under /sandbox or /opt/nxmodels",
                    )
                };
            }
        }
        // SAFETY: caller contract.
        Err(e) => return unsafe { det_msg(msg, cap, e) },
    }
    // `by_script`: the camera stays whose it is (security review
    // 2027-01-01), so `camera::undo_script_camera` still closes or restores
    // it when the script ends; `source=camera|hdmi` is refused in `on`.
    match crate::kernel::det_cli::start(line, principal, true) {
        Ok(_) => {
            SCRIPT_SESSION.store(det_svc::session(), DetOrdering::Release);
            SCRIPT_BESIDE_BG.store(
                crate::kernel::python::exec_is_beside_background_app(),
                DetOrdering::Release,
            );
            SCRIPT_OWNER.store(
                crate::kernel::sandbox::capability::current_script(),
                DetOrdering::Release,
            );
            // Whose start it was: a row of its own next to `detect/on`.
            audit_log(
                principal,
                AuditAction::Detect,
                "detect/on-app",
                AuditResult::Success,
                0,
            );
            0
        }
        // SAFETY: caller contract.
        Err(e) => unsafe { det_msg(msg, cap, &e) },
    }
}

/// The console verb is local-console-only.  The common script identity keeps
/// that rule for start AND stop: from SSH, a captured line, or a background
/// app a remote line started, only an app whose SIGNED manifest holds
/// `detect` switches the detector (security review 2027-01-01).
fn script_at_local_console() -> bool {
    crate::kernel::sandbox::capability::current_script()
        != crate::kernel::sandbox::DEFAULT_SCRIPT_ID
        || !(crate::kernel::python::script_origin_is_remote()
            || crate::drivers::uart::is_intercept_active())
}

/// The detection a script started is still the one running.
fn script_session_live() -> bool {
    let s = SCRIPT_SESSION.load(DetOrdering::Acquire);
    s != 0 && det_svc::is_on() && det_svc::session() == s
}

/// `_img.detect_off()`: stop the detection THIS script started.  1 stopped,
/// 0 nothing of this script runs (a person's session is never stopped from
/// here), -1 busy (try again).
#[no_mangle]
pub extern "C" fn nexusai_det_off() -> i32 {
    use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
    // The same gates as the start (security review 2027-01-01): never the
    // agent, the right `detect`, and only the identity that started it.
    if crate::kernel::python::script_origin_is_agent() {
        audit_log(
            u32::MAX,
            AuditAction::Detect,
            "detect/off",
            AuditResult::Denied,
            0,
        );
        return 0;
    }
    if !crate::kernel::sandbox::check_or_audit(
        crate::kernel::sandbox::Capability::Detect,
        "ffi_detect",
    ) {
        return 0;
    }
    if !script_at_local_console() {
        audit_log(
            u32::MAX,
            AuditAction::Detect,
            "detect/off",
            AuditResult::Denied,
            0,
        );
        return 0;
    }
    if script_session_live()
        && SCRIPT_OWNER.load(DetOrdering::Acquire)
            != crate::kernel::sandbox::capability::current_script()
    {
        return 0;
    }
    stop_script_session()
}

/// Kernel-only stop of the session a script started (no caller to gate: the
/// script's end).  Same results as [`nexusai_det_off`].
fn stop_script_session() -> i32 {
    if !script_session_live() {
        SCRIPT_SESSION.store(0, DetOrdering::Release);
        return 0;
    }
    match det_svc::off(u32::MAX) {
        Ok(_) | Err(det_svc::OffError::NotOn) => {
            SCRIPT_SESSION.store(0, DetOrdering::Release);
            1
        }
        Err(det_svc::OffError::Busy) => -1,
    }
}

/// The script ended: its detection ends with it.  False = still running
/// (the detector was busy); the next script end tries again.
pub fn script_detect_stop() -> bool {
    stop_script_session() >= 0
}

/// An exec ended.  `background_app`: a background GUI app lives on.  It
/// keeps the detection it started itself; one that a script beside it
/// started ends with that script (security review 2027-01-01).
pub fn script_detect_end(background_app: bool) -> bool {
    if background_app && !SCRIPT_BESIDE_BG.load(DetOrdering::Acquire) {
        return true;
    }
    script_detect_stop()
}
