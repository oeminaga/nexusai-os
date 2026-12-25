//! Camera pixels for the NXUI `camera` widget (2026-11-30).  Pure leaf —
//! `core` + `alloc` only: the frame a script pushes (`app.frame`), the fit of
//! a frame into the widget's box, and the nearest-neighbour scale to the
//! packed ARGB the display blit takes.  Host-tested in `tests/ui_frame_tests.rs`.
//!
//! Why a widget at all: the scanner template could read the camera but showed
//! nothing, so nobody could aim the label.  NXUI had `image`/`video` only for
//! catalog frames (the medical signal bus); a script had no way to hand a
//! window pixels.
//!
//! Bounds: a frame is at most [`MAX_PIXELS`] (1280x800 = a 720p camera with
//! room to spare), 1 byte (gray) or 3 bytes (RGB888) per pixel, so a script
//! cannot ask the kernel for an unbounded buffer.  The widget keeps ONE frame
//! (the latest) and nothing else.

use alloc::vec;
use alloc::vec::Vec;

/// Largest frame accepted, in pixels.
pub const MAX_PIXELS: usize = 1280 * 800;

/// Why a frame was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// Zero size, too many pixels, a channel count other than 1 or 3, or a
    /// byte count that is not `w * h * channels`.
    BadFrame,
}

/// The latest picture of one `camera` widget, kept as packed RGB888.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub w: usize,
    pub h: usize,
    rgb: Vec<u8>,
    /// Bumped on every push; a renderer can tell a new picture from a repaint.
    pub serial: u32,
}

impl Frame {
    /// Overwrite the picture before its memory is freed (interpreter reset,
    /// 2026-12-24).
    pub fn forget(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.rgb);
        self.w = 0;
        self.h = 0;
    }

    /// Build from `data`: `channels` 1 = gray, 3 = RGB888.
    pub fn new(
        data: &[u8],
        w: usize,
        h: usize,
        channels: usize,
        serial: u32,
    ) -> Result<Frame, FrameError> {
        let px = w.checked_mul(h).ok_or(FrameError::BadFrame)?;
        if w == 0 || h == 0 || px > MAX_PIXELS || !(channels == 1 || channels == 3) {
            return Err(FrameError::BadFrame);
        }
        if data.len() != px * channels {
            return Err(FrameError::BadFrame);
        }
        let rgb = if channels == 3 {
            data.to_vec()
        } else {
            data.iter().flat_map(|&v| [v, v, v]).collect()
        };
        Ok(Frame { w, h, rgb, serial })
    }

    /// Replace the pixels in place (same buffer when the size is unchanged).
    pub fn replace(
        &mut self,
        data: &[u8],
        w: usize,
        h: usize,
        channels: usize,
    ) -> Result<(), FrameError> {
        let next = Frame::new(data, w, h, channels, self.serial.wrapping_add(1))?;
        *self = next;
        Ok(())
    }

    /// The pixels, packed RGB888, `w` to a row.
    pub fn rgb(&self) -> &[u8] {
        &self.rgb
    }
}

/// Where a frame lands inside a `box_w` x `box_h` area: the drawn size and
/// the offset that centres it.  `cover` fills the box (the overflow is
/// cropped by [`to_argb`]); otherwise the whole frame shows ("contain").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fit {
    pub dst_w: usize,
    pub dst_h: usize,
    pub off_x: usize,
    pub off_y: usize,
}

pub fn fit(src_w: usize, src_h: usize, box_w: usize, box_h: usize, cover: bool) -> Option<Fit> {
    if src_w == 0 || src_h == 0 || box_w == 0 || box_h == 0 {
        return None;
    }
    if cover {
        return Some(Fit {
            dst_w: box_w,
            dst_h: box_h,
            off_x: 0,
            off_y: 0,
        });
    }
    // Whole frame, aspect kept: the limiting side decides.
    let (dst_w, dst_h) = if src_w * box_h >= src_h * box_w {
        (box_w, (src_h * box_w / src_w).max(1))
    } else {
        ((src_w * box_h / src_h).max(1), box_h)
    };
    Some(Fit {
        dst_w,
        dst_h,
        off_x: (box_w - dst_w) / 2,
        off_y: (box_h - dst_h) / 2,
    })
}

/// The part of a `fw` x `fh` frame that is shown, as `(x, y, w, h)` in
/// source pixels: all of it, or (`cover`) the centred crop with the aspect
/// of the drawn size.
pub fn window(fw: usize, fh: usize, f: Fit, cover: bool) -> (usize, usize, usize, usize) {
    let (dw, dh) = (f.dst_w, f.dst_h);
    if cover && dw != 0 && dh != 0 && dw * fh != dh * fw {
        if dw * fh > dh * fw {
            let sh = (fw * dh / dw).clamp(1, fh);
            (0, (fh - sh) / 2, fw, sh)
        } else {
            let sw = (fh * dw / dh).clamp(1, fw);
            ((fw - sw) / 2, 0, sw, fh)
        }
    } else {
        (0, 0, fw, fh)
    }
}

/// Source column of every destination column (2026-12-18, live pictures: no
/// division per pixel).  `win` is [`window`]'s result.
pub fn col_map(win: (usize, usize, usize, usize), dw: usize, mirror: bool, out: &mut Vec<usize>) {
    out.clear();
    out.extend((0..dw).map(|x| {
        let cx = if mirror { dw - 1 - x } else { x };
        win.0 + cx * win.2 / dw
    }));
}

/// Rows `y0 .. y0 + rows` of the scaled picture as packed ARGB, `cols.len()`
/// pixels a row, into `out` (2026-12-18).  `rgb` is packed RGB888, `fw`
/// pixels a row; `dh` is the full drawn height.  A caller draws a picture
/// of any size in bands with one small buffer, straight from the camera's
/// own frame; any split into bands gives the same pixels as [`to_argb`].
/// Rows or bytes that are not there are left as they are.
pub fn scale_rows(
    rgb: &[u8],
    fw: usize,
    win: (usize, usize, usize, usize),
    dh: usize,
    cols: &[usize],
    y0: usize,
    rows: usize,
    out: &mut [u32],
) {
    let dw = cols.len();
    if dw == 0 || dh == 0 {
        return;
    }
    for (r, row) in out.chunks_exact_mut(dw).take(rows).enumerate() {
        let sy = win.1 + (y0 + r) * win.3 / dh;
        let Some(line) = rgb.get(sy * fw * 3..(sy + 1) * fw * 3) else {
            return;
        };
        for (o, &sx) in row.iter_mut().zip(cols) {
            if let Some(p) = line.get(sx * 3..sx * 3 + 3) {
                *o = 0xFF00_0000 | u32::from(p[0]) << 16 | u32::from(p[1]) << 8 | u32::from(p[2]);
            }
        }
    }
}

/// The frame scaled (nearest neighbour) into `fit.dst_w x fit.dst_h` packed
/// ARGB.  `cover` crops the centre of the source to the box's aspect;
/// `mirror` flips left-right (a self-view feels natural mirrored).
pub fn to_argb(frame: &Frame, f: Fit, cover: bool, mirror: bool) -> Vec<u32> {
    let (dw, dh) = (f.dst_w, f.dst_h);
    let win = window(frame.w, frame.h, f, cover);
    let mut cols = Vec::new();
    col_map(win, dw, mirror, &mut cols);
    let mut out = vec![0u32; dw * dh];
    scale_rows(&frame.rgb, frame.w, win, dh, &cols, 0, dh, &mut out);
    out
}
