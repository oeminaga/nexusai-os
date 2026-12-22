//! Live video pane glue (2026-12-10, path B = framebuffer).
//!
//! A `video src=live` pane shows ONLY analysed frames, each with its own
//! results (owner correction 2026-12-10: "frame + boxes same"): the colour
//! copy `det_svc` makes of a published frame and that frame's detections,
//! read together under one `try_lock` (`det_svc::live_pair_into`).  A frame
//! the detector skipped is never shown, so the displayed rate is the
//! detection rate and the picture is late by the analysis; the engine says
//! so in a warning bar (`live_pane::warning`) whenever AI is on.
//!
//! Every number a clinician reads (fit, box mapping, banner, warning text
//! and colour, rate) comes from the pure leaf `live_pane`; this module only
//! moves pixels and keeps the bookkeeping.  Rules: GUI thread / pump only,
//! `try_lock` only (never waits on the detector), no HDMI-RX buffer is
//! touched here - `det_svc` owns the slots and copies out of them.
//!
//! The picture is always blitted by the CPU into the back buffer first (an
//! RGA2 framebuffer blit is not wired), and the AI layers are drawn over it
//! there.  Path A (VOP2 Esmart overlay, 2026-12-10, opt-in with `monitor
//! video overlay on`, BOARD-PENDING) then copies the finished pane - the
//! picture with its own results, one frame - into one of two overlay
//! buffers below 4 GiB and flips the window to it once the previous flip
//! has latched (pure `live_pane::OverlayFlip`).  So the framebuffer always
//! holds the same frame under the window: hiding it (cover, move, off)
//! never uncovers a stale picture, and a screenshot holds the GUI's copy.
//! The gain of path A today is tear-free latched presentation, NOT a CPU
//! saving (painting straight into the overlay buffer is a follow-up).  The
//! overlay is compiled only with the native RK3588 display driver; QEMU
//! builds report `fb-cpu` and never take a buffer.

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

use super::det_pipeline::{pair_step, Detections, PairAction, PairRead};
use super::det_svc as ds;
use super::live_pane::{self as lp, Banner, Path, RateMeter};

/// Without a pane asking for this long, `det_svc` stops making colour
/// copies and frees the copy buffer (4K XRGB = 32 MiB of low DMA heap).
pub const IDLE_RELEASE_MS: u64 = 2000;

/// Path the last drawn pane used (`Path as u8`; 0 = none).
static PATH: AtomicU8 = AtomicU8::new(0);
/// Path in use before the last release (status `(last fb-cpu)`).
static LAST_PATH: AtomicU8 = AtomicU8::new(0);
/// Clock ms a live pane last asked for a pair; 0 = no pane.
static LAST_USE_MS: AtomicU64 = AtomicU64::new(0);
/// Picture delay of the last drawn pair (ms); `u64::MAX` = none.
static LAG_MS: AtomicU64 = AtomicU64::new(u64::MAX);
/// Fix round 1 (C1), fail closed: the overlay sits ABOVE the whole GUI
/// plane, so it is allowed only on positive evidence that the NXUI engine
/// is the sole GUI-plane writer.  `SOLE_NATIVE` = exactly one NXUI window,
/// native-drawn (set every poll); `FOREIGN` = a GUI-plane write
/// (`vga::gui_plane_writes`) happened outside the engine's own draws since
/// its last FULL redraw; `OWN_GEN` = the write count after its last draw.
static SOLE_NATIVE: AtomicBool = AtomicBool::new(false);
static FOREIGN: AtomicBool = AtomicBool::new(true);
static OWN_GEN: AtomicU64 = AtomicU64::new(0);
/// A flip never latched (I1): status `overlay=stuck`.
static OVL_STUCK: AtomicBool = AtomicBool::new(false);
/// The window shows an older pair than the framebuffer (a skipped pair,
/// bounded by `live_pane::MAX_SKIPS` / `MAX_UNLATCHED_MS`).
static OVL_BEHIND: AtomicBool = AtomicBool::new(false);
/// The overlay window shows a live pane right now (screenshot note).
static OVL_SHOWN: AtomicBool = AtomicBool::new(false);
/// New pairs the overlay could not take because the last flip had not
/// latched (the window kept the previous complete pair).
static OVL_SKIPPED: AtomicU64 = AtomicU64::new(0);

/// The overlay window is compiled in (same `cfg` as `drivers::vop2_rk3588`).
const OVERLAY_BUILT: bool = cfg!(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
));

/// Every NXUI poll, BEFORE anything is drawn (bar-only redraws included):
/// record whether this is the sole, native-drawn window and whether anyone
/// else wrote the GUI plane since the engine's last draw.  If path A is no
/// longer allowed the window goes off here and now, before the engine (or
/// anything else) draws again; the framebuffer under it already holds the
/// same or a newer pane, so nothing stale is uncovered.
pub fn plane_check(sole_native_window: bool) {
    SOLE_NATIVE.store(sole_native_window, Ordering::Release);
    if crate::drivers::vga::gui_plane_writes() != OWN_GEN.load(Ordering::Acquire) {
        FOREIGN.store(true, Ordering::Release);
    }
    if OVL_SHOWN.load(Ordering::Acquire) && !gate_now(true, false) {
        force_fb();
    }
}

/// After the engine's own draw (`end_frame` done): its writes are not
/// foreign.  A FULL redraw repainted every pixel the engine owns, so a
/// foreign write before it no longer shows - the flag clears only then.
pub fn plane_settled(full: bool) {
    OWN_GEN.store(crate::drivers::vga::gui_plane_writes(), Ordering::Release);
    if full {
        FOREIGN.store(false, Ordering::Release);
    }
}

/// The gate without the per-pane parts (`dst_ok`, `stuck`), which the
/// commit adds.
fn gate_now(dst_ok: bool, stuck: bool) -> bool {
    lp::overlay_allowed(&lp::OverlayGate {
        enabled: OVERLAY_BUILT && super::demo_stream_hd::overlay_enabled(),
        sole_native_window: SOLE_NATIVE.load(Ordering::Acquire),
        no_foreign_writes: !FOREIGN.load(Ordering::Acquire),
        screensaver: super::screensaver::is_active(),
        demo_stream: super::demo_stream_hd::running(),
        stuck,
        dst_ok,
    })
}

/// Window off now; the label stops saying `overlay`.
fn force_fb() {
    ovl_hw::hide();
    OVL_SHOWN.store(false, Ordering::Release);
    OVL_BEHIND.store(false, Ordering::Release);
    if PATH.load(Ordering::Acquire) == path_code(Path::Overlay) {
        PATH.store(path_code(Path::FbCpu), Ordering::Release);
    }
}

/// The live picture is on the hardware overlay layer right now.
#[must_use]
pub fn overlay_shown() -> bool {
    OVL_SHOWN.load(Ordering::Acquire)
}

fn path_code(p: Path) -> u8 {
    match p {
        Path::None => 0,
        Path::Overlay => 1,
        Path::FbRga => 2,
        Path::FbCpu => 3,
    }
}

fn path_of(c: u8) -> Path {
    match c {
        1 => Path::Overlay,
        2 => Path::FbRga,
        3 => Path::FbCpu,
        _ => Path::None,
    }
}

/// `detect status` `live=`: the path the live pane draws with, `none`
/// when no pane is open.  Atomics only (called under `det_svc`'s RUN lock).
#[must_use]
pub fn path_label() -> &'static str {
    path_of(PATH.load(Ordering::Acquire)).label()
}

/// Tail of the `detect status` live line: the picture delay while a pane
/// draws, else the path used before the last release (so a status typed
/// just after a window closed still names it).
#[must_use]
pub fn status_suffix() -> String {
    let lag = LAG_MS.load(Ordering::Acquire);
    if PATH.load(Ordering::Acquire) != 0 && lag != u64::MAX {
        let mut t = alloc::format!(" live_lag_ms={lag}");
        let skipped = OVL_SKIPPED.load(Ordering::Relaxed);
        if skipped > 0 {
            t.push_str(&alloc::format!(" overlay_skipped={skipped}"));
        }
        if OVL_BEHIND.load(Ordering::Acquire) {
            t.push_str(" overlay_behind");
        }
        if OVL_STUCK.load(Ordering::Acquire) {
            t.push_str(" overlay=stuck");
        }
        return t;
    }
    let last = path_of(LAST_PATH.load(Ordering::Acquire));
    if last == Path::None {
        String::new()
    } else {
        alloc::format!(" (last {})", last.label())
    }
}

/// Service pump (every origin; one atomic load when no pane was open):
/// 2 s after the last pane read, release `det_svc`'s copy buffer.
pub fn pump() {
    let t = LAST_USE_MS.load(Ordering::Acquire);
    if t == 0 || ds::clock_ms().saturating_sub(t) <= IDLE_RELEASE_MS {
        return;
    }
    // A buffer RGA2 may still write is kept: retried on a later pump.
    if ds::live_release() {
        LAST_USE_MS.store(0, Ordering::Release);
        let p = PATH.swap(0, Ordering::AcqRel);
        if p != 0 {
            LAST_PATH.store(p, Ordering::Release);
        }
        LAG_MS.store(u64::MAX, Ordering::Release);
    }
}

/// One pane's held pair and measurements (lives in the widget; the
/// picture buffer keeps its capacity, so no per-frame heap).
#[derive(Default)]
pub struct LiveView {
    pic: Vec<u32>,
    pic_wh: (u32, u32),
    frame_wh: (u32, u32),
    /// (seq, capture ms) of the pair on screen.
    held: Option<(u64, u64)>,
    rate: RateMeter,
    last_src: Option<u64>,
    ai_on: bool,
    /// Pane size the copies are made at (set at draw).
    pane: (u32, u32),
    banner: Option<Banner>,
    /// The picture (and the AI layers over it) must be re-blitted at the
    /// next draw: a new pair, a withdrawal, a banner or layer-age change.
    /// Otherwise a poll redraws only the warning bar row (fix round 1: a
    /// full-pane CPU blit per poll stole core 0 from the detector).
    need_full: bool,
    /// Draw scratch kept for the pane's life (fix round 1: no per-draw
    /// heap; reserved with `try_reserve`, never an aborting allocation).
    band: Vec<u32>,
    col: Vec<usize>,
    /// The last draw could not get its scratch: the pane says so.
    no_mem: bool,
    /// Path A bookkeeping (pure) and the picture rectangle of the last
    /// full draw (what `overlay_commit` copies).
    ovl: lp::OverlayFlip,
    ovl_dst: Option<lp::Rect>,
    /// Pane rectangle of the last full draw (`live_pane::dst_ok`).
    pane_rect: Option<lp::Rect>,
}

impl Drop for LiveView {
    /// Window closed (fix round 1, M1): no lag is current any more, and the
    /// path becomes "last" so `detect status` never shows a stale delay.
    fn drop(&mut self) {
        overlay_off(self);
        LAG_MS.store(u64::MAX, Ordering::Release);
        mark_none();
    }
}

/// Nothing is drawn by a live pane right now (degenerate pane, AI off,
/// window closed): `live=none`, the previous path kept as "last".
pub fn mark_none() {
    let p = PATH.swap(0, Ordering::AcqRel);
    if p != 0 {
        LAST_PATH.store(p, Ordering::Release);
    }
}

/// Ask for a full redraw at the next draw (AI layer ages changed).
pub fn want_full(v: &mut LiveView) {
    v.need_full = true;
}

/// Whether the next draw must re-blit the picture.
#[must_use]
pub fn needs_full(v: &LiveView) -> bool {
    v.need_full
}

/// The last draw failed to get its scratch buffers.
#[must_use]
pub fn out_of_memory(v: &LiveView) -> bool {
    v.no_mem
}

/// Grow `v` to `n` elements within a `try_reserve`; false on failure.
fn ensure<T: Copy + Default>(v: &mut Vec<T>, n: usize) -> bool {
    if v.len() < n {
        if v.try_reserve_exact(n - v.len()).is_err() {
            return false;
        }
        v.resize(n, T::default());
    }
    true
}

/// What `refresh` changed about the AI layers' pair.
pub enum Change {
    Keep,
    /// New pair: these results belong to the picture now held.
    Take(Detections, (u32, u32)),
    /// The held pair went stale / detection off: drop the results.
    Withdraw,
}

/// Read the newest complete pair (`try_lock` inside `det_svc`).  Returns
/// whether the pane must be redrawn and what happened to the pair.
pub fn refresh(v: &mut LiveView) -> (bool, Change) {
    let now = ds::clock_ms();
    // Never 0 (0 = "no pane"); the clock starts at boot.
    LAST_USE_MS.store(now.max(1), Ordering::Release);
    if let Ok((src, on)) = ds::live_meta() {
        v.last_src = src;
        v.ai_on = on;
    }
    let (pw, ph) = if v.pane == (0, 0) { (640, 360) } else { v.pane };
    let held_seq = v.held.map_or(0, |h| h.0);
    let res = ds::live_pair_into(&mut v.pic, pw, ph, held_seq);
    let read = match &res {
        Ok(p) => PairRead::Fresh {
            seq: p.det.seq,
            t_ms: p.t_ms,
        },
        Err("busy") => PairRead::Busy,
        Err(_) => PairRead::Gone,
    };
    let mut change = Change::Keep;
    match (pair_step(v.held, read, now, ds::STALE_MS), res) {
        (PairAction::Take, Ok(p)) => {
            v.held = Some((p.det.seq, p.t_ms));
            v.pic_wh = p.pic;
            v.frame_wh = p.frame;
            v.rate.tick(now);
            change = Change::Take(p.det, p.frame);
        }
        (PairAction::Withdraw, _) => {
            v.held = None;
            v.pic.clear();
            change = Change::Withdraw;
        }
        _ => {}
    }
    let b = Some(banner(v, now));
    let dirty = !matches!(change, Change::Keep) || b != v.banner;
    if dirty {
        v.need_full = true;
    }
    v.banner = b;
    (dirty, change)
}

fn banner(v: &LiveView, now: u64) -> Banner {
    lp::banner(now, v.held.map(|h| h.1), v.last_src, v.ai_on)
}

/// The banner the pane shows now (`Banner::None` = a current pair).
#[must_use]
pub fn current_banner(v: &LiveView) -> Banner {
    banner(v, ds::clock_ms())
}

/// The pane has a picture (a held pair).
#[must_use]
pub fn has_picture(v: &LiveView) -> bool {
    v.held.is_some() && !v.pic.is_empty()
}

/// Record the delay of the pair on screen for `detect status`.
pub fn note_lag(v: &LiveView) {
    if let Some((_, t)) = v.held {
        let t = v.ovl.screen_capture_ms(t);
        LAG_MS.store(ds::clock_ms().saturating_sub(t), Ordering::Release);
    }
}

/// Warning bar text + colour (AI on and a picture shown) and the pane tag
/// `AI <fps> fps  <lag> ms`.
#[must_use]
pub fn texts(v: &LiveView) -> Option<((String, u32), String)> {
    let (_, t) = v.held?;
    // The picture actually on screen (an unlatched overlay flip keeps an
    // older pair up): final review I1.
    let t = v.ovl.screen_capture_ms(t);
    let now = ds::clock_ms();
    let lag = now.saturating_sub(t);
    let fps = v.rate.fps_x10(now);
    Some((
        lp::warning(lag),
        alloc::format!("AI {}.{} fps  {} ms", fps / 10, fps % 10, lag),
    ))
}

/// Blit the held picture into `pane` (letterboxed: AI layers must sit on
/// their own frame, so `fit=cover` cropping is not offered here) and return
/// `(dst, crop)` for mapping boxes with `live_pane::map_box`.  None = no
/// picture (the caller draws the banner instead).
pub fn draw_pane(v: &mut LiveView, pane: lp::Rect) -> Option<(lp::Rect, lp::Rect)> {
    v.need_full = false;
    v.no_mem = false;
    v.pane = (pane.w, pane.h);
    v.ovl_dst = None;
    v.pane_rect = Some(pane);
    let (pw, ph) = v.pic_wh;
    let (fw, fh) = v.frame_wh;
    if v.held.is_none() || pw == 0 || ph == 0 || v.pic.len() != (pw * ph) as usize {
        PATH.store(path_code(Path::None), Ordering::Release);
        return None;
    }
    let (dst, crop) = lp::fit(fw, fh, pane, false);
    if dst.w == 0 || dst.h == 0 || dst.x < 0 || dst.y < 0 {
        PATH.store(path_code(Path::None), Ordering::Release);
        return None;
    }
    let path = lp::choose(&lp::PathInputs {
        has_pair: true,
        // Neither the overlay nor an RGA2 framebuffer blit is wired: the
        // CPU loop below is what runs, and the label must say so.
        ..lp::PathInputs::default()
    });
    PATH.store(path_code(path), Ordering::Release);
    note_lag(v);
    // Nearest sample: screen pixel -> source frame (through crop) -> copy
    // pixel (the copy is the frame scaled to `pic_wh`).  Row bands with one
    // rect blit each, as `ui_engine::blit_frame`.
    const BAND: usize = 24;
    let (dw, dh) = (dst.w as usize, dst.h as usize);
    if !ensure(&mut v.band, dw * BAND.min(dh)) || !ensure(&mut v.col, dw) {
        v.no_mem = true;
        PATH.store(path_code(Path::None), Ordering::Release);
        return None;
    }
    for (x, c) in v.col[..dw].iter_mut().enumerate() {
        let fx = u64::from(crop.x as u32) + x as u64 * u64::from(crop.w) / dw as u64;
        *c = ((fx * u64::from(pw) / u64::from(fw.max(1))) as usize).min(pw as usize - 1);
    }
    let (band, col) = (&mut v.band, &v.col[..dw]);
    let mut y0 = 0usize;
    while y0 < dh {
        let rows = BAND.min(dh - y0);
        for ry in 0..rows {
            let fy = u64::from(crop.y as u32) + (y0 + ry) as u64 * u64::from(crop.h) / dh as u64;
            let sy = ((fy * u64::from(ph) / u64::from(fh.max(1))) as usize).min(ph as usize - 1);
            let src = &v.pic[sy * pw as usize..(sy + 1) * pw as usize];
            for (d, &cx) in band[ry * dw..ry * dw + dw].iter_mut().zip(col.iter()) {
                *d = src[cx] | 0xFF00_0000;
            }
        }
        crate::drivers::vga::restore_rect(
            dst.x as usize,
            dst.y as usize + y0,
            dw,
            rows,
            &band[..dw * rows],
        );
        y0 += rows;
    }
    v.ovl_dst = Some(dst);
    Some((dst, crop))
}

/// No picture in the pane (banner, AI off, window closed): the overlay
/// window, if it shows this pane, goes off at once.
pub fn overlay_off(v: &mut LiveView) {
    v.ovl_dst = None;
    if v.ovl.shown() {
        v.ovl.refused();
    }
    if v.ovl.shown() || OVL_SHOWN.load(Ordering::Acquire) {
        ovl_hw::hide();
    }
    OVL_SHOWN.store(false, Ordering::Release);
    OVL_BEHIND.store(false, Ordering::Release);
    // Fix round 1 (I2): `live=` never says overlay once the window is off.
    if PATH.load(Ordering::Acquire) == path_code(Path::Overlay) {
        mark_none();
    }
}

/// Path A, after a FULL draw put the picture and its AI layers into the
/// framebuffer: copy that pane into the overlay buffer the window is not
/// scanning and show / flip to it.  Bar-only redraws never call this (the
/// bar is outside the picture rectangle).  Never waits: an unlatched flip
/// means this pair is skipped and the next poll redraws in full to retry.
pub fn overlay_commit(v: &mut LiveView) {
    let Some(dst) = v.ovl_dst.take() else {
        return;
    };
    // The demo stream drives the same window; another owner, a window
    // turned off behind our back (`monitor video overlay off`), or
    // `plane_check` hiding it resets us.
    if v.ovl.shown() && (!ovl_hw::on() || !OVL_SHOWN.load(Ordering::Acquire)) {
        v.ovl.refused();
    }
    // Fix round 1 (I3): the window must lie wholly on the mode and wholly
    // inside its own pane, or it would cover neighbouring widgets.
    let st = crate::drivers::vga::status();
    let on_screen = v.pane_rect.is_some_and(|p| {
        lp::dst_ok(
            dst,
            p,
            u32::try_from(st.mode_width).unwrap_or(0),
            u32::try_from(st.mode_height).unwrap_or(0),
        )
    });
    let usable = gate_now(on_screen, v.ovl.stuck())
        && super::demo_stream_hd::ovl::scale_ok(dst.w, dst.h, dst.w, dst.h)
        && ovl_hw::buffers_for(dst.w as usize * dst.h as usize);
    let step = v
        .ovl
        .step(usable, dst, true, ovl_hw::flip_latched(), ds::clock_ms());
    let path = match step {
        lp::OverlayStep::Show(n) | lp::OverlayStep::Flip(n) => {
            let ok = ovl_hw::fill_from_fb(n, dst)
                && match step {
                    lp::OverlayStep::Show(_) => ovl_hw::show(n, dst),
                    _ => ovl_hw::flip(n),
                };
            if ok {
                if let Some((_, t)) = v.held {
                    v.ovl.wrote(n, t);
                }
            }
            if ok {
                OVL_BEHIND.store(false, Ordering::Release);
                Path::Overlay
            } else {
                v.ovl.refused();
                ovl_hw::hide();
                Path::FbCpu
            }
        }
        lp::OverlayStep::Skip => {
            OVL_SKIPPED.fetch_add(1, Ordering::Relaxed);
            OVL_BEHIND.store(true, Ordering::Release);
            v.need_full = true;
            Path::Overlay
        }
        lp::OverlayStep::Stuck => {
            ovl_hw::hide();
            OVL_BEHIND.store(false, Ordering::Release);
            if !OVL_STUCK.swap(true, Ordering::AcqRel) {
                crate::kernel::console_log::status_note(
                    "live pane: overlay flip did not latch; the pane is back on the framebuffer path",
                );
            }
            Path::FbCpu
        }
        lp::OverlayStep::Keep => Path::Overlay,
        lp::OverlayStep::Hide => {
            ovl_hw::hide();
            OVL_BEHIND.store(false, Ordering::Release);
            Path::FbCpu
        }
        lp::OverlayStep::Fb => Path::FbCpu,
    };
    OVL_SHOWN.store(v.ovl.shown(), Ordering::Release);
    PATH.store(path_code(path), Ordering::Release);
}

/// The two overlay buffers and the window calls.  Real only with the native
/// RK3588 display driver; elsewhere inert (never allocates).
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
mod ovl_hw {
    use super::lp;
    use crate::kernel::demo_stream_hd::ovl;
    use spin::Mutex;

    /// (buffer physical addresses, capacity in pixels).  Taken once at the
    /// first overlay use and kept for the boot (like the demo stream's);
    /// a later, larger pane than the first falls back to the framebuffer.
    static BUFS: Mutex<Option<([usize; 2], usize)>> = Mutex::new(None);
    static TRIED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

    /// Whole buffer below 4 GiB (`dma_pa_ok` checks the end too).
    fn alloc_dma(bytes: usize) -> Option<usize> {
        let page = crate::kernel::memory::PAGE_SIZE_4K;
        let pages = bytes.div_ceil(page).max(1);
        let addr = crate::kernel::frame_allocator::PAGE_FRAMES.alloc_frames(pages)?;
        let ok = addr.checked_add(pages * page).is_some_and(|end| {
            end <= 0x1_0000_0000
                && crate::kernel::memory::dma_pa_ok(addr as u64)
                && crate::kernel::memory::dma_pa_ok((end - 1) as u64)
        });
        if !ok {
            free_dma(addr, bytes);
            return None;
        }
        Some(addr)
    }

    fn free_dma(addr: usize, bytes: usize) {
        let pages = bytes.div_ceil(crate::kernel::memory::PAGE_SIZE_4K).max(1);
        // SAFETY: `addr` came from `alloc_frames(pages)` above and nothing
        // else holds it (never shown, never handed out).
        unsafe { crate::kernel::frame_allocator::PAGE_FRAMES.free_frames(addr, pages) };
    }

    pub fn buffers_for(px: usize) -> bool {
        let Some(mut g) = BUFS.try_lock() else {
            return false;
        };
        if g.is_none() && !TRIED.swap(true, core::sync::atomic::Ordering::AcqRel) {
            let a = alloc_dma(px * 4);
            let b = a.and_then(|_| alloc_dma(px * 4));
            if let (Some(a), Some(b)) = (a, b) {
                *g = Some(([a, b], px));
            } else {
                if let Some(a) = a {
                    free_dma(a, px * 4);
                }
                crate::kernel::console_log::status_note(
                    "live pane: no overlay buffers below 4 GiB; the pane stays on the framebuffer path",
                );
            }
        }
        g.is_some_and(|(_, cap)| px <= cap)
    }

    fn pa(n: u8) -> Option<usize> {
        BUFS.try_lock()?.map(|(b, _)| b[usize::from(n & 1)])
    }

    /// Copy the finished pane out of the GUI shadow buffer into buffer `n`
    /// (stride = pane width) and clean it to memory for the VOP2.
    pub fn fill_from_fb(n: u8, dst: lp::Rect) -> bool {
        let Some(base) = pa(n) else {
            return false;
        };
        let (w, h) = (dst.w as usize, dst.h as usize);
        // SAFETY: `base` is an identity-mapped buffer of at least w*h u32
        // (`buffers_for` checked the capacity), owned by this module; the
        // window scans the OTHER buffer (`OverlayFlip` latch rule).
        let buf = unsafe { core::slice::from_raw_parts_mut(base as *mut u32, w * h) };
        if crate::drivers::vga::save_rect(dst.x as usize, dst.y as usize, w, h, buf) != w * h {
            return false;
        }
        for p in buf.iter_mut() {
            *p |= 0xFF00_0000; // opaque: per-pixel alpha must not show the GUI
        }
        crate::arch::aarch64::flush_data_cache_range(base, base + w * h * 4);
        true
    }

    pub fn show(n: u8, dst: lp::Rect) -> bool {
        let Some(base) = pa(n) else {
            return false;
        };
        ovl::show(
            base,
            dst.w,
            dst.w,
            dst.h,
            dst.x as u32,
            dst.y as u32,
            dst.w,
            dst.h,
        )
    }

    /// False when the buffer cannot be named: the caller falls back to fb.
    pub fn flip(n: u8) -> bool {
        let Some(base) = pa(n) else {
            return false;
        };
        ovl::flip(base);
        true
    }

    pub fn flip_latched() -> bool {
        ovl::flip_latched()
    }

    pub fn hide() {
        ovl::hide();
    }

    pub fn on() -> bool {
        ovl::on()
    }
}

#[cfg(not(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
)))]
mod ovl_hw {
    use super::lp;
    pub fn buffers_for(_: usize) -> bool {
        false
    }
    pub fn fill_from_fb(_: u8, _: lp::Rect) -> bool {
        false
    }
    pub fn show(_: u8, _: lp::Rect) -> bool {
        false
    }
    pub fn flip(_: u8) -> bool {
        false
    }
    pub fn flip_latched() -> bool {
        true
    }
    pub fn hide() {}
    pub fn on() -> bool {
        false
    }
}
