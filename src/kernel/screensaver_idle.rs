//! Idle-screen screensaver policy (pure leaf, 2026-12-06).
//!
//! Until 2026-12-06 the screensaver was drawn only from the window-manager
//! run loop (`wm::WindowManager::process_input`), so the screen a board
//! actually idles on — the static start logo left by boot and by every GUI
//! exit — never showed it, whatever `screensaver timeout` said.  The main
//! loop now asks [`step`] what to do each iteration; the glue is
//! `screensaver::idle_tick`.
//!
//! The saver covers ONLY the idle logo screen.  A foreground Python / NXUI /
//! WM session owns the scanout (and may be a patient monitor): while one is
//! up the answer is never `Draw`, and a saver that was showing is forgotten
//! without a repaint, because the screen is no longer ours to restore.
//!
//! No kernel dependencies: host-tested in `tests/kernel_unit_tests.rs`
//! (`screensaver_idle_tests`).

/// What the main loop does this iteration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Leave the screen alone.
    Nothing,
    /// Draw one screensaver frame.
    Draw,
    /// Input arrived (or the saver was switched off) while the saver was on
    /// the idle screen: put the logo screen back.
    Restore,
    /// Something else took the screen while the saver was showing: clear
    /// the "showing" state and paint nothing.
    Forget,
}

/// Everything [`step`] looks at.  Times are monotonic counter ticks.
#[derive(Clone, Copy, Debug)]
pub struct Inputs {
    pub now: u64,
    /// Counter frequency; 0 = unknown, never draw.
    pub freq_hz: u64,
    /// Idle timeout; 0 = screensaver disabled.
    pub timeout_secs: u64,
    /// Newest user activity (console byte, key, pointer, touch).
    pub last_activity: u64,
    /// A saver frame is on the idle screen now.
    pub shown: bool,
    /// When the last saver frame was drawn.
    pub last_frame: u64,
    /// How long that frame took to draw and flush.
    pub last_cost: u64,
    /// A foreground session owns the screen, or there is no display.
    pub blocked: bool,
}

/// Frames per second the saver aims for when drawing is cheap.
pub const TARGET_FPS: u64 = 15;

/// A frame may take at most 1/`COST_SHARE` of core 0: the next one is not
/// started before `COST_SHARE` times the last frame's cost has passed.  The
/// main loop also serves the console, SSH and the medical listeners, and a
/// full 4K software repaint is tens of milliseconds.
pub const COST_SHARE: u64 = 4;

/// Ticks between two saver frames.
pub fn frame_period(freq_hz: u64, last_cost: u64) -> u64 {
    (freq_hz / TARGET_FPS).max(last_cost.saturating_mul(COST_SHARE))
}

/// True when the user has been idle for at least the timeout.
pub fn idle_long_enough(i: &Inputs) -> bool {
    if i.timeout_secs == 0 || i.freq_hz == 0 {
        return false;
    }
    i.now.wrapping_sub(i.last_activity) / i.freq_hz >= i.timeout_secs
}

/// The decision for one main-loop iteration.
pub fn step(i: &Inputs) -> Step {
    if i.blocked {
        return if i.shown { Step::Forget } else { Step::Nothing };
    }
    let idle = idle_long_enough(i);
    match (i.shown, idle) {
        (true, false) => Step::Restore,
        (false, false) => Step::Nothing,
        (false, true) => Step::Draw,
        (true, true) => {
            if i.now.wrapping_sub(i.last_frame) >= frame_period(i.freq_hz, i.last_cost) {
                Step::Draw
            } else {
                Step::Nothing
            }
        }
    }
}
