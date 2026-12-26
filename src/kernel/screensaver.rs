//! Screensaver — activates after a configurable idle timeout.
//!
//! Activity is tracked via [`record_activity`] (call on any user input).
//! Two drivers: the main loop calls [`idle_tick`] every iteration, which
//! covers the idle start-logo screen (2026-12-06; policy in the pure leaf
//! `screensaver_idle.rs`), and the WM run loop asks [`is_active`] each
//! frame and draws [`draw_frame`] instead of the desktop.  A foreground
//! Python / NXUI app is never covered.
//!
//! Runtime configuration is supported via [`set_timeout`] and [`set_style`].
//! These override the compile-time branding defaults until next boot.

use crate::drivers::vga;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};

// ---------------------------------------------------------------------------
// Activity tracking
// ---------------------------------------------------------------------------

/// Monotonic tick of the last user-visible input event.
static LAST_ACTIVITY: AtomicU64 = AtomicU64::new(0);

/// Whether the screensaver is currently active.
static ACTIVE: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------
// Runtime configuration (overrides branding defaults at runtime)
// ---------------------------------------------------------------------------

/// Runtime-overridable idle timeout in seconds.
/// `u64::MAX` means "use the branding default".
static RUNTIME_TIMEOUT_SECS: AtomicU64 = AtomicU64::new(u64::MAX);

/// Runtime-overridable style index (see [`style_index_to_name`]).
/// `u8::MAX` means "use the branding default".
static RUNTIME_STYLE: AtomicU8 = AtomicU8::new(u8::MAX);

/// Style index constants.
const STYLE_BOUNCING_LOGO: u8 = 0;
const STYLE_STARFIELD: u8 = 1;
const STYLE_CLOCK: u8 = 2;
const STYLE_BLANK: u8 = 3;

fn style_name_to_index(name: &str) -> Option<u8> {
    match name {
        "bouncing_logo" => Some(STYLE_BOUNCING_LOGO),
        "starfield" => Some(STYLE_STARFIELD),
        "clock" => Some(STYLE_CLOCK),
        "blank" => Some(STYLE_BLANK),
        _ => None,
    }
}

fn style_index_to_name(idx: u8) -> &'static str {
    match idx {
        STYLE_STARFIELD => "starfield",
        STYLE_CLOCK => "clock",
        STYLE_BLANK => "blank",
        _ => "bouncing_logo",
    }
}

/// Returns the effective timeout in seconds (runtime override or branding default).
pub fn effective_timeout_secs() -> u64 {
    let rt = RUNTIME_TIMEOUT_SECS.load(Ordering::Relaxed);
    if rt == u64::MAX {
        u64::from(super::branding::SCREENSAVER_TIMEOUT_SECS)
    } else {
        rt
    }
}

/// Returns the effective style name (runtime override or branding default).
pub fn effective_style() -> &'static str {
    let rt = RUNTIME_STYLE.load(Ordering::Relaxed);
    if rt == u8::MAX {
        super::branding::SCREENSAVER_STYLE
    } else {
        style_index_to_name(rt)
    }
}

/// Override the idle timeout at runtime.  Pass `0` to disable the screensaver.
pub fn set_timeout(secs: u64) {
    RUNTIME_TIMEOUT_SECS.store(secs, Ordering::Relaxed);
}

/// Override the screensaver style at runtime.
/// Returns `false` if `name` is not a recognised style.
pub fn set_style(name: &str) -> bool {
    match style_name_to_index(name) {
        Some(idx) => {
            RUNTIME_STYLE.store(idx, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

/// Reset both timeout and style back to the branding defaults.
pub fn reset_to_defaults() {
    RUNTIME_TIMEOUT_SECS.store(u64::MAX, Ordering::Relaxed);
    RUNTIME_STYLE.store(u8::MAX, Ordering::Relaxed);
}

/// Record user activity (call from input polling).
#[inline]
pub fn record_activity() {
    let now = crate::arch::aarch64::counter_value();
    LAST_ACTIVITY.store(now, Ordering::Relaxed);
    if ACTIVE.load(Ordering::Relaxed) {
        ACTIVE.store(false, Ordering::Relaxed);
    }
}

/// Counter value of the last recorded activity (0 = none this boot).  The
/// scheduled cert check-in's input-idleness gate (Plan D fix round 2).
pub fn last_activity_ticks() -> u64 {
    LAST_ACTIVITY.load(Ordering::Relaxed)
}

/// Returns `true` when user-visible activity happened within `window_ticks`.
#[inline]
pub fn recently_active(now_ticks: u64, window_ticks: u64) -> bool {
    if window_ticks == 0 {
        return false;
    }

    let last = LAST_ACTIVITY.load(Ordering::Relaxed);
    last != 0 && now_ticks.wrapping_sub(last) <= window_ticks
}

/// Returns `true` when the screensaver should be displayed.
///
/// Call this once per frame from the WM loop.  It compares the elapsed
/// idle time against the effective timeout (runtime override or branding default).
pub fn is_active() -> bool {
    let timeout_secs = effective_timeout_secs();
    if timeout_secs == 0 {
        return false;
    }

    let freq = crate::arch::aarch64::counter_frequency_hz();
    if freq == 0 {
        return false;
    }

    let now = crate::arch::aarch64::counter_value();
    let last = LAST_ACTIVITY.load(Ordering::Relaxed);
    let elapsed_ticks = now.wrapping_sub(last);
    let elapsed_secs = elapsed_ticks / freq;

    if elapsed_secs >= timeout_secs {
        ACTIVE.store(true, Ordering::Relaxed);
        true
    } else {
        false
    }
}

/// Return `true` if the screensaver was active (and we should dismiss it).
pub fn dismiss() -> bool {
    ACTIVE.swap(false, Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Idle screen (main loop), 2026-12-06
// ---------------------------------------------------------------------------

/// A saver frame drawn by [`idle_tick`] is on the idle logo screen.
static IDLE_SHOWN: AtomicBool = AtomicBool::new(false);
/// Counter value when [`idle_tick`] drew its last frame, and what it cost.
static IDLE_LAST_FRAME: AtomicU64 = AtomicU64::new(0);
static IDLE_LAST_COST: AtomicU64 = AtomicU64::new(0);
/// Times the saver came up on the idle screen this boot (`screensaver status`).
static IDLE_SHOWS: AtomicU64 = AtomicU64::new(0);
/// The first [`idle_tick`] counts as activity, so a long boot is not "idle".
static IDLE_SEEDED: AtomicBool = AtomicBool::new(false);
/// `vga::mode_generation` the idle screen was drawn for (2026-12-17): after
/// a display mode change (HDMI re-probe, `hdmi mode`, `camera follow`) the
/// start logo is drawn again at the new size instead of leaving the old
/// frame's pixels read at the new stride.
static IDLE_MODE_GEN: AtomicUsize = AtomicUsize::new(0);

/// Times the screensaver came up on the idle screen this boot.
pub fn idle_shows() -> u64 {
    IDLE_SHOWS.load(Ordering::Relaxed)
}

/// True while a saver frame from [`idle_tick`] is on the idle screen.
pub fn idle_shown() -> bool {
    IDLE_SHOWN.load(Ordering::Relaxed)
}

/// Screensaver on the idle logo screen: call once per main-loop iteration.
///
/// Before 2026-12-06 only the WM run loop drew the saver, so the screen a
/// board really idles on (the start logo) never showed it.  The decision is
/// the pure `screensaver_idle::step`; this is the glue.  Activity is the
/// newer of [`record_activity`] (console, WM) and the input drivers' own
/// stamp, so a mouse or touch that no console path sees still dismisses.
/// A foreground Python / NXUI / WM session owns the screen and is never
/// covered (it may be a patient monitor).  Main loop only: it repaints the
/// whole screen, which a nested pump must not do under a running GUI.
pub fn idle_tick() {
    use super::screensaver_idle::{step, Inputs, Step};

    if !IDLE_SEEDED.swap(true, Ordering::Relaxed) {
        IDLE_MODE_GEN.store(vga::mode_generation(), Ordering::Relaxed);
        record_activity();
        return;
    }
    let (w, h) = vga::mode_dims();
    let blocked = w <= 1
        || h <= 1
        || super::python::interpreter_busy()
        || super::python::foreground_gui_session_active()
        // Between two runs of an app whose profile says `screensaver off`.
        || super::app_state::screen_held()
        || super::wm::gui_active_window() != usize::MAX;
    if !blocked {
        let gen = vga::mode_generation();
        if IDLE_MODE_GEN.swap(gen, Ordering::Relaxed) != gen && !IDLE_SHOWN.load(Ordering::Relaxed)
        {
            // A running screensaver redraws its whole frame at the new size
            // by itself; the still start screen needs drawing once.
            vga::show_boot_logo_still();
            #[cfg(feature = "login-screen")]
            vga::draw_login_screen();
        }
    }
    let now = crate::arch::aarch64::counter_value();
    let last_activity = LAST_ACTIVITY
        .load(Ordering::Relaxed)
        .max(crate::drivers::virtio_input::last_input_ticks());
    let inputs = Inputs {
        now,
        freq_hz: crate::arch::aarch64::counter_frequency_hz(),
        timeout_secs: effective_timeout_secs(),
        last_activity,
        shown: IDLE_SHOWN.load(Ordering::Relaxed),
        last_frame: IDLE_LAST_FRAME.load(Ordering::Relaxed),
        last_cost: IDLE_LAST_COST.load(Ordering::Relaxed),
        blocked,
    };
    match step(&inputs) {
        Step::Nothing => {}
        Step::Draw => {
            if !IDLE_SHOWN.swap(true, Ordering::Relaxed) {
                IDLE_SHOWS.fetch_add(1, Ordering::Relaxed);
            }
            ACTIVE.store(true, Ordering::Relaxed);
            draw_frame(w, h);
            let done = crate::arch::aarch64::counter_value();
            IDLE_LAST_FRAME.store(done, Ordering::Relaxed);
            IDLE_LAST_COST.store(done.wrapping_sub(now), Ordering::Relaxed);
        }
        Step::Restore => {
            IDLE_SHOWN.store(false, Ordering::Relaxed);
            ACTIVE.store(false, Ordering::Relaxed);
            // The screen under the saver was the start logo (boot leaves it,
            // every GUI exit restores it): put that back, as one still frame.
            vga::show_boot_logo_still();
            #[cfg(feature = "login-screen")]
            vga::draw_login_screen();
        }
        Step::Forget => {
            IDLE_SHOWN.store(false, Ordering::Relaxed);
            ACTIVE.store(false, Ordering::Relaxed);
        }
    }
}

// ---------------------------------------------------------------------------
// Frame counter for animations (incremented each draw_frame call)
// ---------------------------------------------------------------------------

static FRAME: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// Public render entry point
// ---------------------------------------------------------------------------

/// Draw one frame of the active screensaver effect.
///
/// The style is determined by the runtime override (if set) or `branding::SCREENSAVER_STYLE`.
pub fn draw_frame(screen_w: usize, screen_h: usize) {
    let frame = FRAME.fetch_add(1, Ordering::Relaxed);

    match effective_style() {
        "starfield" => draw_starfield(screen_w, screen_h, frame),
        "clock" => draw_clock(screen_w, screen_h, frame),
        "blank" => draw_blank(screen_w, screen_h),
        // Default / "bouncing_logo"
        _ => draw_bouncing_logo(screen_w, screen_h, frame),
    }
}

// ---------------------------------------------------------------------------
// Bouncing Logo (DVD-style)
// ---------------------------------------------------------------------------

fn draw_bouncing_logo(screen_w: usize, screen_h: usize, frame: u64) {
    vga::begin_frame();
    vga::clear(0xFF00_0000); // black

    // Logo dimensions — use the boot logo BMP if available, otherwise a text
    // block showing the device name.
    let has_bmp = super::bmp::get_boot_logo_bytes().len() > 54;

    if has_bmp {
        draw_bouncing_bmp(screen_w, screen_h, frame);
    } else {
        draw_bouncing_text(screen_w, screen_h, frame);
    }

    vga::end_frame();
}

fn draw_bouncing_bmp(screen_w: usize, screen_h: usize, frame: u64) {
    // HD-format: logo fills up to 1/3 of the shorter screen edge (up from 1/4).
    let max_logo = core::cmp::min(screen_w, screen_h) / 3;
    let max_logo = core::cmp::max(max_logo, 64);
    let Some((logo_w, logo_h)) = super::bmp::nexusai_os_logo_scaled_dimensions(max_logo, max_logo)
    else {
        draw_bouncing_text(screen_w, screen_h, frame);
        return;
    };

    let (bx, by) = bounce_pos(screen_w, screen_h, logo_w, logo_h, frame);

    let _ = super::bmp::for_each_nexusai_os_logo_pixel_scaled(logo_w, logo_h, |lx, ly, argb| {
        let px = bx + lx;
        let py = by + ly;
        if px < screen_w && py < screen_h {
            vga::set_pixel(px, py, argb);
        }
    });
}

fn draw_bouncing_text(screen_w: usize, screen_h: usize, frame: u64) {
    let label = {
        let wm = super::branding::BOOT_WORDMARK;
        if wm.is_empty() {
            super::branding::DEVICE_NAME
        } else {
            wm
        }
    };
    let scale = if screen_w >= 1600 { 3 } else { 2 };
    let tw = super::font::str_width(label, scale);
    let th = super::font::CHAR_H * scale;

    let (bx, by) = bounce_pos(screen_w, screen_h, tw, th, frame);

    // Cycle through warm colours for a DVD-logo effect
    let hue = ((frame / 120) % 6) as u32;
    let fg = match hue {
        0 => 0xFF_FF_44_44, // red
        1 => 0xFF_44_FF_44, // green
        2 => 0xFF_44_44_FF, // blue
        3 => 0xFF_FF_FF_44, // yellow
        4 => 0xFF_FF_44_FF, // magenta
        _ => 0xFF_44_FF_FF, // cyan
    };

    super::font::for_each_text_pixel(bx, by, label, scale, |x, y| {
        if x < screen_w && y < screen_h {
            vga::set_pixel(x, y, fg);
        }
    });
}

/// Compute a bouncing position for an object of size (w, h) inside a
/// (`screen_w`, `screen_h`) rectangle, parameterised by `frame`.
fn bounce_pos(screen_w: usize, screen_h: usize, w: usize, h: usize, frame: u64) -> (usize, usize) {
    let area_w = screen_w.saturating_sub(w).max(1);
    let area_h = screen_h.saturating_sub(h).max(1);

    // Use different speeds for X and Y so the path isn't a simple diagonal.
    let fx = (frame.wrapping_mul(3)) as usize % (area_w * 2);
    let fy = (frame.wrapping_mul(2)) as usize % (area_h * 2);

    // Triangle-wave bounce
    let bx = if fx < area_w { fx } else { area_w * 2 - fx };
    let by = if fy < area_h { fy } else { area_h * 2 - fy };

    (bx, by)
}

// ---------------------------------------------------------------------------
// Starfield
// ---------------------------------------------------------------------------

/// Simple pseudo-random number from a seed.
fn xorshift32(mut state: u32) -> u32 {
    state ^= state << 13;
    state ^= state >> 17;
    state ^= state << 5;
    state
}

const NUM_STARS: usize = 128;

fn draw_starfield(screen_w: usize, screen_h: usize, frame: u64) {
    vga::begin_frame();
    vga::clear(0xFF00_0000);

    let cx = (screen_w / 2) as i64;
    let cy = (screen_h / 2) as i64;

    // Each star is seeded from its index; its position evolves with `frame`.
    let mut seed = 0xDEAD_BEEFu32;
    for _ in 0..NUM_STARS {
        seed = xorshift32(seed);
        let angle_fixed = seed & 0xFFFF; // 0..65535 representing 0..2π
        seed = xorshift32(seed);
        let speed = u64::from(seed % 3) + 1; // 1..3 pixels per frame
        seed = xorshift32(seed);
        let phase = u64::from(seed % 500); // initial depth offset

        let depth = ((frame.wrapping_mul(speed) + phase) % 600) as i64;

        // Convert angle + depth to screen coordinates
        // angle_fixed / 65536 * 2π — approximate with fixed-point sin/cos
        let (sin, cos) = fixed_sincos(i64::from(angle_fixed));
        let x = cx + (cos * depth) / 256;
        let y = cy + (sin * depth) / 256;

        if x >= 0 && x < screen_w as i64 && y >= 0 && y < screen_h as i64 {
            let brightness = core::cmp::min(255, (depth as u32 * 255) / 600);
            let col = 0xFF00_0000 | (brightness << 16) | (brightness << 8) | brightness;
            let px = x as usize;
            let py = y as usize;
            vga::set_pixel(px, py, col);
            // Make brighter stars larger
            if brightness > 150 {
                if px + 1 < screen_w {
                    vga::set_pixel(px + 1, py, col);
                }
                if py + 1 < screen_h {
                    vga::set_pixel(px, py + 1, col);
                }
            }
        }
    }

    vga::end_frame();
}

/// Fixed-point sin/cos approximation.  Input: 0..65535 → 0..2π.
/// Output: signed value in [-256, 256] range (8-bit fixed point).
fn fixed_sincos(angle: i64) -> (i64, i64) {
    // Quarter-wave symmetry lookup
    const Q: usize = 256; // quarter period

    // Map 0..65535 to 0..1023 (10-bit LUT index)
    let idx = ((angle & 0xFFFF) * 1024 / 65536) as usize;

    let (sin_val, cos_val) = match idx / Q {
        0 => {
            let i = idx % Q;
            (sin_lut(i), sin_lut(Q - i))
        }
        1 => {
            let i = idx % Q;
            (sin_lut(Q - i), (-sin_lut(i)))
        }
        2 => {
            let i = idx % Q;
            (-sin_lut(i), -sin_lut(Q - i))
        }
        _ => {
            let i = idx % Q;
            (-sin_lut(Q - i), sin_lut(i))
        }
    };

    (sin_val, cos_val)
}

/// Quarter-wave sine: maps 0..256 → 0..256 (fixed-point).
fn sin_lut(i: usize) -> i64 {
    // Quadratic approximation: sin(x) ≈ x*(512-x)/256 for x in 0..256
    let x = i as i64;
    (x * (512 - x)) / 256
}

// ---------------------------------------------------------------------------
// Clock
// ---------------------------------------------------------------------------

fn draw_clock(screen_w: usize, screen_h: usize, frame: u64) {
    vga::begin_frame();
    vga::clear(0xFF00_0000);

    // Wall clock (UCF TIME-001).  The previous code sliced HH:MM:SS out of
    // "YYYYMMDDTHHmmssZ" at [0..6] — i.e. rendered year/month digits as the
    // time — and showed a fabricated 2026-01-01 when unsynced
    // (platform-boot-time-power-v02).  Unset now says so.
    let iso = crate::kernel::wallclock::iso8601_now();
    let mut buf = *b"--:--:--";
    if let Some(ref i) = iso {
        buf.copy_from_slice(&i[11..19]);
    }
    let time_str = core::str::from_utf8(&buf).unwrap_or("--:--:--");

    // Large scale for the clock
    let scale = if screen_w >= 2560 {
        8
    } else if screen_w >= 1600 {
        6
    } else {
        4
    };
    let tw = super::font::str_width(time_str, scale);
    let th = super::font::CHAR_H * scale;

    // Slowly drift the clock position
    let _drift_x = ((frame / 4) as usize % (screen_w.saturating_sub(tw).max(1) * 2))
        .min(screen_w.saturating_sub(tw).max(1));
    let _drift_y = ((frame / 6) as usize % (screen_h.saturating_sub(th).max(1) * 2))
        .min(screen_h.saturating_sub(th).max(1));
    let area_w = screen_w.saturating_sub(tw).max(1);
    let area_h = screen_h.saturating_sub(th).max(1);
    let raw_x = (frame / 4) as usize % (area_w * 2);
    let raw_y = (frame / 6) as usize % (area_h * 2);
    let cx = if raw_x < area_w {
        raw_x
    } else {
        area_w * 2 - raw_x
    };
    let cy = if raw_y < area_h {
        raw_y
    } else {
        area_h * 2 - raw_y
    };

    // Soft bluish-white
    let fg = 0xFF_C8_D8_FF;

    super::font::for_each_text_pixel(cx, cy, time_str, scale, |x, y| {
        if x < screen_w && y < screen_h {
            vga::set_pixel(x, y, fg);
        }
    });

    // Date line beneath
    let date_str: &str = match iso {
        Some(ref i) => core::str::from_utf8(&i[0..10]).unwrap_or("TIME NOT SET"),
        None => "TIME NOT SET",
    };

    let date_scale = scale / 2;
    let dw = super::font::str_width(date_str, date_scale);
    let dx = cx + (tw.saturating_sub(dw)) / 2;
    let dy = cy + th + scale * 2;

    let date_fg = 0xFF_88_99_AA;
    super::font::for_each_text_pixel(dx, dy, date_str, date_scale, |x, y| {
        if x < screen_w && y < screen_h {
            vga::set_pixel(x, y, date_fg);
        }
    });

    vga::end_frame();
}

// ---------------------------------------------------------------------------
// Blank
// ---------------------------------------------------------------------------

fn draw_blank(_screen_w: usize, _screen_h: usize) {
    vga::begin_frame();
    vga::clear(0xFF00_0000);
    vga::end_frame();
}
