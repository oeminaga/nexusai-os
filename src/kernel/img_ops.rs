//! Image operations on packed frames (2026-12-08): pure leaf, host-tested.
//!
//! Camera frames reach device Python as packed bytes (RGB888, 3 bytes per
//! pixel, or 1-byte grey). A 1080p frame is 6 MB; a Python loop over it is
//! seconds per frame, and `MicroPython` has no threads. So the operations live
//! here and the glue (`img_ffi.rs`) splits each one into row bands over the
//! `llm_workers` pool: one Python call, every core.
//!
//! Every function here computes a BAND of the result - rows `y0..y1`, or a
//! byte range for the per-pixel ones - into an output slice that holds
//! exactly that band. Bands never overlap and never read the output, so any
//! split gives the same bytes as one serial call (host test `band_split`).
//!
//! Integer arithmetic only: the same input gives the same bytes on every
//! core count and on the host.

/// Rows per band the glue hands to one worker.
pub const BAND_ROWS: usize = 32;
/// Bytes per band for the operations that have no geometry.
pub const BAND_BYTES: usize = 96 * 1024;
/// Largest box-blur window (odd).
pub const BLUR_MAX: usize = 31;

/// `threshold` kinds; numbers follow `OpenCV`'s `THRESH_*`.
pub const THRESH_BINARY: u32 = 0;
pub const THRESH_BINARY_INV: u32 = 1;
pub const THRESH_TRUNC: u32 = 2;
pub const THRESH_TOZERO: u32 = 3;
pub const THRESH_TOZERO_INV: u32 = 4;

/// `w * h * ch` when it is a real picture that `len` bytes hold exactly.
#[must_use]
pub fn frame_len(w: usize, h: usize, ch: usize) -> Option<usize> {
    if w == 0 || h == 0 || !(ch == 1 || ch == 3) {
        return None;
    }
    w.checked_mul(h)?.checked_mul(ch)
}

/// RGB <-> BGR. `src` and `out` are the same whole number of pixels.
/// On aarch64 sixteen pixels at a time with NEON LD3/ST3 (2026-12-17: the
/// HDMI receiver stores B,G,R and every 4K frame is swapped while it is
/// copied out of the DMA ring); the tail and other targets take the scalar
/// loop, which defines the result.
pub fn swap_rb(src: &[u8], out: &mut [u8]) {
    let n = src.len().min(out.len()) / 3 * 3;
    let (src, out) = (&src[..n], &mut out[..n]);
    #[cfg(target_arch = "aarch64")]
    let done = {
        use core::arch::aarch64::{uint8x16x3_t, vld3q_u8, vst3q_u8};
        let blocks = n / 48;
        for i in 0..blocks {
            // SAFETY: block `i` covers bytes 48 i .. 48 i + 48, inside both
            // slices (`blocks` = n / 48 and both are `n` long); LD3/ST3 have
            // no alignment requirement and NEON is baseline on aarch64.
            unsafe {
                let v = vld3q_u8(src.as_ptr().add(i * 48));
                vst3q_u8(out.as_mut_ptr().add(i * 48), uint8x16x3_t(v.2, v.1, v.0));
            }
        }
        blocks * 48
    };
    #[cfg(not(target_arch = "aarch64"))]
    let done = 0;
    for (s, o) in src[done..]
        .chunks_exact(3)
        .zip(out[done..].chunks_exact_mut(3))
    {
        o[0] = s[2];
        o[1] = s[1];
        o[2] = s[0];
    }
}

/// Three-channel to grey, `(77 R + 150 G + 29 B) >> 8` (the luma the Python
/// `cvtColor` always used). `bgr` = the first byte is blue.
pub fn to_gray(src: &[u8], out: &mut [u8], bgr: bool) {
    for (s, o) in src.chunks_exact(3).zip(out.iter_mut()) {
        let (r, b) = if bgr { (s[2], s[0]) } else { (s[0], s[2]) };
        *o = ((77 * u32::from(r) + 150 * u32::from(s[1]) + 29 * u32::from(b)) >> 8) as u8;
    }
}

/// Grey to three equal channels.
pub fn gray_to_rgb(src: &[u8], out: &mut [u8]) {
    for (s, o) in src.iter().zip(out.chunks_exact_mut(3)) {
        o[0] = *s;
        o[1] = *s;
        o[2] = *s;
    }
}

/// Per-byte threshold. False = unknown kind (nothing written).
pub fn threshold(src: &[u8], out: &mut [u8], thresh: u8, maxval: u8, kind: u32) -> bool {
    let f: fn(u8, u8, u8) -> u8 = match kind {
        THRESH_BINARY => |v, t, m| if v > t { m } else { 0 },
        THRESH_BINARY_INV => |v, t, m| if v > t { 0 } else { m },
        THRESH_TRUNC => |v, t, _| v.min(t),
        THRESH_TOZERO => |v, t, _| if v > t { v } else { 0 },
        THRESH_TOZERO_INV => |v, t, _| if v > t { 0 } else { v },
        _ => return false,
    };
    for (s, o) in src.iter().zip(out.iter_mut()) {
        *o = f(*s, thresh, maxval);
    }
    true
}

/// Per-byte `|a - b|`.
pub fn absdiff(a: &[u8], b: &[u8], out: &mut [u8]) {
    for ((x, y), o) in a.iter().zip(b.iter()).zip(out.iter_mut()) {
        *o = x.abs_diff(*y);
    }
}

/// Rows `y0..y1` of the `cw`-wide window at (`x`, `y`) of a `w`-wide frame.
/// The caller checked that the window lies inside the frame.
#[allow(clippy::too_many_arguments)]
pub fn crop_rows(
    src: &[u8],
    w: usize,
    ch: usize,
    x: usize,
    y: usize,
    cw: usize,
    y0: usize,
    y1: usize,
    out: &mut [u8],
) {
    let row = cw * ch;
    for (i, yy) in (y0..y1).enumerate() {
        let s = ((y + yy) * w + x) * ch;
        out[i * row..(i + 1) * row].copy_from_slice(&src[s..s + row]);
    }
}

/// Display orientation (2026-12-11): 0 = as captured, 1 = mirror
/// (left-right), 2 = flip (top-bottom), 3 = rotate 180 degrees.  Used only
/// for a DISPLAY copy - the source frame is never changed (source-integrity
/// rule, 2026-12-10).
pub fn orient_ok(mode: u8) -> bool {
    mode <= 3
}

/// Rows `y0..y1` of the `w` x `h` frame `src` shown in orientation `mode`.
#[allow(clippy::too_many_arguments)]
pub fn orient_rows(
    src: &[u8],
    w: usize,
    h: usize,
    ch: usize,
    mode: u8,
    y0: usize,
    y1: usize,
    out: &mut [u8],
) {
    let row = w * ch;
    let mirror = mode == 1 || mode == 3;
    let flip = mode == 2 || mode == 3;
    for (i, y) in (y0..y1).enumerate() {
        let sy = if flip { h - 1 - y } else { y };
        let s = &src[sy * row..(sy + 1) * row];
        let d = &mut out[i * row..(i + 1) * row];
        if mirror {
            for x in 0..w {
                let sx = (w - 1 - x) * ch;
                d[x * ch..(x + 1) * ch].copy_from_slice(&s[sx..sx + ch]);
            }
        } else {
            d.copy_from_slice(s);
        }
    }
}

/// Rows `y0..y1` of the `dw` x `dh` resize of a `w` x `h` frame.
///
/// `bilinear` false = nearest (`sx = x * w / dw`). True = bilinear with
/// pixel centres aligned, `sx = (x + 0.5) * w / dw - 0.5`, in 16.16 fixed
/// point with the edges clamped - the mapping `OpenCV`'s `INTER_LINEAR` uses,
/// though not its exact rounding. Shrinking by more than 2x with either
/// skips source pixels (no area averaging): blur first if that matters.
#[allow(clippy::too_many_arguments)]
pub fn resize_rows(
    src: &[u8],
    w: usize,
    h: usize,
    ch: usize,
    dw: usize,
    dh: usize,
    bilinear: bool,
    y0: usize,
    y1: usize,
    out: &mut [u8],
) {
    let row = dw * ch;
    if !bilinear {
        for (i, y) in (y0..y1).enumerate() {
            let sy = (y * h / dh).min(h - 1);
            let o = &mut out[i * row..(i + 1) * row];
            for x in 0..dw {
                let sx = (x * w / dw).min(w - 1);
                let s = (sy * w + sx) * ch;
                o[x * ch..x * ch + ch].copy_from_slice(&src[s..s + ch]);
            }
        }
        return;
    }
    // Source position of destination index `d`: ((2d + 1) * n / dn - 1) / 2,
    // as 16.16, clamped to 0..=n-1.
    let pos = |d: usize, n: usize, dn: usize| -> (usize, usize, u32) {
        let p = (((2 * d as u64 + 1) * n as u64) << 16) / dn as u64;
        let p = (p.saturating_sub(1 << 16)) / 2;
        let i = ((p >> 16) as usize).min(n - 1);
        let f = if i + 1 >= n { 0 } else { (p & 0xFFFF) as u32 };
        (i, (i + 1).min(n - 1), f)
    };
    for (i, y) in (y0..y1).enumerate() {
        let (ya, yb, fy) = pos(y, h, dh);
        let o = &mut out[i * row..(i + 1) * row];
        for x in 0..dw {
            let (xa, xb, fx) = pos(x, w, dw);
            for c in 0..ch {
                let p = |yy: usize, xx: usize| u64::from(src[(yy * w + xx) * ch + c]);
                let top = p(ya, xa) * u64::from(65536 - fx) + p(ya, xb) * u64::from(fx);
                let bot = p(yb, xa) * u64::from(65536 - fx) + p(yb, xb) * u64::from(fx);
                let v = top * u64::from(65536 - fy) + bot * u64::from(fy);
                o[x * ch + c] = ((v + (1 << 31)) >> 32) as u8;
            }
        }
    }
}

/// Source position of destination index 0 and the step per index, in 16.16
/// fixed point, for a centre-aligned resize of `n` to `dn`:
/// `p(d) = (d + 0.5) * n / dn - 0.5`.
fn scale_walk(n: usize, dn: usize) -> (i64, i64) {
    let step = ((n as i64) << 16) / dn as i64;
    (step / 2 - (1 << 15), step)
}

/// (low index, high index, weight of high in 0..=256) of a 16.16 position.
#[inline]
fn scale_tap(p: i64, n: usize) -> (usize, usize, u32) {
    if p <= 0 {
        return (0, 0, 0);
    }
    let i = (p >> 16) as usize;
    if i + 1 >= n {
        return (n - 1, n - 1, 0);
    }
    (i, i + 1, ((p >> 8) & 0xFF) as u32)
}

/// Rows `y0..y1` of a bilinear `dw` x `dh` R,G,B resize of a `w` x `h`
/// **B,G,R** frame whose rows are `pitch` bytes apart - the HDMI receiver's
/// DMA store (`hdmi_rx_rk3588::RGB888_STORE_IS_BGR`) - so the camera gets
/// the size the operator asked for (2026-12-17) in ONE pass: scale + R/B
/// swap + pitch removal. Same centre-aligned mapping as `resize_rows`
/// bilinear, but 8-bit weights and an accumulated position instead of a
/// division per pixel (it runs on every frame of a 60 Hz stream); within 1
/// of `resize_rows`. An exact 2x shrink averages each 2x2 block.
#[allow(clippy::too_many_arguments)]
pub fn resize_bgr_to_rgb_rows(
    src: &[u8],
    pitch: usize,
    w: usize,
    h: usize,
    dw: usize,
    dh: usize,
    y0: usize,
    y1: usize,
    out: &mut [u8],
) {
    if w == 0 || h == 0 || dw == 0 || dh == 0 {
        return;
    }
    let row = dw * 3;
    let (x_start, x_step) = scale_walk(w, dw);
    let (y_start, y_step) = scale_walk(h, dh);
    for (i, y) in (y0..y1).enumerate() {
        let (ya, yb, fy) = scale_tap(y_start + y as i64 * y_step, h);
        let ra = &src[ya * pitch..ya * pitch + w * 3];
        let rb = &src[yb * pitch..yb * pitch + w * 3];
        let o = &mut out[i * row..(i + 1) * row];
        let mut p = x_start;
        for x in 0..dw {
            let (xa, xb, fx) = scale_tap(p, w);
            p += x_step;
            let (a, b) = (xa * 3, xb * 3);
            for c in 0..3 {
                let top = u32::from(ra[a + c]) * (256 - fx) + u32::from(ra[b + c]) * fx;
                let bot = u32::from(rb[a + c]) * (256 - fx) + u32::from(rb[b + c]) * fx;
                let v = (top * (256 - fy) + bot * fy + (1 << 15)) >> 16;
                // B,G,R in -> R,G,B out.
                o[x * 3 + 2 - c] = v as u8;
            }
        }
    }
}

/// How a picture is placed on a screen of another shape (`camera fit`,
/// 2026-12-17, owner: "it should fill the destination if possible").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// Largest size that shows the whole picture undistorted, centred:
    /// fills the screen whenever the shapes match (the default).
    Contain,
    /// Fills the screen undistorted; the picture's overhanging edges are cut
    /// off (centred).
    Cover,
    /// Fills the screen; the picture is distorted to the screen's shape.
    Stretch,
}

/// Source crop (`sx, sy, sw, sh`) drawn into the screen rectangle
/// (`x, y, w, h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FitRect {
    pub sx: usize,
    pub sy: usize,
    pub sw: usize,
    pub sh: usize,
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

/// Place a `src_w` x `src_h` picture on a `disp_w` x `disp_h` screen.
/// A `Cover` crop starts on a multiple of 4 pixels (RGA2 reads 24-bit rows
/// from a word-aligned address). `None` for an empty picture or screen.
#[must_use]
pub fn fit_rect(
    src_w: usize,
    src_h: usize,
    disp_w: usize,
    disp_h: usize,
    fit: Fit,
) -> Option<FitRect> {
    if src_w == 0 || src_h == 0 || disp_w == 0 || disp_h == 0 {
        return None;
    }
    let whole = FitRect {
        sx: 0,
        sy: 0,
        sw: src_w,
        sh: src_h,
        x: 0,
        y: 0,
        w: disp_w,
        h: disp_h,
    };
    // Picture wider than the screen (relative to height)?
    let wider = src_w * disp_h > disp_w * src_h;
    Some(match fit {
        Fit::Stretch => whole,
        Fit::Contain => {
            let (w, h) = if wider {
                (disp_w, (src_h * disp_w / src_w).clamp(1, disp_h))
            } else {
                ((src_w * disp_h / src_h).clamp(1, disp_w), disp_h)
            };
            FitRect {
                x: (disp_w - w) / 2,
                y: (disp_h - h) / 2,
                w,
                h,
                ..whole
            }
        }
        Fit::Cover => {
            if wider {
                let sw = (disp_w * src_h / disp_h).clamp(1, src_w);
                let sx = ((src_w - sw) / 2) & !3;
                FitRect { sx, sw, ..whole }
            } else {
                let sh = (disp_h * src_w / disp_w).clamp(1, src_h);
                FitRect {
                    sy: (src_h - sh) / 2,
                    sh,
                    ..whole
                }
            }
        }
    })
}

/// Box-blur window check: odd, 1..=`BLUR_MAX`.
#[must_use]
pub fn blur_k_ok(k: usize) -> bool {
    k % 2 == 1 && k <= BLUR_MAX
}

/// Horizontal pass of a `k`-wide box blur, rows `y0..y1`: each sample is the
/// rounded mean of the `k` samples around it in its row, the edge sample
/// repeated past the border.
#[allow(clippy::too_many_arguments)]
pub fn blur_h_rows(
    src: &[u8],
    w: usize,
    ch: usize,
    k: usize,
    y0: usize,
    y1: usize,
    out: &mut [u8],
) {
    let (r, row) = (k / 2, w * ch);
    for (i, y) in (y0..y1).enumerate() {
        let s = &src[y * row..(y + 1) * row];
        let o = &mut out[i * row..(i + 1) * row];
        for c in 0..ch {
            // Running sum over the window, clamped at both ends.
            let at = |x: isize| u32::from(s[(x.clamp(0, w as isize - 1) as usize) * ch + c]);
            let mut sum: u32 = (-(r as isize)..=r as isize).map(at).sum();
            for x in 0..w {
                o[x * ch + c] = ((sum + k as u32 / 2) / k as u32) as u8;
                sum = sum + at(x as isize + r as isize + 1) - at(x as isize - r as isize);
            }
        }
    }
}

/// Vertical pass, rows `y0..y1`, reading the whole horizontally blurred
/// frame `src` (`w` x `h`).
#[allow(clippy::too_many_arguments)]
pub fn blur_v_rows(
    src: &[u8],
    w: usize,
    h: usize,
    ch: usize,
    k: usize,
    y0: usize,
    y1: usize,
    out: &mut [u8],
) {
    let (r, row) = (k as isize / 2, w * ch);
    for (i, y) in (y0..y1).enumerate() {
        let o = &mut out[i * row..(i + 1) * row];
        for (x, ov) in o.iter_mut().enumerate() {
            let mut sum = 0u32;
            for d in -r..=r {
                let yy = (y as isize + d).clamp(0, h as isize - 1) as usize;
                sum += u32::from(src[yy * row + x]);
            }
            *ov = ((sum + k as u32 / 2) / k as u32) as u8;
        }
    }
}

/// Add the counts of channel `channel` of `src` (`ch` bytes per pixel) to
/// `hist`.
pub fn histogram(src: &[u8], ch: usize, channel: usize, hist: &mut [u32; 256]) {
    for px in src.chunks_exact(ch) {
        hist[usize::from(px[channel])] += 1;
    }
}
