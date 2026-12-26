//! The idle screen of a device locked by its management (2026-12-25).
//!
//! Main loop only, like `screensaver::idle_tick`: it repaints the whole
//! screen.  It draws where the start logo stands and nowhere else: never over
//! an app, a window or the screensaver, because that may be a patient screen.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::drivers::vga;
use crate::kernel::{font, mdm_svc, python, screensaver, wm};

const NOT_SHOWN: u64 = u64::MAX;
/// `vga::gui_plane_writes` right after the lock screen was drawn.  Another
/// value now means somebody drew since, also the start logo.
static SHOWN: AtomicU64 = AtomicU64::new(NOT_SHOWN);

/// What the screen says has changed: draw it again.
pub fn refresh() {
    if SHOWN.load(Ordering::Relaxed) != NOT_SHOWN {
        SHOWN.store(0, Ordering::Relaxed);
    }
}

pub fn tick() {
    let shown = SHOWN.load(Ordering::Relaxed);
    let locked = mdm_svc::locked();
    if !locked && shown == NOT_SHOWN {
        return;
    }
    let (w, h) = vga::mode_dims();
    if w <= 1
        || h <= 1
        || screensaver::idle_shown()
        || python::interpreter_busy()
        || python::foreground_gui_session_active()
        || python::background_app_active()
        || wm::gui_active_window() != usize::MAX
        || vga::is_private()
    {
        return;
    }
    if !locked {
        SHOWN.store(NOT_SHOWN, Ordering::Relaxed);
        vga::show_boot_logo_still();
        return;
    }
    if shown == vga::gui_plane_writes() {
        return;
    }
    draw(w, h);
    vga::note_gui_plane_write();
    SHOWN.store(vga::gui_plane_writes(), Ordering::Relaxed);
}

fn draw(w: usize, h: usize) {
    let device = alloc::format!("device {}", mdm_svc::device_id());
    let unit = (w / 640).clamp(1, 4);
    let mut lines = alloc::vec![
        ("LOCKED", 4 * unit, 0xFFFF_FFFF),
        ("by the management of this device", unit, 0xFFC8_D2DC),
        (device.as_str(), 2 * unit, 0xFFFF_FFFF),
        (
            "To unlock, an Admin types at this console:",
            unit,
            0xFFC8_D2DC,
        ),
        (
            "mdm unlock --by <user> <password> <code>",
            unit,
            0xFFFF_FFFF,
        ),
    ];
    if matches!(
        crate::kernel::startup_cli::effective_app(),
        Some((_, false))
    ) {
        lines.push((
            "To start the device's app again: startup run",
            unit,
            0xFFFF_FFFF,
        ));
    }
    let height: usize = lines.iter().map(|l| font::CHAR_H * (l.1 + unit)).sum();
    let mut y = h.saturating_sub(height) / 2;
    vga::begin_frame();
    vga::clear(0xFF10_1820);
    for (text, scale, colour) in lines {
        let x = w.saturating_sub(font::str_width(text, scale)) / 2;
        let _ = font::draw_str_scaled(x, y, text, colour, None, scale);
        y += font::CHAR_H * (scale + unit);
    }
    vga::end_frame();
}
