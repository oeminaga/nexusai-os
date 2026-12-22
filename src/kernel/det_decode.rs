//! Detector output decode, class-wise NMS and tile-to-frame mapping for the
//! real-time detection pipeline (2026-12-09): pure leaf, host-tested, `core`
//! only, no heap.
//!
//! Head layout (YOLOv8-style, anchor-free, NO objectness): the raw output is
//! `[4 + classes, anchors]` row-major (`out[c * anchors + a]`).  Rows 0..4 are
//! the box centre `cx, cy` and size `w, h` in MODEL pixels; rows 4.. are
//! per-class probabilities (already sigmoided).  Score = the max class
//! probability of the anchor.
//!
//! Letterbox: a tile is placed in the model input keeping its aspect ratio and
//! centred with padding, NEVER stretched.  The scale is `min(1, in/src)`: a
//! tile that already fits is padded, not enlarged (enlarging would invent
//! detail the sensor never had); a larger tile is shrunk.  `scale_x1000` is
//! integer so host and board agree.  Decoded boxes are mapped back to frame
//! pixels (`origin` = the clipped tile's rectangle in the frame), clamped to
//! that tile and rounded half-up.
//!
//! Candidates: per call at most `TOP_CANDIDATES` (300) anchors above
//! `score_min` are kept in a fixed array (lowest evicted), sorted by score,
//! then pushed into the sink.  A full sink (100) replaces its weakest box only
//! for a stronger one, so merging several tiles never loses the best boxes.
//! Duplicates never consume sink slots: `push_best` is greedy NMS at insert
//! (a same-class box already in the sink with `IoU` >= `iou` and a higher score
//! drops the newcomer; a weaker one is replaced by it), so a seam object seen
//! by 2-3 tiles cannot evict a distinct detection from a full sink.
//! Boxes with zero width or height are dropped.  `IoU` is computed on the
//! rounded integer frame-pixel boxes: for boxes around 16 px a one-pixel
//! rounding step moves the `IoU` by a few percent, so a pair sitting right on
//! the threshold may fall either side of a float-IoU reference.
//! `nms` is class-wise, score-descending, and is run on the merged sink so an
//! object seen by two overlapping tiles is reported once.

use super::det_pipeline::{Box as DBox, Detections, MAX_BOXES};
use super::det_tiles::Rect;

/// Candidates kept per decode call before NMS.
pub const TOP_CANDIDATES: usize = 300;

/// The ONE `IoU` threshold used both by `decode_yolo`'s insert-time NMS and the
/// final `nms` over the merged frame (a mismatch would let a pair survive one
/// pass and die in the other).
pub const IOU_MAX: f32 = 0.45;
/// Default minimum class score kept by `decode_yolo`.
pub const SCORE_MIN: f32 = 0.25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Letterbox {
    /// Model pixels per source pixel x 1000 (<= 1000).
    pub scale_x1000: u32,
    pub pad_x: u32,
    pub pad_y: u32,
}

/// Placement of `src` inside an `in_w` x `in_h` model input.
pub fn letterbox(src: Rect, in_w: u32, in_h: u32) -> Letterbox {
    if src.w == 0 || src.h == 0 {
        return Letterbox {
            scale_x1000: 1000,
            pad_x: 0,
            pad_y: 0,
        };
    }
    let sx = u64::from(in_w) * 1000 / u64::from(src.w);
    let sy = u64::from(in_h) * 1000 / u64::from(src.h);
    let s = sx.min(sy).min(1000).max(1) as u32;
    let sw = (u64::from(src.w) * u64::from(s) / 1000) as u32;
    let sh = (u64::from(src.h) * u64::from(s) / 1000) as u32;
    Letterbox {
        scale_x1000: s,
        pad_x: in_w.saturating_sub(sw) / 2,
        pad_y: in_h.saturating_sub(sh) / 2,
    }
}

#[derive(Clone, Copy)]
struct Cand {
    score: f32,
    anchor: usize,
    class: usize,
}

fn round_half_up(v: f32) -> i64 {
    // v >= 0 here; floor(v + 0.5) without libm.
    (v + 0.5) as i64
}

/// Decode one tile's raw output into `sink` (frame pixels).  Duplicates are
/// suppressed greedily at insert (`push_best`, same `iou_max`); the caller
/// still runs `nms` on the merged sink before publishing.
pub fn decode_yolo(
    out: &[f32],
    classes: usize,
    anchors: usize,
    lb: &Letterbox,
    origin: Rect,
    score_min: f32,
    iou_max: f32,
    sink: &mut Detections,
) {
    if classes == 0 || anchors == 0 || out.len() < (4 + classes) * anchors {
        return;
    }
    let mut cands = [Cand {
        score: 0.0,
        anchor: 0,
        class: 0,
    }; TOP_CANDIDATES];
    let mut n = 0usize;
    for a in 0..anchors {
        let mut best = 0usize;
        let mut bs = out[4 * anchors + a];
        for c in 1..classes {
            let v = out[(4 + c) * anchors + a];
            if v > bs {
                bs = v;
                best = c;
            }
        }
        // NaN fails the comparison and is dropped.
        if !(bs >= score_min) {
            continue;
        }
        let c = Cand {
            score: bs,
            anchor: a,
            class: best,
        };
        if n < TOP_CANDIDATES {
            cands[n] = c;
            n += 1;
        } else {
            let mut wi = 0;
            for i in 1..n {
                if cands[i].score < cands[wi].score {
                    wi = i;
                }
            }
            if c.score > cands[wi].score {
                cands[wi] = c;
            }
        }
    }
    // Insertion sort, score descending (stable for equal scores).
    for i in 1..n {
        let mut j = i;
        while j > 0 && cands[j - 1].score < cands[j].score {
            cands.swap(j - 1, j);
            j -= 1;
        }
    }
    let s = lb.scale_x1000 as f32 / 1000.0;
    let (tw, th) = (origin.w as f32, origin.h as f32);
    let map = |v: f32, pad: u32, lim: f32| -> f32 {
        let m = (v - pad as f32) / s;
        if m < 0.0 {
            0.0
        } else if m > lim {
            lim
        } else {
            m
        }
    };
    for c in &cands[..n] {
        let a = c.anchor;
        let (cx, cy) = (out[a], out[anchors + a]);
        let (w, h) = (out[2 * anchors + a], out[3 * anchors + a]);
        let x0 = map(cx - w * 0.5, lb.pad_x, tw);
        let x1 = map(cx + w * 0.5, lb.pad_x, tw);
        let y0 = map(cy - h * 0.5, lb.pad_y, th);
        let y1 = map(cy + h * 0.5, lb.pad_y, th);
        let fx0 = round_half_up(x0 + origin.x as f32);
        let fy0 = round_half_up(y0 + origin.y as f32);
        let fx1 = round_half_up(x1 + origin.x as f32);
        let fy1 = round_half_up(y1 + origin.y as f32);
        let b = DBox {
            x: fx0.clamp(0, i64::from(u16::MAX)) as u16,
            y: fy0.clamp(0, i64::from(u16::MAX)) as u16,
            w: (fx1 - fx0).clamp(0, i64::from(u16::MAX)) as u16,
            h: (fy1 - fy0).clamp(0, i64::from(u16::MAX)) as u16,
            class: c.class as u16,
            score_x1000: round_half_up(c.score * 1000.0).clamp(0, 1000) as u16,
        };
        if b.w == 0 || b.h == 0 {
            continue;
        }
        push_best(sink, b, iou_max);
    }
}

/// Greedy NMS at insert, then push; when full, replace the weakest box if
/// `b` is stronger.
fn push_best(d: &mut Detections, b: DBox, iou_max: f32) {
    for i in 0..d.n {
        if d.boxes[i].class == b.class && iou(&d.boxes[i], &b) >= iou_max {
            if b.score_x1000 > d.boxes[i].score_x1000 {
                d.boxes[i] = b;
            }
            return;
        }
    }
    if d.push(b) {
        return;
    }
    let mut wi = 0;
    for i in 1..MAX_BOXES {
        if d.boxes[i].score_x1000 < d.boxes[wi].score_x1000 {
            wi = i;
        }
    }
    if b.score_x1000 > d.boxes[wi].score_x1000 {
        d.boxes[wi] = b;
    }
}

fn iou(a: &DBox, b: &DBox) -> f32 {
    let (ax1, ay1) = (
        u32::from(a.x) + u32::from(a.w),
        u32::from(a.y) + u32::from(a.h),
    );
    let (bx1, by1) = (
        u32::from(b.x) + u32::from(b.w),
        u32::from(b.y) + u32::from(b.h),
    );
    let iw = ax1
        .min(bx1)
        .saturating_sub(u32::from(a.x).max(u32::from(b.x)));
    let ih = ay1
        .min(by1)
        .saturating_sub(u32::from(a.y).max(u32::from(b.y)));
    let inter = iw as f32 * ih as f32;
    let union = f32::from(a.w) * f32::from(a.h) + f32::from(b.w) * f32::from(b.h) - inter;
    if union > 0.0 {
        inter / union
    } else {
        0.0
    }
}

/// Class-wise non-maximum suppression; leaves `d` score-descending.
pub fn nms(d: &mut Detections, iou_max: f32) {
    let n = d.n;
    for i in 1..n {
        let mut j = i;
        while j > 0 && d.boxes[j - 1].score_x1000 < d.boxes[j].score_x1000 {
            d.boxes.swap(j - 1, j);
            j -= 1;
        }
    }
    let mut dead = [false; MAX_BOXES];
    for i in 0..n {
        if dead[i] {
            continue;
        }
        for j in (i + 1)..n {
            if !dead[j]
                && d.boxes[i].class == d.boxes[j].class
                && iou(&d.boxes[i], &d.boxes[j]) > iou_max
            {
                dead[j] = true;
            }
        }
    }
    let mut w = 0;
    for i in 0..n {
        if !dead[i] {
            d.boxes[w] = d.boxes[i];
            w += 1;
        }
    }
    d.n = w;
}

/// Size of the scaled source inside the model input for `lb` (the same
/// arithmetic `letterbox` used), clamped to 1..=input.
pub fn scaled_size(src: Rect, lb: &Letterbox, in_w: u32, in_h: u32) -> (u32, u32) {
    let sw = ((u64::from(src.w) * u64::from(lb.scale_x1000)) / 1000).max(1) as u32;
    let sh = ((u64::from(src.h) * u64::from(lb.scale_x1000)) / 1000).max(1) as u32;
    (sw.min(in_w), sh.min(in_h))
}

/// Zero the letterbox PAD of a model-input buffer (`in_w` x `in_h`, `bpp`
/// bytes per pixel): every pixel outside the `sw` x `sh` rectangle at
/// (`pad_x`, `pad_y`).  The scaler writes only that rectangle, so without
/// this the bars would keep the pixels of the previous input (a full tile
/// followed by a padded coarse pass fed old tile pixels to the model,
/// review 2026-12-09).  Called before EVERY scale.
pub fn clear_pad(
    buf: &mut [u8],
    in_w: u32,
    in_h: u32,
    bpp: usize,
    lb: &Letterbox,
    sw: u32,
    sh: u32,
) {
    let row = in_w as usize * bpp;
    let (x0, y0) = (lb.pad_x.min(in_w) as usize, lb.pad_y.min(in_h) as usize);
    let x1 = (x0 + sw as usize).min(in_w as usize);
    let y1 = (y0 + sh as usize).min(in_h as usize);
    for y in 0..in_h as usize {
        let r = &mut buf[y * row..(y + 1) * row];
        if y < y0 || y >= y1 {
            r.fill(0);
        } else {
            r[..x0 * bpp].fill(0);
            r[x1 * bpp..].fill(0);
        }
    }
}
