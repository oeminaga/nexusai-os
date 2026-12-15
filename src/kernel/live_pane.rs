//! Live video pane policy (2026-12-10): pure leaf, no hardware, no clock.
//!
//! Decides which path paints the picture, how the frame fits the pane, how a
//! detector box in source pixels lands on screen, which banner and warning
//! bar the pane shows, and the measured frame rate.  The glue lives in
//! `ui_engine`; every number a clinician reads is computed here so the host
//! tests pin it.  The warning text is deliberately plain: while AI is on the
//! picture is delayed by the analysis, and the pane must say so.

extern crate alloc;

use alloc::format;
use alloc::string::String;

/// How the pane's picture reaches the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    /// Hardware overlay window (no copy through the framebuffer).
    Overlay,
    /// Framebuffer blit by RGA2.
    FbRga,
    /// Framebuffer blit by the CPU.
    FbCpu,
    /// Nothing can be drawn (no frame pair).
    None,
}

impl Path {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Path::Overlay => "overlay",
            Path::FbRga => "fb-rga",
            Path::FbCpu => "fb-cpu",
            Path::None => "none",
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PathInputs {
    pub overlay_enabled: bool,
    pub overlay_geometry_ok: bool,
    /// Another window or menu covers part of the pane (an overlay would
    /// show through it).
    pub covered: bool,
    pub rga_present: bool,
    pub has_pair: bool,
}

/// Overlay only when enabled, the geometry is accepted and nothing covers
/// the pane; otherwise the framebuffer, RGA2 before CPU.
#[must_use]
pub fn choose(i: &PathInputs) -> Path {
    if !i.has_pair {
        return Path::None;
    }
    if i.overlay_enabled && i.overlay_geometry_ok && !i.covered {
        Path::Overlay
    } else if i.rga_present {
        Path::FbRga
    } else {
        Path::FbCpu
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// Fit a `src_w` x `src_h` frame into `pane`.  Returns `(dst, crop)`: the
/// rectangle painted on screen and the part of the source it shows.
/// `cover` = fill the pane and crop the source; otherwise letterbox.
/// Whole pixels only; a zero size gives an empty pane rectangle.
#[must_use]
pub fn fit(src_w: u32, src_h: u32, pane: Rect, cover: bool) -> (Rect, Rect) {
    let full = Rect {
        x: 0,
        y: 0,
        w: src_w,
        h: src_h,
    };
    if src_w == 0 || src_h == 0 || pane.w == 0 || pane.h == 0 {
        return (Rect { w: 0, h: 0, ..pane }, full);
    }
    let (sw, sh, pw, ph) = (
        u64::from(src_w),
        u64::from(src_h),
        u64::from(pane.w),
        u64::from(pane.h),
    );
    // Source is wider than the pane when sw/sh > pw/ph.
    let src_wider = sw * ph > pw * sh;
    if cover {
        let crop = if src_wider {
            let cw = (sh * pw / ph).max(1);
            Rect {
                x: ((sw - cw) / 2) as i32,
                y: 0,
                w: cw as u32,
                h: src_h,
            }
        } else {
            let ch = (sw * ph / pw).max(1);
            Rect {
                x: 0,
                y: ((sh - ch) / 2) as i32,
                w: src_w,
                h: ch as u32,
            }
        };
        (pane, crop)
    } else {
        let (dw, dh) = if src_wider {
            (pw, (sh * pw / sw).max(1))
        } else {
            ((sw * ph / sh).max(1), ph)
        };
        let dst = Rect {
            x: pane.x + ((pw - dw) / 2) as i32,
            y: pane.y + ((ph - dh) / 2) as i32,
            w: dw as u32,
            h: dh as u32,
        };
        (dst, full)
    }
}

/// Map a box in source pixels onto the screen.  The box is clipped to the
/// cropped part of the source first; `None` when nothing of it is visible.
#[must_use]
pub fn map_box(b: Rect, crop: Rect, dst: Rect) -> Option<Rect> {
    if crop.w == 0 || crop.h == 0 || dst.w == 0 || dst.h == 0 || b.w == 0 || b.h == 0 {
        return None;
    }
    let (cx0, cy0) = (i64::from(crop.x), i64::from(crop.y));
    let (cx1, cy1) = (cx0 + i64::from(crop.w), cy0 + i64::from(crop.h));
    let x0 = i64::from(b.x).max(cx0);
    let y0 = i64::from(b.y).max(cy0);
    let x1 = (i64::from(b.x) + i64::from(b.w)).min(cx1);
    let y1 = (i64::from(b.y) + i64::from(b.h)).min(cy1);
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let (cw, ch) = (i64::from(crop.w), i64::from(crop.h));
    let (dw, dh) = (i64::from(dst.w), i64::from(dst.h));
    let sx = |v: i64| i64::from(dst.x) + (v - cx0) * dw / cw;
    let sy = |v: i64| i64::from(dst.y) + (v - cy0) * dh / ch;
    let (ax, ay, bx, by) = (sx(x0), sy(y0), sx(x1), sy(y1));
    Some(Rect {
        x: ax as i32,
        y: ay as i32,
        w: (bx - ax).max(1) as u32,
        h: (by - ay).max(1) as u32,
    })
}

/// A result or frame older than this is stale.
pub const STALE_MS: u64 = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Banner {
    None,
    /// Analysis results stopped arriving: the boxes shown are not current.
    Paused,
    /// The source delivers no frames.
    NoSignal,
    /// The operator switched AI off.
    AiOff,
}

#[must_use]
pub fn banner(
    now_ms: u64,
    last_result_ms: Option<u64>,
    last_src_frame_ms: Option<u64>,
    ai_on: bool,
) -> Banner {
    if !ai_on {
        return Banner::AiOff;
    }
    let age = |t: Option<u64>| t.map(|t| now_ms.saturating_sub(t));
    if age(last_src_frame_ms).is_none_or(|a| a > STALE_MS) {
        return Banner::NoSignal;
    }
    if age(last_result_ms).is_none_or(|a| a > STALE_MS) {
        return Banner::Paused;
    }
    Banner::None
}

pub const WARN_AMBER: u32 = 0xFFFF_C400;
pub const WARN_RED: u32 = 0xFFD0_2020;

/// The bar shown while AI is on: how late the picture is.  Amber up to
/// 100 ms, red above.
#[must_use]
pub fn warning(lag_ms: u64) -> (String, u32) {
    let colour = if lag_ms > 100 { WARN_RED } else { WARN_AMBER };
    (format!("AI ON - PICTURE DELAYED {lag_ms} ms"), colour)
}

/// Frames per second over a one-second window (ring of tick stamps).
#[derive(Clone, Debug)]
pub struct RateMeter {
    stamps: [u64; Self::CAP],
    head: usize,
    len: usize,
}

impl Default for RateMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl RateMeter {
    /// Ring size: caps the measured rate at 128 fps.
    const CAP: usize = 128;
    const WINDOW_MS: u64 = 1000;

    #[must_use]
    pub const fn new() -> Self {
        Self {
            stamps: [0; Self::CAP],
            head: 0,
            len: 0,
        }
    }

    pub fn tick(&mut self, now_ms: u64) {
        self.stamps[self.head] = now_ms;
        self.head = (self.head + 1) % Self::CAP;
        self.len = (self.len + 1).min(Self::CAP);
    }

    /// Ticks in the last second, times ten (60 fps -> 600).
    #[must_use]
    pub fn fps_x10(&self, now_ms: u64) -> u32 {
        let mut n = 0u32;
        for k in 0..self.len {
            let t = self.stamps[(self.head + Self::CAP - 1 - k) % Self::CAP];
            if t <= now_ms && now_ms - t < Self::WINDOW_MS {
                n += 1;
            }
        }
        n * 10
    }
}

/// What the overlay path does with one draw of the pane (path A, 2026-12-10,
/// board-pending).  The glue owns two overlay buffers; this machine decides
/// which one is written and when the window may move, so tearing is ruled
/// out by construction (builder-check resolution 8): a buffer is written
/// only once the flip to the OTHER buffer has latched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayStep {
    /// Turn the window off; this draw goes to the framebuffer.  Returned on
    /// cover, geometry change (move/resize) or the overlay switched off.
    Hide,
    /// Nothing new for the overlay (the framebuffer path is not needed).
    Keep,
    /// Write the new pair into buffer `n`, then show the window on it
    /// (first frame at this geometry).
    Show(u8),
    /// Write the new pair into buffer `n`, then flip to it.
    Flip(u8),
    /// A new pair arrived while the last flip has not latched: the window
    /// keeps the previous (complete, same-frame) pair; retry next draw.
    Skip,
    /// The overlay is not in use (off, covered, no geometry): framebuffer.
    Fb,
    /// A flip did not latch within `MAX_SKIPS` pairs / `MAX_UNLATCHED_MS`
    /// (fix round 1, I1): the window would show an old pair as current.
    /// Hide it; the overlay stays off for this pane (`stuck()`).
    Stuck,
}

/// New pairs refused while one flip is unlatched before the overlay is
/// given up (I1).
pub const MAX_SKIPS: u8 = 3;
/// Longest a flip may stay unlatched (ms; 6 frames at 60 Hz) (I1).
pub const MAX_UNLATCHED_MS: u64 = 100;

/// Everything path A needs to be allowed (fix round 1, C1).  The overlay is
/// a plane ABOVE the whole GUI plane: anything drawn into the pane's
/// rectangle by another writer (a dialog, toast, alarm, console text, the
/// pointer) would be hidden under it.  So it is allowed only on POSITIVE
/// evidence that this engine is the sole writer of the GUI plane; anything
/// unknown means the framebuffer path.
#[derive(Clone, Copy, Debug, Default)]
pub struct OverlayGate {
    /// `monitor video overlay on` (opt-in, board-pending).
    pub enabled: bool,
    /// Exactly one NXUI window is open and it is native-drawn (no Python
    /// renderer drawing into it).
    pub sole_native_window: bool,
    /// No GUI-plane write since this engine's last draw came from elsewhere
    /// (`vga::gui_plane_writes`), and none since its last full redraw.
    pub no_foreign_writes: bool,
    pub screensaver: bool,
    /// The demo stream owns the overlay window.
    pub demo_stream: bool,
    /// A flip never latched on this pane (I1 latch).
    pub stuck: bool,
    /// `dst_ok` for the rectangle to show.
    pub dst_ok: bool,
}

#[must_use]
pub fn overlay_allowed(g: &OverlayGate) -> bool {
    g.enabled
        && g.sole_native_window
        && g.no_foreign_writes
        && !g.screensaver
        && !g.demo_stream
        && !g.stuck
        && g.dst_ok
}

/// The overlay rectangle is non-empty, wholly on the `screen_w x screen_h`
/// mode and wholly inside the pane it belongs to (fix round 1, I3: a window
/// off its pane would cover neighbouring widgets - a vital, the alarm bar).
#[must_use]
pub fn dst_ok(dst: Rect, pane: Rect, screen_w: u32, screen_h: u32) -> bool {
    let end = |p: i32, l: u32| i64::from(p) + i64::from(l);
    dst.w > 0
        && dst.h > 0
        && dst.x >= 0
        && dst.y >= 0
        && end(dst.x, dst.w) <= i64::from(screen_w)
        && end(dst.y, dst.h) <= i64::from(screen_h)
        && dst.x >= pane.x
        && dst.y >= pane.y
        && end(dst.x, dst.w) <= end(pane.x, pane.w)
        && end(dst.y, dst.h) <= end(pane.y, pane.h)
}

/// The overlay window's bookkeeping (pure; no registers).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OverlayFlip {
    /// Buffer the window scans (after its flip latched).
    on_screen: Option<u8>,
    /// Buffer flipped to whose flip has not latched yet.
    pending: Option<u8>,
    /// Screen rectangle the window was shown at.
    geom: Option<Rect>,
    /// Clock of the unlatched flip and pairs skipped behind it.
    pending_ms: u64,
    skips: u8,
    /// Capture time (ms) of the pair written into each buffer.
    buf_t: [u64; 2],
    /// Latched by `Stuck`; survives hides (cleared with the pane).
    stuck: bool,
}

impl OverlayFlip {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            on_screen: None,
            pending: None,
            geom: None,
            pending_ms: 0,
            skips: 0,
            stuck: false,
            buf_t: [0; 2],
        }
    }

    /// A flip never latched on this pane: the overlay stays off for it.
    #[must_use]
    pub fn stuck(&self) -> bool {
        self.stuck
    }

    /// Window off; keeps the `stuck` latch.
    fn reset(&mut self) {
        let stuck = self.stuck;
        *self = Self::new();
        self.stuck = stuck;
    }

    /// Whether the window is up (shown or flipping).
    #[must_use]
    pub fn shown(&self) -> bool {
        self.geom.is_some()
    }

    /// One draw.  `usable` = overlay switched on, nothing covers the pane
    /// and the hardware accepts the geometry; `dst` = where the picture is
    /// on screen; `new_pair` = the draw carries a pair the window does not
    /// show yet; `latched` = the last flip has reached the screen.
    pub fn step(
        &mut self,
        usable: bool,
        dst: Rect,
        new_pair: bool,
        latched: bool,
        now_ms: u64,
    ) -> OverlayStep {
        if !usable || self.stuck || self.geom.is_some_and(|g| g != dst) {
            let was = self.shown();
            self.reset();
            return if was {
                OverlayStep::Hide
            } else {
                OverlayStep::Fb
            };
        }
        if let Some(p) = self.pending {
            if latched {
                self.on_screen = Some(p);
                self.pending = None;
                self.skips = 0;
            } else {
                if new_pair {
                    self.skips = self.skips.saturating_add(1);
                }
                if self.skips >= MAX_SKIPS
                    || now_ms.saturating_sub(self.pending_ms) > MAX_UNLATCHED_MS
                {
                    self.reset();
                    self.stuck = true;
                    return OverlayStep::Stuck;
                }
                return if new_pair {
                    OverlayStep::Skip
                } else {
                    OverlayStep::Keep
                };
            }
        }
        if !new_pair {
            return if self.shown() {
                OverlayStep::Keep
            } else {
                OverlayStep::Fb
            };
        }
        // Write the buffer the window is NOT scanning.
        let buf = match self.on_screen {
            Some(0) => 1,
            _ => 0,
        };
        self.pending = Some(buf);
        self.pending_ms = now_ms;
        if self.geom.is_none() {
            self.geom = Some(dst);
            OverlayStep::Show(buf)
        } else {
            OverlayStep::Flip(buf)
        }
    }

    /// The hardware refused to show the window: back to the framebuffer.
    /// Buffer `n` now holds the pair captured at `t_ms`.
    pub fn wrote(&mut self, n: u8, t_ms: u64) {
        self.buf_t[usize::from(n & 1)] = t_ms;
    }

    /// Capture time of the OLDEST picture that may be on screen (final
    /// review I1): while a flip is unlatched the window still scans the
    /// previous buffer (or, before the first latch, the framebuffer), so the
    /// delay printed must be counted from the oldest of them, never from the
    /// newer pair the framebuffer under the window already holds.
    #[must_use]
    pub fn screen_capture_ms(&self, fb_t_ms: u64) -> u64 {
        if !self.shown() {
            return fb_t_ms;
        }
        let mut t = fb_t_ms;
        for b in [self.on_screen, self.pending].into_iter().flatten() {
            t = t.min(self.buf_t[usize::from(b & 1)]);
        }
        t
    }

    pub fn refused(&mut self) {
        self.reset();
    }
}
