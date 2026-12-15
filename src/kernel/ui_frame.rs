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

    fn px(&self, x: usize, y: usize) -> u32 {
        let i = (y * self.w + x) * 3;
        0xFF00_0000
            | u32::from(self.rgb[i]) << 16
            | u32::from(self.rgb[i + 1]) << 8
            | u32::from(self.rgb[i + 2])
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

/// The frame scaled (nearest neighbour) into `fit.dst_w x fit.dst_h` packed
/// ARGB.  `cover` crops the centre of the source to the box's aspect;
/// `mirror` flips left-right (a self-view feels natural mirrored).
pub fn to_argb(frame: &Frame, f: Fit, cover: bool, mirror: bool) -> Vec<u32> {
    let (dw, dh) = (f.dst_w, f.dst_h);
    // The source window shown: all of it, or the centred crop that matches
    // the box aspect when covering.
    let (sx0, sy0, sw, sh) = if cover && dw * frame.h != dh * frame.w {
        if dw * frame.h > dh * frame.w {
            let sh = (frame.w * dh / dw).clamp(1, frame.h);
            (0, (frame.h - sh) / 2, frame.w, sh)
        } else {
            let sw = (frame.h * dw / dh).clamp(1, frame.w);
            ((frame.w - sw) / 2, 0, sw, frame.h)
        }
    } else {
        (0, 0, frame.w, frame.h)
    };
    let mut out = vec![0u32; dw * dh];
    for y in 0..dh {
        let sy = sy0 + y * sh / dh;
        let row = &mut out[y * dw..(y + 1) * dw];
        for (x, o) in row.iter_mut().enumerate() {
            let cx = if mirror { dw - 1 - x } else { x };
            *o = frame.px(sx0 + cx * sw / dw, sy);
        }
    }
    out
}
