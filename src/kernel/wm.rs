//! `NexusAI` OS embedded window manager.
//!
//! Renders a dark, industrial-grade GUI designed for embedded and edge
//! computing devices.  Uses a dashboard-style layout with status bar,
//! panel-based app views, and a tile launcher.
//!
//! # Layout (default 640×480)
//!
//! ```text
//! ┌────────────────────────────────────────────────────────────┐  ← y=0
//! │  NexusAI OS ●  eth0  ▲ 48°C  ■ 23%           12:34  ▸ ≡    │  ← status bar
//! ├────────────────────────────────────────────────────────────┤
//! │                                                            │
//! │  ┌─────────────┐ ┌─────────────┐ ┌─────────────┐          │
//! │  │  Terminal    │ │  Monitor    │ │  Network    │  ← tiles │
//! │  └─────────────┘ └─────────────┘ └─────────────┘          │
//! │                                                            │
//! │  ┌──────────────────────────────┐  ← panel (minimal)      │
//! │  │ ● Terminal           ─  ✕    │  ← panel header          │
//! │  ├──────────────────────────────┤                          │
//! │  │ [dark client area]           │                          │
//! │  └──────────────────────────────┘                          │
//! └────────────────────────────────────────────────────────────┘
//! ```

use crate::drivers::vga;
use crate::kernel::branding;
use crate::kernel::font;
use alloc::vec::Vec;

// ---------------------------------------------------------------------------
// Resolution-aware UI scale factor
// ---------------------------------------------------------------------------
// Returns an integer scale (1–5) based on screen height so that UI elements
// and text remain readable at any resolution from 480p to 8K.
//
// Scale mapping (optimised for HiDPI crispness):
//   ≥4320 → 5  (8K)
//   ≥2880 → 4  (5K / Retina iMac)
//   ≥2160 → 3  (4K — was 4; reduced to show more content & sharper glyphs)
//   ≥1440 → 2  (QHD / 1440p)
//   ≥ 900 → 2  (1080p)
//       …  → 1  (720p/480p)

static UI_SCALE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(1);

/// Compute and store the UI scale factor from the screen height.
// 2026-10-29 (IEC 62304 §5.5.2): the 1080p and 720p tiers both yield scale 2
// on purpose — the ladder keeps one arm per commented display tier so future
// DPI retuning has an obvious edit point per tier.
#[allow(clippy::if_same_then_else)]
pub fn set_scale(screen_h: usize) {
    // DPI_SCALE_OVERRIDE is a branding-time constant (0 = auto).  A match
    // instead of `> 0`: clippy absurd_extreme_comparisons rejects comparing
    // an unsigned constant against its type minimum, even though the value
    // is configuration-dependent, not type-dependent.
    let s = match branding::DPI_SCALE_OVERRIDE {
        v if v > 0 => v,
        _ => {
            if screen_h >= 4320 {
                5
            }
            // 8K
            else if screen_h >= 2880 {
                4
            }
            // 5K / Retina
            else if screen_h >= 2160 {
                3
            }
            // 4K — tighter to leverage DPI
            else if screen_h >= 1080 {
                2
            }
            // FHD / QHD
            else if screen_h >= 720 {
                2
            }
            // HD
            else {
                1
            }
        }
    };
    UI_SCALE.store(s, core::sync::atomic::Ordering::Relaxed);
}

/// Current UI scale (1 = base 640×480, 2 = 1080p, 3 = 4K, etc.).
#[inline]
pub fn ui_scale() -> usize {
    UI_SCALE.load(core::sync::atomic::Ordering::Relaxed)
}

/// Multiply a base-pixel value by the UI scale factor.
#[inline]
fn sc(base: usize) -> usize {
    base * ui_scale()
}

/// Text scale tracks UI scale up to 3 so that glyphs stay crisp on `HiDPI`
/// panels while remaining compact enough to preserve content density.
#[inline]
fn text_scale() -> usize {
    core::cmp::min(ui_scale(), 3)
}

// Scaled text helpers — forwards to font with the current scale factor.
#[inline]
fn wm_draw_str(x: usize, y: usize, s: &str, fg: u32) {
    // Ambient face (font library, 2026-11-28): builtin Edge Neo — byte-
    // identical to `draw_str_scaled` — unless the compositor (`composite*`,
    // UI font) or the NXUI engine (a window's `font=`) set one for the span
    // of its own drawing.  The Python `gui` toolkit reaches these painters
    // with no ambient face and stays on the builtin font.
    font::draw_ambient(x, y, s, fg, None, text_scale());
}
#[inline]
fn wm_draw_char(x: usize, y: usize, ch: char, fg: u32) {
    font::draw_char_scaled(x, y, ch, fg, None, text_scale());
}
#[allow(dead_code)]
#[inline]
fn wm_draw_str_shadowed(x: usize, y: usize, s: &str, fg: u32, shadow: u32) {
    let sc = text_scale();
    font::draw_ambient(x + 1, y + 1, s, shadow, None, sc);
    font::draw_ambient(x, y, s, fg, None, sc);
}
/// Pixel width of a string at current UI scale.
#[inline]
fn wm_text_w(s: &str) -> usize {
    font::ambient_width(s, text_scale())
}
/// Character cell width at current UI scale.
#[inline]
fn wm_ch_w() -> usize {
    font::CHAR_W * text_scale()
}
/// Character cell height at current UI scale.
#[inline]
fn wm_ch_h() -> usize {
    font::CHAR_H * text_scale()
}

// ---------------------------------------------------------------------------
// Theme system
// ---------------------------------------------------------------------------

/// Complete colour/style definition for one visual theme.
#[derive(Clone, Copy)]
pub struct Theme {
    pub name: &'static str,
    // Desktop / Background
    pub desktop_top: u32,
    pub desktop_bot: u32,
    pub desktop_grid: u32,
    // Window chrome
    pub window_bg: u32,
    pub client_bg: u32,
    pub title_active_top: u32,
    pub title_active_bot: u32,
    pub title_inactive_top: u32,
    pub title_inactive_bot: u32,
    pub title_text_active: u32,
    pub title_text_inactive: u32,
    // Accent & interactive
    pub accent: u32,
    pub accent_hover: u32,
    pub success: u32,
    pub warning: u32,
    pub error: u32,
    // Borders / separators
    pub border: u32,
    pub border_active: u32,
    pub separator: u32,
    // Text
    pub text: u32,
    pub text_secondary: u32,
    pub text_tertiary: u32,
    // Status bar
    pub taskbar_bg: u32,
    pub clock_text: u32,
    pub dock_item: u32,
    // Caption buttons
    pub close_bg: u32,
    pub close_hover: u32,
    pub caption_bg: u32,
    pub caption_hover: u32,
    // Scrollbar
    pub scrollbar_track: u32,
    pub scrollbar_thumb: u32,
    // Modern styling
    pub shadow_color: u32,
    pub border_radius: usize,
}

/// Built-in themes.
pub const THEME_DARK: Theme = Theme {
    name: "Dark Industrial",
    desktop_top: 0xFF_00_00_00,
    desktop_bot: 0xFF_00_00_00,
    desktop_grid: 0x00_00_00_00,
    window_bg: 0xFF_1A_25_38,
    client_bg: 0xFF_14_1E_30,
    title_active_top: 0xFF_24_35_50,
    title_active_bot: 0xFF_1D_2C_44,
    title_inactive_top: 0xFF_18_24_37,
    title_inactive_bot: 0xFF_14_1E_30,
    title_text_active: 0xFF_E8_F0_FA,
    title_text_inactive: 0xFF_7A_89_A0,
    accent: 0xFF_29_B6_F6,
    accent_hover: 0xFF_58_C7_FF,
    success: 0xFF_4A_D6_8F,
    warning: 0xFF_FFB_B44,
    error: 0xFF_FF_66_6F,
    border: 0xFF_2D_3E_58,
    border_active: 0xFF_29_B6_F6,
    separator: 0xFF_25_34_4D,
    text: 0xFF_DA_E4_F0,
    text_secondary: 0xFF_8B_9E_B5,
    text_tertiary: 0xFF_5F_72_89,
    taskbar_bg: 0xFF_0A_14_24,
    clock_text: 0xFF_A9_DA_FF,
    dock_item: 0xFF_21_31_4A,
    close_bg: 0xFF_88_44_4A,
    close_hover: 0xFF_C0_58_60,
    caption_bg: 0xFF_25_35_4E,
    caption_hover: 0xFF_31_44_60,
    scrollbar_track: 0xFF_22_31_48,
    scrollbar_thumb: 0xFF_4A_66_86,
    shadow_color: 0x40_00_00_00,
    border_radius: 8,
};

/// Modern Geist theme (Vercel-inspired)
pub const THEME_GEIST: Theme = Theme {
    name: "Geist",
    desktop_top: 0xFF_F7_F7_F4,
    desktop_bot: 0xFF_EE_EE_E8,
    desktop_grid: 0xFF_DD_DD_D5,
    window_bg: 0xFF_F8_F8_F5,
    client_bg: 0xFF_FF_FF_FC,
    title_active_top: 0xFF_EB_EB_E5,
    title_active_bot: 0xFF_E4_E4_DE,
    title_inactive_top: 0xFF_F1_F1_EC,
    title_inactive_bot: 0xFF_EA_EA_E4,
    title_text_active: 0xFF_00_00_00,
    title_text_inactive: 0xFF_66_66_60,
    accent: 0xFF_17_1B_23,
    accent_hover: 0xFF_35_3B_46,
    success: 0x0F_F0_CC_75,
    warning: 0xFF_FF_B8_13,
    error: 0xFF_FF_57_57,
    border: 0xFF_CE_CE_C5,
    border_active: 0xFF_17_1B_23,
    separator: 0xFF_DB_DB_D2,
    text: 0xFF_17_1B_23,
    text_secondary: 0xFF_5C_61_69,
    text_tertiary: 0xFF_8B_90_98,
    taskbar_bg: 0xFF_F3_F3_ED,
    clock_text: 0xFF_17_1B_23,
    dock_item: 0xFF_EC_EC_E4,
    close_bg: 0xFF_FF_57_57,
    close_hover: 0xFF_E5_3E_3E,
    caption_bg: 0xFF_E7_E7_E0,
    caption_hover: 0xFF_DA_DA_D2,
    scrollbar_track: 0xFF_E8_E8_E1,
    scrollbar_thumb: 0xFF_BE_BE_B5,
    shadow_color: 0xFF_D8_D8_D0,
    border_radius: 12,
};

/// Modern Catppuccin Mocha theme
pub const THEME_CATPPUCCIN: Theme = Theme {
    name: "Catppuccin Mocha",
    desktop_top: 0xFF_1E_1E_2E,
    desktop_bot: 0xFF_2A_2A_3D,
    desktop_grid: 0xFF_45_47_66,
    window_bg: 0xFF_31_3B_4C,
    client_bg: 0xFF_1E_1E_2E,
    title_active_top: 0xFF_45_47_66,
    title_active_bot: 0xFF_31_3B_4C,
    title_inactive_top: 0xFF_2A_2A_3D,
    title_inactive_bot: 0xFF_1E_1E_2E,
    title_text_active: 0xFF_CD_D6_F4,
    title_text_inactive: 0xFF_6C_70_86,
    accent: 0xFF_89_B4_FA,
    accent_hover: 0xFF_A6_C7_FF,
    success: 0xFF_A6_E3_A1,
    warning: 0xFF_F9_E2_AF,
    error: 0xFF_F3_8B_A8,
    border: 0xFF_45_47_66,
    border_active: 0xFF_89_B4_FA,
    separator: 0xFF_31_3B_4C,
    text: 0xFF_CD_D6_F4,
    text_secondary: 0xFF_A6_AD_C0,
    text_tertiary: 0xFF_6C_70_86,
    taskbar_bg: 0xFF_16_16_24,
    clock_text: 0xFF_89_D1_DC,
    dock_item: 0xFF_2A_2A_3D,
    close_bg: 0xFF_F3_8B_A8,
    close_hover: 0xFF_FF_A9_C0,
    caption_bg: 0xFF_31_3B_4C,
    caption_hover: 0xFF_45_47_66,
    scrollbar_track: 0xFF_2A_2A_3D,
    scrollbar_thumb: 0xFF_45_47_66,
    shadow_color: 0x40_00_00_00,
    border_radius: 10,
};

/// GitHub Dark theme
pub const THEME_GITHUB: Theme = Theme {
    name: "GitHub Dark",
    desktop_top: 0xFF_0D_11_17,
    desktop_bot: 0xFF_16_1B_22,
    desktop_grid: 0xFF_30_36_41,
    window_bg: 0xFF_16_1B_22,
    client_bg: 0xFF_0D_11_17,
    title_active_top: 0xFF_21_26_2D,
    title_active_bot: 0xFF_16_1B_22,
    title_inactive_top: 0xFF_16_1B_22,
    title_inactive_bot: 0xFF_0D_11_17,
    title_text_active: 0xFF_C9_D1_D9,
    title_text_inactive: 0xFF_6E_76_81,
    accent: 0xFF_58_A6_FF,
    accent_hover: 0xFF_79_C0_FF,
    success: 0xFF_3F_B9_50,
    warning: 0xFF_D2_98_00,
    error: 0xFF_F8_57_52,
    border: 0xFF_30_36_41,
    border_active: 0xFF_58_A6_FF,
    separator: 0xFF_21_26_2D,
    text: 0xFF_C9_D1_D9,
    text_secondary: 0xFF_8B_94_A5,
    text_tertiary: 0xFF_6E_76_81,
    taskbar_bg: 0xFF_0D_11_17,
    clock_text: 0xFF_58_A6_FF,
    dock_item: 0xFF_21_26_2D,
    close_bg: 0xFF_F8_57_52,
    close_hover: 0xFF_FF_7B_72,
    caption_bg: 0xFF_21_26_2D,
    caption_hover: 0xFF_30_36_41,
    scrollbar_track: 0xFF_16_1B_22,
    scrollbar_thumb: 0xFF_30_36_41,
    shadow_color: 0x30_00_00_00,
    border_radius: 8,
};

pub const THEME_NORD: Theme = Theme {
    name: "Nord",
    desktop_top: 0xFF_2E_34_40,
    desktop_bot: 0xFF_3B_42_52,
    desktop_grid: 0x06_D8_DE_E9,
    window_bg: 0xFF_3B_42_52,
    client_bg: 0xFF_2E_34_40,
    title_active_top: 0xFF_43_4C_5E,
    title_active_bot: 0xFF_3B_42_52,
    title_inactive_top: 0xFF_2E_34_40,
    title_inactive_bot: 0xFF_2E_34_40,
    title_text_active: 0xFF_EC_EF_F4,
    title_text_inactive: 0xFF_6C_7A_96,
    accent: 0xFF_88_C0_D0,
    accent_hover: 0xFF_81_A1_C1,
    success: 0xFF_A3_BE_8C,
    warning: 0xFF_EB_CB_8B,
    error: 0xFF_BF_61_6A,
    border: 0xFF_4C_56_6A,
    border_active: 0xFF_88_C0_D0,
    separator: 0xFF_43_4C_5E,
    text: 0xFF_EC_EF_F4,
    text_secondary: 0xFF_81_A1_C1,
    text_tertiary: 0xFF_6C_7A_96,
    taskbar_bg: 0xFF_2E_34_40,
    clock_text: 0xFF_A3_BE_8C,
    dock_item: 0xFF_43_4C_5E,
    close_bg: 0xFF_BF_61_6A,
    close_hover: 0xFF_D0_87_70,
    caption_bg: 0xFF_43_4C_5E,
    caption_hover: 0xFF_4C_56_6A,
    scrollbar_track: 0xFF_43_4C_5E,
    scrollbar_thumb: 0xFF_6C_7A_96,
    shadow_color: 0x3A_00_00_00,
    border_radius: 6,
};

pub const THEME_SOLARIZED: Theme = Theme {
    name: "Solarized",
    desktop_top: 0xFF_00_2B_36,
    desktop_bot: 0xFF_07_36_42,
    desktop_grid: 0x06_58_6E_75,
    window_bg: 0xFF_07_36_42,
    client_bg: 0xFF_00_2B_36,
    title_active_top: 0xFF_0A_40_4E,
    title_active_bot: 0xFF_07_36_42,
    title_inactive_top: 0xFF_00_2B_36,
    title_inactive_bot: 0xFF_00_2B_36,
    title_text_active: 0xFF_FD_F6_E3,
    title_text_inactive: 0xFF_58_6E_75,
    accent: 0xFF_26_8B_D2,
    accent_hover: 0xFF_2A_A1_98,
    success: 0xFF_85_99_00,
    warning: 0xFF_B5_89_00,
    error: 0xFF_DC_32_2F,
    border: 0xFF_58_6E_75,
    border_active: 0xFF_26_8B_D2,
    separator: 0xFF_07_36_42,
    text: 0xFF_93_A1_A1,
    text_secondary: 0xFF_65_7B_83,
    text_tertiary: 0xFF_58_6E_75,
    taskbar_bg: 0xFF_00_2B_36,
    clock_text: 0xFF_B5_89_00,
    dock_item: 0xFF_0A_40_4E,
    close_bg: 0xFF_DC_32_2F,
    close_hover: 0xFF_CB_4B_16,
    caption_bg: 0xFF_0A_40_4E,
    caption_hover: 0xFF_58_6E_75,
    scrollbar_track: 0xFF_07_36_42,
    scrollbar_thumb: 0xFF_58_6E_75,
    shadow_color: 0x35_00_00_00,
    border_radius: 7,
};

const THEMES: [Theme; 6] = [
    THEME_DARK,
    THEME_GEIST,
    THEME_CATPPUCCIN,
    THEME_GITHUB,
    THEME_NORD,
    THEME_SOLARIZED,
];

/// The builtin theme.  The operator changes it on the desktop (Alt+T, the
/// context menu), a script through `_gui`; a script's goes with the script.
static THEME_INDEX: crate::kernel::script_marks::Choice =
    crate::kernel::script_marks::Choice::new(1);

/// Get the currently active theme.
#[inline]
pub fn theme() -> &'static Theme {
    // Safety: single-threaded cooperative kernel; CUSTOM_THEME is only
    // written by set_custom_theme_color / apply_custom_theme which run on
    // the same (only) core.
    unsafe {
        if CUSTOM_THEME_ACTIVE.load(core::sync::atomic::Ordering::Relaxed) {
            &CUSTOM_THEME
        } else {
            &THEMES[THEME_INDEX.get() % THEMES.len()]
        }
    }
}

/// Cycle to the next theme. Returns the new theme name.
/// Disables custom theme during cycling.
pub fn cycle_theme() -> &'static str {
    let next = (theme_index() + 1) % THEMES.len();
    set_theme(next);
    THEMES[next].name
}

/// [`cycle_theme`] for a script: undone by [`forget_script_state`].
pub fn cycle_theme_by_script() {
    set_theme_by_script(theme_index() + 1);
}

/// Set a specific theme by index (0..5). Disables custom theme.
pub fn set_theme(idx: usize) {
    CUSTOM_THEME_ACTIVE.store(false, core::sync::atomic::Ordering::Relaxed);
    THEME_INDEX.set(idx % THEMES.len());
    request_full_redraw();
}

/// [`set_theme`] for a script: undone by [`forget_script_state`].
pub fn set_theme_by_script(idx: usize) {
    CUSTOM_THEME_ACTIVE.store(false, core::sync::atomic::Ordering::Relaxed);
    THEME_INDEX.set_by_script(idx % THEMES.len());
    request_full_redraw();
}

/// Number of available themes.
pub fn theme_count() -> usize {
    THEMES.len()
}

/// Get the index of the currently selected built-in theme.
pub fn theme_index() -> usize {
    THEME_INDEX.get() % THEMES.len()
}

/// Deactivate the custom theme (revert to built-in theme).
pub fn deactivate_custom_theme() {
    CUSTOM_THEME_ACTIVE.store(false, core::sync::atomic::Ordering::Relaxed);
    request_full_redraw();
}

// ---------------------------------------------------------------------------
// Custom theme and programmable desktop API
// ---------------------------------------------------------------------------
// Supports runtime theme modification and desktop layout changes from
// user code (MicroPython or native).  Thread-safe for single-core kernel.

/// Mutable custom theme — starts as a copy of `THEME_DARK`, activated by
/// `set_custom_theme_color` or `apply_custom_theme`.
static mut CUSTOM_THEME: Theme = THEME_DARK;
static CUSTOM_THEME_ACTIVE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Theme color field identifiers for `set/get_custom_theme_color`.
pub mod theme_field {
    pub const DESKTOP_TOP: u32 = 0;
    pub const DESKTOP_BOT: u32 = 1;
    pub const DESKTOP_GRID: u32 = 2;
    pub const WINDOW_BG: u32 = 3;
    pub const CLIENT_BG: u32 = 4;
    pub const TITLE_ACTIVE_TOP: u32 = 5;
    pub const TITLE_ACTIVE_BOT: u32 = 6;
    pub const TITLE_INACTIVE_TOP: u32 = 7;
    pub const TITLE_INACTIVE_BOT: u32 = 8;
    pub const TITLE_TEXT_ACTIVE: u32 = 9;
    pub const TITLE_TEXT_INACTIVE: u32 = 10;
    pub const ACCENT: u32 = 11;
    pub const ACCENT_HOVER: u32 = 12;
    pub const BORDER: u32 = 13;
    pub const BORDER_ACTIVE: u32 = 14;
    pub const SEPARATOR: u32 = 15;
    pub const TEXT: u32 = 16;
    pub const TEXT_SECONDARY: u32 = 17;
    pub const TEXT_TERTIARY: u32 = 18;
    pub const SUCCESS: u32 = 19;
    pub const WARNING: u32 = 20;
    pub const ERROR: u32 = 21;
    pub const TASKBAR_BG: u32 = 22;
    pub const CLOCK_TEXT: u32 = 23;
    pub const DOCK_ITEM: u32 = 24;
    pub const CLOSE_BG: u32 = 25;
    pub const CLOSE_HOVER: u32 = 26;
    pub const CAPTION_BG: u32 = 27;
    pub const CAPTION_HOVER: u32 = 28;
    pub const SCROLLBAR_TRACK: u32 = 29;
    pub const SCROLLBAR_THUMB: u32 = 30;
    pub const SHADOW_COLOR: u32 = 31;
    #[allow(dead_code)]
    pub const FIELD_COUNT: u32 = 32;
}

/// Initialise the custom theme from a built-in preset index.
pub fn init_custom_theme(base_index: usize) {
    let base = &THEMES[base_index % THEMES.len()];
    // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
    unsafe {
        CUSTOM_THEME = *base;
    }
}

/// Apply custom theme as active. Call after setting desired colours.
pub fn apply_custom_theme() {
    CUSTOM_THEME_ACTIVE.store(true, core::sync::atomic::Ordering::Relaxed);
    request_full_redraw();
}

/// Set one colour field of the custom theme. Activates custom theme.
pub fn set_custom_theme_color(field: u32, color: u32) {
    // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
    unsafe {
        if !CUSTOM_THEME_ACTIVE.load(core::sync::atomic::Ordering::Relaxed) {
            // First custom colour: copy current built-in theme as base
            let cur = THEME_INDEX.get();
            CUSTOM_THEME = THEMES[cur % THEMES.len()];
            CUSTOM_THEME.name = "Custom";
            CUSTOM_THEME_ACTIVE.store(true, core::sync::atomic::Ordering::Relaxed);
        }
        match field {
            theme_field::DESKTOP_TOP => CUSTOM_THEME.desktop_top = color,
            theme_field::DESKTOP_BOT => CUSTOM_THEME.desktop_bot = color,
            theme_field::DESKTOP_GRID => CUSTOM_THEME.desktop_grid = color,
            theme_field::WINDOW_BG => CUSTOM_THEME.window_bg = color,
            theme_field::CLIENT_BG => CUSTOM_THEME.client_bg = color,
            theme_field::TITLE_ACTIVE_TOP => CUSTOM_THEME.title_active_top = color,
            theme_field::TITLE_ACTIVE_BOT => CUSTOM_THEME.title_active_bot = color,
            theme_field::TITLE_INACTIVE_TOP => CUSTOM_THEME.title_inactive_top = color,
            theme_field::TITLE_INACTIVE_BOT => CUSTOM_THEME.title_inactive_bot = color,
            theme_field::TITLE_TEXT_ACTIVE => CUSTOM_THEME.title_text_active = color,
            theme_field::TITLE_TEXT_INACTIVE => CUSTOM_THEME.title_text_inactive = color,
            theme_field::ACCENT => CUSTOM_THEME.accent = color,
            theme_field::ACCENT_HOVER => CUSTOM_THEME.accent_hover = color,
            theme_field::BORDER => CUSTOM_THEME.border = color,
            theme_field::BORDER_ACTIVE => CUSTOM_THEME.border_active = color,
            theme_field::SEPARATOR => CUSTOM_THEME.separator = color,
            theme_field::TEXT => CUSTOM_THEME.text = color,
            theme_field::TEXT_SECONDARY => CUSTOM_THEME.text_secondary = color,
            theme_field::TEXT_TERTIARY => CUSTOM_THEME.text_tertiary = color,
            theme_field::SUCCESS => CUSTOM_THEME.success = color,
            theme_field::WARNING => CUSTOM_THEME.warning = color,
            theme_field::ERROR => CUSTOM_THEME.error = color,
            theme_field::TASKBAR_BG => CUSTOM_THEME.taskbar_bg = color,
            theme_field::CLOCK_TEXT => CUSTOM_THEME.clock_text = color,
            theme_field::DOCK_ITEM => CUSTOM_THEME.dock_item = color,
            theme_field::CLOSE_BG => CUSTOM_THEME.close_bg = color,
            theme_field::CLOSE_HOVER => CUSTOM_THEME.close_hover = color,
            theme_field::CAPTION_BG => CUSTOM_THEME.caption_bg = color,
            theme_field::CAPTION_HOVER => CUSTOM_THEME.caption_hover = color,
            theme_field::SCROLLBAR_TRACK => CUSTOM_THEME.scrollbar_track = color,
            theme_field::SCROLLBAR_THUMB => CUSTOM_THEME.scrollbar_thumb = color,
            theme_field::SHADOW_COLOR => CUSTOM_THEME.shadow_color = color,
            _ => {}
        }
    }
}

/// Get one colour field from the currently active theme.
pub fn get_theme_color(field: u32) -> u32 {
    let t = theme();
    match field {
        theme_field::DESKTOP_TOP => t.desktop_top,
        theme_field::DESKTOP_BOT => t.desktop_bot,
        theme_field::DESKTOP_GRID => t.desktop_grid,
        theme_field::WINDOW_BG => t.window_bg,
        theme_field::CLIENT_BG => t.client_bg,
        theme_field::TITLE_ACTIVE_TOP => t.title_active_top,
        theme_field::TITLE_ACTIVE_BOT => t.title_active_bot,
        theme_field::TITLE_INACTIVE_TOP => t.title_inactive_top,
        theme_field::TITLE_INACTIVE_BOT => t.title_inactive_bot,
        theme_field::TITLE_TEXT_ACTIVE => t.title_text_active,
        theme_field::TITLE_TEXT_INACTIVE => t.title_text_inactive,
        theme_field::ACCENT => t.accent,
        theme_field::ACCENT_HOVER => t.accent_hover,
        theme_field::BORDER => t.border,
        theme_field::BORDER_ACTIVE => t.border_active,
        theme_field::SEPARATOR => t.separator,
        theme_field::TEXT => t.text,
        theme_field::TEXT_SECONDARY => t.text_secondary,
        theme_field::TEXT_TERTIARY => t.text_tertiary,
        theme_field::SUCCESS => t.success,
        theme_field::WARNING => t.warning,
        theme_field::ERROR => t.error,
        theme_field::TASKBAR_BG => t.taskbar_bg,
        theme_field::CLOCK_TEXT => t.clock_text,
        theme_field::DOCK_ITEM => t.dock_item,
        theme_field::CLOSE_BG => t.close_bg,
        theme_field::CLOSE_HOVER => t.close_hover,
        theme_field::CAPTION_BG => t.caption_bg,
        theme_field::CAPTION_HOVER => t.caption_hover,
        theme_field::SCROLLBAR_TRACK => t.scrollbar_track,
        theme_field::SCROLLBAR_THUMB => t.scrollbar_thumb,
        theme_field::SHADOW_COLOR => t.shadow_color,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Static string pool for user-created labels (windows, icons)
// ---------------------------------------------------------------------------

const MAX_USER_STRINGS: usize = 16;
const USER_STRING_LEN: usize = 32;

static mut USER_STRINGS: [[u8; USER_STRING_LEN]; MAX_USER_STRINGS] =
    [[0u8; USER_STRING_LEN]; MAX_USER_STRINGS];
static mut USER_STRING_LENS: [usize; MAX_USER_STRINGS] = [0; MAX_USER_STRINGS];
static USER_STRING_NEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Forget what scripts changed here through `_gui` (interpreter reset,
/// 2026-12-24): the custom colours, running animations, scroll positions, the
/// pointer gesture and - when no desktop runs that still shows them - the
/// window and icon titles.  A script's builtin theme gives way to the
/// operator's.
pub fn forget_script_state() {
    CUSTOM_THEME_ACTIVE.store(false, core::sync::atomic::Ordering::Relaxed);
    THEME_INDEX.forget_script();
    let idle_touch = TouchPoint {
        x: 0,
        y: 0,
        frame: 0,
    };
    // Safety: single-threaded cooperative kernel — these GUI statics are only touched from the primary-core GUI/console path; the titles are 'static strs only a session holds, and there is none.
    unsafe {
        CUSTOM_THEME = THEME_DARK;
        ANIM_STATES = [AnimState::idle(); MAX_ANIMS];
        SCROLL_STATES = [ScrollState {
            offset: 0,
            velocity: 0,
            max_offset: 0,
            active: false,
        }; MAX_SCROLL_VIEWS];
        TOUCH_START = idle_touch;
        TOUCH_CURRENT = idle_touch;
        TOUCH_DOWN = false;
        if gui_session().is_none() {
            USER_STRINGS = [[0u8; USER_STRING_LEN]; MAX_USER_STRINGS];
            USER_STRING_LENS = [0; MAX_USER_STRINGS];
        }
    }
}

/// Copy a string into a static buffer and return a &'static str.
/// Uses a rotating pool of 16 slots.
fn alloc_user_string(s: &str) -> &'static str {
    let idx =
        USER_STRING_NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed) % MAX_USER_STRINGS;
    // Safety: rotating slot pool; idx < MAX_USER_STRINGS by the modulo above, single-threaded GUI path; copy_len bounded by USER_STRING_LEN.
    unsafe {
        let copy_len = s.len().min(USER_STRING_LEN);
        USER_STRINGS[idx][..copy_len].copy_from_slice(&s.as_bytes()[..copy_len]);
        USER_STRING_LENS[idx] = copy_len;
        // Source bytes come from `s: &str` (already valid UTF-8), but copy_len
        // may split a multi-byte char boundary. from_utf8 + unwrap_or("") is
        // the safe path and aligns with Group G hardening.
        core::str::from_utf8(&USER_STRINGS[idx][..copy_len]).unwrap_or("")
    }
}

// ---------------------------------------------------------------------------
// Global GUI session pointer for programmatic access
// ---------------------------------------------------------------------------

static mut GUI_SESSION_PTR: *mut GuiSession = core::ptr::null_mut();

/// ESC / Ctrl+C that reached the console drain while the interactive GUI
/// owns core 0 (`cli::poll` is busy-gated inside `run_interactive` and discards
/// input).  Without this the exit key was lost whenever it arrived during
/// `process_input` — the GUI then never returned (2026-09-29, SVC test-svc-cli
/// wm-gui after time-sync).
pub fn request_interactive_exit() -> bool {
    // Safety: GUI_SESSION_PTR is published/cleared only by run_interactive on the primary core (see the export/clear sites); volatile read.
    unsafe {
        let p = core::ptr::read_volatile(core::ptr::addr_of!(GUI_SESSION_PTR));
        if p.is_null() {
            return false;
        }
        (*p).exit_requested = true;
    }
    true
}

/// Get a mutable reference to the active GUI session (if any).
/// Returns None when no interactive session is running.
fn gui_session() -> Option<&'static mut GuiSession> {
    // Safety: GUI_SESSION_PTR contract as in request_interactive_exit; the session outlives the GUI loop it is cleared after.
    unsafe {
        if GUI_SESSION_PTR.is_null() {
            None
        } else {
            Some(&mut *GUI_SESSION_PTR)
        }
    }
}

/// Add a desktop icon programmatically. `kind`: 0=Computer, 1=Folder,
/// 2=Document, 3=Settings. Returns icon index or -1 on failure.
pub fn gui_add_icon(x: usize, y: usize, label: &str, kind: u32) -> i32 {
    let ik = match kind {
        0 => IconKind::Computer,
        1 => IconKind::Folder,
        2 => IconKind::Document,
        _ => IconKind::Recycle,
    };
    let lbl = alloc_user_string(label);
    if let Some(session) = gui_session() {
        let idx = session.desktop.icon_count;
        if session.desktop.add_icon(DesktopIcon {
            x,
            y,
            label: lbl,
            icon_kind: ik,
        }) {
            session.dirty = true;
            idx as i32
        } else {
            -1
        }
    } else {
        -1
    }
}

/// Remove a desktop icon by index. Returns true on success.
pub fn gui_remove_icon(index: usize) -> bool {
    if let Some(session) = gui_session() {
        if index >= session.desktop.icon_count {
            return false;
        }
        // Shift icons down
        for i in index..session.desktop.icon_count.saturating_sub(1) {
            session.desktop.icons[i] = session.desktop.icons[i + 1];
        }
        session.desktop.icons[session.desktop.icon_count.saturating_sub(1)] = None;
        session.desktop.icon_count = session.desktop.icon_count.saturating_sub(1);
        session.dirty = true;
        true
    } else {
        false
    }
}

/// Add a window programmatically. Returns window index or -1.
pub fn gui_add_window(x: usize, y: usize, w: usize, h: usize, title: &str) -> i32 {
    let t = alloc_user_string(title);
    if let Some(session) = gui_session() {
        let idx = session.desktop.win_count;
        if session.desktop.add_window(Window::new(x, y, w, h, t)) {
            session.dirty = true;
            idx as i32
        } else {
            -1
        }
    } else {
        -1
    }
}

/// Close (hide) a window by index. Returns true on success.
pub fn gui_close_window(index: usize) -> bool {
    if let Some(session) = gui_session() {
        if index >= session.desktop.win_count {
            return false;
        }
        if let Some(ref mut w) = session.desktop.windows[index] {
            w.visible = false;
            session.dirty = true;
            return true;
        }
        false
    } else {
        false
    }
}

/// Move a window to new coordinates. Returns true on success.
pub fn gui_move_window(index: usize, x: usize, y: usize) -> bool {
    if let Some(session) = gui_session() {
        if index >= session.desktop.win_count {
            return false;
        }
        if let Some(ref mut w) = session.desktop.windows[index] {
            w.x = x;
            w.y = y;
            session.dirty = true;
            return true;
        }
        false
    } else {
        false
    }
}

/// Resize a window. Returns true on success.
pub fn gui_resize_window(index: usize, w: usize, h: usize) -> bool {
    if let Some(session) = gui_session() {
        if index >= session.desktop.win_count {
            return false;
        }
        if let Some(ref mut win) = session.desktop.windows[index] {
            win.w = w.max(sc(MIN_WIN_W));
            win.h = h.max(sc(MIN_WIN_H));
            session.dirty = true;
            return true;
        }
        false
    } else {
        false
    }
}

/// Set a window title. Returns true on success.
pub fn gui_set_window_title(index: usize, title: &str) -> bool {
    if let Some(session) = gui_session() {
        if index >= session.desktop.win_count {
            return false;
        }
        let t = alloc_user_string(title);
        if let Some(ref mut w) = session.desktop.windows[index] {
            w.title = t;
            session.dirty = true;
            return true;
        }
        false
    } else {
        false
    }
}

/// Get the number of windows.
pub fn gui_window_count() -> usize {
    gui_session().map_or(0, |s| s.desktop.win_count)
}

/// Get the number of desktop icons.
pub fn gui_icon_count() -> usize {
    gui_session().map_or(0, |s| s.desktop.icon_count)
}

/// Force a full scene redraw on the next frame.
pub fn gui_mark_dirty() {
    if let Some(session) = gui_session() {
        session.dirty = true;
    }
}

/// Focus (activate and raise) a window by index. Returns true on success.
/// Equivalent to the user clicking the window — makes it topmost and active.
pub fn gui_focus_window(index: usize) -> bool {
    if let Some(session) = gui_session() {
        if index >= session.desktop.win_count {
            return false;
        }
        // Un-minimize if needed
        if let Some(ref mut w) = session.desktop.windows[index] {
            if !w.visible {
                return false;
            }
            w.minimized = false;
        }
        session.activate_window(index);
        session.dirty = true;
        true
    } else {
        false
    }
}

/// Returns the index of the currently active (focused) window, or `usize::MAX` if none.
pub fn gui_active_window() -> usize {
    if let Some(session) = gui_session() {
        for i in 0..session.desktop.win_count {
            if let Some(ref w) = session.desktop.windows[i] {
                if w.active {
                    return i;
                }
            }
        }
    }
    usize::MAX
}

// ---------------------------------------------------------------------------
// Responsive Layout API — For responsive GUI design across screen sizes
// ---------------------------------------------------------------------------

/// Get recommended window width for the current screen. Returns 60% of screen width.
pub fn gui_responsive_width() -> usize {
    let (w, _) = gui_screen_size();
    (w * 60) / 100
}

/// Get recommended window height for the current screen. Returns 70% of available height.
pub fn gui_responsive_height() -> usize {
    let (_, h) = gui_screen_size();
    let taskbar = sc(TASKBAR_H);
    ((h.saturating_sub(taskbar)) * 70) / 100
}

/// Get optimal tile grid dimensions (width, height, gap) for current screen.
pub fn gui_grid_layout() -> (usize, usize, usize) {
    let (w, _) = gui_screen_size();
    let tile_w = sc(ICON_W);
    let tile_h = sc(ICON_H);
    let gap = adaptive_gap(w);
    (tile_w, tile_h, gap)
}

/// Get content padding for responsive margins.
pub fn gui_content_padding() -> usize {
    let (w, _) = gui_screen_size();
    adaptive_padding(w)
}

/// Frame rate control: Call once per render frame to update frame counter.
/// Enables efficient input debouncing and animation timing.
pub fn gui_advance_frame() {
    advance_frame();
}

/// Check if sufficient input debounce time has passed (prevents rapid flickering).
pub fn gui_is_input_responsive() -> bool {
    is_input_ready()
}

/// Record a user input event (stores timestamp for debounce).
pub fn gui_record_user_action() {
    record_input();
}

// ---------------------------------------------------------------------------
// Dirty-region tracking — skip redrawing unchanged windows each frame
// ---------------------------------------------------------------------------

/// Axis-aligned bounding box for a dirty region.
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct DirtyRect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

#[allow(dead_code)]
const MAX_DIRTY: usize = MAX_WINDOWS + 4; // windows + desktop + taskbar + overlay slots

#[allow(dead_code)]
static mut DIRTY_RECTS: [Option<DirtyRect>; MAX_DIRTY] = [None; MAX_DIRTY];
static DIRTY_COUNT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static FULL_REDRAW: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Mark a rectangular region as needing a repaint.
#[allow(dead_code)]
pub fn mark_dirty_rect(x: usize, y: usize, w: usize, h: usize) {
    if FULL_REDRAW.load(core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let n = DIRTY_COUNT.load(core::sync::atomic::Ordering::Relaxed);
    if n >= MAX_DIRTY {
        FULL_REDRAW.store(true, core::sync::atomic::Ordering::Relaxed);
        return;
    }
    // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
    unsafe {
        DIRTY_RECTS[n] = Some(DirtyRect { x, y, w, h });
    }
    DIRTY_COUNT.store(n + 1, core::sync::atomic::Ordering::Relaxed);
}

/// Require a complete frame redraw next cycle (e.g. theme changed).
pub fn request_full_redraw() {
    FULL_REDRAW.store(true, core::sync::atomic::Ordering::Relaxed);
    DIRTY_COUNT.store(0, core::sync::atomic::Ordering::Relaxed);
}

/// Returns true if any dirty region overlaps (rx, ry, rw, rh).
#[allow(dead_code)]
pub fn region_needs_redraw(rx: usize, ry: usize, rw: usize, rh: usize) -> bool {
    if FULL_REDRAW.load(core::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    let n = DIRTY_COUNT.load(core::sync::atomic::Ordering::Relaxed);
    // 2026-10-29 (IEC 62304 §5.5.2): the loop reads the DIRTY_RECTS static
    // only through scoped unsafe blocks; an iterator would have to be created
    // in the header, widening the unsafe scope — keep the range form.
    #[allow(clippy::needless_range_loop)]
    for i in 0..n {
        // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
        if let Some(d) = unsafe { DIRTY_RECTS[i] } {
            // AABB overlap test
            if rx < d.x + d.w && rx + rw > d.x && ry < d.y + d.h && ry + rh > d.y {
                return true;
            }
        }
    }
    false
}

/// Clear all dirty regions after the frame has been rendered.
#[allow(dead_code)]
pub fn clear_dirty_regions() {
    FULL_REDRAW.store(false, core::sync::atomic::Ordering::Relaxed);
    DIRTY_COUNT.store(0, core::sync::atomic::Ordering::Relaxed);
    // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
    unsafe {
        DIRTY_RECTS = [None; MAX_DIRTY];
    }
}

// ---------------------------------------------------------------------------
// Easing functions for animations (fixed-point, input 0–256 → output 0–256)
// ---------------------------------------------------------------------------
/// Linear interpolation helper: t ∈ [0,256], output ∈ [from, to].
#[inline]
fn lerp(from: i32, to: i32, t: i32) -> i32 {
    from + ((to - from) * t) / 256
}

/// Blend two opaque ARGB colours. t=0 → 100% `a`, t=256 → 100% `b`.
#[inline]
fn lerp_color(a: u32, b: u32, t: i32) -> u32 {
    let r = lerp(((a >> 16) & 0xFF) as i32, ((b >> 16) & 0xFF) as i32, t) as u32;
    let g = lerp(((a >> 8) & 0xFF) as i32, ((b >> 8) & 0xFF) as i32, t) as u32;
    let bl = lerp((a & 0xFF) as i32, (b & 0xFF) as i32, t) as u32;
    0xFF_00_00_00 | (r << 16) | (g << 8) | bl
}

/// Ease-out-cubic: fast start, decelerates to rest.
#[inline]
fn ease_out_cubic(t: i32) -> i32 {
    let t1 = 256 - t;
    256 - (t1 * t1 * t1) / (256 * 256)
}

/// Ease-in-out-quad: smooth acceleration and deceleration.
#[inline]
#[allow(dead_code)]
fn ease_in_out_quad(t: i32) -> i32 {
    if t < 128 {
        (2 * t * t) / 256
    } else {
        let t2 = 256 - t;
        256 - (2 * t2 * t2) / 256
    }
}

// ---------------------------------------------------------------------------
// Animation system — fade / slide transitions
// ---------------------------------------------------------------------------

/// Animation kind.
#[derive(Clone, Copy, PartialEq)]
pub enum AnimKind {
    FadeIn,
    FadeOut,
    SlideInLeft,
    SlideInRight,
    SlideInDown,
}

/// Per-element animation state.
#[derive(Clone, Copy)]
pub struct AnimState {
    pub kind: AnimKind,
    pub progress: u16, // 0–256 (256 = complete)
    pub speed: u16,    // increment per frame (default 16 = ~1 frame for 16-step anim)
    pub active: bool,
}

impl AnimState {
    pub const fn idle() -> Self {
        AnimState {
            kind: AnimKind::FadeIn,
            progress: 256,
            speed: 16,
            active: false,
        }
    }
    pub fn start(&mut self, kind: AnimKind, speed: u16) {
        self.kind = kind;
        self.progress = 0;
        self.speed = speed;
        self.active = true;
    }
    /// Advance by one frame. Returns true while still running.
    pub fn tick(&mut self) -> bool {
        if !self.active {
            return false;
        }
        self.progress = (self.progress + self.speed).min(256);
        if self.progress >= 256 {
            self.active = false;
            return false;
        }
        true
    }
    /// Eased progress value [0–256].
    pub fn eased(self) -> i32 {
        ease_out_cubic(i32::from(self.progress))
    }
}

const MAX_ANIMS: usize = MAX_WINDOWS;
static mut ANIM_STATES: [AnimState; MAX_ANIMS] = [AnimState::idle(); MAX_ANIMS];

/// Start an animation for a window slot.
pub fn gui_anim_start(win_idx: usize, kind: AnimKind, speed: u16) {
    if win_idx < MAX_ANIMS {
        // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
        unsafe {
            ANIM_STATES[win_idx].start(kind, speed);
        }
        // A full redraw is needed: the window's geometry changes every frame.
        request_full_redraw();
        if let Some(session) = gui_session() {
            session.dirty = true;
        }
    }
}

/// Tick all animations. Returns number still active.
pub fn gui_anim_tick() -> usize {
    let mut active = 0usize;
    // 2026-10-29 (IEC 62304 §5.5.2): ANIM_STATES is a `static mut` read only
    // through scoped unsafe blocks; an iterator in the header would move the
    // static access out of the unsafe scope — keep the range form.
    #[allow(clippy::needless_range_loop)]
    for i in 0..MAX_ANIMS {
        // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
        if unsafe { ANIM_STATES[i].tick() } {
            active += 1;
        }
    }
    active
}

/// Get animated position offset for a window based on its animation state.
/// Returns (`x_offset`, `y_offset`, `alpha_0_to_256`).
pub fn gui_anim_offsets(win_idx: usize) -> (i32, i32, i32) {
    if win_idx >= MAX_ANIMS {
        return (0, 0, 256);
    }
    // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
    let a = unsafe { &ANIM_STATES[win_idx] };
    if !a.active && a.progress >= 256 {
        return (0, 0, 256);
    }
    let t = a.eased();
    match a.kind {
        AnimKind::FadeIn => (0, 0, t),
        AnimKind::FadeOut => (0, 0, 256 - t),
        AnimKind::SlideInLeft => (lerp(-200, 0, t), 0, t.min(256)),
        AnimKind::SlideInRight => (lerp(200, 0, t), 0, t.min(256)),
        AnimKind::SlideInDown => (0, lerp(80, 0, t), t.min(256)),
    }
}

// ---------------------------------------------------------------------------
// Smooth scrolling with momentum/inertia
// ---------------------------------------------------------------------------

const MAX_SCROLL_VIEWS: usize = MAX_WINDOWS;

/// Scroll state for a scrollable view.
#[derive(Clone, Copy)]
pub struct ScrollState {
    pub offset: i32,   // current scroll position (pixels)
    pub velocity: i32, // pixels per frame (fixed-point × 4)
    pub max_offset: i32,
    pub active: bool,
}

impl ScrollState {
    #[allow(dead_code)]
    pub const fn new(max_offset: i32) -> Self {
        ScrollState {
            offset: 0,
            velocity: 0,
            max_offset,
            active: false,
        }
    }
    /// Apply a scroll impulse (positive = scroll down).
    pub fn push(&mut self, delta: i32) {
        self.velocity += delta * 4; // × 4 for sub-pixel precision
        self.active = true;
    }
    /// Advance physics one frame. Returns true if still moving.
    pub fn tick(&mut self) -> bool {
        if self.velocity == 0 {
            return false;
        }
        self.offset = (self.offset + self.velocity / 4)
            .max(0)
            .min(self.max_offset);
        // Snap back at bounds BEFORE zeroing — so bounce still has velocity to work with.
        if self.offset <= 0 || self.offset >= self.max_offset {
            self.velocity = -(self.velocity / 2);
        }
        // Friction: decay velocity by ~12% per frame
        self.velocity = self.velocity * 115 / 128;
        if self.velocity.abs() < 2 {
            self.velocity = 0;
            self.active = false;
        }
        self.active
    }
}

static mut SCROLL_STATES: [ScrollState; MAX_SCROLL_VIEWS] = [ScrollState {
    offset: 0,
    velocity: 0,
    max_offset: 0,
    active: false,
}; MAX_SCROLL_VIEWS];

/// Set the max scrollable distance for a view.
pub fn gui_scroll_set_max(view: usize, max: i32) {
    if view < MAX_SCROLL_VIEWS {
        // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
        unsafe {
            SCROLL_STATES[view].max_offset = max;
        }
    }
}

/// Apply a scroll impulse (e.g., mouse wheel, swipe).
pub fn gui_scroll_push(view: usize, delta: i32) {
    if view < MAX_SCROLL_VIEWS {
        // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
        unsafe {
            SCROLL_STATES[view].push(delta);
        }
        if let Some(session) = gui_session() {
            session.dirty = true;
        }
    }
}

/// Tick scroll physics. Returns true if any view is still moving.
pub fn gui_scroll_tick() -> bool {
    let mut any = false;
    // Same static-mut discipline as gui_anim_tick (2026-10-29, IEC 62304
    // §5.5.2): SCROLL_STATES is read inside scoped unsafe only.
    #[allow(clippy::needless_range_loop)]
    for i in 0..MAX_SCROLL_VIEWS {
        // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
        if unsafe { SCROLL_STATES[i].tick() } {
            any = true;
        }
    }
    any
}

/// Get the current scroll offset for a view.
pub fn gui_scroll_offset(view: usize) -> i32 {
    if view < MAX_SCROLL_VIEWS {
        // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
        unsafe { SCROLL_STATES[view].offset }
    } else {
        0
    }
}

/// HW-accelerated vertical scroll: blit the retained region of the view rect
/// up (dy < 0) or down (dy > 0) by |dy| pixels using `vga::copy_rect`, then
/// let the caller repaint only the newly exposed band.
///
/// Returns true if the retained blit was performed (caller repaints the band);
/// false if the shift covers the whole view (caller does a full repaint).
///
/// NOT wired into the render path yet: the wm.rs scroll model returns a raw
/// pixel offset via `gui_scroll_offset()` and redraws from scratch each frame.
/// A per-frame delta is needed to use this safely; that requires Increment 2
/// work to track last-rendered offset and compute the delta before each repaint.
/// Defined here so the symbol is available for future wiring without ABI churn.
#[allow(dead_code)]
pub fn scroll_blit(vx: usize, vy: usize, vw: usize, vh: usize, dy: i32) -> bool {
    if dy == 0 || (dy.unsigned_abs() as usize) >= vh {
        return false; // nothing retained — caller does a full repaint
    }
    let shift = dy.unsigned_abs() as usize;
    if dy < 0 {
        // content moves up: copy lower region up
        crate::drivers::vga::copy_rect(vx, vy + shift, vw, vh - shift, vx, vy)
    } else {
        // content moves down: copy upper region down
        crate::drivers::vga::copy_rect(vx, vy, vw, vh - shift, vx, vy + shift)
    }
}

// ---------------------------------------------------------------------------
// Gesture recognition — swipe, tap, hold
// ---------------------------------------------------------------------------

/// Recognized gesture types.
#[derive(Clone, Copy, PartialEq)]
pub enum Gesture {
    None,
    Tap,
    Hold,
    SwipeLeft,
    SwipeRight,
    SwipeUp,
    SwipeDown,
}

#[derive(Clone, Copy)]
struct TouchPoint {
    x: i32,
    y: i32,
    frame: usize,
}

static mut TOUCH_START: TouchPoint = TouchPoint {
    x: 0,
    y: 0,
    frame: 0,
};
static mut TOUCH_CURRENT: TouchPoint = TouchPoint {
    x: 0,
    y: 0,
    frame: 0,
};
static mut TOUCH_DOWN: bool = false;

const SWIPE_THRESHOLD: i32 = 40; // pixels to register a swipe
const HOLD_FRAMES: usize = 36; // ~600ms at 60fps

/// Record a pointer press-down event.
pub fn gui_touch_down(x: i32, y: i32) {
    let fc = FRAME_COUNT.load(core::sync::atomic::Ordering::Relaxed);
    // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
    unsafe {
        TOUCH_START = TouchPoint { x, y, frame: fc };
        TOUCH_CURRENT = TouchPoint { x, y, frame: fc };
        TOUCH_DOWN = true;
    }
    record_input();
}

/// Update pointer position during drag.
pub fn gui_touch_move(x: i32, y: i32) {
    // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
    unsafe {
        TOUCH_CURRENT.x = x;
        TOUCH_CURRENT.y = y;
    }
}

/// Release pointer and classify the gesture.
pub fn gui_touch_up() -> Gesture {
    // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
    unsafe {
        TOUCH_DOWN = false;
        let dx = TOUCH_CURRENT.x - TOUCH_START.x;
        let dy = TOUCH_CURRENT.y - TOUCH_START.y;
        let fc = FRAME_COUNT.load(core::sync::atomic::Ordering::Relaxed);
        let held_frames = fc.saturating_sub(TOUCH_START.frame);

        if dx.abs() < 8 && dy.abs() < 8 {
            if held_frames >= HOLD_FRAMES {
                Gesture::Hold
            } else {
                Gesture::Tap
            }
        } else if dx.abs() > dy.abs() {
            if dx < -SWIPE_THRESHOLD {
                Gesture::SwipeLeft
            } else if dx > SWIPE_THRESHOLD {
                Gesture::SwipeRight
            } else {
                Gesture::None
            }
        } else {
            if dy < -SWIPE_THRESHOLD {
                Gesture::SwipeUp
            } else if dy > SWIPE_THRESHOLD {
                Gesture::SwipeDown
            } else {
                Gesture::None
            }
        }
    }
}

/// Check if a hold gesture is in progress (before release).
pub fn gui_is_holding() -> bool {
    let fc = FRAME_COUNT.load(core::sync::atomic::Ordering::Relaxed);
    // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
    unsafe { TOUCH_DOWN && fc.saturating_sub(TOUCH_START.frame) >= HOLD_FRAMES }
}

/// Current drag delta since touch-down (x, y). Returns (0, 0) if not touching.
pub fn gui_drag_delta() -> (i32, i32) {
    // Safety: single-threaded cooperative kernel — this GUI state static is only touched from the primary-core GUI/console path.
    unsafe {
        if !TOUCH_DOWN {
            return (0, 0);
        }
        (
            TOUCH_CURRENT.x - TOUCH_START.x,
            TOUCH_CURRENT.y - TOUCH_START.y,
        )
    }
}

/// Get window geometry. Returns (x, y, w, h) or (0,0,0,0) on failure.
pub fn gui_get_window_geom(index: usize) -> (usize, usize, usize, usize) {
    if let Some(session) = gui_session() {
        if index < session.desktop.win_count {
            if let Some(ref w) = session.desktop.windows[index] {
                return (w.x, w.y, w.w, w.h);
            }
        }
    }
    (0, 0, 0, 0)
}

/// Get screen dimensions.
pub fn gui_screen_size() -> (usize, usize) {
    gui_session().map_or((0, 0), |s| (s.screen_w, s.screen_h))
}

// Keep the COL_* constants for backward-compatible API; all internal drawing
// now reads from theme().
pub const COL_DESKTOP: u32 = 0xFF_00_00_00;

// ---------------------------------------------------------------------------
// Embedded OS colour palette — legacy constants (prefer theme() fields)
// ---------------------------------------------------------------------------
#[allow(dead_code)]
pub const COL_DESKTOP_TOP: u32 = 0xFF_00_00_00;
#[allow(dead_code)]
pub const COL_DESKTOP_BOT: u32 = 0xFF_00_00_00;
#[allow(dead_code)]
pub const COL_WINDOW_BG: u32 = 0xFF_1E_1E_2E;
#[allow(dead_code)]
pub const COL_TITLE_ACTIVE: u32 = 0xFF_24_24_38;
#[allow(dead_code)]
pub const COL_TITLE_TEXT: u32 = 0xFF_E0_E0_E0;
#[allow(dead_code)]
pub const COL_CLIENT: u32 = 0xFF_1A_1A_26;
#[allow(dead_code)]
pub const COL_TEXT: u32 = 0xFF_D0_D4_DC;
#[allow(dead_code)]
pub const COL_TEXT_SECONDARY: u32 = 0xFF_70_78_88;
#[allow(dead_code)]
pub const COL_TASKBAR: u32 = 0xFF_10_10_1A;
#[allow(dead_code)]
pub const COL_DOCK_ITEM: u32 = 0xFF_28_28_3C;
#[allow(dead_code)]
pub const COL_START_TEXT: u32 = 0xFF_E0_E0_E0;
#[allow(dead_code)]
pub const COL_CLOCK_TEXT: u32 = 0xFF_90_C8_E0;
#[allow(dead_code)]
pub const COL_ACCENT: u32 = 0xFF_00_B8_A9;
#[allow(dead_code)]
pub const COL_ACCENT_HOVER: u32 = 0xFF_00_96_8A;
#[allow(dead_code)]
pub const COL_CLOSE_BG: u32 = 0xFF_80_36_36;
#[allow(dead_code)]
pub const COL_CLOSE_HOVER: u32 = 0xFF_C0_40_40;
#[allow(dead_code)]
pub const COL_BORDER: u32 = 0xFF_30_30_42;
#[allow(dead_code)]
pub const COL_BORDER_ACTIVE: u32 = 0xFF_00_B8_A9;
#[allow(dead_code)]
pub const COL_SEPARATOR: u32 = 0xFF_28_28_3A;
#[allow(dead_code)]
pub const COL_HI: u32 = 0xFF_30_30_44;
#[allow(dead_code)]
pub const COL_BHI: u32 = 0xFF_38_38_4C;
#[allow(dead_code)]
pub const COL_SHD: u32 = 0xFF_0A_0A_14;
#[allow(dead_code)]
pub const COL_DSHD: u32 = 0xFF_08_08_10;
#[allow(dead_code)]
pub const COL_INSET_BG: u32 = 0xFF_18_18_24;
#[allow(dead_code)]
pub const COL_INSET_SHD: u32 = 0xFF_10_10_1C;

// ---------------------------------------------------------------------------
// Base sizing constants (for 640×480 @ scale=1; multiplied by ui_scale())
// ---------------------------------------------------------------------------
pub const TITLE_H: usize = 32; // compact panel header
pub const BORDER: usize = 1;
pub const WIN_RADIUS: usize = 6;
pub const TASKBAR_H: usize = 36; // touch-friendly top status bar
pub const BTN_W: usize = 32; // larger caption controls for touch
pub const BTN_H: usize = 32;
#[allow(dead_code)]
pub const START_W: usize = 28;
pub const ICON_W: usize = 104; // larger launcher tiles for touch
pub const ICON_H: usize = 84;
pub const ICON_LABEL_H: usize = 24;
#[allow(dead_code)]
pub const SCROLLBAR_W: usize = 6;
#[allow(dead_code)]
pub const MENU_H: usize = 28;
#[allow(dead_code)]
pub const STATUS_H: usize = 20;
pub const SHADOW_SIZE: usize = 2; // subtler shadow
pub const TOUCH_HIT_PAD: usize = 10;
pub const TOUCH_MENU_ITEM_H: usize = 36;
pub const TOUCH_TASK_BTN_W: usize = 124;
pub const TOUCH_TASK_BTN_H: usize = 28;

struct DemoLayout {
    tile_x_start: usize,
    tile_y: usize,
    tile_gap: usize,
    workspace_x: usize,
    workspace_y: usize,
    workspace_w: usize,
    workspace_h: usize,
}

fn build_demo_layout(screen_w: usize, screen_h: usize) -> DemoLayout {
    let pad = adaptive_padding(screen_w).max(sc(16));
    let bar_h = sc(TASKBAR_H);
    let tile_gap = adaptive_gap(screen_w) + sc(4);
    let tile_y = if screen_h < 720 {
        bar_h + sc(10)
    } else {
        bar_h + sc(18)
    };
    let total_tiles_w = sc(ICON_W) * 4 + tile_gap * 3;
    let tile_x_start = core::cmp::max(pad, screen_w.saturating_sub(total_tiles_w) / 2);
    let workspace_gap = if screen_h < 720 { sc(14) } else { sc(24) };
    let workspace_y = tile_y + sc(ICON_H) + sc(ICON_LABEL_H) + workspace_gap;
    let workspace_w = screen_w.saturating_sub(pad * 2);
    // Cap to available height; never extend the window off-screen.
    // Use a small scaled minimum so very tall screens still see a useful panel.
    let workspace_h = screen_h.saturating_sub(workspace_y + pad).max(sc(120));

    DemoLayout {
        tile_x_start,
        tile_y,
        tile_gap,
        workspace_x: pad,
        workspace_y,
        workspace_w,
        workspace_h,
    }
}

fn build_demo_desktop(screen_w: usize, screen_h: usize) -> Desktop {
    let mut desktop = Desktop::new();
    let layout = build_demo_layout(screen_w, screen_h);

    desktop.add_icon(DesktopIcon {
        x: layout.tile_x_start,
        y: layout.tile_y,
        label: "Console",
        icon_kind: IconKind::Computer,
    });
    desktop.add_icon(DesktopIcon {
        x: layout.tile_x_start + sc(ICON_W) + layout.tile_gap,
        y: layout.tile_y,
        label: "Media",
        icon_kind: IconKind::Folder,
    });
    desktop.add_icon(DesktopIcon {
        x: layout.tile_x_start + (sc(ICON_W) + layout.tile_gap) * 2,
        y: layout.tile_y,
        label: "Network",
        icon_kind: IconKind::Document,
    });
    desktop.add_icon(DesktopIcon {
        x: layout.tile_x_start + (sc(ICON_W) + layout.tile_gap) * 3,
        y: layout.tile_y,
        label: "Settings",
        icon_kind: IconKind::Recycle,
    });

    desktop.add_window(Window::new(
        layout.workspace_x,
        layout.workspace_y,
        layout.workspace_w,
        layout.workspace_h,
        DEMO_WORKSPACE_TITLE,
    ));

    desktop
}

// ---------------------------------------------------------------------------
// Responsive layout helpers
// ---------------------------------------------------------------------------
/// Get adaptive spacing based on screen size (larger screens = more padding).
#[inline]
pub fn adaptive_padding(screen_w: usize) -> usize {
    if screen_w >= 3840 {
        sc(20)
    }
    // 4K+ ultra-sharp
    else if screen_w >= 2560 {
        sc(16)
    }
    // 5K+ ultra-wide
    else if screen_w >= 1920 {
        sc(12)
    }
    // 1080p/1440p
    else if screen_w >= 1366 {
        sc(10)
    }
    // 768p
    else {
        sc(8)
    } // 480p/640p (base)
}

/// Get adaptive gap spacing for grid layouts.
#[inline]
pub fn adaptive_gap(screen_w: usize) -> usize {
    if screen_w >= 3840 {
        sc(14)
    }
    // 4K+
    else if screen_w >= 2560 {
        sc(12)
    }
    // 5K+
    else if screen_w >= 1920 {
        sc(8)
    }
    // 1080p+
    else if screen_w >= 1366 {
        sc(6)
    }
    // 768p
    else {
        sc(4)
    } // mobile/small
}

/// Get responsive column count for tile grid.
#[allow(dead_code)]
#[inline]
pub fn grid_columns(screen_w: usize) -> usize {
    if screen_w >= 3840 {
        8
    }
    // 4K — leverage extra horizontal space
    else if screen_w >= 2560 {
        6
    }
    // 5K ultra-wide
    else if screen_w >= 1920 {
        4
    }
    // 1080p+
    else if screen_w >= 1366 {
        3
    }
    // 768p
    else {
        2
    } // mobile/small
}

// ---------------------------------------------------------------------------
// Frame rate & input optimization
// ---------------------------------------------------------------------------
/// Debounce rapid state changes (e.g. button clicks). Returns true if enough
/// time has passed since last event.
static LAST_INPUT_TIME: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static FRAME_COUNT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// Record an input event (for debouncing). Call ONCE per user action.
#[inline]
pub fn record_input() {
    let fc = FRAME_COUNT.load(core::sync::atomic::Ordering::Relaxed);
    LAST_INPUT_TIME.store(fc, core::sync::atomic::Ordering::Relaxed);
}

/// Check if input debounce interval has passed (5 frames @ 60fps ≈ 83ms).
#[inline]
pub fn is_input_ready() -> bool {
    let fc = FRAME_COUNT.load(core::sync::atomic::Ordering::Relaxed);
    let last = LAST_INPUT_TIME.load(core::sync::atomic::Ordering::Relaxed);
    fc.saturating_sub(last) >= 5
}

/// Advance frame counter (call once per render frame).
#[inline]
pub fn advance_frame() {
    let fc = FRAME_COUNT.load(core::sync::atomic::Ordering::Relaxed);
    FRAME_COUNT.store(fc.wrapping_add(1), core::sync::atomic::Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// Data structures
// ---------------------------------------------------------------------------

pub const MAX_WINDOWS: usize = 8;
pub const MAX_ICONS: usize = 8;

/// A top-level window on the desktop.
#[derive(Clone, Copy)]
pub struct Window {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub title: &'static str,
    pub visible: bool,
    pub active: bool,
    pub minimized: bool,
    /// Saved geometry before maximize (x, y, w, h). `None` if not maximized.
    pub saved_geom: Option<(usize, usize, usize, usize)>,
    /// Frames remaining in activation animation (5 → 0).  Set to 5 on focus
    /// gain so the title bar and glow fade in smoothly over ~5 frames.
    pub activation_ticks: u8,
}

impl Window {
    pub const fn new(x: usize, y: usize, w: usize, h: usize, title: &'static str) -> Self {
        Window {
            x,
            y,
            w,
            h,
            title,
            visible: true,
            active: true,
            minimized: false,
            saved_geom: None,
            activation_ticks: 0,
        }
    }

    #[allow(dead_code)]
    pub const fn new_inactive(x: usize, y: usize, w: usize, h: usize, title: &'static str) -> Self {
        Window {
            x,
            y,
            w,
            h,
            title,
            visible: true,
            active: false,
            minimized: false,
            saved_geom: None,
            activation_ticks: 0,
        }
    }

    /// Toggle between maximized (fills screen minus taskbar) and restored.
    pub fn toggle_maximize(&mut self, screen_w: usize, screen_h: usize) {
        if let Some((ox, oy, ow, oh)) = self.saved_geom {
            // Restore
            self.x = ox;
            self.y = oy;
            self.w = ow;
            self.h = oh;
            self.saved_geom = None;
        } else {
            // Maximize: fill screen below status bar
            self.saved_geom = Some((self.x, self.y, self.w, self.h));
            self.x = 0;
            self.y = sc(TASKBAR_H);
            self.w = screen_w;
            self.h = screen_h.saturating_sub(sc(TASKBAR_H));
        }
    }

    pub fn is_maximized(&self) -> bool {
        self.saved_geom.is_some()
    }
}

/// A desktop icon (small graphic + label).
#[derive(Clone, Copy)]
pub struct DesktopIcon {
    pub x: usize,
    pub y: usize,
    pub label: &'static str,
    pub icon_kind: IconKind,
}

/// Predefined icon styles.
#[derive(Clone, Copy, PartialEq)]
pub enum IconKind {
    Computer,
    Folder,
    Document,
    Recycle,
}

/// The desktop scene.
pub struct Desktop {
    pub windows: [Option<Window>; MAX_WINDOWS],
    pub icons: [Option<DesktopIcon>; MAX_ICONS],
    pub win_count: usize,
    pub icon_count: usize,
}

impl Desktop {
    pub const fn new() -> Self {
        const NONE_WIN: Option<Window> = None;
        const NONE_ICON: Option<DesktopIcon> = None;
        Desktop {
            windows: [NONE_WIN; MAX_WINDOWS],
            icons: [NONE_ICON; MAX_ICONS],
            win_count: 0,
            icon_count: 0,
        }
    }

    pub fn add_window(&mut self, win: Window) -> bool {
        if self.win_count >= MAX_WINDOWS {
            return false;
        }
        self.windows[self.win_count] = Some(win);
        self.win_count += 1;
        true
    }

    pub fn add_icon(&mut self, icon: DesktopIcon) -> bool {
        if self.icon_count >= MAX_ICONS {
            return false;
        }
        self.icons[self.icon_count] = Some(icon);
        self.icon_count += 1;
        true
    }
}

// ---------------------------------------------------------------------------
// Low-level drawing helpers
// ---------------------------------------------------------------------------

/// Horizontal 1-pixel line.
#[inline]
fn hline(x: usize, y: usize, len: usize, col: u32) {
    if len > 0 {
        vga::fill_rect(x, y, len, 1, col);
    }
}

/// Vertical 1-pixel line.
#[inline]
fn vline(x: usize, y: usize, len: usize, col: u32) {
    if len > 0 {
        vga::fill_rect(x, y, 1, len, col);
    }
}

/// Draw a Win95-style **raised** bevel border (1 pixel thick on each of the 4 edges, 2 colours).
///
/// Raised: top+left = bright, bottom+right = dark.
#[allow(dead_code)]
fn raised_border_1px(x: usize, y: usize, w: usize, h: usize, top_left: u32, bot_right: u32) {
    if w < 2 || h < 2 {
        return;
    }
    hline(x, y, w, top_left); // top
    vline(x, y + 1, h - 2, top_left); // left (inside corners)
    hline(x, y + h - 1, w, bot_right); // bottom
    vline(x + w - 1, y, h - 1, bot_right); // right (inside corners)
}

/// Draw a modern flat border (1px, single colour).
pub fn draw_flat_border(x: usize, y: usize, w: usize, h: usize, col: u32) {
    if w < 2 || h < 2 {
        return;
    }
    hline(x, y, w, col);
    hline(x, y + h - 1, w, col);
    vline(x, y + 1, h.saturating_sub(2), col);
    vline(x + w - 1, y + 1, h.saturating_sub(2), col);
}

/// Draw a full 2-pixel Win95 raised bevel (outer + inner highlight/shadow).
/// Kept for backward compatibility.
pub fn draw_raised_border(x: usize, y: usize, w: usize, h: usize) {
    draw_flat_border(x, y, w, h, theme().border);
}

/// Draw a 2-pixel Win95 sunken bevel — now a flat inset border.
pub fn draw_sunken_border(x: usize, y: usize, w: usize, h: usize) {
    draw_flat_border(x, y, w, h, theme().border);
}

// ---------------------------------------------------------------------------
// Button (modern flat pill-style)
// ---------------------------------------------------------------------------

/// Draw a modern flat button with optional rounded corners.
///
/// `pressed = true` shows depressed state (darker background).
pub fn draw_button(x: usize, y: usize, w: usize, h: usize, label: &str, pressed: bool) {
    let t = theme();
    // white text on accent
    draw_button_filled(
        x,
        y,
        w,
        h,
        label,
        pressed,
        t.accent,
        t.accent_hover,
        0xFF_FF_FF_FF,
    );
}

/// `draw_button` with the caller's fill and label colours (2026-11-27: NXUI
/// `button ... accent=` — a primary or destructive action).  Same hover,
/// press and label metrics as every other button, so a filled button beside a
/// plain one differs only in colour.
#[allow(clippy::too_many_arguments)]
pub fn draw_button_filled(
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    label: &str,
    pressed: bool,
    base: u32,
    base_pressed: u32,
    fg: u32,
) {
    let mouse = crate::drivers::virtio_input::mouse_state();
    let hovered = mouse.x >= x && mouse.x < x + w && mouse.y >= y && mouse.y < y + h;
    let is_pressed = pressed || (hovered && (mouse.buttons & 1 != 0));

    let bg = if is_pressed {
        lerp_color(base_pressed, 0xFF_00_00_00, 48) // darken more
    } else if hovered {
        lerp_color(base, 0xFF_FF_FF_FF, 32) // lighten on hover
    } else {
        base
    };

    // Apply a scale-down / push-down effect when pressed
    let (dx, dy, dw, dh) = if is_pressed {
        (
            x + sc(1),
            y + sc(1),
            w.saturating_sub(sc(2)),
            h.saturating_sub(sc(2)),
        )
    } else {
        (x, y, w, h)
    };

    let radius = dh.min(sc(6));
    vga::fill_rounded_rect(dx, dy, dw, dh, radius, bg);

    if !label.is_empty() {
        let text_px = wm_text_w(label);
        let text_py = wm_ch_h();
        let tx = if dw > text_px + sc(4) {
            dx + (dw - text_px) / 2
        } else {
            dx + sc(2)
        };
        let ty = if dh > text_py + sc(4) {
            dy + (dh - text_py) / 2
        } else {
            dy + sc(2)
        };
        wm_draw_str(tx, ty, label, fg);
    }
}

/// Draw a secondary (outline) flat button.
#[allow(dead_code)]
pub fn draw_button_secondary(x: usize, y: usize, w: usize, h: usize, label: &str, pressed: bool) {
    let t = theme();
    let mouse = crate::drivers::virtio_input::mouse_state();
    let hovered = mouse.x >= x && mouse.x < x + w && mouse.y >= y && mouse.y < y + h;
    let is_pressed = pressed || (hovered && (mouse.buttons & 1 != 0));

    let bg = if is_pressed {
        lerp_color(t.separator, 0xFF_00_00_00, 32)
    } else if hovered {
        lerp_color(t.window_bg, t.border, 64)
    } else {
        t.window_bg
    };

    let (dx, dy, dw, dh) = if is_pressed {
        (
            x + sc(1),
            y + sc(1),
            w.saturating_sub(sc(2)),
            h.saturating_sub(sc(2)),
        )
    } else {
        (x, y, w, h)
    };

    let radius = dh.min(sc(6));
    vga::fill_rounded_rect(dx, dy, dw, dh, radius, bg);
    draw_flat_border(dx, dy, dw, dh, if hovered { t.accent } else { t.border });

    if !label.is_empty() {
        let text_px = wm_text_w(label);
        let tx = if dw > text_px + sc(4) {
            dx + (dw - text_px) / 2
        } else {
            dx + sc(2)
        };
        let ty = if dh > wm_ch_h() + sc(4) {
            dy + (dh - wm_ch_h()) / 2
        } else {
            dy + sc(2)
        };
        wm_draw_str(tx, ty, label, t.text);
    }
}

// ---------------------------------------------------------------------------
// Title-bar (modern flat)
// ---------------------------------------------------------------------------

/// Draw a flat panel header bar.
#[allow(dead_code)]
fn draw_title_gradient(x: usize, y: usize, w: usize, h: usize, active: bool) {
    let t = theme();
    if active {
        vga::fill_gradient_v(x, y, w, h, t.title_active_top, t.title_active_bot);
    } else {
        vga::fill_gradient_v(x, y, w, h, t.title_inactive_top, t.title_inactive_bot);
    }
}

// ---------------------------------------------------------------------------
// Caption button glyphs (modern thin lines)
// ---------------------------------------------------------------------------

/// Draw the close (×) glyph centred in a caption button area.
fn draw_close_glyph(x: usize, y: usize, w: usize, h: usize, fg: u32) {
    let sz = sc(10);
    let gx = x + (w.saturating_sub(sz)) / 2;
    let gy = y + (h.saturating_sub(sz)) / 2;
    let stroke = sc(2).max(1);
    for i in 0..sz {
        vga::fill_rect(gx + i, gy + i, stroke, stroke, fg);
        vga::fill_rect(gx + sz - 1 - i, gy + i, stroke, stroke, fg);
    }
}

/// Draw the maximize (□) glyph (outlined rectangle, 2px border).
fn draw_max_glyph(x: usize, y: usize, w: usize, h: usize, fg: u32) {
    let sz = sc(10);
    let stroke = sc(2).max(1);
    let gx = x + (w.saturating_sub(sz)) / 2;
    let gy = y + (h.saturating_sub(sz - 1)) / 2;
    hline(gx, gy, sz, fg);
    hline(gx, gy + 1, sz, fg);
    vline(gx, gy + stroke, sz - stroke * 2, fg);
    if stroke > 1 {
        vline(gx + 1, gy + stroke, sz - stroke * 2, fg);
    }
    vline(gx + sz - 1, gy + stroke, sz - stroke * 2, fg);
    if stroke > 1 {
        vline(gx + sz - 2, gy + stroke, sz - stroke * 2, fg);
    }
    hline(gx, gy + sz - stroke, sz, fg);
    if stroke > 1 {
        hline(gx, gy + sz - 1, sz, fg);
    }
}

/// Draw the minimize (—) glyph (thick dash).
fn draw_min_glyph(x: usize, y: usize, w: usize, h: usize, fg: u32) {
    let sz = sc(10);
    let stroke = sc(2).max(1);
    let gx = x + (w.saturating_sub(sz)) / 2;
    let gy = y + h / 2;
    vga::fill_rect(gx, gy - stroke / 2, sz, stroke, fg);
}

/// Mouse hover position for interactive caption-button highlighting.
static HOVER_MX: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static HOVER_MY: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

fn set_hover_pos(mx: usize, my: usize) {
    HOVER_MX.store(mx, core::sync::atomic::Ordering::Relaxed);
    HOVER_MY.store(my, core::sync::atomic::Ordering::Relaxed);
}

/// Draw a minimal embedded caption button.
fn draw_caption_button(x: usize, y: usize, kind: u8, hovered: bool) {
    let bw = sc(BTN_W);
    let bh = sc(BTN_H);
    let t = theme();
    let mouse = crate::drivers::virtio_input::mouse_state();
    let is_actually_hovered = mouse.x >= x && mouse.x < x + bw && mouse.y >= y && mouse.y < y + bh;
    let pressed = is_actually_hovered && (mouse.buttons & 1 != 0);
    let eff_hovered = hovered || is_actually_hovered;

    let (mut bg, fg) = match (kind, eff_hovered) {
        (0, true) => (t.close_hover, 0xFF_FF_FF_FF),
        (0, false) => (t.close_bg, 0xFF_D0_D0_D0),
        (_, true) => (t.caption_hover, t.title_text_active),
        (_, false) => (t.caption_bg, t.text_secondary),
    };

    if pressed {
        bg = lerp_color(bg, 0xFF_00_00_00, 48);
    }

    let (dx, dy, dw, dh) = if pressed {
        (
            x + sc(1),
            y + sc(1),
            bw.saturating_sub(sc(2)),
            bh.saturating_sub(sc(2)),
        )
    } else {
        (x, y, bw, bh)
    };

    // Use rounded corners for modern look (8x scale)
    let radius = (sc(4)).max(1);
    vga::fill_rounded_rect(dx, dy, dw, dh, radius, bg);
    match kind {
        0 => draw_close_glyph(dx, dy, dw, dh, fg),
        1 => draw_max_glyph(dx, dy, dw, dh, fg),
        _ => draw_min_glyph(dx, dy, dw, dh, fg),
    }
}

// ---------------------------------------------------------------------------
// Scrollbar (modern thin track)
// ---------------------------------------------------------------------------

/// Draw a modern thin scrollbar.
#[allow(dead_code)]
pub fn draw_scrollbar(x: usize, y: usize, h: usize) {
    let sw = sc(SCROLLBAR_W);
    let t = theme();
    vga::fill_rounded_rect(x, y, sw, h, sw / 2, t.scrollbar_track);

    let track_h = h;
    if track_h > sc(30) {
        let thumb_h = sc(30);
        let thumb_y = y + sc(10);
        let tw = sw.saturating_sub(2);
        vga::fill_rounded_rect(x + 1, thumb_y, tw, thumb_h, tw / 2, t.scrollbar_thumb);
    }
}

// ---------------------------------------------------------------------------
// Status bar
// ---------------------------------------------------------------------------

/// Draw a modern status bar (thin separator + text).
#[allow(dead_code)]
pub fn draw_status_bar(x: usize, y: usize, w: usize, text: &str) {
    let sh = sc(STATUS_H);
    let t = theme();
    vga::fill_rect(x, y, w, sh, t.window_bg);
    hline(x, y, w, t.separator);
    wm_draw_str(x + sc(8), y + (sh - wm_ch_h()) / 2, text, t.text_secondary);
}

// ---------------------------------------------------------------------------
// Window
// ---------------------------------------------------------------------------

/// Draw a modern flat window with glow, rounded corners, and clean title bar.
/// When `win.activation_ticks > 0` the border/glow/title-bar transition
/// smoothly from inactive→active colours over 5 frames.
pub fn draw_window(win: &Window) {
    if !win.visible {
        return;
    }
    let x = win.x;
    let y = win.y;
    let w = win.w;
    let h = win.h;
    let bd = sc(BORDER);
    let th = sc(TITLE_H);
    let bw = sc(BTN_W);
    let bh = sc(BTN_H);
    let t = theme();
    let is_dashboard = is_dashboard_window(win);

    // Compute animation blend factor:
    //   activation_ticks  5→4→3→2→1  maps to  active_t  51→102→154→205
    //   0 (idle / fully done)         →         256  (full active colours)
    let active_t: i32 = if win.active && win.activation_ticks > 0 {
        ((5 - i32::from(win.activation_ticks)) * 256) / 5
    } else if win.active {
        256
    } else {
        0
    };

    // --- Glow effect — alpha scaled by animation progress ----------------
    if win.active && !is_dashboard {
        let glow_layers = sc(3);
        let glow_base = (0x18i32 * active_t / 256) as u32;
        for g in 1..=glow_layers {
            let alpha = glow_base.saturating_sub(g as u32 * 4);
            if alpha == 0 {
                continue;
            }
            let glow_col = (alpha << 24) | (t.accent & 0x00_FF_FF_FF);
            vga::fill_rect(
                x.saturating_sub(g),
                y.saturating_sub(g),
                w + g * 2,
                1,
                glow_col,
            );
            vga::fill_rect(x.saturating_sub(g), y + h + g - 1, w + g * 2, 1, glow_col);
            vga::fill_rect(x.saturating_sub(g), y, 1, h + g, glow_col);
            vga::fill_rect(x + w + g - 1, y, 1, h + g, glow_col);
        }
    }

    // --- Drop shadow ------------------------------------------------------
    // Skipped for dashboard/maximized windows: the shadow layers are 4-6
    // near-fullscreen alpha blends that the opaque body then fully covers
    // (~30+ ms/frame at 1920x2160 for zero visible pixels).
    if !is_dashboard && !win.is_maximized() {
        let shadow_depth = if win.active { sc(3) } else { sc(2) };
        vga::draw_shadow(x, y, w, h, 2, shadow_depth);
    }

    // --- Window body -------------------------------------------------------
    let win_radius_base = match t.border_radius {
        0..=5 => 4,
        6..=8 => 6,
        9..=12 => 8,
        _ => 10,
    };
    let win_radius = sc(win_radius_base);

    // --- Border (lerps inactive → active during animation) ----------------
    let border_col = lerp_color(t.border, t.border_active, active_t);

    // Draw outer rect as border, inner rect as background.
    vga::fill_rounded_rect(x, y, w, h, win_radius, border_col);
    let inner_r = win_radius.saturating_sub(bd);

    // --- Title bar gradient (lerps inactive → active) ---------------------
    let tb_x = x + bd;
    let tb_y = y + bd;
    let tb_w = w.saturating_sub(bd * 2);

    let title_top = lerp_color(t.title_inactive_top, t.title_active_top, active_t);
    let title_bot = lerp_color(t.title_inactive_bot, t.title_active_bot, active_t);
    vga::fill_top_rounded_gradient_v(tb_x, tb_y, tb_w, th, inner_r, title_top, title_bot);

    // Fill the rest with window_bg without double blending the top curve!
    let body_h = h.saturating_sub(bd * 2 + th);
    vga::fill_bottom_rounded_rect(x + bd, y + bd + th, tb_w, body_h, inner_r, t.window_bg);

    // Subtle accent rail under the title for stronger hierarchy on active windows.
    let rail_col = lerp_color(t.separator, t.accent, active_t / 2);
    vga::fill_rect(tb_x, tb_y + th.saturating_sub(sc(2)), tb_w, sc(1), rail_col);

    // --- Title text (lerps inactive → active text colour) -----------------
    let title_fg = lerp_color(t.title_text_inactive, t.title_text_active, active_t);
    let text_y = tb_y + (th.saturating_sub(wm_ch_h())) / 2;

    // Active-indicator pill fades in once animation is past halfway
    if win.active && active_t > 128 && !is_dashboard {
        let dot = sc(6);
        let dot_y = text_y + (wm_ch_h() - dot) / 2;
        let pill_col = lerp_color(t.title_inactive_top, t.accent, (active_t - 128) * 2);
        vga::fill_rounded_rect(tb_x + sc(5), dot_y, dot, dot, dot / 2, pill_col);
    }
    let title_off = if is_dashboard {
        sc(12)
    } else {
        sc(10) + (sc(6) * active_t as usize / 256)
    };
    // Window title and badge in the UI font (`font default`), bold weight;
    // builtin when none is set.  Scoped to the title bar: window CONTENT
    // (console, dashboards) is laid out in 8-px cells and stays Edge Neo.
    let title_font =
        crate::kernel::font_lib::ambient_scope(crate::kernel::font_lib::ui_face(), true);
    wm_draw_str(tb_x + title_off, text_y, win.title, title_fg);

    if is_dashboard {
        let badge = "Touch Mode";
        let badge_w = wm_text_w(badge) + sc(16);
        let badge_x = tb_x + tb_w.saturating_sub(badge_w + sc(8));
        let badge_y = tb_y + (th.saturating_sub(sc(20))) / 2;
        let badge_bg = lerp_color(t.client_bg, t.dock_item, 88);
        vga::fill_rounded_rect(badge_x, badge_y, badge_w, sc(20), sc(10), badge_bg);
        draw_flat_border(badge_x, badge_y, badge_w, sc(20), t.border);
        wm_draw_str(
            badge_x + sc(8),
            badge_y + (sc(20).saturating_sub(wm_ch_h())) / 2,
            badge,
            t.text_secondary,
        );
    }

    // --- Caption buttons (only visible on active/animating window) --------
    if !is_dashboard {
        let close_x = tb_x + tb_w.saturating_sub(bw + sc(4));
        let max_x = close_x.saturating_sub(bw + sc(4));
        let min_x = max_x.saturating_sub(bw + sc(4));
        let btn_y = tb_y + (th.saturating_sub(bh)) / 2;

        let hmx = HOVER_MX.load(core::sync::atomic::Ordering::Relaxed);
        let hmy = HOVER_MY.load(core::sync::atomic::Ordering::Relaxed);
        let show_btns = win.active;
        let min_hov =
            show_btns && hmx >= min_x && hmx < min_x + bw && hmy >= btn_y && hmy < btn_y + bh;
        let max_hov =
            show_btns && hmx >= max_x && hmx < max_x + bw && hmy >= btn_y && hmy < btn_y + bh;
        let close_hov =
            show_btns && hmx >= close_x && hmx < close_x + bw && hmy >= btn_y && hmy < btn_y + bh;
        draw_caption_button(min_x, btn_y, 2, min_hov);
        draw_caption_button(max_x, btn_y, 1, max_hov);
        draw_caption_button(close_x, btn_y, 0, close_hov);
    }

    drop(title_font);
    // --- Separator line below title bar -----------------------------------
    hline(tb_x, tb_y + th, tb_w, t.separator);

    // --- Client area -------------------------------------------------------
    let client_x = x + bd;
    let client_y = y + bd + th + 1;
    let client_w = w.saturating_sub(bd * 2);
    let client_h = h.saturating_sub(bd * 2 + th + 1);
    if client_w > 0 && client_h > 0 {
        let cr = sc(match t.border_radius {
            0..=5 => 4,
            6..=8 => 6,
            9..=12 => 8,
            _ => 10,
        })
        .saturating_sub(bd);
        vga::fill_rounded_rect(client_x, client_y, client_w, client_h, cr, t.client_bg);
        vga::fill_rect(client_x, client_y, client_w, cr.min(client_h), t.client_bg);
        // Gentle top highlight to separate content from title chrome.
        vga::fill_rect(client_x, client_y, client_w, sc(1), t.separator);
    }
}

// ---------------------------------------------------------------------------
// Desktop icons
// ---------------------------------------------------------------------------

fn draw_icon_graphic(x: usize, y: usize, kind: IconKind) {
    let tw = sc(ICON_W);
    let th = sc(ICON_H);
    let t = theme();
    // Flat modern tile with subtle top sheen and border.
    vga::fill_rounded_rect(x, y, tw, th, sc(8), t.dock_item);
    vga::fill_gradient_v(
        x + sc(1),
        y + sc(1),
        tw.saturating_sub(sc(2)),
        sc(10),
        t.caption_hover,
        t.dock_item,
    );
    draw_flat_border(x, y, tw, th, t.border);
    // Icon glyph centered in tile
    let glyph_sz = sc(32);
    let gx = x + (tw - glyph_sz) / 2;
    let gy = y + (th - glyph_sz) / 2 - sc(4);
    match kind {
        IconKind::Computer => {
            // Monitor body
            let mon_w = sc(28);
            let mon_h = sc(18);
            let mx = gx + (glyph_sz - mon_w) / 2;
            let my = gy;
            vga::fill_rounded_rect(mx, my, mon_w, mon_h, sc(2), 0xFF_2D_3E_57);
            draw_flat_border(mx, my, mon_w, mon_h, t.text_secondary);
            // Screen (inner glow)
            let sx = mx + sc(2);
            let sy = my + sc(2);
            let sw = mon_w - sc(4);
            let sh = mon_h - sc(4);
            vga::fill_gradient_v(sx, sy, sw, sh, t.accent_hover, 0xFF_0F_2E_4A);
            // Terminal text on screen
            wm_draw_str(sx + sc(2), sy + sc(1), ">_", 0xFF_E0_FF_F0);
            // Stand
            let stand_w = sc(10);
            let stand_x = mx + (mon_w - stand_w) / 2;
            vga::fill_rect(stand_x, my + mon_h, stand_w, sc(3), 0xFF_30_30_44);
            // Base
            let base_w = sc(16);
            let base_x = mx + (mon_w - base_w) / 2;
            vga::fill_rounded_rect(
                base_x,
                my + mon_h + sc(3),
                base_w,
                sc(2),
                sc(1),
                t.text_secondary,
            );
        }
        IconKind::Folder => {
            // Folder back
            let fw = sc(28);
            let fh = sc(20);
            let fx = gx + (glyph_sz - fw) / 2;
            let fy = gy + sc(6);
            vga::fill_rounded_rect(fx, fy, fw, fh, sc(3), 0xFF_BE_85_34);
            // Folder tab
            vga::fill_rounded_rect(fx, fy - sc(4), sc(12), sc(6), sc(2), 0xFF_9C_6A_24);
            // Folder front flap (lighter)
            vga::fill_rounded_rect(fx, fy + sc(4), fw, fh - sc(4), sc(3), 0xFF_D9_AB_5A);
            // Document peeking out
            vga::fill_rect(fx + sc(6), fy + sc(2), sc(14), sc(2), 0xFF_F0_F0_F0);
            vga::fill_rect(fx + sc(8), fy + sc(5), sc(10), sc(1), 0xFF_D0_D0_D0);
        }
        IconKind::Document => {
            // Page body
            let dw = sc(22);
            let dh = sc(26);
            let dx = gx + (glyph_sz - dw) / 2;
            let dy = gy + sc(2);
            vga::fill_rounded_rect(dx, dy, dw, dh, sc(2), 0xFF_E8_E8_EC);
            // Dog-ear fold
            vga::fill_rect(dx + dw - sc(6), dy, sc(6), sc(6), 0xFF_D0_D0_D8);
            vga::fill_rect(dx + dw - sc(6), dy + sc(5), sc(6), sc(1), 0xFF_B0_B0_B8);
            vga::fill_rect(dx + dw - sc(1), dy, sc(1), sc(6), 0xFF_B0_B0_B8);
            // Text lines
            vga::fill_rect(dx + sc(3), dy + sc(8), sc(14), sc(2), t.accent);
            vga::fill_rect(dx + sc(3), dy + sc(12), sc(12), sc(1), 0xFF_90_90_A0);
            vga::fill_rect(dx + sc(3), dy + sc(15), sc(14), sc(1), 0xFF_90_90_A0);
            vga::fill_rect(dx + sc(3), dy + sc(18), sc(10), sc(1), 0xFF_90_90_A0);
            vga::fill_rect(dx + sc(3), dy + sc(21), sc(14), sc(1), 0xFF_90_90_A0);
        }
        IconKind::Recycle => {
            // Gear/settings icon
            let ctr_x = gx + glyph_sz / 2;
            let ctr_y = gy + glyph_sz / 2;
            // Outer ring (gear teeth simulated with 4 rectangles)
            let r = sc(11);
            let teeth = sc(3);
            vga::fill_rounded_rect(ctr_x - r, ctr_y - r, r * 2, r * 2, r, t.text_secondary);
            // Gear teeth (N, S, E, W, NE, NW, SE, SW)
            vga::fill_rect(
                ctr_x - teeth / 2,
                ctr_y - r - sc(2),
                teeth,
                sc(4),
                t.text_secondary,
            );
            vga::fill_rect(
                ctr_x - teeth / 2,
                ctr_y + r - sc(2),
                teeth,
                sc(4),
                t.text_secondary,
            );
            vga::fill_rect(
                ctr_x - r - sc(2),
                ctr_y - teeth / 2,
                sc(4),
                teeth,
                t.text_secondary,
            );
            vga::fill_rect(
                ctr_x + r - sc(2),
                ctr_y - teeth / 2,
                sc(4),
                teeth,
                t.text_secondary,
            );
            // Inner circle (hole)
            let ir = sc(5);
            vga::fill_rounded_rect(ctr_x - ir, ctr_y - ir, ir * 2, ir * 2, ir, t.client_bg);
            // Center dot
            let dr = sc(2);
            vga::fill_rounded_rect(ctr_x - dr, ctr_y - dr, dr * 2, dr * 2, dr, t.accent);
        }
    }
}

#[allow(dead_code)]
pub fn draw_desktop_icon(icon: &DesktopIcon) {
    draw_desktop_icon_with_state(icon, false);
}

pub fn draw_desktop_icon_with_state(icon: &DesktopIcon, selected: bool) {
    draw_icon_graphic(icon.x, icon.y, icon.icon_kind);
    if selected {
        let accent = theme().accent;
        let outline_x = icon.x.saturating_sub(sc(2));
        let outline_y = icon.y.saturating_sub(sc(2));
        let outline_w = sc(ICON_W) + sc(4);
        let outline_h = sc(ICON_H) + sc(4);
        draw_flat_border(outline_x, outline_y, outline_w, outline_h, accent);
        vga::fill_rect(
            icon.x + sc(6),
            icon.y + sc(ICON_H).saturating_sub(sc(4)),
            sc(ICON_W).saturating_sub(sc(12)),
            sc(3),
            accent,
        );
    }
    let label_w = wm_text_w(icon.label);
    let iw = sc(ICON_W);
    let lx = if iw > label_w {
        icon.x + (iw - label_w) / 2
    } else {
        icon.x
    };
    let ly = icon.y + sc(ICON_H) + sc(2);
    // Small label chip for modern readability.
    let chip_x = lx.saturating_sub(sc(4));
    let chip_w = label_w + sc(8);
    let chip_col = if selected {
        lerp_color(theme().accent, theme().window_bg, 72)
    } else {
        lerp_color(theme().dock_item, theme().window_bg, 96)
    };
    vga::fill_rounded_rect(
        chip_x,
        ly.saturating_sub(sc(1)),
        chip_w,
        wm_ch_h() + sc(2),
        sc(4),
        chip_col,
    );
    draw_flat_border(
        chip_x,
        ly.saturating_sub(sc(1)),
        chip_w,
        wm_ch_h() + sc(2),
        if selected {
            theme().accent
        } else {
            theme().border
        },
    );
    wm_draw_str(
        lx,
        ly,
        icon.label,
        if selected {
            0xFF_FF_FF_FF
        } else {
            theme().text
        },
    );
}

// ---------------------------------------------------------------------------
// Taskbar
// ---------------------------------------------------------------------------

/// Draw the status bar at the top of the screen (embedded style).
pub fn draw_taskbar(screen_w: usize, _screen_h: usize) {
    // Taskbar labels in the UI font (`font default`); every width here is
    // measured (`wm_text_w`), not counted in cells.
    let _font = crate::kernel::font_lib::ambient_scope(crate::kernel::font_lib::ui_face(), false);
    let tbh = sc(TASKBAR_H);
    let t = theme();
    let top = lerp_color(t.taskbar_bg, t.title_active_top, 70);
    let bot = lerp_color(t.taskbar_bg, t.desktop_top, 52);
    vga::fill_gradient_v(0, 0, screen_w, tbh, top, bot);
    hline(
        0,
        0,
        screen_w,
        lerp_color(t.title_active_top, 0xFF_FF_FF_FF, 210),
    );
    hline(0, tbh.saturating_sub(2), screen_w, t.separator);
    hline(0, tbh.saturating_sub(1), screen_w, t.border);

    let text_y = (tbh.saturating_sub(wm_ch_h())) / 2;

    // Brand pill on the left.
    let brand_x = sc(8);
    let brand_h = tbh.saturating_sub(sc(10));
    let brand_y = (tbh.saturating_sub(brand_h)) / 2;
    let brand_label = super::branding::DEVICE_NAME;
    let brand_w = wm_text_w(brand_label) + sc(20);
    let brand_bg_top = lerp_color(t.dock_item, t.accent, 192);
    let brand_bg_bot = lerp_color(t.dock_item, t.window_bg, 120);
    vga::fill_gradient_v(
        brand_x,
        brand_y,
        brand_w,
        brand_h,
        brand_bg_top,
        brand_bg_bot,
    );
    draw_flat_border(
        brand_x,
        brand_y,
        brand_w,
        brand_h,
        lerp_color(t.accent, t.border, 124),
    );
    wm_draw_str(brand_x + sc(10), text_y, brand_label, t.text);

    // Link indicator in a small status chip.
    let status_w = sc(70);
    let status_x = brand_x + brand_w + sc(8);
    if status_x + status_w + sc(120) < screen_w {
        vga::fill_rounded_rect(
            status_x,
            brand_y,
            status_w,
            brand_h,
            sc(6),
            lerp_color(t.window_bg, t.desktop_bot, 72),
        );
        draw_flat_border(status_x, brand_y, status_w, brand_h, t.border);
        vga::fill_rounded_rect(
            status_x + sc(7),
            brand_y + brand_h / 2 - sc(3),
            sc(6),
            sc(6),
            sc(3),
            t.success,
        );
        wm_draw_str(status_x + sc(18), text_y, "eth0", t.text_secondary);
    }

    // Right-side utility area: battery pulse, clock and menu glyph.
    let utility_w = sc(132);
    let utility_x = screen_w.saturating_sub(utility_w + sc(8));

    // degraded-review I-2 (2026-11-27): the persistence indicator — system
    // chrome, never over a window's content.  A red chip left of the
    // utility area while storage is OFF (or a reboot is required after the
    // operator's format); fixed text from `persistence_policy`.
    let mut chips_right = utility_x;
    if let Some(label) = super::persistence_policy::indicator(super::fs::persist_state()) {
        let chip_w = wm_text_w(label) + sc(16);
        if let Some(chip_x) = utility_x.checked_sub(chip_w + sc(8)) {
            if chip_x > status_x + status_w + sc(8) {
                vga::fill_rounded_rect(chip_x, brand_y, chip_w, brand_h, sc(6), t.error);
                wm_draw_str(chip_x + sc(8), text_y, label, 0xFF_FF_FF_FF);
                chips_right = chip_x;
            }
        }
    }
    // Redundancy group (2026-12-09): STANDBY / DEGRADED / NOT IN THE GROUP,
    // left of the storage chip, redrawn with the taskbar so it follows the
    // group's state.  Fixed text from `group_svc::screen_notice`.
    #[cfg(feature = "redundancy-group")]
    if let Some(label) = super::group_svc::screen_notice() {
        let chip_w = wm_text_w(label) + sc(16);
        if let Some(chip_x) = chips_right.checked_sub(chip_w + sc(8)) {
            if chip_x > status_x + status_w + sc(8) {
                vga::fill_rounded_rect(chip_x, brand_y, chip_w, brand_h, sc(6), t.warning);
                wm_draw_str(chip_x + sc(8), text_y, label, 0xFF_FF_FF_FF);
            }
        }
    }
    let _ = chips_right;
    vga::fill_rounded_rect(
        utility_x,
        brand_y,
        utility_w,
        brand_h,
        sc(6),
        lerp_color(t.window_bg, t.desktop_bot, 82),
    );
    draw_flat_border(utility_x, brand_y, utility_w, brand_h, t.border);

    let batt_x = utility_x + sc(8);
    let batt_y = text_y + sc(2);
    let batt_w = sc(16);
    let batt_h = wm_ch_h().saturating_sub(sc(4));
    draw_flat_border(batt_x, batt_y, batt_w, batt_h, t.text_secondary);
    vga::fill_rect(
        batt_x + batt_w,
        batt_y + batt_h / 4,
        sc(2),
        batt_h / 2,
        t.text_secondary,
    );
    let batt_fill = ((batt_w.saturating_sub(sc(2))) * 75) / 100;
    vga::fill_rect(
        batt_x + sc(1),
        batt_y + sc(1),
        batt_fill,
        batt_h.saturating_sub(sc(2)),
        t.success,
    );

    let pulse = (FRAME_COUNT.load(core::sync::atomic::Ordering::Relaxed) / 20) % 2;
    let pulse_col = if pulse == 0 { t.success } else { t.accent };
    vga::fill_rounded_rect(
        batt_x.saturating_sub(sc(7)),
        batt_y + batt_h / 2 - sc(2),
        sc(4),
        sc(4),
        sc(2),
        pulse_col,
    );

    draw_clock_area(utility_x + sc(28), 0, utility_w.saturating_sub(sc(30)), tbh);

    let menu_x = utility_x + utility_w.saturating_sub(sc(16));
    for i in 0usize..3 {
        let col = if i == 1 { t.text } else { t.text_secondary };
        vga::fill_rounded_rect(menu_x, text_y + i * sc(5), sc(8), sc(2), sc(1), col);
    }
}

/// Draw a task indicator pill for an open panel.
pub fn draw_task_button(x: usize, y: usize, w: usize, h: usize, title: &str, active: bool) {
    let t = theme();
    let bg = if active { t.dock_item } else { t.desktop_bot };
    vga::fill_rounded_rect(x, y, w, h, sc(4), bg);
    if active {
        // Accent underline for active panel
        vga::fill_rect(x + sc(4), y + h - sc(2), w - sc(8), sc(2), t.accent);
        // Active dot
        let dot = sc(4);
        vga::fill_rounded_rect(x + sc(4), y + (h - dot) / 2, dot, dot, dot / 2, t.accent);
    }
    let text_off = if active { sc(12) } else { sc(6) };
    let text_y = y + (h.saturating_sub(wm_ch_h())) / 2;
    let text_col = if active { t.text } else { t.text_secondary };
    // 2026-10-27 (W7.23): budget the label in PIXELS via font::str_width and
    // draw it in one pass — the old per-char loop advanced a fixed wm_ch_w()
    // per char and overdrew wide (CJK) glyphs past the pill edge.
    let max_w = w.saturating_sub(text_off + sc(6));
    let mut fit = 0usize; // byte length of the longest prefix that fits
    for (off, ch) in title.char_indices() {
        let end = off + ch.len_utf8();
        if wm_text_w(&title[..end]) > max_w {
            break;
        }
        fit = end;
    }
    wm_draw_str(x + text_off, text_y, &title[..fit], text_col);
}

#[allow(dead_code)]
fn draw_start_button(x: usize, y: usize, _bar_h: usize) {
    // Minimal: just the NexusAI OS name is the start area (no separate button)
    // This is now handled inline in draw_taskbar
    let _ = (x, y);
}
/// Taskbar MIC pill geometry: left of the clock, inside the taskbar.
fn mic_pill_rect(screen_w: usize) -> (usize, usize, usize, usize) {
    let tbh = sc(TASKBAR_H);
    let w = sc(52);
    let h = tbh.saturating_sub(sc(10)).max(1);
    (screen_w.saturating_sub(sc(200) + w), (tbh - h) / 2, w, h)
}

fn paint_mic_pill(screen_w: usize) {
    let (x, y, w, h) = mic_pill_rect(screen_w);
    vga::fill_rounded_rect(x, y, w, h, h / 2, 0xFF_D0_30_30);
    let ty = y + h.saturating_sub(wm_ch_h()) / 2;
    let tx = x + w.saturating_sub(wm_text_w("MIC")) / 2;
    wm_draw_str(tx, ty, "MIC", 0xFF_FF_FF_FF);
}

/// Privacy indicator (2026-12-02): a red "MIC" pill in the taskbar while
/// any capture runs (`speech_policy::mic_active`).  Painted and flushed at
/// once on start - a GUI `listen:` blocks the event loop, so waiting for
/// the next taskbar redraw would hide it for the whole recording - and
/// repainted by every taskbar draw while active.  On stop the area is
/// cleared to the taskbar base colour; the next full taskbar draw restores
/// the exact background (erring on showing it, never on hiding it).
pub fn draw_mic_indicator(on: bool) {
    let (sw, _) = vga::display_resolution();
    if sw == 0 {
        return;
    }
    let (x, y, w, h) = mic_pill_rect(sw);
    if on {
        paint_mic_pill(sw);
    } else {
        vga::fill_rect(x, y, w, h, theme().desktop_bot);
    }
    vga::flush_rects(&[(x, y, w, h)]);
}

fn draw_clock_area(dock_x: usize, dock_y: usize, dock_w: usize, dock_h: usize) {
    if crate::kernel::speech_policy::mic_active() {
        let (sw, _) = vga::display_resolution();
        paint_mic_pill(sw);
    }
    // Clock sits at right side of the status bar (before menu icon)
    let clock_w = sc(72);
    let cx = dock_x + dock_w.saturating_sub(clock_w + sc(30));
    let x_pos = cx;
    let y_pos = dock_y + (dock_h - wm_ch_h()) / 2;
    let clk = theme().clock_text;
    let freq = crate::arch::aarch64::counter_frequency_hz();
    if freq > 0 {
        let ticks = crate::arch::aarch64::counter_value();
        let secs = ticks / freq;
        let mins = ((secs / 60) % 60) as u8;
        let hrs_24 = (((12 * 3600 + secs) / 3600) % 24) as u8;
        let hrs_12 = match hrs_24 {
            0 => 12u8,
            13..=23 => hrs_24 - 12,
            _ => hrs_24,
        };
        let is_pm = hrs_24 >= 12;
        let cw = wm_ch_w();
        let d1: char = if hrs_12 >= 10 { '1' } else { ' ' };
        wm_draw_char(x_pos, y_pos, d1, clk);
        wm_draw_char(x_pos + cw, y_pos, (b'0' + hrs_12 % 10) as char, clk);
        wm_draw_char(x_pos + cw * 2, y_pos, ':', clk);
        wm_draw_char(x_pos + cw * 3, y_pos, (b'0' + mins / 10) as char, clk);
        wm_draw_char(x_pos + cw * 4, y_pos, (b'0' + mins % 10) as char, clk);
        wm_draw_char(x_pos + cw * 5, y_pos, ' ', clk);
        wm_draw_char(x_pos + cw * 6, y_pos, if is_pm { 'P' } else { 'A' }, clk);
        wm_draw_char(x_pos + cw * 7, y_pos, 'M', clk);
    } else {
        wm_draw_str(x_pos, y_pos, "12:00 PM", clk);
    }
}

// ---------------------------------------------------------------------------
// Desktop background
// ---------------------------------------------------------------------------

/// Fill the desktop with a solid black background.
pub fn draw_desktop_bg(screen_w: usize, screen_h: usize) {
    let bar_h = sc(TASKBAR_H);
    let t = theme();
    let desktop_h = screen_h.saturating_sub(bar_h);
    if desktop_h == 0 {
        return;
    }

    // Layer 1: deep gradient base.
    let bg_top = lerp_color(t.desktop_top, t.accent, 24);
    let bg_bot = lerp_color(t.desktop_bot, t.window_bg, 36);
    vga::fill_gradient_v(0, bar_h, screen_w, desktop_h, bg_top, bg_bot);

    // Layer 2: subtle vertical rhythm for depth.
    let stripe_col = lerp_color(t.desktop_grid, t.desktop_bot, 186);
    let stripe_step = core::cmp::max(sc(16), 10);
    let mut x = sc(6);
    while x < screen_w {
        vline(
            x,
            bar_h + sc(4),
            desktop_h.saturating_sub(sc(8)),
            stripe_col,
        );
        x += stripe_step;
    }

    // Layer 3: soft horizon guides.
    let band_col = lerp_color(t.desktop_grid, t.desktop_top, 196);
    let band_step = core::cmp::max(sc(22), 14);
    let mut y = bar_h + sc(10);
    while y < screen_h {
        hline(0, y, screen_w, band_col);
        y += band_step;
    }

    // Layer 4: ambient panels to avoid a flat, dead background.
    let orb1_w = core::cmp::max(screen_w / 4, sc(140));
    let orb1_h = core::cmp::max(desktop_h / 3, sc(110));
    let orb1_x = screen_w.saturating_sub(orb1_w + sc(26));
    // Keep orb below the launcher icon tile area so it doesn't overlap icons.
    // Tiles end at approximately: bar_h + tile_y_offset + ICON_H + ICON_LABEL_H.
    let icon_tile_end = bar_h
        .saturating_add(sc(18 + ICON_H + ICON_LABEL_H))
        .saturating_add(sc(12));
    let orb1_y = core::cmp::max(bar_h + sc(22), icon_tile_end);
    vga::fill_rounded_rect(
        orb1_x,
        orb1_y,
        orb1_w,
        orb1_h,
        core::cmp::max(sc(20), 10),
        lerp_color(t.accent, t.desktop_top, 196),
    );

    let orb2_w = core::cmp::max(screen_w / 3, sc(180));
    let orb2_h = core::cmp::max(desktop_h / 4, sc(96));
    let orb2_x = sc(20);
    let orb2_y = screen_h.saturating_sub(orb2_h + sc(28));
    vga::fill_rounded_rect(
        orb2_x,
        orb2_y,
        orb2_w,
        orb2_h,
        core::cmp::max(sc(20), 10),
        lerp_color(t.title_active_bot, t.desktop_bot, 128),
    );
}

// ---------------------------------------------------------------------------
// Message / Dialog box
// ---------------------------------------------------------------------------

/// Draw a modern dialog box centred on screen with icon and styling.
pub fn draw_message_box(
    screen_w: usize,
    screen_h: usize,
    title: &'static str,
    message: &'static str,
) {
    set_scale(screen_h);
    let bw = sc(320);
    let bh = sc(160);
    let bx = screen_w.saturating_sub(bw) / 2;
    let by = screen_h.saturating_sub(bh) / 2;
    let t = theme();

    // Backdrop overlay (dim)
    vga::fill_rect(0, 0, screen_w, screen_h, 0x60_00_00_00);

    vga::draw_shadow(
        bx,
        by,
        bw,
        bh,
        sc(SHADOW_SIZE) + sc(3),
        sc(SHADOW_SIZE) + sc(3),
    );
    vga::fill_rounded_rect(bx, by, bw, bh, sc(WIN_RADIUS), t.window_bg);
    draw_flat_border(bx, by, bw, bh, t.border);
    // Top accent bar
    vga::fill_rect(bx + sc(1), by + sc(1), bw - sc(2), sc(3), t.accent);

    // Info icon (circle with "i")
    let icon_r = sc(14);
    let icon_x = bx + sc(20);
    let icon_y = by + sc(24);
    vga::fill_rounded_rect(icon_x, icon_y, icon_r * 2, icon_r * 2, icon_r, t.accent);
    wm_draw_str(
        icon_x + icon_r - wm_ch_w() / 2,
        icon_y + icon_r - wm_ch_h() / 2,
        "i",
        0xFF_FF_FF_FF,
    );

    let text_x = icon_x + icon_r * 2 + sc(12);
    wm_draw_str(text_x, by + sc(20), title, t.text);
    hline(bx + sc(16), by + sc(44), bw - sc(32), t.separator);
    wm_draw_str(bx + sc(20), by + sc(56), message, t.text_secondary);

    let ok_w = sc(80);
    let ok_h = sc(30);
    let ok_x = bx + (bw - ok_w) / 2;
    let ok_y = by + bh - ok_h - sc(16);

    let mut prev_left_down = false;
    loop {
        // 2026-09-29 (SVC / python-runtime-gui-02): a focused GUI used to take
        // SSH and every medical listener offline for its whole lifetime.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::GuiEventLoop);
        crate::drivers::virtio_input::poll_all();
        let mouse = crate::drivers::virtio_input::mouse_state();
        let left_down = (mouse.buttons & 1) != 0;
        let over_ok =
            mouse.x >= ok_x && mouse.x < ok_x + ok_w && mouse.y >= ok_y && mouse.y < ok_y + ok_h;

        // Render modal frame with button hover/press state.
        vga::begin_frame();
        vga::fill_rect(0, 0, screen_w, screen_h, 0x60_00_00_00);
        vga::draw_shadow(
            bx,
            by,
            bw,
            bh,
            sc(SHADOW_SIZE) + sc(3),
            sc(SHADOW_SIZE) + sc(3),
        );
        vga::fill_rounded_rect(bx, by, bw, bh, sc(WIN_RADIUS), t.window_bg);
        draw_flat_border(bx, by, bw, bh, t.border);
        vga::fill_rect(bx + sc(1), by + sc(1), bw - sc(2), sc(3), t.accent);

        vga::fill_rounded_rect(icon_x, icon_y, icon_r * 2, icon_r * 2, icon_r, t.accent);
        wm_draw_str(
            icon_x + icon_r - wm_ch_w() / 2,
            icon_y + icon_r - wm_ch_h() / 2,
            "i",
            0xFF_FF_FF_FF,
        );
        wm_draw_str(text_x, by + sc(20), title, t.text);
        hline(bx + sc(16), by + sc(44), bw - sc(32), t.separator);
        wm_draw_str(bx + sc(20), by + sc(56), message, t.text_secondary);

        draw_button(ok_x, ok_y, ok_w, ok_h, "OK", over_ok && left_down);
        draw_cursor(mouse.x, mouse.y, screen_w, screen_h);
        vga::end_frame();

        // Mouse click release on OK closes the dialog.
        if !left_down && prev_left_down && over_ok {
            break;
        }
        prev_left_down = left_down;

        // Keyboard close shortcuts: Enter, Esc, Space.
        while let Some(key_ev) = crate::drivers::virtio_input::pop_key_event() {
            if key_ev.pressed && (key_ev.code == 28 || key_ev.code == 1 || key_ev.code == 57) {
                return;
            }
        }

        crate::arch::aarch64::wait_for_event();
    }
}

// ---------------------------------------------------------------------------
// Menu bar
// ---------------------------------------------------------------------------

/// Draw a modern menu bar inside a window's client area top.
#[allow(dead_code)]
pub fn draw_menu_bar(x: usize, y: usize, w: usize, items: &[&str]) {
    let mh = sc(MENU_H);
    let t = theme();
    vga::fill_rect(x, y, w, mh, t.window_bg);
    hline(x, y + mh - 1, w, t.separator);

    let mut mx = x + sc(6);
    for item in items {
        let item_w = wm_text_w(item) + sc(16);
        wm_draw_str(mx + sc(8), y + (mh - wm_ch_h()) / 2, item, t.text_secondary);
        mx += item_w;
    }
}

// ---------------------------------------------------------------------------
// Full desktop renderer
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum DashboardSection {
    Console,
    Media,
    Network,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DashboardDetailTarget {
    Metric0,
    Metric1,
    Metric2,
    PrimaryCard,
    PrimaryRow(u8),
    SecondaryCard,
    SecondaryRow(u8),
}

#[derive(Clone, Copy)]
struct DashboardRect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl DashboardRect {
    fn contains(&self, px: usize, py: usize) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Clone, Copy)]
struct DashboardLayout {
    client: DashboardRect,
    metrics: [DashboardRect; 3],
    primary: DashboardRect,
    secondary: DashboardRect,
    pad: usize,
    gap: usize,
    hero_h: usize,
}

fn dashboard_detail_visibility_t(reveal_ticks: u8, close_ticks: u8) -> usize {
    if close_ticks > 0 {
        let progress = (DETAIL_SHEET_OUTRO_TICKS
            .saturating_sub(close_ticks)
            .saturating_add(1)) as usize;
        let denom = core::cmp::max(DETAIL_SHEET_OUTRO_TICKS as usize, 1);
        let t = core::cmp::min(progress.saturating_mul(256) / denom, 256) as i32;
        256usize.saturating_sub(ease_out_cubic(t) as usize)
    } else {
        let t = ((DETAIL_SHEET_REVEAL_TICKS.saturating_sub(reveal_ticks) as usize * 256)
            / core::cmp::max(DETAIL_SHEET_REVEAL_TICKS as usize, 1)) as i32;
        ease_out_cubic(t) as usize
    }
}

fn compute_dashboard_detail_sheet_rect(
    desktop: &Desktop,
    reveal_ticks: u8,
    close_ticks: u8,
    drag_offset: usize,
) -> Option<DashboardRect> {
    let layout = compute_dashboard_layout(desktop)?;
    let sheet_w = layout.client.w.saturating_sub(layout.pad * 2);
    let sheet_h = core::cmp::min(
        layout.client.h.saturating_sub(layout.pad * 2),
        core::cmp::max(sc(188), layout.client.h * 46 / 100),
    );
    let sheet_x = layout.client.x + layout.pad;
    let base_sheet_y = layout.client.y + layout.client.h.saturating_sub(layout.pad + sheet_h);
    let hidden_offset = core::cmp::max(sc(14), sheet_h / 8);
    let visibility_t = dashboard_detail_visibility_t(reveal_ticks, close_ticks);
    let hidden = hidden_offset.saturating_mul(256usize.saturating_sub(visibility_t)) / 256;
    let sheet_y = base_sheet_y + hidden + drag_offset;
    Some(DashboardRect {
        x: sheet_x,
        y: sheet_y,
        w: sheet_w,
        h: sheet_h,
    })
}

fn dashboard_detail_sheet_header_contains(
    desktop: &Desktop,
    reveal_ticks: u8,
    close_ticks: u8,
    drag_offset: usize,
    px: usize,
    py: usize,
) -> bool {
    let Some(rect) =
        compute_dashboard_detail_sheet_rect(desktop, reveal_ticks, close_ticks, drag_offset)
    else {
        return false;
    };
    let header_h = sc(48);
    px >= rect.x && px < rect.x + rect.w && py >= rect.y && py < rect.y + header_h
}

fn dashboard_section_for_icon(icon: &DesktopIcon) -> Option<DashboardSection> {
    match icon.label {
        "Console" => Some(DashboardSection::Console),
        "Media" => Some(DashboardSection::Media),
        "Network" => Some(DashboardSection::Network),
        "Settings" => Some(DashboardSection::Settings),
        _ => None,
    }
}

fn compute_dashboard_layout(desktop: &Desktop) -> Option<DashboardLayout> {
    let win = demo_workspace_window(desktop)?;
    let bd = sc(BORDER);
    let client_x = win.x + bd;
    let client_y = win.y + bd + sc(TITLE_H) + 1;
    let client_w = win.w.saturating_sub(bd * 2);
    let client_h = win.h.saturating_sub(bd * 2 + sc(TITLE_H) + 1);
    if client_w < sc(200) || client_h < sc(160) {
        return None;
    }

    let compact_h = client_h < 400;
    let compact_w = client_w < sc(560);
    let pad = if compact_w {
        adaptive_padding(client_w).max(sc(8))
    } else {
        adaptive_padding(client_w).max(sc(12))
    };
    let gap = if compact_h {
        adaptive_gap(client_w).max(sc(6))
    } else {
        adaptive_gap(client_w).max(sc(10))
    };
    // Hero height: proportional to client height so it fits on compact screens.
    // Raw pixel bounds avoid the hero consuming the entire window at scale=2.
    let hero_h = if client_h < 400 {
        let proportional = client_h * 28 / 100;
        proportional.clamp(64, 100)
    } else if client_h < 600 {
        let proportional = client_h * 24 / 100;
        proportional.min(sc(80)).max(sc(60))
    } else {
        core::cmp::min(sc(96), client_h / 3)
    };
    let metrics_y = client_y + pad + hero_h + gap;
    let metric_cols: usize = if client_w < sc(360) {
        1
    } else if client_w < sc(560) {
        2
    } else {
        3
    };
    // Metric card height: proportional cap in compact mode so cards don't
    // crowd out the lower section on 800-px screens at scale=2.
    let metrics_h = if metric_cols == 1 {
        sc(56)
    } else if compact_h {
        let proportional = client_h * 22 / 100;
        proportional.clamp(56, 80)
    } else {
        sc(84)
    };
    let metric_w =
        client_w.saturating_sub(pad * 2 + gap * metric_cols.saturating_sub(1)) / metric_cols;
    let metric_rows = 3_usize.div_ceil(metric_cols);
    let metrics_total_h = metrics_h * metric_rows + gap * metric_rows.saturating_sub(1);
    let lower_y = metrics_y + metrics_total_h + gap;
    let lower_h = client_h.saturating_sub(lower_y.saturating_sub(client_y) + pad);
    let stacked_lower = client_w < sc(440) || lower_h < sc(150);

    let mut metrics = [DashboardRect {
        x: 0,
        y: 0,
        w: 0,
        h: 0,
    }; 3];
    for (idx, rect) in metrics.iter_mut().enumerate() {
        let row = idx / metric_cols;
        let col = idx % metric_cols;
        *rect = DashboardRect {
            x: client_x + pad + col * (metric_w + gap),
            y: metrics_y + row * (metrics_h + gap),
            w: metric_w,
            h: metrics_h,
        };
    }

    let (primary, secondary) = if stacked_lower {
        let card_h = lower_h.saturating_sub(gap) / 2;
        (
            DashboardRect {
                x: client_x + pad,
                y: lower_y,
                w: client_w.saturating_sub(pad * 2),
                h: card_h,
            },
            DashboardRect {
                x: client_x + pad,
                y: lower_y + card_h + gap,
                w: client_w.saturating_sub(pad * 2),
                h: lower_h.saturating_sub(card_h + gap),
            },
        )
    } else {
        let left_w = client_w.saturating_sub(pad * 2 + gap) * 58 / 100;
        let right_w = client_w.saturating_sub(pad * 2 + gap + left_w);
        (
            DashboardRect {
                x: client_x + pad,
                y: lower_y,
                w: left_w,
                h: lower_h,
            },
            DashboardRect {
                x: client_x + pad + left_w + gap,
                y: lower_y,
                w: right_w,
                h: lower_h,
            },
        )
    };

    // Require a minimum card height so the cards render something visible.
    // Use raw pixels (not sc()) so compact 800-px screens at scale=2 pass.
    if primary.h < 32 || secondary.h < 32 {
        return None;
    }

    Some(DashboardLayout {
        client: DashboardRect {
            x: client_x,
            y: client_y,
            w: client_w,
            h: client_h,
        },
        metrics,
        primary,
        secondary,
        pad,
        gap,
        hero_h,
    })
}

fn dashboard_visible_primary_rows(card_y: usize, card_h: usize) -> usize {
    let row_h = sc(26);
    let body_y = card_y + sc(34);
    let footer_y = card_y + card_h.saturating_sub(sc(36));
    footer_y.saturating_sub(body_y) / row_h
}

fn dashboard_visible_secondary_lines(card_y: usize, card_h: usize) -> usize {
    let line_h = wm_ch_h() + sc(5);
    let body_y = card_y + sc(30);
    let footer_y = card_y + card_h.saturating_sub(sc(34));
    footer_y.saturating_sub(body_y) / line_h
}

fn dashboard_hit_target(desktop: &Desktop, mx: usize, my: usize) -> Option<DashboardDetailTarget> {
    let layout = compute_dashboard_layout(desktop)?;
    for (idx, rect) in layout.metrics.iter().enumerate() {
        if rect.contains(mx, my) {
            return Some(match idx {
                0 => DashboardDetailTarget::Metric0,
                1 => DashboardDetailTarget::Metric1,
                _ => DashboardDetailTarget::Metric2,
            });
        }
    }
    let row_h = sc(26);
    let visible_rows = core::cmp::min(
        4usize,
        dashboard_visible_primary_rows(layout.primary.y, layout.primary.h),
    );
    for idx in 0..visible_rows {
        let row_rect = DashboardRect {
            x: layout.primary.x + sc(8),
            y: layout.primary.y + sc(34) + idx * row_h,
            w: layout.primary.w.saturating_sub(sc(16)),
            h: row_h.saturating_sub(sc(4)),
        };
        if row_rect.contains(mx, my) {
            return Some(DashboardDetailTarget::PrimaryRow(idx as u8));
        }
    }
    let line_h = wm_ch_h() + sc(5);
    let visible_lines = core::cmp::min(
        5usize,
        dashboard_visible_secondary_lines(layout.secondary.y, layout.secondary.h),
    );
    for idx in 0..visible_lines {
        let line_rect = DashboardRect {
            x: layout.secondary.x + sc(8),
            y: layout.secondary.y + sc(30) + idx * line_h,
            w: layout.secondary.w.saturating_sub(sc(16)),
            h: line_h,
        };
        if line_rect.contains(mx, my) {
            return Some(DashboardDetailTarget::SecondaryRow(idx as u8));
        }
    }
    if layout.primary.contains(mx, my) {
        return Some(DashboardDetailTarget::PrimaryCard);
    }
    if layout.secondary.contains(mx, my) {
        return Some(DashboardDetailTarget::SecondaryCard);
    }
    None
}

/// Composite the entire scene: background → icons → windows → taskbar.
#[allow(dead_code)]
pub fn render(desktop: &Desktop, screen_w: usize, screen_h: usize) {
    set_scale(screen_h);
    vga::begin_frame();
    render_inner(desktop, screen_w, screen_h, Some(DashboardSection::Console));
    let mouse = crate::drivers::virtio_input::mouse_state();
    draw_cursor(mouse.x, mouse.y, screen_w, screen_h);
    vga::end_frame();
}

pub fn restore_desktop_after_python_gui() {
    // Return to the boot logo screen when a GUI app exits.  (The agent_ui
    // show_logo_screen variant is left out of this hot path for now — it was
    // implicated in a GUI hang; the proven boot-logo animation is used instead.)
    // The deduped entry keeps this free when the MicroPython exec epilogue
    // already restored the logo a moment ago.
    vga::restore_logo_screen_after_gui_exit();
}

// ── Cached desktop background ────────────────────────────────────────────────
// draw_desktop_bg recomputes a full-screen gradient plus four decorative
// layers per pixel — ~8.3M px at 4K on EVERY full redraw (every click, hover
// promotion, and animation frame), the dominant cost of scene recompose. The
// result depends only on (w, h, theme colors, ui scale): render it once into
// a heap buffer and blit it back on subsequent redraws (one memcpy-speed
// restore instead of per-pixel gradient math).
struct BgCache {
    w: usize,
    h: usize,
    theme_key: u32,
    scale: usize,
    pixels: alloc::vec::Vec<u32>,
}
static mut BG_CACHE: Option<BgCache> = None;

fn bg_theme_key() -> u32 {
    let t = theme();
    t.desktop_top
        ^ t.desktop_bot.rotate_left(7)
        ^ t.desktop_grid.rotate_left(13)
        ^ t.window_bg.rotate_left(19)
        ^ t.accent.rotate_left(25)
}

fn draw_desktop_bg_cached(screen_w: usize, screen_h: usize) {
    let key = bg_theme_key();
    let s = ui_scale();
    let n = screen_w.saturating_mul(screen_h);
    if n == 0 {
        return;
    }
    // Safety: BG_CACHE is only mutated from the primary-core GUI draw path; addr_of_mut avoids a static-mut reference.
    unsafe {
        let cache = &mut *core::ptr::addr_of_mut!(BG_CACHE);
        if let Some(c) = cache {
            if c.w == screen_w && c.h == screen_h && c.theme_key == key && c.scale == s {
                vga::restore_rect(0, 0, screen_w, screen_h, &c.pixels);
                return;
            }
        }
        draw_desktop_bg(screen_w, screen_h);
        let mut pixels = alloc::vec![0u32; n];
        if vga::save_rect(0, 0, screen_w, screen_h, &mut pixels) == n {
            *cache = Some(BgCache {
                w: screen_w,
                h: screen_h,
                theme_key: key,
                scale: s,
                pixels,
            });
        }
    }
}

/// `render_inner` stage micro-timings (ms), for the slow-frame UART breakdown:
/// [bg-cache restore, desktop icons, windows chrome, taskbar].
static SCENE_STAGE_MS: [core::sync::atomic::AtomicU32; 4] = [
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
    core::sync::atomic::AtomicU32::new(0),
];

fn render_inner(
    desktop: &Desktop,
    screen_w: usize,
    screen_h: usize,
    dashboard_section: Option<DashboardSection>,
) {
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let ms = |a: u64, b: u64| (b.wrapping_sub(a) * 1000 / freq) as u32;
    let t0 = crate::arch::aarch64::counter_value();
    draw_desktop_bg_cached(screen_w, screen_h);
    let t1 = crate::arch::aarch64::counter_value();

    for icon in desktop.icons.iter().flatten() {
        let selected = dashboard_section
            .and_then(|section| {
                dashboard_section_for_icon(icon).map(|icon_section| icon_section == section)
            })
            .unwrap_or(false);
        draw_desktop_icon_with_state(icon, selected);
    }
    let t2 = crate::arch::aarch64::counter_value();

    for win in desktop.windows.iter().flatten() {
        if !win.minimized {
            draw_window(win);
        }
    }
    let t3 = crate::arch::aarch64::counter_value();

    draw_taskbar(screen_w, screen_h);
    let t4 = crate::arch::aarch64::counter_value();

    SCENE_STAGE_MS[0].store(ms(t0, t1), core::sync::atomic::Ordering::Relaxed);
    SCENE_STAGE_MS[1].store(ms(t1, t2), core::sync::atomic::Ordering::Relaxed);
    SCENE_STAGE_MS[2].store(ms(t2, t3), core::sync::atomic::Ordering::Relaxed);
    SCENE_STAGE_MS[3].store(ms(t3, t4), core::sync::atomic::Ordering::Relaxed);
}

const DEMO_WORKSPACE_TITLE: &str = "Operations Hub";

fn is_dashboard_title(title: &str) -> bool {
    title == DEMO_WORKSPACE_TITLE
}

fn is_dashboard_window(win: &Window) -> bool {
    is_dashboard_title(win.title)
}

fn desktop_has_dashboard_mode(desktop: &Desktop) -> bool {
    desktop.windows.iter().any(|slot| match slot {
        Some(win) => win.visible && !win.minimized && is_dashboard_window(win),
        None => false,
    })
}

fn demo_workspace_window(desktop: &Desktop) -> Option<Window> {
    for win in desktop.windows.iter().flatten() {
        if win.visible && !win.minimized && is_dashboard_window(win) {
            return Some(*win);
        }
    }
    None
}

fn draw_dashboard_chip(
    x: usize,
    y: usize,
    w: usize,
    label: &str,
    selected: bool,
    focus_open: bool,
    accent: u32,
) {
    let t = theme();
    let mouse = crate::drivers::virtio_input::mouse_state();
    let hovered = mouse.x >= x && mouse.x < x + w && mouse.y >= y && mouse.y < y + sc(26);
    let pressed = hovered && (mouse.buttons & 1 != 0);

    let mut bg = if selected {
        if focus_open {
            lerp_color(accent, t.window_bg, 22)
        } else {
            t.accent
        }
    } else if focus_open {
        lerp_color(t.dock_item, t.window_bg, 26)
    } else {
        t.dock_item
    };

    // Responsive visual states
    if pressed {
        bg = lerp_color(bg, 0xFF_00_00_00, 64); // Darken heavily when pressed
    } else if hovered {
        bg = lerp_color(bg, 0xFF_FF_FF_FF, 32); // Lighten slightly on hover
    }

    let fg = if selected {
        0xFF_FF_FF_FF
    } else if focus_open {
        t.text_secondary
    } else {
        t.text
    };
    let border = if selected {
        accent
    } else if focus_open {
        lerp_color(t.border, accent, 36)
    } else {
        t.border
    };
    vga::fill_rounded_rect(x, y, w, sc(26), sc(13), bg);
    draw_flat_border(
        x,
        y,
        w,
        sc(26),
        if hovered && !selected {
            lerp_color(border, accent, 128)
        } else {
            border
        },
    );

    // Nudge text down slightly if pressed
    let mut ty = y + (sc(26).saturating_sub(wm_ch_h())) / 2;
    if pressed {
        ty += sc(1);
    }

    wm_draw_str(x + (w.saturating_sub(wm_text_w(label))) / 2, ty, label, fg);
}

fn draw_dashboard_metric_card(
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    title: &str,
    value: &str,
    subtitle: &str,
    accent: u32,
    ratio: usize,
    active: bool,
    dimmed: bool,
) {
    let t = theme();
    let clamped_ratio = core::cmp::min(ratio, 100);
    let card_bg = if dimmed {
        lerp_color(t.window_bg, t.desktop_top, 42)
    } else {
        t.window_bg
    };
    vga::fill_rounded_rect(x, y, w, h, sc(10), card_bg);
    draw_flat_border(x, y, w, h, if active { accent } else { t.border });
    if active {
        vga::fill_rect(
            x + sc(12),
            y + sc(8),
            w.saturating_sub(sc(24)),
            sc(2),
            accent,
        );
    }
    wm_draw_str(
        x + sc(10),
        y + sc(10),
        title,
        if dimmed {
            t.text_tertiary
        } else {
            t.text_secondary
        },
    );
    wm_draw_str(
        x + sc(10),
        y + sc(30),
        value,
        if active {
            t.title_text_active
        } else if dimmed {
            t.text_secondary
        } else {
            t.text
        },
    );
    wm_draw_str(
        x + sc(10),
        y + h.saturating_sub(sc(20)),
        subtitle,
        t.text_tertiary,
    );

    let bar_x = x + sc(10);
    let bar_y = y + h.saturating_sub(sc(34));
    let bar_w = w.saturating_sub(sc(20));
    vga::fill_rounded_rect(
        bar_x,
        bar_y,
        bar_w,
        sc(8),
        sc(4),
        if dimmed {
            lerp_color(t.separator, t.window_bg, 40)
        } else {
            t.separator
        },
    );
    vga::fill_rounded_rect(
        bar_x,
        bar_y,
        bar_w * clamped_ratio / 100,
        sc(8),
        sc(4),
        accent,
    );

    let pulse_x = x + w.saturating_sub(sc(24));
    let pulse_y = y + sc(12);
    vga::fill_rounded_rect(pulse_x, pulse_y, sc(8), sc(8), sc(4), accent);
}

fn dashboard_section_accent(section: DashboardSection) -> u32 {
    let t = theme();
    match section {
        DashboardSection::Console => t.accent,
        DashboardSection::Media => t.success,
        DashboardSection::Network => 0xFF_6A_92_C8,
        DashboardSection::Settings => t.warning,
    }
}

fn dashboard_primary_row_index(detail: Option<DashboardDetailTarget>) -> Option<usize> {
    match detail {
        Some(DashboardDetailTarget::PrimaryRow(idx)) => Some(idx as usize),
        _ => None,
    }
}

fn dashboard_secondary_row_index(detail: Option<DashboardDetailTarget>) -> Option<usize> {
    match detail {
        Some(DashboardDetailTarget::SecondaryRow(idx)) => Some(idx as usize),
        _ => None,
    }
}

fn dashboard_metric_index(detail: Option<DashboardDetailTarget>) -> Option<usize> {
    match detail {
        Some(DashboardDetailTarget::Metric0) => Some(0),
        Some(DashboardDetailTarget::Metric1) => Some(1),
        Some(DashboardDetailTarget::Metric2) => Some(2),
        _ => None,
    }
}

fn draw_dashboard_feed_card(
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    active_row: Option<usize>,
    active_card: bool,
    sheet_open: bool,
    accent: u32,
) {
    let t = theme();
    let row_h = sc(26);
    let rows = [
        ("Capture pipeline", "Ready", t.success),
        ("Link uplink-01", "Stable", t.accent),
        ("Disk scrub", "Queued", t.warning),
        ("Model cache", "Warm", 0xFF_6A_92_C8),
    ];
    let dimmed = sheet_open && !active_card;
    let card_bg = if dimmed {
        lerp_color(t.window_bg, t.desktop_top, 42)
    } else {
        t.window_bg
    };
    let title_col = if dimmed { t.text_secondary } else { t.text };

    vga::fill_rounded_rect(x, y, w, h, sc(10), card_bg);
    draw_flat_border(x, y, w, h, if active_card { accent } else { t.border });
    if active_card && sheet_open {
        vga::fill_rect(
            x + sc(12),
            y + sc(8),
            w.saturating_sub(sc(24)),
            sc(2),
            accent,
        );
    }
    wm_draw_str(x + sc(10), y + sc(10), "Live Operations", title_col);
    wm_draw_str(
        x + w.saturating_sub(sc(74)),
        y + sc(10),
        "Updated now",
        t.text_tertiary,
    );

    let visible_rows = core::cmp::min(rows.len(), dashboard_visible_primary_rows(y, h));
    for (idx, (label, status, color)) in rows.iter().take(visible_rows).enumerate() {
        let row_y = y + sc(34) + idx * row_h;
        let is_active = active_row == Some(idx);
        let row_x = x + sc(8);
        let row_w = w.saturating_sub(sc(16));
        let row_fill = if is_active {
            lerp_color(t.client_bg, accent, 72)
        } else if dimmed {
            lerp_color(t.client_bg, t.window_bg, 36)
        } else {
            t.client_bg
        };
        vga::fill_rounded_rect(
            row_x,
            row_y,
            row_w,
            row_h.saturating_sub(sc(4)),
            sc(6),
            row_fill,
        );
        if is_active {
            draw_flat_border(row_x, row_y, row_w, row_h.saturating_sub(sc(4)), accent);
        }
        vga::fill_rounded_rect(x + sc(16), row_y + sc(7), sc(8), sc(8), sc(4), *color);
        wm_draw_str(
            x + sc(32),
            row_y + sc(6),
            label,
            if is_active {
                t.title_text_active
            } else if dimmed {
                t.text_secondary
            } else {
                t.text
            },
        );
        wm_draw_str(
            x + w.saturating_sub(sc(70)),
            row_y + sc(6),
            status,
            if is_active { accent } else { *color },
        );
    }

    let footer_y = y + h.saturating_sub(sc(36));
    vga::fill_rounded_rect(
        x + sc(10),
        footer_y,
        w.saturating_sub(sc(20)),
        sc(18),
        sc(9),
        t.client_bg,
    );
    wm_draw_str(
        x + sc(18),
        footer_y + sc(4),
        "Tap any row to open a full-screen detail view",
        t.text_secondary,
    );
}

fn draw_dashboard_console_card(
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    active_row: Option<usize>,
    active_card: bool,
    sheet_open: bool,
    accent: u32,
) {
    let t = theme();
    let line_h = wm_ch_h() + sc(5);
    let lines = [
        (super::branding::SHELL_PROMPT, t.accent),
        ("session focus --panel ops", t.text),
        ("ops panel locked to touch layout", t.text_secondary),
        (super::branding::SHELL_PROMPT, t.accent),
        ("journalctl --since now-5m", t.text),
        (
            "gpu compositor healthy | net path nominal",
            t.text_secondary,
        ),
    ];
    let dimmed = sheet_open && !active_card;
    let card_bg = if dimmed {
        lerp_color(t.window_bg, t.desktop_top, 42)
    } else {
        t.window_bg
    };

    vga::fill_rounded_rect(x, y, w, h, sc(10), card_bg);
    draw_flat_border(x, y, w, h, if active_card { accent } else { t.border });
    if active_card && sheet_open {
        vga::fill_rect(
            x + sc(12),
            y + sc(8),
            w.saturating_sub(sc(24)),
            sc(2),
            accent,
        );
    }
    wm_draw_str(
        x + sc(10),
        y + sc(10),
        "Command Strip",
        if dimmed { t.text_secondary } else { t.text },
    );
    wm_draw_str(
        x + w.saturating_sub(sc(62)),
        y + sc(10),
        "Pinned",
        t.text_tertiary,
    );

    let visible_lines = core::cmp::min(lines.len(), dashboard_visible_secondary_lines(y, h));
    for (idx, (line, color)) in lines.iter().take(visible_lines).enumerate() {
        let line_y = y + sc(30) + idx * line_h;
        let is_active = active_row == Some(idx);
        if is_active {
            vga::fill_rounded_rect(
                x + sc(8),
                line_y.saturating_sub(sc(2)),
                w.saturating_sub(sc(16)),
                line_h,
                sc(6),
                lerp_color(t.client_bg, accent, 68),
            );
            draw_flat_border(
                x + sc(8),
                line_y.saturating_sub(sc(2)),
                w.saturating_sub(sc(16)),
                line_h,
                accent,
            );
        }
        wm_draw_str(
            x + sc(12),
            y + sc(34) + idx * line_h,
            line,
            if is_active {
                t.title_text_active
            } else if dimmed {
                t.text_secondary
            } else {
                *color
            },
        );
    }

    let status_y = y + h.saturating_sub(sc(34));
    vga::fill_rounded_rect(
        x + sc(10),
        status_y,
        w.saturating_sub(sc(20)),
        sc(20),
        sc(10),
        t.client_bg,
    );
    wm_draw_str(
        x + sc(18),
        status_y + sc(5),
        "Swipe from the top edge for the app launcher",
        t.text_secondary,
    );
}

fn draw_dashboard_rows_card(
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    title: &str,
    badge: &str,
    rows: &[(&str, &str, u32)],
    footer: &str,
    active_row: Option<usize>,
    active_card: bool,
    sheet_open: bool,
    accent: u32,
) {
    let t = theme();
    let row_h = sc(26);
    let dimmed = sheet_open && !active_card;
    let card_bg = if dimmed {
        lerp_color(t.window_bg, t.desktop_top, 42)
    } else {
        t.window_bg
    };

    vga::fill_rounded_rect(x, y, w, h, sc(10), card_bg);
    draw_flat_border(x, y, w, h, if active_card { accent } else { t.border });
    if active_card && sheet_open {
        vga::fill_rect(
            x + sc(12),
            y + sc(8),
            w.saturating_sub(sc(24)),
            sc(2),
            accent,
        );
    }
    wm_draw_str(
        x + sc(10),
        y + sc(10),
        title,
        if dimmed { t.text_secondary } else { t.text },
    );
    wm_draw_str(
        x + w.saturating_sub(sc(10) + wm_text_w(badge)),
        y + sc(10),
        badge,
        t.text_tertiary,
    );

    let visible_rows = core::cmp::min(rows.len(), dashboard_visible_primary_rows(y, h));
    for (idx, (label, status, color)) in rows.iter().take(visible_rows).enumerate() {
        let row_y = y + sc(34) + idx * row_h;
        let is_active = active_row == Some(idx);
        let row_x = x + sc(8);
        let row_w = w.saturating_sub(sc(16));
        let row_fill = if is_active {
            lerp_color(t.client_bg, accent, 72)
        } else if dimmed {
            lerp_color(t.client_bg, t.window_bg, 36)
        } else {
            t.client_bg
        };
        vga::fill_rounded_rect(
            row_x,
            row_y,
            row_w,
            row_h.saturating_sub(sc(4)),
            sc(6),
            row_fill,
        );
        if is_active {
            draw_flat_border(row_x, row_y, row_w, row_h.saturating_sub(sc(4)), accent);
        }
        vga::fill_rounded_rect(x + sc(16), row_y + sc(7), sc(8), sc(8), sc(4), *color);
        wm_draw_str(
            x + sc(32),
            row_y + sc(6),
            label,
            if is_active {
                t.title_text_active
            } else if dimmed {
                t.text_secondary
            } else {
                t.text
            },
        );
        wm_draw_str(
            x + w.saturating_sub(sc(10) + wm_text_w(status)),
            row_y + sc(6),
            status,
            if is_active { accent } else { *color },
        );
    }

    let footer_y = y + h.saturating_sub(sc(36));
    vga::fill_rounded_rect(
        x + sc(10),
        footer_y,
        w.saturating_sub(sc(20)),
        sc(18),
        sc(9),
        t.client_bg,
    );
    wm_draw_str(x + sc(18), footer_y + sc(4), footer, t.text_secondary);
}

fn draw_dashboard_log_card(
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    title: &str,
    badge: &str,
    lines: &[(&str, u32)],
    footer: &str,
    active_row: Option<usize>,
    active_card: bool,
    sheet_open: bool,
    accent: u32,
) {
    let t = theme();
    let line_h = wm_ch_h() + sc(5);
    let dimmed = sheet_open && !active_card;
    let card_bg = if dimmed {
        lerp_color(t.window_bg, t.desktop_top, 42)
    } else {
        t.window_bg
    };

    vga::fill_rounded_rect(x, y, w, h, sc(10), card_bg);
    draw_flat_border(x, y, w, h, if active_card { accent } else { t.border });
    if active_card && sheet_open {
        vga::fill_rect(
            x + sc(12),
            y + sc(8),
            w.saturating_sub(sc(24)),
            sc(2),
            accent,
        );
    }
    wm_draw_str(
        x + sc(10),
        y + sc(10),
        title,
        if dimmed { t.text_secondary } else { t.text },
    );
    wm_draw_str(
        x + w.saturating_sub(sc(10) + wm_text_w(badge)),
        y + sc(10),
        badge,
        t.text_tertiary,
    );

    let visible_lines = core::cmp::min(lines.len(), dashboard_visible_secondary_lines(y, h));
    for (idx, (line, color)) in lines.iter().take(visible_lines).enumerate() {
        let line_y = y + sc(30) + idx * line_h;
        let is_active = active_row == Some(idx);
        if is_active {
            vga::fill_rounded_rect(
                x + sc(8),
                line_y.saturating_sub(sc(2)),
                w.saturating_sub(sc(16)),
                line_h,
                sc(6),
                lerp_color(t.client_bg, accent, 68),
            );
            draw_flat_border(
                x + sc(8),
                line_y.saturating_sub(sc(2)),
                w.saturating_sub(sc(16)),
                line_h,
                accent,
            );
        }
        wm_draw_str(
            x + sc(12),
            y + sc(34) + idx * line_h,
            line,
            if is_active {
                t.title_text_active
            } else if dimmed {
                t.text_secondary
            } else {
                *color
            },
        );
    }

    let status_y = y + h.saturating_sub(sc(34));
    vga::fill_rounded_rect(
        x + sc(10),
        status_y,
        w.saturating_sub(sc(20)),
        sc(20),
        sc(10),
        t.client_bg,
    );
    wm_draw_str(x + sc(18), status_y + sc(5), footer, t.text_secondary);
}

fn draw_dashboard_detail_sheet(
    desktop: &Desktop,
    section: DashboardSection,
    target: DashboardDetailTarget,
    reveal_ticks: u8,
    close_ticks: u8,
    drag_offset: usize,
) {
    let Some(layout) = compute_dashboard_layout(desktop) else {
        return;
    };
    let t = theme();
    let visibility_t = dashboard_detail_visibility_t(reveal_ticks, close_ticks);
    let overlay_t = core::cmp::min(256usize, visibility_t.saturating_mul(2));
    let overlay_alpha = 16 + (48 * overlay_t / 256) as i32;
    let overlay = lerp_color(t.desktop_top, 0xFF_00_00_00, overlay_alpha);
    vga::fill_rect(
        layout.client.x,
        layout.client.y,
        layout.client.w,
        layout.client.h,
        overlay,
    );

    let Some(sheet_rect) =
        compute_dashboard_detail_sheet_rect(desktop, reveal_ticks, close_ticks, drag_offset)
    else {
        return;
    };
    let sheet_x = sheet_rect.x;
    let sheet_y = sheet_rect.y;
    let sheet_w = sheet_rect.w;
    let sheet_h = sheet_rect.h;
    let accent = match section {
        DashboardSection::Console => t.accent,
        DashboardSection::Media => t.success,
        DashboardSection::Network => 0xFF_6A_92_C8,
        DashboardSection::Settings => t.warning,
    };

    let (title, badge, lines): (&str, &str, [&str; 5]) = match (section, target) {
        (DashboardSection::Console, DashboardDetailTarget::Metric0) => (
            "Compositor Detail",
            "59 FPS",
            [
                "Render cadence is stable under touch input.",
                "Cursor-only redraws are still throttled separately.",
                "GPU path remains the primary visual health signal.",
                "No fallback display path is active.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::Metric1) => (
            "Queue Detail",
            "14 jobs",
            [
                "Foreground command deck is carrying short-running tasks.",
                "No starvation is visible in the active queue.",
                "Pinned console focus reduces navigation cost.",
                "Task bursts should stay inside current thermal headroom.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::Metric2) => (
            "Storage Detail",
            "82% warm",
            [
                "Most operator-facing assets are already resident.",
                "Cold fetches are limited to deep history access.",
                "This helps keep preview and logs responsive.",
                "No archive pressure warning is active.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::PrimaryCard) => (
            "Live Operations",
            "Ready",
            [
                "This card surfaces the most recent operational state changes.",
                "Use it for triage before opening a deeper subsystem view.",
                "Row taps now open more specific operational summaries.",
                "The status footer keeps this view touch-oriented.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::PrimaryRow(0)) => (
            "Capture Pipeline",
            "Ready",
            [
                "Capture remains healthy in the current session.",
                "No ingest stall is visible in the latest state.",
                "This row gives operators the fastest capture check.",
                "A deeper subsystem view can still be layered later.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::PrimaryRow(1)) => (
            "Uplink Link",
            "Stable",
            [
                "The primary uplink remains stable under current load.",
                "Network pressure is not affecting command responsiveness.",
                "This row keeps console operators aware of link health.",
                "Route-level investigation stays in the network section.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::PrimaryRow(2)) => (
            "Disk Scrub",
            "Queued",
            [
                "Background scrub work is queued behind foreground tasks.",
                "No urgent storage fault is forcing priority escalation.",
                "This summary keeps maintenance load visible in the shell.",
                "It remains intentionally concise for touch use.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::PrimaryRow(3)) => (
            "Model Cache",
            "Warm",
            [
                "Model cache residency is high enough for interactive use.",
                "Cold start pressure is currently low.",
                "This helps keep inference-adjacent tasks responsive.",
                "Cache policy remains managed outside this sheet.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::SecondaryCard) => (
            "Command Strip",
            "Pinned",
            [
                "The command strip keeps shell context on-screen.",
                "It acts as a compact control lane, not a full terminal.",
                "Pinned views are favored over overlapping console windows.",
                "This keeps touch navigation predictable.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::SecondaryRow(0)) => (
            "Prompt",
            super::branding::SHELL_PROMPT,
            [
                "The prompt row anchors the command surface.",
                "It signals shell focus without opening a full terminal.",
                "This keeps the dashboard dense but still touch-friendly.",
                "Full console expansion can be added separately if needed.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::SecondaryRow(1)) => (
            "Session Focus",
            "ops",
            [
                "The dashboard is currently focused on the operations panel.",
                "This row documents the top-level context directly in the shell.",
                "It replaces traditional window switching as a mental model.",
                "Focus stays pinned until changed from the launcher.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::SecondaryRow(2)) => (
            "Touch Lock",
            "enabled",
            [
                "Touch layout lock prevents drift back to desktop behavior.",
                "Drag, resize, and task-pill affordances are intentionally suppressed.",
                "This stabilizes the dashboard interaction model.",
                "The lock is part of the shell policy surface.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::SecondaryRow(3)) => (
            "Journal Command",
            "journalctl",
            [
                "This row hints at the active diagnostics command path.",
                "It keeps text-mode diagnostics visible without another panel.",
                "The goal is recognition, not raw terminal throughput.",
                "Deeper command execution can be layered later.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::SecondaryRow(4)) => (
            "Health Summary",
            "nominal",
            [
                "The summary line compresses compositor and network health.",
                "It is designed for touch-first glanceability.",
                "Operators can jump sections if the summary degrades.",
                "This keeps the shell compact and readable.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::PrimaryRow(_)) => (
            "Operations Row",
            "Ready",
            [
                "This operational row is available for quick inspection.",
                "The shell is using a generic fallback for an unmapped row index.",
                "Hit testing currently targets a smaller fixed row set.",
                "A more specific detail sheet can be added if this expands.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Console, DashboardDetailTarget::SecondaryRow(_)) => (
            "Command Row",
            "Pinned",
            [
                "This command-strip row is available for quick inspection.",
                "The shell is using a generic fallback for an unmapped row index.",
                "Hit testing currently targets a smaller fixed line set.",
                "A more specific detail sheet can be added if this expands.",
                "Tap anywhere to dismiss.",
            ],
        ),

        (DashboardSection::Media, DashboardDetailTarget::Metric0) => (
            "Decoder Detail",
            "4 streams",
            [
                "All active ingest streams are decoding normally.",
                "Frame pacing remains within the target window.",
                "No channel is reporting buffer starvation.",
                "The media dashboard is optimized for quick wall status reads.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::Metric1) => (
            "Latency Detail",
            "18 ms",
            [
                "Pipeline latency stays in an interactive preview range.",
                "Most delay is in capture-to-preview synchronization.",
                "Archive writes are not materially affecting playback.",
                "This metric should remain visible in the summary row.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::Metric2) => (
            "Archive Detail",
            "61% hot",
            [
                "Recent clips are held near the top of storage residency.",
                "Playback seeks should remain fast for recent material.",
                "Long-tail retention is pushed to cooler storage tiers.",
                "This view is intended for operator confidence, not configuration.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::PrimaryCard) => (
            "Playback Deck",
            "4 active",
            [
                "This surface tracks ingest, encode, archive, and preview flow.",
                "It is tuned for at-a-glance media operations.",
                "Row taps now open more specific playback summaries.",
                "Current rows are grouped by pipeline stage.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::PrimaryRow(0)) => (
            "Ingress Camera",
            "Streaming",
            [
                "Camera ingest is live and feeding the preview path.",
                "This is the first row operators check during media incidents.",
                "It highlights source vitality rather than codec internals.",
                "A future drill-in can expose per-camera timing.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::PrimaryRow(1)) => (
            "Encoder Lane",
            "18 ms",
            [
                "Encoder latency is inside the target envelope.",
                "The lane remains synchronized with the current preview wall.",
                "No encoder pressure is affecting usability right now.",
                "This summary is tuned for touch scanning.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::PrimaryRow(2)) => (
            "Archive Writer",
            "Buffered",
            [
                "Archive writes are buffered and not blocking preview.",
                "This row keeps storage state visible to media operators.",
                "The buffering strategy favors interactive playback over raw throughput.",
                "Long-term retention policy stays outside this dashboard.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::PrimaryRow(3)) => (
            "Preview Wall",
            "2 outputs",
            [
                "Preview outputs are synchronized for the current wall layout.",
                "This row is about operator confidence, not rendering internals.",
                "No output drift is being reported.",
                "A deeper preview sheet can be added later.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::SecondaryCard) => (
            "Media Trace",
            "Pinned",
            [
                "Trace lines capture frame clock, archive, and preview state.",
                "The goal is to keep diagnosis visible without a raw log wall.",
                "Media operators should not need to juggle several windows.",
                "This sheet intentionally compresses low-level events.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::SecondaryRow(0)) => (
            "Frame Clock",
            "aligned",
            [
                "Frame clock alignment is currently healthy.",
                "This is a quick indicator that capture and preview stay in sync.",
                "Operators can trust the wall timing while this holds.",
                "The trace is compressed for touch use.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::SecondaryRow(1)) => (
            "Decoder Health",
            "4/4",
            [
                "All decoder channels are reporting healthy status.",
                "No channel downgrade or fallback path is active.",
                "This keeps the media shell focused on availability.",
                "Fine-grained codec metrics are not exposed here yet.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::SecondaryRow(2)) => (
            "Archive Commit",
            "rolling",
            [
                "Rolling segment commits are succeeding as expected.",
                "Archive flow remains secondary to live playback responsiveness.",
                "This line confirms persistence is keeping pace.",
                "The detail remains intentionally lightweight.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::SecondaryRow(3)) => (
            "Wall Sync",
            "<1 frame",
            [
                "Preview wall synchronization remains extremely tight.",
                "This indicates no visible desync between active outputs.",
                "The sheet favors operator readability over waveform detail.",
                "Touch dismissal keeps the interaction fast.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::SecondaryRow(4)) => (
            "Operator Focus",
            "ingest",
            [
                "Current media focus is ingest rather than archive review.",
                "This captures workflow state directly in the dashboard.",
                "It helps reduce navigation ambiguity in the shell.",
                "The row is designed for quick recognition.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::PrimaryRow(_)) => (
            "Playback Row",
            "Active",
            [
                "This playback row is available for quick inspection.",
                "The shell is using a generic fallback for an unmapped row index.",
                "Hit testing currently targets a smaller fixed row set.",
                "A more specific detail sheet can be added if this expands.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Media, DashboardDetailTarget::SecondaryRow(_)) => (
            "Trace Row",
            "Pinned",
            [
                "This trace row is available for quick inspection.",
                "The shell is using a generic fallback for an unmapped row index.",
                "Hit testing currently targets a smaller fixed line set.",
                "A more specific detail sheet can be added if this expands.",
                "Tap anywhere to dismiss.",
            ],
        ),

        (DashboardSection::Network, DashboardDetailTarget::Metric0) => (
            "Uplink Detail",
            "1.2 Gbps",
            [
                "Primary uplink is healthy and carrying the expected load.",
                "Telemetry and media traffic are sharing the path safely.",
                "Burst protection remains available for short spikes.",
                "This stays as a summary metric for routing decisions.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::Metric1) => (
            "Loss Detail",
            "0.02%",
            [
                "Observed loss is below operator concern thresholds.",
                "Shielding is active for brief bursts on active classes.",
                "No sustained degradation pattern is visible.",
                "The route watch card remains the deeper diagnostic surface.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::Metric2) => (
            "Peer Detail",
            "12 nodes",
            [
                "Mesh peers are present and route convergence is stable.",
                "Standby paths remain visible in the route watch lane.",
                "This summary helps distinguish topology from link health.",
                "It is intentionally compact for touch use.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::PrimaryCard) => (
            "Link Matrix",
            "12 peers",
            [
                "The matrix is the primary operational view for active links.",
                "Rows focus on health and throughput instead of process logs.",
                "This surface is meant to cut the time to routing awareness.",
                "A future drill-in can expose per-link charts.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::PrimaryRow(0)) => (
            "Primary Uplink",
            "1.2 Gbps",
            [
                "This row captures the current primary egress path.",
                "Capacity remains well inside the active envelope.",
                "Operators can use this as the first routing confidence check.",
                "More detailed flow analysis can come later.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::PrimaryRow(1)) => (
            "Mesh East",
            "Stable",
            [
                "The east mesh segment is currently healthy.",
                "No reroute pressure is visible on this path.",
                "This keeps topology state visible without a separate panel.",
                "Touch-first status is favored over raw route tables.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::PrimaryRow(2)) => (
            "Mesh West",
            "Reroute",
            [
                "West mesh traffic is presently taking an alternate path.",
                "This row flags operator attention without going full diagnostic.",
                "The route watch card carries the surrounding context.",
                "The shell remains summary-first by design.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::PrimaryRow(3)) => (
            "Telemetry Bus",
            "Nominal",
            [
                "Telemetry transport is healthy and not backpressuring the shell.",
                "This keeps observability signal visible alongside link health.",
                "The dashboard treats it as shared infrastructure.",
                "No alert state is active here.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::SecondaryCard) => (
            "Route Watch",
            "Live",
            [
                "Routing changes and QoS shifts land here first.",
                "It is the bridge between quick status and deep diagnostics.",
                "Operators can scan this before invoking CLI tools.",
                "The sheet stays brief to preserve touch readability.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::SecondaryRow(0)) => (
            "BGP Change",
            "mesh-east",
            [
                "Recent prefix movement favored the east mesh path.",
                "This row highlights topology change, not packet-level detail.",
                "It is intended for fast operator confirmation.",
                "Deep route analysis remains out of band.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::SecondaryRow(1)) => (
            "QoS Class",
            "priority 1",
            [
                "Video traffic is pinned to the highest active service class.",
                "This confirms media protection under shared load.",
                "The network dashboard keeps class state visible but compact.",
                "Further tuning belongs in settings or CLI flows.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::SecondaryRow(2)) => (
            "Loss Guard",
            "enabled",
            [
                "Burst shielding is active for current transport conditions.",
                "This indicates active protection rather than passive observation.",
                "The shell surfaces it as an operational assurance signal.",
                "It is not a full policy editor.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::SecondaryRow(3)) => (
            "DNS Cache",
            "98% hit",
            [
                "Resolver cache efficiency remains high.",
                "This keeps general network interactions feeling immediate.",
                "The row is included because it influences operator perception.",
                "No degradation is visible here.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::SecondaryRow(4)) => (
            "Standby Path",
            "ready",
            [
                "The secondary uplink path is ready if failover is needed.",
                "This line supports confidence without invoking deeper tools.",
                "It is intentionally terse for touch scanning.",
                "Standby activation is not exposed from this sheet.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::PrimaryRow(_)) => (
            "Link Row",
            "Live",
            [
                "This network row is available for quick inspection.",
                "The shell is using a generic fallback for an unmapped row index.",
                "Hit testing currently targets a smaller fixed row set.",
                "A more specific detail sheet can be added if this expands.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Network, DashboardDetailTarget::SecondaryRow(_)) => (
            "Route Row",
            "Live",
            [
                "This route-watch row is available for quick inspection.",
                "The shell is using a generic fallback for an unmapped row index.",
                "Hit testing currently targets a smaller fixed line set.",
                "A more specific detail sheet can be added if this expands.",
                "Tap anywhere to dismiss.",
            ],
        ),

        (DashboardSection::Settings, DashboardDetailTarget::Metric0) => (
            "Display Detail",
            "1440p",
            [
                "Display policy is tuned for the touch shell layout.",
                "The pinned dashboard mode suppresses desktop chrome here.",
                "Scale and density are stabilized for large targets.",
                "This is a summary, not the full configuration surface.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::Metric1) => (
            "Input Detail",
            "Low drift",
            [
                "Gesture thresholds have been tuned for touch-first use.",
                "Window-style drag and resize affordances are suppressed.",
                "Launcher switching is now the primary navigation path.",
                "Input policy remains stable across redraw cycles.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::Metric2) => (
            "Runtime Detail",
            "Balanced",
            [
                "Runtime policy keeps thermals and responsiveness aligned.",
                "The shell avoids over-animating to stay predictable.",
                "This keeps the interface feeling solid under load.",
                "Power state is not currently user-adjustable from here.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::PrimaryCard) => (
            "Device Policies",
            "3 profiles",
            [
                "This card surfaces display, gesture, and thermal policy together.",
                "It is intentionally summary-first so operators avoid settings sprawl.",
                "The next step could turn rows into full configuration sheets.",
                "Current state is optimized for confident review.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::PrimaryRow(0)) => (
            "Display Density",
            "Comfort",
            [
                "Density is tuned for larger touch targets.",
                "This is part of keeping the shell legible on large displays.",
                "The row reflects policy, not raw framebuffer settings.",
                "Display configuration can be expanded later.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::PrimaryRow(1)) => (
            "Gesture Lock",
            "Enabled",
            [
                "Gesture lock keeps touch behavior consistent across redraws.",
                "It prevents drift back into window-manager conventions.",
                "This row is central to the shell's current design direction.",
                "It remains policy-driven for now.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::PrimaryRow(2)) => (
            "Thermal Policy",
            "Balanced",
            [
                "Thermal behavior is set to preserve responsiveness without spikes.",
                "This supports visual smoothness under sustained use.",
                "The shell uses this as a confidence signal, not a tuning panel.",
                "No thermal warning is active.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::PrimaryRow(3)) => (
            "Input Debounce",
            "Low",
            [
                "Input debounce is tuned for quicker touch acknowledgement.",
                "This helps the UI feel responsive without appearing noisy.",
                "The policy remains global to the shell right now.",
                "It is intentionally simple at this layer.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::SecondaryCard) => (
            "Apply Queue",
            "Ready",
            [
                "Queued settings changes are summarized here before application.",
                "This keeps runtime policy changes auditable in the shell.",
                "The touch UI uses this as a review layer, not a modal editor.",
                "It stays compact to preserve large tap targets elsewhere.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::SecondaryRow(0)) => (
            "Display Lock",
            "active",
            [
                "Compositor scale is currently locked for stability.",
                "This avoids accidental layout drift in touch mode.",
                "The row exists to make state explicit to operators.",
                "Editing remains out of scope for this sheet.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::SecondaryRow(1)) => (
            "Gesture Calibration",
            "complete",
            [
                "Current gesture thresholds were applied successfully.",
                "This confirms the shell is using tuned touch parameters.",
                "The row is an audit signal rather than a control.",
                "Calibration editing can be added later.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::SecondaryRow(2)) => (
            "Thermal Ceiling",
            "unchanged",
            [
                "No runtime change has adjusted the thermal ceiling recently.",
                "This helps explain stable shell behavior over time.",
                "The queue surfaces configuration history lightly.",
                "It avoids full settings sprawl.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::SecondaryRow(3)) => (
            "Autoplay Policy",
            "disabled",
            [
                "Boot video autoplay remains disabled so the dashboard stays clear.",
                "This preserves the touch-first shell as the primary boot surface.",
                "The row links runtime policy back to observed UI behavior.",
                "It is intentionally terse.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::SecondaryRow(4)) => (
            "Theme State",
            "geist",
            [
                "The current theme is aligned to the touch shell cleanup work.",
                "The row is meant for verification, not heavy customization.",
                "Visual consistency remains the priority here.",
                "Theme cycling still exists elsewhere in the shell.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::PrimaryRow(_)) => (
            "Policy Row",
            "Ready",
            [
                "This settings row is available for quick inspection.",
                "The shell is using a generic fallback for an unmapped row index.",
                "Hit testing currently targets a smaller fixed row set.",
                "A more specific detail sheet can be added if this expands.",
                "Tap anywhere to dismiss.",
            ],
        ),
        (DashboardSection::Settings, DashboardDetailTarget::SecondaryRow(_)) => (
            "Queue Row",
            "Ready",
            [
                "This apply-queue row is available for quick inspection.",
                "The shell is using a generic fallback for an unmapped row index.",
                "Hit testing currently targets a smaller fixed line set.",
                "A more specific detail sheet can be added if this expands.",
                "Tap anywhere to dismiss.",
            ],
        ),
    };

    let radius = sc(14);
    let header_h = sc(48);
    let body_x = sheet_x + sc(16);
    let body_w = sheet_w.saturating_sub(sc(32));
    let handle_w = core::cmp::min(sc(56), sheet_w / 6);

    // Soft sheet shadow. Layer count is the per-frame cost multiplier: each
    // layer alpha-blends nearly the whole sheet area (then the opaque body
    // covers all but the outer ring), and this runs on EVERY slide-animation
    // frame. The previous sc(SHADOW_SIZE)+sc(6) (= up to ~32) layers cost
    // ~80 ms/frame at 1920x2160; sc(3) matches the window chrome shadow.
    // Mid-animation frames (slide/drag) skip it entirely — the sheet is in
    // motion and the settled frame repaints with the shadow.
    let sheet_animating = reveal_ticks > 0 || close_ticks > 0 || drag_offset > 0;
    if !sheet_animating {
        vga::draw_shadow(
            sheet_x,
            sheet_y,
            sheet_w,
            sheet_h,
            sc(SHADOW_SIZE) + sc(2),
            sc(3),
        );
    }

    let bg_inner_r = radius.saturating_sub(sc(1));

    // Outer Border
    vga::fill_rounded_rect(sheet_x, sheet_y, sheet_w, sheet_h, radius, accent);

    // Provide the clean single top rounded background gradient.
    let grad_top = lerp_color(t.title_active_top, accent, 42);
    let grad_bot = lerp_color(t.title_active_bot, t.window_bg, 52);
    vga::fill_top_rounded_gradient_v(
        sheet_x + sc(1),
        sheet_y + sc(1),
        sheet_w.saturating_sub(sc(2)),
        header_h,
        bg_inner_r,
        grad_top,
        grad_bot,
    );

    // Draw the exact bottom rounded background body to match cleanly.
    let body_h = sheet_h.saturating_sub(sc(2) + header_h);
    vga::fill_bottom_rounded_rect(
        sheet_x + sc(1),
        sheet_y + sc(1) + header_h,
        sheet_w.saturating_sub(sc(2)),
        body_h,
        bg_inner_r,
        t.window_bg,
    );
    vga::fill_rounded_rect(
        sheet_x + (sheet_w.saturating_sub(handle_w)) / 2,
        sheet_y + sc(8),
        handle_w,
        sc(6),
        sc(3),
        lerp_color(t.title_text_active, accent, 88),
    );
    wm_draw_str(
        sheet_x + sc(16),
        sheet_y + sc(22),
        title,
        t.title_text_active,
    );

    let badge_w = wm_text_w(badge) + sc(18);
    let badge_h = sc(18);
    let badge_x = sheet_x + sheet_w.saturating_sub(sc(16) + badge_w);
    let badge_y = sheet_y + sc(18);
    vga::fill_rounded_rect(
        badge_x,
        badge_y,
        badge_w,
        badge_h,
        sc(9),
        lerp_color(accent, t.window_bg, 86),
    );
    wm_draw_str(badge_x + sc(9), badge_y + sc(4), badge, t.title_text_active);

    let body_y = sheet_y + header_h + sc(10);
    let footer_y = sheet_y + sheet_h.saturating_sub(sc(34));
    let body_h = footer_y.saturating_sub(body_y + sc(6));
    vga::fill_rounded_rect(
        body_x,
        body_y,
        body_w,
        body_h,
        sc(10),
        lerp_color(t.client_bg, accent, 20),
    );

    let mut line_y = body_y + sc(14);
    for line in &lines {
        wm_draw_str(body_x + sc(14), line_y, line, t.text);
        line_y += wm_ch_h() + sc(8);
    }

    vga::fill_rounded_rect(
        sheet_x + sc(14),
        footer_y,
        sheet_w.saturating_sub(sc(28)),
        sc(20),
        sc(10),
        t.client_bg,
    );
    wm_draw_str(
        sheet_x + sc(24),
        footer_y + sc(5),
        "Tap anywhere to close this detail sheet",
        t.text_secondary,
    );
}

fn draw_dashboard_section_chips(
    x: usize,
    y: usize,
    labels: [&str; 3],
    active_idx: usize,
    client_w: usize,
    pad: usize,
    gap: usize,
    focus_open: bool,
    accent: u32,
) {
    let chip_w = core::cmp::min(sc(116), client_w.saturating_sub(pad * 2 + gap * 2) / 3);
    draw_dashboard_chip(x, y, chip_w, labels[0], active_idx == 0, focus_open, accent);
    draw_dashboard_chip(
        x + chip_w + gap,
        y,
        chip_w,
        labels[1],
        active_idx == 1,
        focus_open,
        accent,
    );
    draw_dashboard_chip(
        x + (chip_w + gap) * 2,
        y,
        chip_w,
        labels[2],
        active_idx == 2,
        focus_open,
        accent,
    );
}

fn draw_demo_workspace_content(
    desktop: &Desktop,
    section: DashboardSection,
    active_detail: Option<DashboardDetailTarget>,
) {
    let Some(layout) = compute_dashboard_layout(desktop) else {
        return;
    };
    let client_x = layout.client.x;
    let client_y = layout.client.y;
    let client_w = layout.client.w;

    let t = theme();
    let accent = dashboard_section_accent(section);
    let active_metric = dashboard_metric_index(active_detail);
    let metric_focus_open = active_metric.is_some();
    let active_primary_row = dashboard_primary_row_index(active_detail);
    let active_secondary_row = dashboard_secondary_row_index(active_detail);
    let active_primary_card = matches!(
        active_detail,
        Some(DashboardDetailTarget::PrimaryCard | DashboardDetailTarget::PrimaryRow(_))
    );
    let active_secondary_card = matches!(
        active_detail,
        Some(DashboardDetailTarget::SecondaryCard | DashboardDetailTarget::SecondaryRow(_))
    );
    let sheet_open = active_detail.is_some();
    let pad = layout.pad;
    let gap = layout.gap;
    let hero_h = layout.hero_h;
    let focus_open = active_detail.is_some();
    let hero_bg_top = if focus_open {
        lerp_color(t.title_active_top, accent, 84)
    } else {
        lerp_color(t.title_active_top, t.accent_hover, 72)
    };
    let hero_bg_bot = if focus_open {
        lerp_color(t.client_bg, accent, 16)
    } else {
        lerp_color(t.client_bg, t.window_bg, 88)
    };
    let hero_title = match section {
        DashboardSection::Console => "Command Center",
        DashboardSection::Media => "Media Pipeline",
        DashboardSection::Network => "Network Fabric",
        DashboardSection::Settings => "System Settings",
    };
    let hero_subtitle = match section {
        DashboardSection::Console => {
            "Console tools and operational logs stay pinned for fast triage."
        }
        DashboardSection::Media => {
            "Monitor ingest, playback, and codec health from one touch surface."
        }
        DashboardSection::Network => {
            "Track link state, routing pressure, and transport quality live."
        }
        DashboardSection::Settings => {
            "Apply device policy, display, and runtime tuning without window hopping."
        }
    };

    vga::fill_gradient_v(
        client_x + pad,
        client_y + pad,
        client_w.saturating_sub(pad * 2),
        hero_h,
        hero_bg_top,
        hero_bg_bot,
    );
    draw_flat_border(
        client_x + pad,
        client_y + pad,
        client_w.saturating_sub(pad * 2),
        hero_h,
        if focus_open { accent } else { t.border },
    );
    if focus_open {
        vga::fill_rect(
            client_x + pad + sc(14),
            client_y + pad + sc(10),
            client_w.saturating_sub(pad * 2 + sc(28)),
            sc(2),
            accent,
        );
    }
    wm_draw_str(
        client_x + pad + sc(14),
        client_y + pad + sc(14),
        hero_title,
        if focus_open {
            t.title_text_active
        } else {
            t.text
        },
    );
    wm_draw_str(
        client_x + pad + sc(14),
        client_y + pad + sc(34),
        hero_subtitle,
        if focus_open { t.text } else { t.text_secondary },
    );

    if focus_open {
        let badge = "Detail Focus";
        let badge_w = wm_text_w(badge) + sc(18);
        let badge_x = client_x + client_w.saturating_sub(pad + sc(14) + badge_w);
        let badge_y = client_y + pad + sc(14);
        vga::fill_rounded_rect(
            badge_x,
            badge_y,
            badge_w,
            sc(18),
            sc(9),
            lerp_color(accent, t.window_bg, 84),
        );
        wm_draw_str(badge_x + sc(9), badge_y + sc(4), badge, t.title_text_active);
    }

    // Chips sit near the bottom of the hero banner.  At compact sizes (e.g.
    // 800-px screens at scale=2) the hero is too short to fit chips below
    // the subtitle text, so skip them to avoid drawing over the title.
    // Required: hero_h > sc(38) [chip offset from bottom] + sc(20) [chip height].
    let hero_has_chip_room = hero_h > sc(38).saturating_add(sc(20));
    if hero_has_chip_room {
        let chip_y = client_y + pad + hero_h.saturating_sub(sc(38));
        match section {
            DashboardSection::Console => draw_dashboard_section_chips(
                client_x + pad + sc(14),
                chip_y,
                ["Shell", "Logs", "Tasks"],
                0,
                client_w,
                pad,
                gap,
                focus_open,
                accent,
            ),
            DashboardSection::Media => draw_dashboard_section_chips(
                client_x + pad + sc(14),
                chip_y,
                ["Capture", "Playback", "Archive"],
                1,
                client_w,
                pad,
                gap,
                focus_open,
                accent,
            ),
            DashboardSection::Network => draw_dashboard_section_chips(
                client_x + pad + sc(14),
                chip_y,
                ["Links", "Routes", "Telemetry"],
                0,
                client_w,
                pad,
                gap,
                focus_open,
                accent,
            ),
            DashboardSection::Settings => draw_dashboard_section_chips(
                client_x + pad + sc(14),
                chip_y,
                ["Display", "Input", "Runtime"],
                2,
                client_w,
                pad,
                gap,
                focus_open,
                accent,
            ),
        }
    }

    let metric0 = layout.metrics[0];
    let metric1 = layout.metrics[1];
    let metric2 = layout.metrics[2];
    match section {
        DashboardSection::Console => {
            draw_dashboard_metric_card(
                metric0.x,
                metric0.y,
                metric0.w,
                metric0.h,
                "GPU Path",
                "59 FPS",
                "Compositor headroom",
                t.success,
                78,
                active_metric == Some(0),
                metric_focus_open && active_metric != Some(0),
            );
            draw_dashboard_metric_card(
                metric1.x,
                metric1.y,
                metric1.w,
                metric1.h,
                "Queue",
                "14 jobs",
                "Foreground command deck",
                t.accent,
                64,
                active_metric == Some(1),
                metric_focus_open && active_metric != Some(1),
            );
            draw_dashboard_metric_card(
                metric2.x,
                metric2.y,
                metric2.w,
                metric2.h,
                "Storage",
                "82% warm",
                "Read cache primed",
                t.warning,
                82,
                active_metric == Some(2),
                metric_focus_open && active_metric != Some(2),
            );
        }
        DashboardSection::Media => {
            draw_dashboard_metric_card(
                metric0.x,
                metric0.y,
                metric0.w,
                metric0.h,
                "Decoder",
                "4 streams",
                "MJPEG ingest live",
                t.success,
                72,
                active_metric == Some(0),
                metric_focus_open && active_metric != Some(0),
            );
            draw_dashboard_metric_card(
                metric1.x,
                metric1.y,
                metric1.w,
                metric1.h,
                "Latency",
                "18 ms",
                "Frame pacing stable",
                t.accent,
                58,
                active_metric == Some(1),
                metric_focus_open && active_metric != Some(1),
            );
            draw_dashboard_metric_card(
                metric2.x,
                metric2.y,
                metric2.w,
                metric2.h,
                "Archive",
                "61% hot",
                "Recent clips resident",
                t.warning,
                61,
                active_metric == Some(2),
                metric_focus_open && active_metric != Some(2),
            );
        }
        DashboardSection::Network => {
            draw_dashboard_metric_card(
                metric0.x,
                metric0.y,
                metric0.w,
                metric0.h,
                "Uplink",
                "1.2 Gbps",
                "Shared with telemetry",
                t.accent,
                64,
                active_metric == Some(0),
                metric_focus_open && active_metric != Some(0),
            );
            draw_dashboard_metric_card(
                metric1.x,
                metric1.y,
                metric1.w,
                metric1.h,
                "Loss",
                "0.02%",
                "Burst shield active",
                t.success,
                92,
                active_metric == Some(1),
                metric_focus_open && active_metric != Some(1),
            );
            draw_dashboard_metric_card(
                metric2.x,
                metric2.y,
                metric2.w,
                metric2.h,
                "Peers",
                "12 nodes",
                "Mesh settled",
                t.warning,
                48,
                active_metric == Some(2),
                metric_focus_open && active_metric != Some(2),
            );
        }
        DashboardSection::Settings => {
            draw_dashboard_metric_card(
                metric0.x,
                metric0.y,
                metric0.w,
                metric0.h,
                "Display",
                "1440p",
                "Touch shell tuned",
                t.accent,
                76,
                active_metric == Some(0),
                metric_focus_open && active_metric != Some(0),
            );
            draw_dashboard_metric_card(
                metric1.x,
                metric1.y,
                metric1.w,
                metric1.h,
                "Input",
                "Low drift",
                "Gesture thresholds locked",
                t.success,
                84,
                active_metric == Some(1),
                metric_focus_open && active_metric != Some(1),
            );
            draw_dashboard_metric_card(
                metric2.x,
                metric2.y,
                metric2.w,
                metric2.h,
                "Runtime",
                "Balanced",
                "Power and thermals aligned",
                t.warning,
                56,
                active_metric == Some(2),
                metric_focus_open && active_metric != Some(2),
            );
        }
    }

    let primary = layout.primary;
    let secondary = layout.secondary;
    match section {
        DashboardSection::Console => {
            draw_dashboard_feed_card(
                primary.x,
                primary.y,
                primary.w,
                primary.h,
                active_primary_row,
                active_primary_card,
                sheet_open,
                accent,
            );
            draw_dashboard_console_card(
                secondary.x,
                secondary.y,
                secondary.w,
                secondary.h,
                active_secondary_row,
                active_secondary_card,
                sheet_open,
                accent,
            );
        }
        DashboardSection::Media => {
            draw_dashboard_rows_card(
                primary.x,
                primary.y,
                primary.w,
                primary.h,
                "Playback Deck",
                "4 active",
                &[
                    ("Ingress camera-01", "Streaming", t.success),
                    ("Encoder lane", "18 ms", t.accent),
                    ("Archive writer", "Buffered", t.warning),
                    ("Preview wall", "2 outputs", 0xFF_6A_92_C8),
                ],
                "Tap a stream row to open a larger playback view",
                active_primary_row,
                active_primary_card,
                sheet_open,
                accent,
            );
            draw_dashboard_log_card(
                secondary.x,
                secondary.y,
                secondary.w,
                secondary.h,
                "Media Trace",
                "Pinned",
                &[
                    ("capture: frame clock aligned", t.accent),
                    ("decoder: 4/4 channels healthy", t.text),
                    ("archive: rolling segment committed", t.text_secondary),
                    ("preview: wall sync under 1 frame", t.text_secondary),
                    ("operator: playback focus -> ingest", t.text),
                ],
                "Swipe from the top edge for the app launcher",
                active_secondary_row,
                active_secondary_card,
                sheet_open,
                accent,
            );
        }
        DashboardSection::Network => {
            draw_dashboard_rows_card(
                primary.x,
                primary.y,
                primary.w,
                primary.h,
                "Link Matrix",
                "12 peers",
                &[
                    ("uplink-01", "1.2 Gbps", t.accent),
                    ("mesh-east", "Stable", t.success),
                    ("mesh-west", "Reroute", t.warning),
                    ("telemetry bus", "Nominal", 0xFF_6A_92_C8),
                ],
                "Network rows favor link health over process-level detail",
                active_primary_row,
                active_primary_card,
                sheet_open,
                accent,
            );
            draw_dashboard_log_card(
                secondary.x,
                secondary.y,
                secondary.w,
                secondary.h,
                "Route Watch",
                "Live",
                &[
                    ("bgp: 2 prefixes moved to mesh-east", t.text),
                    ("qos: video class pinned priority 1", t.accent),
                    ("loss guard: burst shield enabled", t.success),
                    ("dns: cache warm / 98% hit", t.text_secondary),
                    ("uplink-02: standby ready", t.text_secondary),
                ],
                "Link changes propagate here before opening deeper diagnostics",
                active_secondary_row,
                active_secondary_card,
                sheet_open,
                accent,
            );
        }
        DashboardSection::Settings => {
            draw_dashboard_rows_card(
                primary.x,
                primary.y,
                primary.w,
                primary.h,
                "Device Policies",
                "3 profiles",
                &[
                    ("Display density", "Comfort", t.accent),
                    ("Gesture lock", "Enabled", t.success),
                    ("Thermal policy", "Balanced", t.warning),
                    ("Input debounce", "Low", 0xFF_6A_92_C8),
                ],
                "Settings rows surface the runtime policy state at a glance",
                active_primary_row,
                active_primary_card,
                sheet_open,
                accent,
            );
            draw_dashboard_log_card(
                secondary.x,
                secondary.y,
                secondary.w,
                secondary.h,
                "Apply Queue",
                "Ready",
                &[
                    ("display: compositor scale locked", t.text),
                    ("input: drag thresholds calibrated", t.success),
                    ("runtime: thermal ceiling unchanged", t.text_secondary),
                    ("boot: demo video autoplay disabled", t.accent),
                    ("theme: geist touch shell active", t.text_secondary),
                ],
                "Tap a policy row later to expose a full configuration sheet",
                active_secondary_row,
                active_secondary_card,
                sheet_open,
                accent,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Convenience: build and render a modern demo desktop
// ---------------------------------------------------------------------------

/// Render a demonstration desktop scene — suitable for `gui demo` CLI command.
pub fn render_demo(_screen_w: usize, _screen_h: usize) {
    let prev_display = crate::drivers::vga::active_display();
    let mouse = crate::drivers::virtio_input::mouse_state();
    for display in 0..crate::drivers::vga::display_count() {
        crate::drivers::vga::set_active_display(display);
        let status = crate::drivers::vga::status();
        let desktop = build_demo_desktop(status.mode_width, status.mode_height);
        set_scale(status.mode_height);
        vga::begin_frame();
        render_inner(
            &desktop,
            status.mode_width,
            status.mode_height,
            Some(DashboardSection::Console),
        );
        draw_demo_workspace_content(&desktop, DashboardSection::Console, None);
        draw_cursor(mouse.x, mouse.y, status.mode_width, status.mode_height);
        vga::end_frame();
    }
    crate::drivers::vga::set_active_display(prev_display);
}

// ---------------------------------------------------------------------------
// Mouse cursor
// ---------------------------------------------------------------------------

/// Modern pointer cursor (12×18 pixels).
/// 0 = transparent, 1 = outline, 2 = fill, 3 = accent edge.
const CURSOR_W: usize = 12;
const CURSOR_H: usize = 18;

#[rustfmt::skip]
static CURSOR_BITMAP: [[u8; CURSOR_W]; CURSOR_H] = [
    [1,0,0,0,0,0,0,0,0,0,0,0],
    [1,1,0,0,0,0,0,0,0,0,0,0],
    [1,2,1,0,0,0,0,0,0,0,0,0],
    [1,2,3,1,0,0,0,0,0,0,0,0],
    [1,2,2,3,1,0,0,0,0,0,0,0],
    [1,2,2,2,3,1,0,0,0,0,0,0],
    [1,2,2,2,2,3,1,0,0,0,0,0],
    [1,2,2,2,2,2,3,1,0,0,0,0],
    [1,2,2,2,2,2,2,3,1,0,0,0],
    [1,2,2,2,2,2,2,2,3,1,0,0],
    [1,2,2,2,2,2,2,2,2,3,1,0],
    [1,2,2,2,2,2,2,2,2,2,1,0],
    [1,2,2,2,2,2,1,1,1,1,1,0],
    [1,2,2,2,1,2,1,0,0,0,0,0],
    [1,2,2,1,0,1,2,1,0,0,0,0],
    [1,2,1,0,0,1,2,1,0,0,0,0],
    [1,1,0,0,0,0,1,2,1,0,0,0],
    [0,0,0,0,0,0,0,1,0,0,0,0],
];

/// Source-over blend of `src` (with alpha) onto opaque `dst`.
fn blend_px(dst: u32, src: u32) -> u32 {
    let a = (src >> 24) & 0xFF;
    if a == 0xFF {
        return src;
    }
    if a == 0 {
        return dst;
    }
    let a = u64::from(a);
    let inv = 255 - a;
    let rb = ((u64::from(src & 0x00FF_00FF) * a + u64::from(dst & 0x00FF_00FF) * inv) >> 8) as u32
        & 0x00FF_00FF;
    let g = ((u64::from(src & 0x0000_FF00) * a + u64::from(dst & 0x0000_FF00) * inv) >> 8) as u32
        & 0x0000_FF00;
    0xFF00_0000 | rb | g
}

/// Compose the cursor (shadow pass + glyph, same art as `draw_cursor`) into a
/// `bw`×`bh` tile that already holds the saved background under the cursor.
///
/// Under zero-copy direct scanout the working buffer IS the panel: drawing
/// the cursor cell-by-cell via `draw_cursor` makes every intermediate state
/// (background restored → shadow blobs → glyph) visible whenever the scanout
/// passes by — a flattened/flickering cursor while moving. Composing here and
/// blitting the finished tile in ONE write leaves no intermediate to scan.
fn compose_cursor_tile(tile: &mut [u32], bw: usize, bh: usize) {
    let s = ui_scale();
    let fill_col = 0xFF_F3_F8_FF;
    let accent_col = theme().accent;
    let mut fill = |x0: usize, y0: usize, color: u32, blend: bool| {
        for dy in 0..s {
            let y = y0 + dy;
            if y >= bh {
                break;
            }
            for dx in 0..s {
                let x = x0 + dx;
                if x >= bw {
                    break;
                }
                let idx = y * bw + x;
                tile[idx] = if blend {
                    blend_px(tile[idx], color)
                } else {
                    color
                };
            }
        }
    };
    // Shadow pass (offset by one scaled cell, alpha-blended).
    for (row, item) in CURSOR_BITMAP.iter().enumerate().take(CURSOR_H) {
        for (col, cell) in item.iter().enumerate().take(CURSOR_W) {
            if *cell == 1 {
                fill(col * s + s, row * s + s, 0x40_00_00_00, true);
            }
        }
    }
    // Main cursor.
    for (row, item) in CURSOR_BITMAP.iter().enumerate().take(CURSOR_H) {
        for (col, cell) in item.iter().enumerate().take(CURSOR_W) {
            let v = *cell;
            if v == 0 {
                continue;
            }
            let color = match v {
                1 => 0xFF_12_18_24,
                2 => fill_col,
                _ => accent_col,
            };
            fill(col * s, row * s, color, false);
        }
    }
}

// ── Hardware cursor plane (VOP2 overlay) ─────────────────────────────────────
// When active, the cursor lives on its own VOP2 overlay window: motion is one
// shadow-register write latched at vblank, the framebuffer is never touched,
// and every software cursor path (draw/save/restore/flush) short-circuits.
// Falls back to the software cursor when the plane isn't available (QEMU,
// setup failure).
use core::sync::atomic::{
    AtomicBool as WmAtomicBool, AtomicU32 as WmAtomicU32, Ordering as WmOrdering,
};
static HW_CURSOR_ACTIVE: WmAtomicBool = WmAtomicBool::new(false);
/// `vga::mode_generation` the hardware cursor plane was set up for.
#[cfg(feature = "soc-rk3588")]
static HW_CURSOR_GEN: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// Intra-surface offset the cursor art is currently painted at (edge clamp).
static HW_CURSOR_OFF: WmAtomicU32 = WmAtomicU32::new(0);

pub fn hw_cursor_active() -> bool {
    HW_CURSOR_ACTIVE.load(WmOrdering::Acquire)
}

/// Paint the cursor art (transparent background, per-pixel alpha shadow) into
/// the VOP2 cursor surface at intra-surface offset (ox, oy).
#[cfg(feature = "soc-rk3588")]
fn hw_cursor_paint(ox: usize, oy: usize) {
    let (sw, sh) = crate::drivers::vop2_rk3588::hwcursor_dims();
    let surf = crate::drivers::vop2_rk3588::hwcursor_surface();
    for px in surf.iter_mut() {
        *px = 0; // fully transparent
    }
    let s = ui_scale();
    let fill_col = 0xFF_F3_F8_FF;
    let accent_col = theme().accent;
    let mut fill = |x0: usize, y0: usize, color: u32| {
        for dy in 0..s {
            let y = y0 + dy;
            if y >= sh {
                break;
            }
            for dx in 0..s {
                let x = x0 + dx;
                if x >= sw {
                    break;
                }
                surf[y * sw + x] = color;
            }
        }
    };
    // Shadow pass: semi-transparent black — the PLANE blends it now.
    for row in 0..CURSOR_H {
        for col in 0..CURSOR_W {
            if CURSOR_BITMAP[row][col] == 1 {
                fill(ox + col * s + s, oy + row * s + s, 0x40_00_00_00);
            }
        }
    }
    // Main cursor (opaque, over the shadow where they overlap).
    for row in 0..CURSOR_H {
        for col in 0..CURSOR_W {
            let v = CURSOR_BITMAP[row][col];
            if v == 0 {
                continue;
            }
            let color = match v {
                1 => 0xFF_12_18_24,
                2 => fill_col,
                _ => accent_col,
            };
            fill(ox + col * s, oy + row * s, color);
        }
    }
    crate::drivers::vop2_rk3588::hwcursor_flush();
}

/// Try to bring up the VOP2 hardware cursor (call once on a quiescent display
/// before the render loop). Returns whether the hardware cursor is active.
/// Also used by the Python GUI FFI (python.rs cursor overlay) so `gui widgets`
/// gets the same one-register-write cursor as `gui run`.
///
/// 2026-12-17: the plane is set up for one display mode (its window is
/// clamped to the screen and its art is drawn at that mode's UI scale), so
/// after a mode change (`vga::mode_generation`) an active cursor is taken
/// down and set up again here, at the caller's - new - scale.
#[cfg(feature = "soc-rk3588")]
pub(crate) fn hw_cursor_try_enable(mx: usize, my: usize) -> bool {
    let gen = vga::mode_generation();
    if HW_CURSOR_ACTIVE.load(WmOrdering::Acquire) {
        if HW_CURSOR_GEN.load(WmOrdering::Relaxed) == gen {
            return true;
        }
        hw_cursor_disable();
    }
    if !crate::drivers::vop2_rk3588::hwcursor_setup() {
        return false;
    }
    hw_cursor_paint(0, 0);
    HW_CURSOR_OFF.store(0, WmOrdering::Relaxed);
    let _ = crate::drivers::vop2_rk3588::hwcursor_move(mx as u16, my as u16);
    HW_CURSOR_GEN.store(gen, WmOrdering::Relaxed);
    HW_CURSOR_ACTIVE.store(true, WmOrdering::Release);
    true
}

/// Move the hardware cursor; repaints the surface only when the edge-clamp
/// intra-surface offset changes (i.e. within one surface-size of the
/// right/bottom screen edges).
#[cfg(feature = "soc-rk3588")]
pub(crate) fn hw_cursor_move(mx: usize, my: usize) {
    let (ox, oy) = crate::drivers::vop2_rk3588::hwcursor_move(mx as u16, my as u16);
    let packed = ((ox as u32) << 16) | oy as u32;
    if HW_CURSOR_OFF.swap(packed, WmOrdering::Relaxed) != packed {
        hw_cursor_paint(ox as usize, oy as usize);
    }
}

/// Tear down the hardware cursor plane (idempotent) — GUI/Python session exit.
#[cfg(feature = "soc-rk3588")]
pub(crate) fn hw_cursor_disable() {
    if HW_CURSOR_ACTIVE.swap(false, WmOrdering::AcqRel) {
        crate::drivers::vop2_rk3588::hwcursor_off();
    }
}

/// Draw the mouse cursor at absolute pixel position (cx, cy).
/// Uses theme accent colour for the fill instead of plain white.
pub fn draw_cursor(cx: usize, cy: usize, screen_w: usize, screen_h: usize) {
    if hw_cursor_active() {
        // Cursor is on its own VOP2 plane — nothing to draw in the FB.
        return;
    }
    let s = ui_scale();
    let fill_col = 0xFF_F3_F8_FF;
    let accent_col = theme().accent;
    // Shadow pass (offset 1px, dark)
    for (row, item) in CURSOR_BITMAP.iter().enumerate().take(CURSOR_H) {
        for (col, cell) in item.iter().enumerate().take(CURSOR_W) {
            if *cell == 1 {
                let px = cx + col * s + s;
                let py = cy + row * s + s;
                if px + s <= screen_w && py + s <= screen_h {
                    vga::fill_rect(px, py, s, s, 0x40_00_00_00);
                }
            }
        }
    }
    // Main cursor
    for (row, item) in CURSOR_BITMAP.iter().enumerate().take(CURSOR_H) {
        for (col, cell) in item.iter().enumerate().take(CURSOR_W) {
            if let 1..=3 = *cell {
                let color = match *cell {
                    1 => 0xFF_12_18_24,
                    2 => fill_col,
                    _ => accent_col,
                };
                let px = cx + col * s;
                let py = cy + row * s;
                if px + s <= screen_w && py + s <= screen_h {
                    vga::fill_rect(px, py, s, s, color);
                }
            }
        }
    }
}

/// Render the full desktop scene including the mouse cursor at the current
/// position reported by the virtio-input driver.
#[allow(dead_code)]
pub fn render_with_cursor(desktop: &Desktop, screen_w: usize, screen_h: usize) {
    set_scale(screen_h);
    vga::begin_frame();
    render_inner(desktop, screen_w, screen_h, Some(DashboardSection::Console));
    let mouse = crate::drivers::virtio_input::mouse_state();
    draw_cursor(mouse.x, mouse.y, screen_w, screen_h);
    vga::end_frame();
}

// ---------------------------------------------------------------------------
// Interactive GUI state machine
// ---------------------------------------------------------------------------

/// Minimum window size for resize constraints.
const MIN_WIN_W: usize = 200;
const MIN_WIN_H: usize = 124;
const RESIZE_GRAB: usize = 14;
const SNAP_ZONE: usize = 28;

/// Edge or corner being resized.
#[derive(Clone, Copy, PartialEq)]
enum ResizeEdge {
    Right,
    Bottom,
    BottomRight,
    Left,
    Top,
    TopRight,
    BottomLeft,
    TopLeft,
}

/// Describes what the user is doing with the mouse.
#[derive(Clone, Copy, PartialEq)]
enum DragMode {
    None,
    /// Finger/mouse pressed on title bar; drag starts only after threshold.
    PendingTitleDrag {
        win_idx: usize,
        off_x: isize,
        off_y: isize,
        start_mx: usize,
        start_my: usize,
    },
    /// Dragging the dashboard detail sheet downward to dismiss it.
    DashboardDetailSheet {
        start_my: usize,
        start_tick: u64,
    },
    /// Dragging window by its title bar.
    TitleDrag {
        win_idx: usize,
        off_x: isize,
        off_y: isize,
    },
    /// Resizing a window by an edge or corner.
    Resize {
        win_idx: usize,
        edge: ResizeEdge,
        start_mx: usize,
        start_my: usize,
        orig: (usize, usize, usize, usize),
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoverRedrawTarget {
    None,
    Caption,
    StartMenu(u8),
    ContextMenu(u8),
}

// Cursor backing store: max cursor footprint at scale 4 is (12+1)*4 × (18+1)*4 = 52×76 → 3952.
// Round up to 4096 for safety.
const CURSOR_BACK_MAX: usize = 4096;
#[allow(dead_code)]
const CURSOR_MAX_FPS: u64 = 90;
const SCENE_MAX_FPS: u64 = 60;
const DETAIL_SHEET_REVEAL_TICKS: u8 = 4;
const DETAIL_SHEET_OUTRO_TICKS: u8 = 4;
const DETAIL_SHEET_DISMISS_DY: usize = 72;
const DETAIL_SHEET_SNAPBACK_TICKS: u8 = 4;
const DETAIL_SHEET_FLICK_MS: u64 = 180;
const DETAIL_SHEET_FLICK_DY: usize = 28;
const TOUCH_DRAG_ACTIVATION: usize = 3;
const TOUCH_SWIPE_OPEN_DY: usize = 48;
const TOUCH_LONG_PRESS_MS: u64 = 420;

/// Mutable state for the interactive desktop session.
pub struct GuiSession {
    pub desktop: Desktop,
    pub screen_w: usize,
    pub screen_h: usize,
    dashboard_section: DashboardSection,
    dashboard_detail: Option<DashboardDetailTarget>,
    dashboard_detail_closing: Option<DashboardDetailTarget>,
    dashboard_detail_reveal_ticks: u8,
    dashboard_detail_close_ticks: u8,
    dashboard_detail_drag_offset: usize,
    dashboard_detail_snapback_ticks: u8,
    dashboard_detail_snapback_origin: usize,
    drag: DragMode,
    prev_mouse_x: usize,
    prev_mouse_y: usize,
    prev_buttons: u8,
    dirty: bool,
    start_menu_open: bool,
    context_menu_open: bool,
    context_menu_x: usize,
    context_menu_y: usize,
    // ── Cursor backing store for fast cursor-only redraws ────────────
    cursor_back: [u32; CURSOR_BACK_MAX],
    cursor_back_x: usize,
    cursor_back_y: usize,
    cursor_back_w: usize,
    cursor_back_h: usize,
    cursor_back_valid: bool,
    // Last hover target so menu hover changes can be redrawn cheaply.
    prev_hover_target: HoverRedrawTarget,
    // Backing store for the menu popups: the desktop pixels underneath are
    // saved when a menu opens and restored on close/hover changes, avoiding a
    // full scene recompose for every menu-item hover.
    start_menu_back: Option<Vec<u32>>,
    start_menu_back_rect: (usize, usize, usize, usize),
    context_menu_back: Option<Vec<u32>>,
    context_menu_back_rect: (usize, usize, usize, usize),
    // Backing store for the active window's caption-button strip: hover
    // entering/leaving the buttons repaints only this strip instead of the
    // whole scene (same idea as the menu backs). Invalidated on full redraws.
    caption_back: Option<Vec<u32>>,
    caption_back_rect: (usize, usize, usize, usize),
    #[allow(dead_code)]
    last_cursor_redraw_tick: u64,
    last_scene_redraw_tick: u64,
    press_start_tick: u64,
    press_start_x: usize,
    press_start_y: usize,
    long_press_armed: bool,
    swipe_open_armed: bool,
    // Set when a key event requests leaving interactive mode (ESC / Ctrl+C
    // from a USB/virtio keyboard). `run_interactive` breaks on it — the UART
    // exit check there only sees the serial FIFO, so without this a USB
    // keyboard had no way out of the GUI.
    exit_requested: bool,
    /// `vga::mode_generation` the session is laid out for (2026-12-17).
    mode_gen: usize,
}

impl GuiSession {
    pub fn new(screen_w: usize, screen_h: usize) -> Self {
        Self {
            desktop: Desktop::new(),
            screen_w,
            screen_h,
            dashboard_section: DashboardSection::Console,
            dashboard_detail: None,
            dashboard_detail_closing: None,
            dashboard_detail_reveal_ticks: 0,
            dashboard_detail_close_ticks: 0,
            dashboard_detail_drag_offset: 0,
            dashboard_detail_snapback_ticks: 0,
            dashboard_detail_snapback_origin: 0,
            drag: DragMode::None,
            prev_mouse_x: 0,
            prev_mouse_y: 0,
            prev_buttons: 0,
            dirty: true,
            start_menu_open: false,
            context_menu_open: false,
            context_menu_x: 0,
            context_menu_y: 0,
            cursor_back: [0u32; CURSOR_BACK_MAX],
            cursor_back_x: 0,
            cursor_back_y: 0,
            cursor_back_w: 0,
            cursor_back_h: 0,
            cursor_back_valid: false,
            prev_hover_target: HoverRedrawTarget::None,
            start_menu_back: None,
            start_menu_back_rect: (0, 0, 0, 0),
            context_menu_back: None,
            context_menu_back_rect: (0, 0, 0, 0),
            caption_back: None,
            caption_back_rect: (0, 0, 0, 0),
            last_cursor_redraw_tick: 0,
            last_scene_redraw_tick: 0,
            press_start_tick: 0,
            press_start_x: 0,
            press_start_y: 0,
            long_press_armed: false,
            swipe_open_armed: false,
            exit_requested: false,
            mode_gen: vga::mode_generation(),
        }
    }

    /// The display changed mode under the session (2026-12-17, operator: "the
    /// OS should adapt to the change in resolution of the monitor" - an HDMI
    /// re-probe, `hdmi mode`, `camera follow`): take the new size, scale and
    /// pointer range, fit every window inside the new screen (a maximized
    /// one fills it again), drop the pixels saved under menus and the
    /// cursor (they belong to the old frame) and redraw everything.
    pub fn adapt_to_display(&mut self) {
        let gen = vga::mode_generation();
        if gen == self.mode_gen {
            return;
        }
        self.mode_gen = gen;
        let (w, h) = vga::mode_dims();
        if w <= 1 || h <= 1 || (w == self.screen_w && h == self.screen_h) {
            // Same size (a refresh-rate change or a re-registered buffer):
            // only the picture must be drawn again.
            self.cursor_back_valid = false;
            self.dirty = true;
            return;
        }
        self.screen_w = w;
        self.screen_h = h;
        crate::drivers::virtio_input::set_screen_size(w, h);
        set_scale(h);
        let top = sc(TASKBAR_H);
        for win in self.desktop.windows.iter_mut().flatten() {
            if win.is_maximized() {
                win.x = 0;
                win.y = top;
                win.w = w;
                win.h = h.saturating_sub(top);
                continue;
            }
            win.w = win.w.min(w);
            win.h = win.h.min(h.saturating_sub(top));
            win.x = win.x.min(w.saturating_sub(win.w));
            win.y = win.y.clamp(top, h.saturating_sub(win.h).max(top));
        }
        self.start_menu_open = false;
        self.context_menu_open = false;
        self.start_menu_back = None;
        self.start_menu_back_rect = (0, 0, 0, 0);
        self.context_menu_back = None;
        self.context_menu_back_rect = (0, 0, 0, 0);
        self.caption_back = None;
        self.caption_back_rect = (0, 0, 0, 0);
        self.cursor_back_valid = false;
        #[cfg(feature = "soc-rk3588")]
        {
            let m = crate::drivers::virtio_input::mouse_state();
            let _ = hw_cursor_try_enable(m.x.min(w - 1), m.y.min(h - 1));
        }
        self.dirty = true;
        super::console_log::status_note(&alloc::format!("gui: desktop laid out again for {w}x{h}"));
    }

    /// Keep cursor-only redraws paced to avoid flush storms on very high-rate
    /// mouse movement, which can cause visible instability on software/MMIO VGA.
    #[allow(dead_code)]
    fn should_defer_cursor_redraw(&mut self) -> bool {
        let freq = crate::arch::aarch64::counter_frequency_hz();
        if freq == 0 {
            return false;
        }
        let min_delta = core::cmp::max(1, freq / CURSOR_MAX_FPS);
        let now = crate::arch::aarch64::counter_value();
        if self.last_cursor_redraw_tick != 0
            && now.wrapping_sub(self.last_cursor_redraw_tick) < min_delta
        {
            return true;
        }
        self.last_cursor_redraw_tick = now;
        false
    }

    /// Pace full-scene redraws to reduce visible jitter and flush pressure
    /// during sustained mouse-move activity.
    fn should_defer_scene_redraw(&mut self) -> bool {
        let freq = crate::arch::aarch64::counter_frequency_hz();
        if freq == 0 {
            return false;
        }
        let min_delta = core::cmp::max(1, freq / SCENE_MAX_FPS);
        let now = crate::arch::aarch64::counter_value();
        if self.last_scene_redraw_tick != 0
            && now.wrapping_sub(self.last_scene_redraw_tick) < min_delta
        {
            return true;
        }
        self.last_scene_redraw_tick = now;
        false
    }

    /// Build the default demo desktop for the interactive session.
    pub fn setup_demo(&mut self) {
        self.desktop = build_demo_desktop(self.screen_w, self.screen_h);

        self.dashboard_section = DashboardSection::Console;
        self.dashboard_detail = None;
        self.dashboard_detail_closing = None;
        self.dashboard_detail_reveal_ticks = 0;
        self.dashboard_detail_close_ticks = 0;
        self.dashboard_detail_drag_offset = 0;
        self.dashboard_detail_snapback_ticks = 0;
        self.dashboard_detail_snapback_origin = 0;
        self.dirty = true;
    }

    fn dismiss_dashboard_detail(&mut self, animated: bool) {
        if animated {
            if let Some(detail) = self.dashboard_detail.take() {
                self.dashboard_detail_closing = Some(detail);
                self.dashboard_detail_close_ticks = DETAIL_SHEET_OUTRO_TICKS;
            }
        } else {
            self.dashboard_detail = None;
            self.dashboard_detail_closing = None;
            self.dashboard_detail_close_ticks = 0;
        }
        self.dashboard_detail_reveal_ticks = 0;
        self.dashboard_detail_drag_offset = 0;
        self.dashboard_detail_snapback_ticks = 0;
        self.dashboard_detail_snapback_origin = 0;
        self.dirty = true;
    }

    /// Mark the scene as needing a redraw.
    #[allow(dead_code)]
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// True when a redraw is pending — used by the run loop to skip WFE.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Process one frame of mouse input.  Returns `true` if the scene was
    /// re-rendered (allows caller to throttle).
    pub fn process_input(&mut self) -> bool {
        crate::drivers::virtio_input::poll_all();
        let mouse = crate::drivers::virtio_input::mouse_state();

        // ── Screensaver activity tracking ─────────────────────────────
        let has_input = mouse.has_events
            || mouse.x != self.prev_mouse_x
            || mouse.y != self.prev_mouse_y
            || mouse.buttons != self.prev_buttons;
        if has_input {
            super::screensaver::record_activity();
        }
        // Check for keyboard events as activity
        if crate::drivers::virtio_input::peek_key_event() {
            super::screensaver::record_activity();
        }

        // If screensaver is active, consume input to dismiss it and skip
        // normal processing this frame.
        if super::screensaver::is_active() {
            if has_input || crate::drivers::virtio_input::peek_key_event() {
                super::screensaver::dismiss();
                self.dirty = true;
                self.prev_mouse_x = mouse.x;
                self.prev_mouse_y = mouse.y;
                self.prev_buttons = mouse.buttons;
                self.redraw(true);
                return true;
            }
            // Draw a screensaver frame
            super::screensaver::draw_frame(self.screen_w, self.screen_h);
            return true;
        }

        let now_ticks = crate::arch::aarch64::counter_value();
        let freq = crate::arch::aarch64::counter_frequency_hz();
        let long_press_ticks = if freq > 0 {
            core::cmp::max(1, (freq * TOUCH_LONG_PRESS_MS) / 1000)
        } else {
            0
        };

        let mx = mouse.x;
        let my = mouse.y;
        let btn = mouse.buttons;
        let left_down = (btn & 1) != 0;
        let left_was_down = (self.prev_buttons & 1) != 0;
        let left_click = left_down && !left_was_down; // leading edge
        let left_release = !left_down && left_was_down; // trailing edge
        let moved = mx != self.prev_mouse_x || my != self.prev_mouse_y;

        // Track whether any user action this frame (click / drag / key) caused a
        // dirty state.  Computed by delta was fragile when dirty was already true
        // from a prior deferred frame — use an explicit flag instead.
        let mut action_dirty = false;

        // ── Handle ongoing drag ──────────────────────────────────────────
        match self.drag {
            DragMode::PendingTitleDrag {
                win_idx,
                off_x,
                off_y,
                start_mx,
                start_my,
            } => {
                if left_down {
                    let dx = mx.abs_diff(start_mx);
                    let dy = my.abs_diff(start_my);
                    if dx >= sc(TOUCH_DRAG_ACTIVATION) || dy >= sc(TOUCH_DRAG_ACTIVATION) {
                        self.drag = DragMode::TitleDrag {
                            win_idx,
                            off_x,
                            off_y,
                        };
                        action_dirty = true;
                    }
                } else {
                    self.drag = DragMode::None;
                }
            }
            DragMode::DashboardDetailSheet {
                start_my,
                start_tick,
            } => {
                if left_down {
                    self.dashboard_detail_snapback_ticks = 0;
                    self.dashboard_detail_snapback_origin = 0;
                    self.dashboard_detail_drag_offset = my.saturating_sub(start_my);
                    self.dirty = true;
                    action_dirty = true;
                } else {
                    let drag_dy = self.dashboard_detail_drag_offset;
                    let elapsed_ticks = now_ticks.wrapping_sub(start_tick);
                    let flick_dismiss = if freq > 0 {
                        let elapsed_ms = (elapsed_ticks.saturating_mul(1000)) / freq;
                        elapsed_ms <= DETAIL_SHEET_FLICK_MS && drag_dy >= sc(DETAIL_SHEET_FLICK_DY)
                    } else {
                        false
                    };
                    if drag_dy >= sc(DETAIL_SHEET_DISMISS_DY) || flick_dismiss {
                        self.dismiss_dashboard_detail(true);
                    } else if self.dashboard_detail_drag_offset > 0 {
                        self.dashboard_detail_snapback_origin = self.dashboard_detail_drag_offset;
                        self.dashboard_detail_snapback_ticks = DETAIL_SHEET_SNAPBACK_TICKS;
                    }
                    self.drag = DragMode::None;
                    self.dirty = true;
                    action_dirty = true;
                }
            }
            DragMode::TitleDrag {
                win_idx,
                off_x,
                off_y,
            } => {
                if left_down {
                    // Clamp vertically so the title bar stays on-screen:
                    // - top: at least below the taskbar
                    // - bottom: at most screen_h - TITLE_H (title bar fully visible)
                    let raw_y = my as isize + off_y;
                    let min_y = sc(TASKBAR_H) as isize;
                    let max_y = (self.screen_h as isize - sc(TITLE_H) as isize).max(min_y);
                    let new_x = (mx as isize + off_x).max(0) as usize;
                    let new_y = raw_y.clamp(min_y, max_y) as usize;
                    if let Some(ref mut win) = self.desktop.windows[win_idx] {
                        if win.x != new_x || win.y != new_y {
                            win.x = new_x;
                            win.y = new_y;
                            self.dirty = true;
                            action_dirty = true;
                        }
                    }
                } else {
                    self.handle_snap(win_idx, mx, my);
                    self.drag = DragMode::None;
                }
            }
            DragMode::Resize {
                win_idx,
                edge,
                start_mx,
                start_my,
                orig,
            } => {
                if left_down {
                    self.apply_resize(win_idx, edge, mx, my, start_mx, start_my, orig);
                    action_dirty = true;
                } else {
                    self.drag = DragMode::None;
                }
            }
            DragMode::None => {}
        }

        // ── New click ────────────────────────────────────────────────────
        if left_click && self.drag == DragMode::None {
            action_dirty = true; // any click is a user action — never throttle it
                                 // Check status bar (menu button at right, or NexusAI OS label area)
            let bar_h = sc(TASKBAR_H);
            let dashboard_mode = desktop_has_dashboard_mode(&self.desktop);
            self.press_start_tick = now_ticks;
            self.press_start_x = mx;
            self.press_start_y = my;
            self.long_press_armed = my >= bar_h;
            self.swipe_open_armed = my < bar_h;
            let menu_hit_w = sc(56);
            if my < bar_h && mx >= self.screen_w.saturating_sub(menu_hit_w) {
                // Hamburger menu button — toggle app launcher
                self.start_menu_open = !self.start_menu_open;
                self.dirty = true;
                self.long_press_armed = false;
                self.swipe_open_armed = false;
            } else {
                // Close menus on any other click
                if self.start_menu_open {
                    self.start_menu_open = false;
                    self.dirty = true;
                }
                if self.context_menu_open {
                    // Hit-test context menu items before closing
                    let ctx_items = 5usize;
                    let ctx_item_h = sc(TOUCH_MENU_ITEM_H);
                    let ctx_pad = sc(6);
                    let ctx_menu_w = sc(180);
                    let ctx_menu_h = ctx_items * ctx_item_h + ctx_pad * 2;
                    let ctx_menu_x = self
                        .context_menu_x
                        .min(self.screen_w.saturating_sub(ctx_menu_w));
                    let ctx_menu_y = self
                        .context_menu_y
                        .min(self.screen_h.saturating_sub(ctx_menu_h));
                    if mx >= ctx_menu_x + sc(4)
                        && mx < ctx_menu_x + ctx_menu_w - sc(4)
                        && my >= ctx_menu_y + ctx_pad
                        && my < ctx_menu_y + ctx_pad + ctx_items * ctx_item_h
                    {
                        let clicked_idx = (my - ctx_menu_y - ctx_pad) / ctx_item_h;
                        if clicked_idx == 3 {
                            // "Theme" item — cycle theme
                            cycle_theme();
                        }
                    }
                    self.context_menu_open = false;
                    self.dirty = true;
                }

                // Check taskbar task buttons
                let mut handled = false;
                if my < bar_h && !dashboard_mode {
                    let btn_h = sc(TOUCH_TASK_BTN_H);
                    let tbtn_y = (bar_h - btn_h) / 2;
                    let btn_w = sc(TOUCH_TASK_BTN_W);
                    let mut bx = self.screen_w / 3;
                    for i in 0..self.desktop.win_count {
                        let (vis, mini, act) = match self.desktop.windows[i] {
                            Some(ref w) => (w.visible, w.minimized, w.active),
                            None => continue,
                        };
                        if !vis {
                            continue;
                        }
                        if mx >= bx && mx < bx + btn_w && my >= tbtn_y && my < tbtn_y + btn_h {
                            if mini {
                                if let Some(ref mut w) = self.desktop.windows[i] {
                                    w.minimized = false;
                                }
                                self.activate_window(i);
                            } else if act {
                                if let Some(ref mut w) = self.desktop.windows[i] {
                                    w.minimized = true;
                                    w.active = false;
                                }
                            } else {
                                self.activate_window(i);
                            }
                            self.dirty = true;
                            handled = true;
                            self.long_press_armed = false;
                            self.swipe_open_armed = false;
                            break;
                        }
                        bx += btn_w + sc(4);
                    }
                }

                // Check dashboard launcher icons
                if dashboard_mode {
                    if self.dashboard_detail.is_some() {
                        let detail_rect = compute_dashboard_detail_sheet_rect(
                            &self.desktop,
                            self.dashboard_detail_reveal_ticks,
                            self.dashboard_detail_close_ticks,
                            self.dashboard_detail_drag_offset,
                        );
                        let inside_sheet = detail_rect.is_some_and(|rect| rect.contains(mx, my));
                        if inside_sheet {
                            if dashboard_detail_sheet_header_contains(
                                &self.desktop,
                                self.dashboard_detail_reveal_ticks,
                                self.dashboard_detail_close_ticks,
                                self.dashboard_detail_drag_offset,
                                mx,
                                my,
                            ) {
                                self.dashboard_detail_snapback_ticks = 0;
                                self.dashboard_detail_snapback_origin = 0;
                                self.drag = DragMode::DashboardDetailSheet {
                                    start_my: my.saturating_sub(self.dashboard_detail_drag_offset),
                                    start_tick: now_ticks,
                                };
                            }
                            handled = true;
                            self.long_press_armed = false;
                            self.swipe_open_armed = false;
                        } else {
                            self.dismiss_dashboard_detail(true);
                            handled = true;
                            self.long_press_armed = false;
                            self.swipe_open_armed = false;
                        }
                    } else if self.dashboard_detail_closing.is_some() {
                        handled = true;
                        self.long_press_armed = false;
                        self.swipe_open_armed = false;
                    }

                    if !handled {
                        for slot in &self.desktop.icons {
                            let Some(icon) = slot else {
                                continue;
                            };
                            let icon_x0 = icon.x.saturating_sub(sc(2));
                            let icon_y0 = icon.y.saturating_sub(sc(2));
                            let icon_w = sc(ICON_W) + sc(4);
                            let icon_h = sc(ICON_H) + sc(ICON_LABEL_H) + sc(8);
                            if mx >= icon_x0
                                && mx < icon_x0 + icon_w
                                && my >= icon_y0
                                && my < icon_y0 + icon_h
                            {
                                if let Some(section) = dashboard_section_for_icon(icon) {
                                    self.dashboard_section = section;
                                    self.dismiss_dashboard_detail(false);
                                    handled = true;
                                    self.long_press_armed = false;
                                    self.swipe_open_armed = false;
                                    break;
                                }
                            }
                        }
                    }

                    if !handled {
                        if let Some(target) = dashboard_hit_target(&self.desktop, mx, my) {
                            self.dashboard_detail = Some(target);
                            self.dashboard_detail_closing = None;
                            self.dashboard_detail_reveal_ticks = DETAIL_SHEET_REVEAL_TICKS;
                            self.dashboard_detail_close_ticks = 0;
                            self.dashboard_detail_drag_offset = 0;
                            self.dashboard_detail_snapback_ticks = 0;
                            self.dashboard_detail_snapback_origin = 0;
                            self.start_menu_open = false;
                            self.context_menu_open = false;
                            self.dirty = true;
                            handled = true;
                            self.long_press_armed = false;
                            self.swipe_open_armed = false;
                        }
                    }
                }

                // Check windows in reverse (top-most first)
                for idx in (0..self.desktop.win_count).rev() {
                    if handled {
                        break;
                    }
                    let (wx, wy, ww, wh, wvis, wmini, is_dashboard) =
                        match self.desktop.windows[idx] {
                            Some(ref win) => (
                                win.x,
                                win.y,
                                win.w,
                                win.h,
                                win.visible,
                                win.minimized,
                                is_dashboard_window(win),
                            ),
                            None => continue,
                        };
                    if !wvis || wmini {
                        continue;
                    }
                    if mx >= wx && mx < wx + ww && my >= wy && my < wy + wh {
                        if is_dashboard {
                            self.activate_window(idx);
                            self.dirty = true;
                            handled = true;
                            self.long_press_armed = false;
                            self.swipe_open_armed = false;
                            break;
                        }
                        // Hit this window — check sub-regions
                        let tb_x = wx + sc(BORDER);
                        let tb_y = wy + sc(BORDER);
                        let tb_w = ww.saturating_sub(sc(BORDER) * 2);

                        // Close button
                        let close_x = tb_x + tb_w.saturating_sub(sc(BTN_W) + sc(4));
                        let btn_y = tb_y + (sc(TITLE_H).saturating_sub(sc(BTN_H))) / 2;
                        let hit_pad = sc(TOUCH_HIT_PAD);
                        if mx >= close_x.saturating_sub(hit_pad)
                            && mx < close_x + sc(BTN_W) + hit_pad
                            && my >= btn_y.saturating_sub(hit_pad)
                            && my < btn_y + sc(BTN_H) + hit_pad
                        {
                            // Close (hide) the window
                            if let Some(ref mut w) = self.desktop.windows[idx] {
                                w.visible = false;
                            }
                            self.dirty = true;
                            handled = true;
                            self.long_press_armed = false;
                            self.swipe_open_armed = false;
                            break;
                        }

                        // Maximize button
                        let max_x = close_x.saturating_sub(sc(BTN_W) + sc(4));
                        if mx >= max_x.saturating_sub(hit_pad)
                            && mx < max_x + sc(BTN_W) + hit_pad
                            && my >= btn_y.saturating_sub(hit_pad)
                            && my < btn_y + sc(BTN_H) + hit_pad
                        {
                            self.activate_window(idx);
                            let (sw, sh) = (self.screen_w, self.screen_h);
                            if let Some(ref mut w) =
                                self.desktop.windows[self.desktop.win_count - 1]
                            {
                                w.toggle_maximize(sw, sh);
                            }
                            self.dirty = true;
                            handled = true;
                            self.long_press_armed = false;
                            self.swipe_open_armed = false;
                            break;
                        }

                        // Minimize button
                        let min_x = max_x.saturating_sub(sc(BTN_W) + sc(4));
                        if mx >= min_x.saturating_sub(hit_pad)
                            && mx < min_x + sc(BTN_W) + hit_pad
                            && my >= btn_y.saturating_sub(hit_pad)
                            && my < btn_y + sc(BTN_H) + hit_pad
                        {
                            if let Some(ref mut w) = self.desktop.windows[idx] {
                                w.minimized = true;
                                w.active = false;
                            }
                            self.dirty = true;
                            handled = true;
                            break;
                        }

                        // Title bar — start drag (extend grab zone to include top border)
                        if my >= wy && my < tb_y + sc(TITLE_H) {
                            self.activate_window(idx);
                            self.drag = DragMode::PendingTitleDrag {
                                win_idx: self.desktop.win_count - 1,
                                off_x: wx as isize - mx as isize,
                                off_y: wy as isize - my as isize,
                                start_mx: mx,
                                start_my: my,
                            };
                            self.dirty = true;
                            handled = true;
                            self.long_press_armed = false;
                            self.swipe_open_armed = false;
                            break;
                        }

                        // Check resize edges
                        if let Some(edge) = Self::detect_edge(mx, my, wx, wy, ww, wh) {
                            self.activate_window(idx);
                            self.drag = DragMode::Resize {
                                win_idx: self.desktop.win_count - 1,
                                edge,
                                start_mx: mx,
                                start_my: my,
                                orig: (wx, wy, ww, wh),
                            };
                            self.dirty = true;
                            handled = true;
                            self.long_press_armed = false;
                            self.swipe_open_armed = false;
                            break;
                        }

                        // Click inside window body — just activate
                        self.activate_window(idx);
                        self.dirty = true;
                        handled = true;
                        self.long_press_armed = false;
                        self.swipe_open_armed = false;
                        break;
                    }
                }

                // Click on desktop background — deactivate all
                if !handled {
                    for i in 0..self.desktop.win_count {
                        if let Some(ref mut w) = self.desktop.windows[i] {
                            if w.active {
                                w.active = false;
                                self.dirty = true;
                            }
                        }
                    }
                }
            }
        }

        // ── Touch gestures: swipe-down launcher + long-press context menu ──
        if left_down {
            if self.swipe_open_armed {
                let dy = my.saturating_sub(self.press_start_y);
                let dx = mx.abs_diff(self.press_start_x);
                if dy >= sc(TOUCH_SWIPE_OPEN_DY) && dy > dx.saturating_mul(2) {
                    self.start_menu_open = true;
                    self.context_menu_open = false;
                    self.dirty = true;
                    action_dirty = true;
                    self.swipe_open_armed = false;
                    self.long_press_armed = false;
                }
            }

            if self.long_press_armed {
                let drift = mx.abs_diff(self.press_start_x) + my.abs_diff(self.press_start_y);
                if drift > sc(TOUCH_HIT_PAD + 2) {
                    self.long_press_armed = false;
                } else if long_press_ticks > 0
                    && now_ticks.wrapping_sub(self.press_start_tick) >= long_press_ticks
                {
                    self.context_menu_open = true;
                    self.context_menu_x = self.press_start_x;
                    self.context_menu_y = self.press_start_y;
                    self.start_menu_open = false;
                    self.dirty = true;
                    action_dirty = true;
                    self.long_press_armed = false;
                    self.swipe_open_armed = false;
                }
            }
        }

        if left_release {
            self.long_press_armed = false;
            self.swipe_open_armed = false;
        }

        // ── Right-click for context menu ─────────────────────────────────
        let right_click = (btn & 2) != 0 && (self.prev_buttons & 2) == 0;
        if right_click {
            let on_window = (0..self.desktop.win_count).any(|i| match self.desktop.windows[i] {
                Some(ref w) => {
                    w.visible
                        && !w.minimized
                        && mx >= w.x
                        && mx < w.x + w.w
                        && my >= w.y
                        && my < w.y + w.h
                }
                None => false,
            });
            let tb_h = sc(TASKBAR_H);
            if !on_window && my >= tb_h {
                self.context_menu_open = true;
                self.context_menu_x = mx;
                self.context_menu_y = my;
                self.dirty = true;
                action_dirty = true;
            }
        }

        // ── Keyboard shortcuts ───────────────────────────────────────────
        // Non-shortcut key events are collected and re-queued so that
        // cli::poll() (called by run_interactive after process_input) can
        // receive regular typing instead of having it silently dropped here.
        let mut passthrough = [crate::drivers::virtio_input::KeyEvent {
            code: 0,
            pressed: false,
        }; 32];
        let mut passthrough_count = 0usize;

        while let Some(key_ev) = crate::drivers::virtio_input::pop_key_event() {
            if key_ev.pressed {
                action_dirty = true; // key press is a user action
                let alt_held = crate::drivers::virtio_input::is_key_down(56)
                    || crate::drivers::virtio_input::is_key_down(100);
                let ctrl_held = crate::drivers::virtio_input::is_key_down(29)
                    || crate::drivers::virtio_input::is_key_down(97);
                let handled = match key_ev.code {
                    1 => {
                        // ESC: request leaving interactive mode. USB/virtio
                        // keyboards never reach the UART-only exit check in
                        // run_interactive, so the GUI must consume ESC here.
                        self.exit_requested = true;
                        true
                    }
                    46 if ctrl_held => {
                        // Ctrl+C: same exit path the serial console gets.
                        self.exit_requested = true;
                        true
                    }
                    62 if alt_held => {
                        // Alt+F4: close active window
                        for i in (0..self.desktop.win_count).rev() {
                            if let Some(ref mut w) = self.desktop.windows[i] {
                                if w.active && w.visible && !w.minimized && !is_dashboard_window(w)
                                {
                                    w.visible = false;
                                    self.dirty = true;
                                    break;
                                }
                            }
                        }
                        true
                    }
                    15 if alt_held => {
                        // Alt+Tab: cycle windows
                        self.cycle_next_window();
                        self.dirty = true;
                        true
                    }
                    20 if alt_held => {
                        // Alt+T: cycle theme
                        cycle_theme();
                        self.dirty = true;
                        true
                    }
                    _ => false,
                };
                if !handled && passthrough_count < passthrough.len() {
                    passthrough[passthrough_count] = key_ev;
                    passthrough_count += 1;
                }
            }
            // Key-up events are dropped: cli::poll() skips them anyway.
        }

        // Re-queue unhandled key presses so cli::poll() can process them.
        for item in passthrough.iter().take(passthrough_count) {
            crate::drivers::virtio_input::requeue_key_event(*item);
        }

        // Mark dirty on any mouse move so the cursor follows.
        // action_dirty is set explicitly at each action event site above.
        let scene_dirty = self.dirty;
        let prev_hover = self.prev_hover_target;
        let curr_hover = self.hover_redraw_target(mx, my);
        self.prev_hover_target = curr_hover;
        if moved && !scene_dirty {
            if prev_hover != curr_hover {
                // Hover crossed a UI boundary. If a menu is open, the only
                // visible change is the menu-item highlight, so redraw just the
                // menu rectangle instead of the whole scene.
                let dragging = !matches!(self.drag, DragMode::None);
                if (self.start_menu_open || self.context_menu_open) && !action_dirty && !dragging {
                    self.prev_mouse_x = mx;
                    self.prev_mouse_y = my;
                    self.prev_buttons = btn;
                    self.redraw_menu_hover_only();
                    return true;
                }
                // Caption-button hover (enter/leave): only the active window's
                // three caption buttons change — repaint just that strip.
                // Hardware-cursor sessions only (see redraw_caption_hover_only).
                #[cfg(feature = "soc-rk3588")]
                if !action_dirty
                    && !dragging
                    && hw_cursor_active()
                    && matches!(
                        curr_hover,
                        HoverRedrawTarget::Caption | HoverRedrawTarget::None
                    )
                    && matches!(
                        prev_hover,
                        HoverRedrawTarget::Caption | HoverRedrawTarget::None
                    )
                {
                    let entering = matches!(curr_hover, HoverRedrawTarget::Caption);
                    if self.redraw_caption_hover_only(entering) {
                        hw_cursor_move(mx, my);
                        self.prev_mouse_x = mx;
                        self.prev_mouse_y = my;
                        self.prev_buttons = btn;
                        return true;
                    }
                }
                self.dirty = true;
                // fall through to full redraw below
            } else if crate::drivers::vga::display_count() > 1 {
                self.dirty = true;
            } else {
                // Only the cursor moved — use fast cursor-only redraw.
                // The cursor-only path flushes only 2 small rects, so no
                // throttle is needed here; removing it eliminates the
                // defer → wait_for_event → freeze stutter pattern.
                self.prev_mouse_x = mx;
                self.prev_mouse_y = my;
                self.prev_buttons = btn;
                self.redraw_cursor_only(mx, my);
                return true;
            }
        }

        if moved {
            self.dirty = true;
        }

        self.prev_mouse_x = mx;
        self.prev_mouse_y = my;
        self.prev_buttons = btn;

        // ── Redraw if dirty ──────────────────────────────────────────────
        if self.dirty {
            // Throttle only pure motion-driven redraws. Action-driven redraws
            // (focus change, click, keyboard) always fire immediately so the
            // window reaction feels instant.  Active drags also bypass the
            // throttle so window movement stays smooth.
            let dragging = !matches!(self.drag, DragMode::None);
            if moved && !action_dirty && !dragging && self.should_defer_scene_redraw() {
                return false;
            }
            self.dirty = false;
            // Detail-sheet animation frame with no input this poll: repaint
            // and flush only the dashboard client area instead of the full
            // scene (the dominant cost of the sheet slide feeling sluggish).
            if !moved && !action_dirty && self.redraw_detail_sheet_only() {
                return true;
            }
            self.redraw(action_dirty);
            return true;
        }
        false
    }

    fn hover_redraw_target(&self, mx: usize, my: usize) -> HoverRedrawTarget {
        if let Some(item_idx) = self.start_menu_hover_item(mx, my) {
            return HoverRedrawTarget::StartMenu(item_idx);
        }
        if let Some(item_idx) = self.context_menu_hover_item(mx, my) {
            return HoverRedrawTarget::ContextMenu(item_idx);
        }
        if self.over_caption_zone(mx, my) {
            return HoverRedrawTarget::Caption;
        }
        HoverRedrawTarget::None
    }

    fn start_menu_hover_item(&self, mx: usize, my: usize) -> Option<u8> {
        if !self.start_menu_open {
            return None;
        }

        let bar_h = sc(TASKBAR_H);
        let menu_w = sc(210);
        let item_h = sc(TOUCH_MENU_ITEM_H + 2);
        let pad = sc(8);
        let header_h = sc(28);
        let menu_x = self.screen_w.saturating_sub(menu_w + sc(4));
        let menu_y = bar_h + sc(2);

        if mx < menu_x + sc(4) || mx >= menu_x + menu_w - sc(4) {
            return None;
        }

        for idx in 0..5usize {
            let item_y = menu_y + header_h + pad + idx * item_h;
            if my >= item_y && my < item_y + item_h {
                return Some(idx as u8);
            }
        }

        None
    }

    fn context_menu_hover_item(&self, mx: usize, my: usize) -> Option<u8> {
        if !self.context_menu_open {
            return None;
        }

        let item_h = sc(TOUCH_MENU_ITEM_H);
        let pad = sc(6);
        let menu_w = sc(200);
        let menu_h = 5usize * item_h + pad * 2;
        let menu_x = self
            .context_menu_x
            .min(self.screen_w.saturating_sub(menu_w));
        let menu_y = self
            .context_menu_y
            .min(self.screen_h.saturating_sub(menu_h));

        if mx < menu_x + sc(4) || mx >= menu_x + menu_w - sc(4) {
            return None;
        }

        for idx in 0..5usize {
            let item_y = menu_y + pad + idx * item_h;
            if my >= item_y && my < item_y + item_h {
                return Some(idx as u8);
            }
        }

        None
    }

    /// Returns true if (mx, my) is over any caption button of any visible window.
    /// Used to detect hover-zone entry/exit and promote cursor-only to full redraw.
    fn over_caption_zone(&self, mx: usize, my: usize) -> bool {
        let bw = sc(BTN_W);
        let bh = sc(BTN_H);
        let hit_pad = sc(TOUCH_HIT_PAD / 2);
        for i in 0..self.desktop.win_count {
            if let Some(ref w) = self.desktop.windows[i] {
                if !w.visible || w.minimized || is_dashboard_window(w) {
                    continue;
                }
                let tb_x = w.x + sc(BORDER);
                let tb_y = w.y + sc(BORDER);
                let tb_w = w.w.saturating_sub(sc(BORDER) * 2);
                let btn_y = tb_y + (sc(TITLE_H).saturating_sub(bh)) / 2;
                let close_x = tb_x + tb_w.saturating_sub(bw + sc(4));
                // Three buttons span [close_x - 2*(bw+4) .. close_x + bw]
                let zone_start = close_x.saturating_sub(2 * (bw + sc(4)) + hit_pad);
                let zone_end = close_x + bw + hit_pad;
                if mx >= zone_start
                    && mx < zone_end
                    && my >= btn_y.saturating_sub(hit_pad)
                    && my < btn_y + bh + hit_pad
                {
                    return true;
                }
            }
        }
        false
    }

    /// Set window `idx` as active and deactivate all others; also move it
    /// to the end of the array so it paints last (on top).
    fn activate_window(&mut self, idx: usize) {
        if idx >= self.desktop.win_count {
            return;
        }
        // Deactivate all
        for i in 0..self.desktop.win_count {
            if let Some(ref mut w) = self.desktop.windows[i] {
                w.active = false;
            }
        }
        // Move this window to the end (topmost)
        if idx < self.desktop.win_count - 1 {
            let win = self.desktop.windows[idx].take();
            for i in idx..self.desktop.win_count - 1 {
                self.desktop.windows[i] = self.desktop.windows[i + 1].take();
            }
            self.desktop.windows[self.desktop.win_count - 1] = win;
        }
        // Activate the top window and start its focus animation
        if let Some(ref mut w) = self.desktop.windows[self.desktop.win_count - 1] {
            w.active = true;
            w.activation_ticks = 5; // 5-frame ease-in for glow + title bar
        }
    }

    /// Detect which resize edge (if any) the mouse is near.
    fn detect_edge(
        mx: usize,
        my: usize,
        wx: usize,
        wy: usize,
        ww: usize,
        wh: usize,
    ) -> Option<ResizeEdge> {
        let rb = sc(RESIZE_GRAB);
        let near_l = mx >= wx && mx < wx + rb;
        let near_r = mx >= wx + ww.saturating_sub(rb) && mx < wx + ww;
        let near_t = my >= wy && my < wy + rb;
        let near_b = my >= wy + wh.saturating_sub(rb) && my < wy + wh;
        if near_b && near_r {
            Some(ResizeEdge::BottomRight)
        } else if near_b && near_l {
            Some(ResizeEdge::BottomLeft)
        } else if near_t && near_r {
            Some(ResizeEdge::TopRight)
        } else if near_t && near_l {
            Some(ResizeEdge::TopLeft)
        } else if near_r {
            Some(ResizeEdge::Right)
        } else if near_b {
            Some(ResizeEdge::Bottom)
        } else if near_l {
            Some(ResizeEdge::Left)
        } else if near_t {
            Some(ResizeEdge::Top)
        } else {
            None
        }
    }

    /// Apply a resize drag delta to the window.
    fn apply_resize(
        &mut self,
        win_idx: usize,
        edge: ResizeEdge,
        mx: usize,
        my: usize,
        start_mx: usize,
        start_my: usize,
        orig: (usize, usize, usize, usize),
    ) {
        let (ox, oy, ow, oh) = orig;
        let dx = mx as isize - start_mx as isize;
        let dy = my as isize - start_my as isize;
        let mw = sc(MIN_WIN_W) as isize;
        let mh = sc(MIN_WIN_H) as isize;
        if let Some(ref mut win) = self.desktop.windows[win_idx] {
            let (mut nx, mut ny, mut nw, mut nh) =
                (ox as isize, oy as isize, ow as isize, oh as isize);
            match edge {
                ResizeEdge::Right => {
                    nw += dx;
                }
                ResizeEdge::Bottom => {
                    nh += dy;
                }
                ResizeEdge::BottomRight => {
                    nw += dx;
                    nh += dy;
                }
                ResizeEdge::Left => {
                    nx += dx;
                    nw -= dx;
                }
                ResizeEdge::Top => {
                    ny += dy;
                    nh -= dy;
                }
                ResizeEdge::TopRight => {
                    ny += dy;
                    nh -= dy;
                    nw += dx;
                }
                ResizeEdge::BottomLeft => {
                    nx += dx;
                    nw -= dx;
                    nh += dy;
                }
                ResizeEdge::TopLeft => {
                    nx += dx;
                    nw -= dx;
                    ny += dy;
                    nh -= dy;
                }
            }
            if nw >= mw && nh >= mh {
                win.x = nx.max(0) as usize;
                win.y = ny.max(0) as usize;
                win.w = nw as usize;
                win.h = nh as usize;
                self.dirty = true;
            }
        }
    }

    /// Snap window to screen edge if cursor ended near one.
    fn handle_snap(&mut self, win_idx: usize, mx: usize, my: usize) {
        let snap = sc(SNAP_ZONE);
        let bar_h = sc(TASKBAR_H);
        if let Some(ref mut win) = self.desktop.windows[win_idx] {
            if win.is_maximized() {
                return;
            }
            let usable_h = self.screen_h.saturating_sub(bar_h);
            if mx <= snap {
                win.saved_geom = Some((win.x, win.y, win.w, win.h));
                win.x = 0;
                win.y = bar_h;
                win.w = self.screen_w / 2;
                win.h = usable_h;
            } else if mx >= self.screen_w.saturating_sub(snap) {
                win.saved_geom = Some((win.x, win.y, win.w, win.h));
                win.x = self.screen_w / 2;
                win.y = bar_h;
                win.w = self.screen_w / 2;
                win.h = usable_h;
            } else if my <= snap && !win.is_maximized() {
                let (sw, sh) = (self.screen_w, self.screen_h);
                win.toggle_maximize(sw, sh);
            }
            self.dirty = true;
        }
    }

    /// Cycle focus to the next visible, non-minimized window.
    fn cycle_next_window(&mut self) {
        if self.desktop.win_count == 0 {
            return;
        }
        for i in 0..self.desktop.win_count {
            if let Some(ref w) = self.desktop.windows[i] {
                if w.visible && !w.minimized && !w.active {
                    self.activate_window(i);
                    if let Some(ref mut w2) = self.desktop.windows[self.desktop.win_count - 1] {
                        w2.minimized = false;
                    }
                    return;
                }
            }
        }
    }

    /// Draw right-click context menu.
    fn draw_context_menu(&self) {
        let items: [&str; 5] = ["Refresh", "Display", "New Panel", "Theme", "About"];
        let icons: [&str; 5] = ["@", "#", "+", "*", "?"];
        let item_h = sc(TOUCH_MENU_ITEM_H);
        let pad = sc(6);
        let menu_w = sc(200);
        let menu_h = items.len() * item_h + pad * 2;
        let menu_x = self
            .context_menu_x
            .min(self.screen_w.saturating_sub(menu_w));
        let menu_y = self
            .context_menu_y
            .min(self.screen_h.saturating_sub(menu_h));
        let t = theme();

        vga::draw_shadow(
            menu_x,
            menu_y,
            menu_w,
            menu_h,
            sc(SHADOW_SIZE) + sc(2),
            sc(SHADOW_SIZE) + sc(2),
        );
        vga::fill_rounded_rect(menu_x, menu_y, menu_w, menu_h, sc(8), t.window_bg);
        draw_flat_border(menu_x, menu_y, menu_w, menu_h, t.border);
        // Top accent line
        vga::fill_rect(menu_x + sc(8), menu_y, menu_w - sc(16), sc(2), t.accent);

        let mouse = crate::drivers::virtio_input::mouse_state();
        for (i, item) in items.iter().enumerate() {
            let iy = menu_y + pad + i * item_h;
            let icon_x = menu_x + sc(8);
            let text_x = menu_x + sc(28);
            let text_y = iy + (item_h - wm_ch_h()) / 2;
            let hovered = mouse.x >= menu_x + sc(4)
                && mouse.x < menu_x + menu_w - sc(4)
                && mouse.y >= iy
                && mouse.y < iy + item_h;
            if hovered {
                vga::fill_rounded_rect(menu_x + sc(4), iy, menu_w - sc(8), item_h, sc(4), t.accent);
                // Icon circle
                vga::fill_rounded_rect(
                    icon_x,
                    text_y - sc(1),
                    sc(16),
                    wm_ch_h() + sc(2),
                    sc(8),
                    0xFF_FF_FF_FF,
                );
                wm_draw_str(icon_x + sc(4), text_y, icons[i], t.accent);
                wm_draw_str(text_x, text_y, item, 0xFF_FF_FF_FF);
            } else {
                // Icon circle (muted)
                vga::fill_rounded_rect(
                    icon_x,
                    text_y - sc(1),
                    sc(16),
                    wm_ch_h() + sc(2),
                    sc(8),
                    t.dock_item,
                );
                wm_draw_str(icon_x + sc(4), text_y, icons[i], t.accent);
                wm_draw_str(text_x, text_y, item, t.text);
            }
            // Separator after "New Panel" (index 2)
            if i == 2 {
                hline(
                    menu_x + sc(28),
                    iy + item_h - 1,
                    menu_w - sc(36),
                    t.separator,
                );
            }
        }
    }

    /// Pixel rectangle of the start menu popup (matches `draw_start_menu`).
    fn start_menu_rect(&self) -> (usize, usize, usize, usize) {
        let bar_h = sc(TASKBAR_H);
        let menu_w = sc(210);
        let items: [&str; 5] = ["Terminal", "File Manager", "Settings", "Network", "Reboot"];
        let item_h = sc(TOUCH_MENU_ITEM_H + 2);
        let pad = sc(8);
        let header_h = sc(28);
        let menu_h = items.len() * item_h + pad * 2 + header_h;
        let menu_x = self.screen_w.saturating_sub(menu_w + sc(4));
        let menu_y = bar_h + sc(2);
        (menu_x, menu_y, menu_w, menu_h)
    }

    /// Pixel rectangle of the context menu popup (matches `draw_context_menu`).
    fn context_menu_rect(&self) -> (usize, usize, usize, usize) {
        let items: [&str; 5] = ["Refresh", "Display", "New Panel", "Theme", "About"];
        let item_h = sc(TOUCH_MENU_ITEM_H);
        let pad = sc(6);
        let menu_w = sc(200);
        let menu_h = items.len() * item_h + pad * 2;
        let menu_x = self
            .context_menu_x
            .min(self.screen_w.saturating_sub(menu_w));
        let menu_y = self
            .context_menu_y
            .min(self.screen_h.saturating_sub(menu_h));
        (menu_x, menu_y, menu_w, menu_h)
    }

    /// Allocate a zeroed pixel buffer for a menu backing store.
    fn alloc_menu_back(w: usize, h: usize) -> Option<Vec<u32>> {
        let count = w.checked_mul(h)?;
        let bytes = count.checked_mul(core::mem::size_of::<u32>())?;
        let layout = core::alloc::Layout::from_size_align(bytes, 4).ok()?;
        // Safety: layout built from checked count*4 above; null checked right after.
        let ptr = unsafe { alloc::alloc::alloc_zeroed(layout) };
        if ptr.is_null() {
            return None;
        }
        // 2026-10-29 (IEC 62304 §5.5.2): len == capacity is deliberate — an
        // exact-size backing store; growth would reallocate (and leak the
        // hand-built allocation) rather than silently extend.
        // Safety: ptr came from alloc_zeroed above (non-null checked),
        // count*w*h*4 bytes initialised to zero.
        #[allow(clippy::same_length_and_capacity)]
        Some(unsafe { Vec::from_raw_parts(ptr.cast::<u32>(), count, count) })
    }

    /// Save the desktop pixels under the start menu so it can be erased/restored
    /// without a full scene recompose.
    fn save_start_menu_back(&mut self) {
        let (x, y, w, h) = self.start_menu_rect();
        if w == 0 || h == 0 {
            return;
        }
        if let Some(ref mut buf) = self.start_menu_back {
            if buf.len() >= w * h {
                vga::save_rect(x, y, w, h, buf);
                self.start_menu_back_rect = (x, y, w, h);
                return;
            }
        }
        if let Some(mut buf) = Self::alloc_menu_back(w, h) {
            vga::save_rect(x, y, w, h, &mut buf);
            self.start_menu_back_rect = (x, y, w, h);
            self.start_menu_back = Some(buf);
        }
    }

    fn restore_start_menu_back(&mut self) {
        if let Some(ref buf) = self.start_menu_back {
            let (x, y, w, h) = self.start_menu_back_rect;
            if w > 0 && h > 0 && buf.len() >= w * h {
                vga::restore_rect(x, y, w, h, buf);
            }
        }
        self.start_menu_back = None;
        self.start_menu_back_rect = (0, 0, 0, 0);
    }

    fn save_context_menu_back(&mut self) {
        let (x, y, w, h) = self.context_menu_rect();
        if w == 0 || h == 0 {
            return;
        }
        if let Some(ref mut buf) = self.context_menu_back {
            if buf.len() >= w * h {
                vga::save_rect(x, y, w, h, buf);
                self.context_menu_back_rect = (x, y, w, h);
                return;
            }
        }
        if let Some(mut buf) = Self::alloc_menu_back(w, h) {
            vga::save_rect(x, y, w, h, &mut buf);
            self.context_menu_back_rect = (x, y, w, h);
            self.context_menu_back = Some(buf);
        }
    }

    fn restore_context_menu_back(&mut self) {
        if let Some(ref buf) = self.context_menu_back {
            let (x, y, w, h) = self.context_menu_back_rect;
            if w > 0 && h > 0 && buf.len() >= w * h {
                vga::restore_rect(x, y, w, h, buf);
            }
        }
        self.context_menu_back = None;
        self.context_menu_back_rect = (0, 0, 0, 0);
    }

    /// Fast menu-hover redraw: restore the saved desktop background, redraw the
    /// menu with its new highlight, and flush only the menu rectangle.
    /// Keeps the backing store allocated so subsequent hovers are allocation-free.
    /// Caption-button strip of the ACTIVE window (the only window whose
    /// buttons are visible), padded by one scaled px for the pressed inset.
    /// Mirrors the geometry in `draw_window` / `over_caption_zone`.
    fn active_caption_strip_rect(&self) -> Option<(usize, usize, usize, usize)> {
        let bw = sc(BTN_W);
        let bh = sc(BTN_H);
        for i in 0..self.desktop.win_count {
            if let Some(ref w) = self.desktop.windows[i] {
                if !w.active || !w.visible || w.minimized || is_dashboard_window(w) {
                    continue;
                }
                let tb_x = w.x + sc(BORDER);
                let tb_y = w.y + sc(BORDER);
                let tb_w = w.w.saturating_sub(sc(BORDER) * 2);
                let btn_y = tb_y + (sc(TITLE_H).saturating_sub(bh)) / 2;
                let close_x = tb_x + tb_w.saturating_sub(bw + sc(4));
                let max_x = close_x.saturating_sub(bw + sc(4));
                let min_x = max_x.saturating_sub(bw + sc(4));
                let pad = sc(1);
                let sx = min_x.saturating_sub(pad);
                let sy = btn_y.saturating_sub(pad);
                let sw = (close_x + bw + pad).saturating_sub(sx);
                let sh = bh + pad * 2;
                return Some((sx, sy, sw, sh));
            }
        }
        None
    }

    /// Fast path for hover entering/leaving the active window's caption
    /// buttons: restore the clean strip, repaint the three buttons, flush only
    /// the strip. Only used with the hardware cursor (the software cursor's
    /// save/restore would interleave with the strip back-buffer). Returns
    /// false when the caller must do a full redraw instead.
    fn redraw_caption_hover_only(&mut self, entering: bool) -> bool {
        let Some((sx, sy, sw, sh)) = self.active_caption_strip_rect() else {
            return false;
        };
        if sw == 0 || sh == 0 {
            return false;
        }
        // If a strip back exists but for different geometry, it's stale.
        if self.caption_back.is_some() && self.caption_back_rect != (sx, sy, sw, sh) {
            self.caption_back = None;
        }
        vga::begin_frame();
        if let Some(ref buf) = self.caption_back {
            if buf.len() >= sw * sh {
                vga::restore_rect(sx, sy, sw, sh, buf);
            }
        } else if entering {
            if let Some(mut buf) = Self::alloc_menu_back(sw, sh) {
                vga::save_rect(sx, sy, sw, sh, &mut buf);
                self.caption_back_rect = (sx, sy, sw, sh);
                self.caption_back = Some(buf);
            } else {
                vga::end_frame_rects(&[]);
                return false;
            }
        }
        if entering {
            // Repaint the three buttons; hover/press state comes from the live
            // mouse inside draw_caption_button, matching the full-redraw look.
            let bw = sc(BTN_W);
            let bh = sc(BTN_H);
            let pad = sc(1);
            let btn_y = sy + pad;
            let min_x = sx + pad;
            let max_x = min_x + bw + sc(4);
            let close_x = max_x + bw + sc(4);
            draw_caption_button(min_x, btn_y, 2, false);
            draw_caption_button(max_x, btn_y, 1, false);
            draw_caption_button(close_x, btn_y, 0, false);
            let _ = bh;
        } else {
            self.caption_back = None;
        }
        vga::end_frame_rects(&[(sx, sy, sw, sh)]);
        true
    }

    fn redraw_menu_hover_only(&mut self) {
        // The cursor moved to trigger this hover change; keep it in sync.
        #[cfg(feature = "soc-rk3588")]
        if hw_cursor_active() {
            let m = crate::drivers::virtio_input::mouse_state();
            hw_cursor_move(m.x, m.y);
        }
        if self.start_menu_open {
            if let Some(ref buf) = self.start_menu_back {
                let (x, y, w, h) = self.start_menu_back_rect;
                if w > 0 && h > 0 && buf.len() >= w * h {
                    // Batch the restore + repaint so the menu's individual draw
                    // primitives don't each trigger a flush (visible progressive
                    // repaint on every hover change); present the rect once.
                    vga::begin_frame();
                    vga::restore_rect(x, y, w, h, buf);
                    self.draw_start_menu();
                    vga::end_frame_rects(&[(x, y, w, h)]);
                    return;
                }
            }
            // Backing store missing (shouldn't happen) — fall back to full redraw.
            self.dirty = true;
        } else if self.context_menu_open {
            if let Some(ref buf) = self.context_menu_back {
                let (x, y, w, h) = self.context_menu_back_rect;
                if w > 0 && h > 0 && buf.len() >= w * h {
                    vga::begin_frame();
                    vga::restore_rect(x, y, w, h, buf);
                    self.draw_context_menu();
                    vga::end_frame_rects(&[(x, y, w, h)]);
                    return;
                }
            }
            self.dirty = true;
        }
    }

    /// Compute the pixel footprint of the cursor at (cx, cy) including shadow.
    fn cursor_footprint(
        cx: usize,
        cy: usize,
        sw: usize,
        sh: usize,
    ) -> (usize, usize, usize, usize) {
        let s = ui_scale();
        let w = CURSOR_W * s + s; // extra col for shadow
        let h = CURSOR_H * s + s; // extra row for shadow
        let cw = if cx + w <= sw {
            w
        } else {
            sw.saturating_sub(cx)
        };
        let ch = if cy + h <= sh {
            h
        } else {
            sh.saturating_sub(cy)
        };
        (cx, cy, cw, ch)
    }

    /// Advance the dashboard detail-sheet reveal / close / drag-snapback
    /// animation counters by one frame.  Returns true while any is active.
    /// Shared by the full `redraw()` and the sheet-only fast path so a frame
    /// never double-ticks.
    fn tick_detail_sheet_anim(&mut self) -> bool {
        let mut animating = false;
        if self.dashboard_detail_reveal_ticks > 0 {
            self.dashboard_detail_reveal_ticks -= 1;
            animating = true;
        }
        if self.dashboard_detail_close_ticks > 0 {
            self.dashboard_detail_close_ticks -= 1;
            if self.dashboard_detail_close_ticks == 0 {
                self.dashboard_detail_closing = None;
            }
            animating = true;
        }
        if self.dashboard_detail_snapback_ticks > 0 {
            let progress =
                (i32::from(DETAIL_SHEET_SNAPBACK_TICKS - self.dashboard_detail_snapback_ticks + 1)
                    * 256)
                    / core::cmp::max(i32::from(DETAIL_SHEET_SNAPBACK_TICKS), 1);
            let eased = ease_out_cubic(progress) as usize;
            self.dashboard_detail_drag_offset = self
                .dashboard_detail_snapback_origin
                .saturating_mul(256usize.saturating_sub(eased))
                / 256;
            self.dashboard_detail_snapback_ticks -= 1;
            if self.dashboard_detail_snapback_ticks == 0 {
                self.dashboard_detail_drag_offset = 0;
                self.dashboard_detail_snapback_origin = 0;
            }
            animating = true;
        }
        animating
    }

    /// Fast path for detail-sheet slide frames: the sheet's overlay fill is
    /// opaque and covers exactly the dashboard client area, so mid-animation
    /// frames only need that region repainted — not a full-scene recompose —
    /// and only its rows flushed (~the client rect instead of the whole 4K
    /// framebuffer per frame).  Returns false when this frame needs the full
    /// `redraw()` instead (caller falls back; animation state untouched then
    /// unless the close animation just finished, which full-redraws cleanly
    /// because all counters are already zero).
    fn redraw_detail_sheet_only(&mut self) -> bool {
        // Only when the sheet is the sole thing changing on a single display.
        if crate::drivers::vga::display_count() > 1
            || self.start_menu_open
            || self.context_menu_open
            || !matches!(self.drag, DragMode::None)
        {
            return false;
        }
        let sheet_anim = self.dashboard_detail_reveal_ticks > 0
            || self.dashboard_detail_close_ticks > 0
            || self.dashboard_detail_snapback_ticks > 0;
        if !sheet_anim {
            return false;
        }
        for i in 0..self.desktop.win_count {
            if let Some(ref w) = self.desktop.windows[i] {
                if w.activation_ticks > 0 {
                    return false;
                }
            }
        }
        let Some(layout) = compute_dashboard_layout(&self.desktop) else {
            return false;
        };

        let animating = self.tick_detail_sheet_anim();
        let Some(detail) = self.dashboard_detail.or(self.dashboard_detail_closing) else {
            // Close animation finished on this tick: the overlay must be
            // cleared, which needs a full recompose of the client content.
            return false;
        };

        vga::begin_frame();
        draw_dashboard_detail_sheet(
            &self.desktop,
            self.dashboard_section,
            detail,
            self.dashboard_detail_reveal_ticks,
            self.dashboard_detail_close_ticks,
            self.dashboard_detail_drag_offset,
        );

        // Flush region: client rect padded for the sheet drop-shadow bleed.
        let margin = sc(SHADOW_SIZE) + sc(8);
        let fx = layout.client.x;
        let fy = layout.client.y;
        let fw = core::cmp::min(layout.client.w + margin, self.screen_w.saturating_sub(fx));
        let fh = core::cmp::min(layout.client.h + margin, self.screen_h.saturating_sub(fy));

        // Re-composite the software cursor if it overlaps the repainted
        // region (the hardware cursor plane is untouched by FB writes).
        #[cfg(feature = "soc-rk3588")]
        let hw_cursor = hw_cursor_active();
        #[cfg(not(feature = "soc-rk3588"))]
        let hw_cursor = false;
        let mouse = crate::drivers::virtio_input::mouse_state();
        let (bx, by, bw, bh) =
            Self::cursor_footprint(mouse.x, mouse.y, self.screen_w, self.screen_h);
        let cursor_overlaps =
            !hw_cursor && bx < fx + fw && bx + bw > fx && by < fy + fh && by + bh > fy;
        if cursor_overlaps && bw > 0 && bh > 0 && bw * bh <= CURSOR_BACK_MAX {
            vga::save_rect(bx, by, bw, bh, &mut self.cursor_back);
            self.cursor_back_x = bx;
            self.cursor_back_y = by;
            self.cursor_back_w = bw;
            self.cursor_back_h = bh;
            self.cursor_back_valid = true;
            let mut tile = [0u32; CURSOR_BACK_MAX];
            tile[..bw * bh].copy_from_slice(&self.cursor_back[..bw * bh]);
            compose_cursor_tile(&mut tile, bw, bh);
            vga::restore_rect(bx, by, bw, bh, &tile);
        }

        vga::end_frame_rects(&[(fx, fy, fw, fh), (bx, by, bw, bh)]);

        // Keep the animation running: schedule the next frame.
        if animating {
            self.dirty = true;
        }
        true
    }

    /// Full scene redraw with cursor overlay.
    fn redraw(&mut self, action_dirty: bool) {
        let mouse = crate::drivers::virtio_input::mouse_state();
        set_hover_pos(mouse.x, mouse.y);

        // Keep the hardware cursor in sync even when a full scene redraw is
        // required; otherwise the cursor lags behind until the next cursor-only
        // poll finishes.
        #[cfg(feature = "soc-rk3588")]
        if hw_cursor_active() {
            hw_cursor_move(mouse.x, mouse.y);
        }

        // ── Menu open/close fast paths ────────────────────────────────────
        // Opening a menu only needs to save the desktop background under it and
        // draw the popup; closing only needs to restore that background. If a
        // close is accompanied by an action (e.g. launching a panel), we restore
        // first so the subsequent full redraw doesn't composite over the stale
        // menu pixels.
        let start_opening = self.start_menu_open && self.start_menu_back.is_none();
        let start_closing = !self.start_menu_open && self.start_menu_back.is_some();
        let ctx_opening = self.context_menu_open && self.context_menu_back.is_none();
        let ctx_closing = !self.context_menu_open && self.context_menu_back.is_some();

        if start_opening || ctx_opening {
            // Batched like redraw_menu_hover_only: without begin_frame every
            // primitive in draw_*_menu flushes individually (progressive
            // repaint + one full dirty-row present per primitive).
            if start_opening {
                self.save_start_menu_back();
                vga::begin_frame();
                self.draw_start_menu();
                let (x, y, w, h) = self.start_menu_back_rect;
                vga::end_frame_rects(&[(x, y, w, h)]);
            } else {
                self.save_context_menu_back();
                vga::begin_frame();
                self.draw_context_menu();
                let (x, y, w, h) = self.context_menu_back_rect;
                vga::end_frame_rects(&[(x, y, w, h)]);
            }
            return;
        }

        if start_closing || ctx_closing {
            if start_closing {
                let (x, y, w, h) = self.start_menu_back_rect;
                self.restore_start_menu_back();
                vga::flush_rects(&[(x, y, w, h)]);
            } else {
                let (x, y, w, h) = self.context_menu_back_rect;
                self.restore_context_menu_back();
                vga::flush_rects(&[(x, y, w, h)]);
            }
            if !action_dirty {
                return;
            }
            // action_dirty: fall through to full redraw so the new state shows.
        }

        // Advance per-window activation animations and schedule another frame
        // while any window is still mid-transition.
        let mut animating = false;
        for i in 0..self.desktop.win_count {
            if let Some(ref mut w) = self.desktop.windows[i] {
                if w.activation_ticks > 0 {
                    w.activation_ticks -= 1;
                    animating = true; // keep going until ticks fully clears
                }
            }
        }
        if self.tick_detail_sheet_anim() {
            animating = true;
        }
        if animating {
            self.dirty = true;
        }

        let detail_visual = self.dashboard_detail.or(self.dashboard_detail_closing);
        let display_count = crate::drivers::vga::display_count();
        let primary_display = crate::drivers::vga::active_display();

        if display_count > 1 && desktop_has_dashboard_mode(&self.desktop) {
            for display in 0..display_count {
                crate::drivers::vga::set_active_display(display);
                let status = crate::drivers::vga::status();
                let mirrored_desktop = if display == primary_display {
                    None
                } else {
                    Some(build_demo_desktop(status.mode_width, status.mode_height))
                };
                let desktop = mirrored_desktop.as_ref().unwrap_or(&self.desktop);

                vga::begin_frame();
                set_scale(status.mode_height);
                render_inner(
                    desktop,
                    status.mode_width,
                    status.mode_height,
                    Some(self.dashboard_section),
                );
                draw_demo_workspace_content(desktop, self.dashboard_section, detail_visual);

                if display == primary_display {
                    if self.start_menu_open {
                        self.draw_start_menu();
                    }

                    if self.context_menu_open {
                        self.draw_context_menu();
                    }
                }

                if let Some(detail) = detail_visual {
                    draw_dashboard_detail_sheet(
                        desktop,
                        self.dashboard_section,
                        detail,
                        self.dashboard_detail_reveal_ticks,
                        self.dashboard_detail_close_ticks,
                        self.dashboard_detail_drag_offset,
                    );
                }

                if display == primary_display {
                    self.draw_task_buttons();
                }

                let (bx, by, bw, bh) =
                    Self::cursor_footprint(mouse.x, mouse.y, status.mode_width, status.mode_height);
                if display == primary_display {
                    if bw > 0 && bh > 0 && bw * bh <= CURSOR_BACK_MAX {
                        vga::save_rect(bx, by, bw, bh, &mut self.cursor_back);
                        self.cursor_back_x = bx;
                        self.cursor_back_y = by;
                        self.cursor_back_w = bw;
                        self.cursor_back_h = bh;
                        self.cursor_back_valid = true;
                    } else {
                        self.cursor_back_valid = false;
                    }
                }

                draw_cursor(mouse.x, mouse.y, status.mode_width, status.mode_height);
                vga::end_frame();
            }

            crate::drivers::vga::set_active_display(primary_display);
            return;
        }

        // Full recompose invalidates the caption-strip backing store (window
        // may move / hover state is repainted from scratch).
        self.caption_back = None;

        let frame_t0 = crate::arch::aarch64::counter_value();
        vga::begin_frame();
        render_inner(
            &self.desktop,
            self.screen_w,
            self.screen_h,
            Some(self.dashboard_section),
        );
        let frame_t1 = crate::arch::aarch64::counter_value();
        draw_demo_workspace_content(&self.desktop, self.dashboard_section, detail_visual);
        let frame_t2 = crate::arch::aarch64::counter_value();

        // Start menu popup
        if self.start_menu_open {
            self.draw_start_menu();
        }

        // Context menu
        if self.context_menu_open {
            self.draw_context_menu();
        }

        if let Some(detail) = detail_visual {
            draw_dashboard_detail_sheet(
                &self.desktop,
                self.dashboard_section,
                detail,
                self.dashboard_detail_reveal_ticks,
                self.dashboard_detail_close_ticks,
                self.dashboard_detail_drag_offset,
            );
        }

        // Task buttons
        self.draw_task_buttons();

        // Save backing store under cursor, then draw cursor
        let (bx, by, bw, bh) =
            Self::cursor_footprint(mouse.x, mouse.y, self.screen_w, self.screen_h);
        if bw > 0 && bh > 0 && bw * bh <= CURSOR_BACK_MAX {
            vga::save_rect(bx, by, bw, bh, &mut self.cursor_back);
            self.cursor_back_x = bx;
            self.cursor_back_y = by;
            self.cursor_back_w = bw;
            self.cursor_back_h = bh;
            self.cursor_back_valid = true;
        } else {
            self.cursor_back_valid = false;
        }

        let frame_t3 = crate::arch::aarch64::counter_value();
        draw_cursor(mouse.x, mouse.y, self.screen_w, self.screen_h);
        vga::end_frame();

        // Throttled full-frame timing breakdown over UART: prints only for
        // slow frames (>20 ms) and at most one line per ~2 s. Stages:
        // scene = render_inner (desktop bg + window chrome)
        // work  = draw_demo_workspace_content (dashboard client area)
        // ovl   = menus/detail sheet/taskbar/cursor-save
        // pres  = cursor draw + end_frame (present copy + 60 Hz pacing wait)
        let freq = crate::arch::aarch64::counter_frequency_hz();
        if freq > 0 {
            static LAST_SLOW_LOG: core::sync::atomic::AtomicU64 =
                core::sync::atomic::AtomicU64::new(0);

            let now = crate::arch::aarch64::counter_value();
            let dt_ms = now.wrapping_sub(frame_t0) * 1000 / freq;
            let last = LAST_SLOW_LOG.load(WmOrdering::Relaxed);
            if dt_ms > 20 && now.wrapping_sub(last) > freq * 2 {
                LAST_SLOW_LOG.store(now, WmOrdering::Relaxed);
                let mut uart = crate::drivers::uart::Uart::new();
                uart.write(b"gui: slow full frame ");
                uart.write_dec(dt_ms as u32);
                uart.write(b" ms: scene=");
                uart.write_dec((frame_t1.wrapping_sub(frame_t0) * 1000 / freq) as u32);
                uart.write(b" work=");
                uart.write_dec((frame_t2.wrapping_sub(frame_t1) * 1000 / freq) as u32);
                uart.write(b" ovl=");
                uart.write_dec((frame_t3.wrapping_sub(frame_t2) * 1000 / freq) as u32);
                uart.write(b" pres=");
                uart.write_dec((now.wrapping_sub(frame_t3) * 1000 / freq) as u32);
                uart.write(b" | scene: bg=");
                uart.write_dec(SCENE_STAGE_MS[0].load(WmOrdering::Relaxed));
                uart.write(b" icons=");
                uart.write_dec(SCENE_STAGE_MS[1].load(WmOrdering::Relaxed));
                uart.write(b" wins=");
                uart.write_dec(SCENE_STAGE_MS[2].load(WmOrdering::Relaxed));
                uart.write(b" bar=");
                uart.write_dec(SCENE_STAGE_MS[3].load(WmOrdering::Relaxed));
                uart.write_line(" (ms)");
            }
        }
    }

    /// Fast cursor-only redraw: restores previous cursor area, saves new
    /// area, draws cursor, and flushes only the affected rectangles.
    /// Skips the expensive `render_inner()` entirely.
    fn redraw_cursor_only(&mut self, mx: usize, my: usize) {
        set_hover_pos(mx, my);

        // Hardware cursor plane: one register write, framebuffer untouched.
        #[cfg(feature = "soc-rk3588")]
        if hw_cursor_active() {
            hw_cursor_move(mx, my);
            return;
        }

        // Restore old cursor area from backing store
        let old_x = self.cursor_back_x;
        let old_y = self.cursor_back_y;
        let old_w = self.cursor_back_w;
        let old_h = self.cursor_back_h;
        if self.cursor_back_valid {
            vga::restore_rect(old_x, old_y, old_w, old_h, &self.cursor_back);
        }

        // Save pixels under new cursor position
        let (bx, by, bw, bh) = Self::cursor_footprint(mx, my, self.screen_w, self.screen_h);
        if bw > 0 && bh > 0 && bw * bh <= CURSOR_BACK_MAX {
            vga::save_rect(bx, by, bw, bh, &mut self.cursor_back);
            self.cursor_back_x = bx;
            self.cursor_back_y = by;
            self.cursor_back_w = bw;
            self.cursor_back_h = bh;
            self.cursor_back_valid = true;
            // Compose background + cursor off-screen and blit ONCE — under
            // zero-copy direct scanout the panel scans the working buffer
            // live, so incremental cursor drawing shows half-drawn states
            // (flattened/flickering cursor while moving).
            let mut tile = [0u32; CURSOR_BACK_MAX];
            tile[..bw * bh].copy_from_slice(&self.cursor_back[..bw * bh]);
            compose_cursor_tile(&mut tile, bw, bh);
            vga::restore_rect(bx, by, bw, bh, &tile);
        } else {
            self.cursor_back_valid = false;
            // Oversized footprint (should not happen): fall back to the
            // direct draw rather than showing no cursor at all.
            draw_cursor(mx, my, self.screen_w, self.screen_h);
        }

        // Flush only the two affected rectangles
        vga::flush_rects(&[(old_x, old_y, old_w, old_h), (bx, by, bw, bh)]);
    }

    fn draw_start_menu(&self) {
        // App launcher drops down from the top-right
        let bar_h = sc(TASKBAR_H);
        let menu_w = sc(210);
        let items: [&str; 5] = ["Terminal", "File Manager", "Settings", "Network", "Reboot"];
        let icons: [&str; 5] = [">", "=", "*", "~", "!"];
        let item_h = sc(TOUCH_MENU_ITEM_H + 2);
        let pad = sc(8);
        let header_h = sc(28);
        let menu_h = items.len() * item_h + pad * 2 + header_h;
        let menu_x = self.screen_w.saturating_sub(menu_w + sc(4));
        let menu_y = bar_h + sc(2);
        let t = theme();

        vga::draw_shadow(
            menu_x,
            menu_y,
            menu_w,
            menu_h,
            sc(SHADOW_SIZE) + sc(2),
            sc(SHADOW_SIZE) + sc(2),
        );
        vga::fill_rounded_rect(menu_x, menu_y, menu_w, menu_h, sc(8), t.window_bg);
        draw_flat_border(menu_x, menu_y, menu_w, menu_h, t.border);

        // Header bar
        vga::fill_gradient_v(
            menu_x + sc(1),
            menu_y + sc(1),
            menu_w - sc(2),
            header_h,
            t.title_active_top,
            t.title_active_bot,
        );
        wm_draw_str(
            menu_x + sc(10),
            menu_y + (header_h - wm_ch_h()) / 2,
            "Applications",
            t.title_text_active,
        );
        hline(
            menu_x + sc(4),
            menu_y + header_h,
            menu_w - sc(8),
            t.separator,
        );

        let mouse = crate::drivers::virtio_input::mouse_state();
        for (i, item) in items.iter().enumerate() {
            let iy = menu_y + header_h + pad + i * item_h;
            let icon_x = menu_x + sc(10);
            let text_x = menu_x + sc(32);
            let text_y = iy + (item_h - wm_ch_h()) / 2;
            let hovered = mouse.x >= menu_x + sc(4)
                && mouse.x < menu_x + menu_w - sc(4)
                && mouse.y >= iy
                && mouse.y < iy + item_h;
            if hovered {
                vga::fill_rounded_rect(menu_x + sc(4), iy, menu_w - sc(8), item_h, sc(4), t.accent);
                vga::fill_rounded_rect(
                    icon_x,
                    text_y - sc(2),
                    sc(18),
                    wm_ch_h() + sc(4),
                    sc(9),
                    0xFF_FF_FF_FF,
                );
                wm_draw_str(icon_x + sc(5), text_y, icons[i], t.accent);
                wm_draw_str(text_x, text_y, item, 0xFF_FF_FF_FF);
            } else {
                vga::fill_rounded_rect(
                    icon_x,
                    text_y - sc(2),
                    sc(18),
                    wm_ch_h() + sc(4),
                    sc(9),
                    t.dock_item,
                );
                wm_draw_str(icon_x + sc(5), text_y, icons[i], t.accent);
                wm_draw_str(text_x, text_y, item, t.text);
            }
            if i == 3 {
                hline(
                    menu_x + sc(32),
                    iy + item_h - 1,
                    menu_w - sc(40),
                    t.separator,
                );
            }
        }
    }

    fn draw_task_buttons(&self) {
        if desktop_has_dashboard_mode(&self.desktop) {
            return;
        }
        // Task pills sit in the status bar, after the system indicators
        let bar_h = sc(TASKBAR_H);
        let btn_h = sc(TOUCH_TASK_BTN_H);
        let btn_y = (bar_h - btn_h) / 2;
        let btn_w = sc(TOUCH_TASK_BTN_W);
        // Keep task pills inside the central band instead of pushing them too far right.
        let start_offset = core::cmp::max(sc(150), self.screen_w / 4);

        let mut bx = start_offset;
        for i in 0..self.desktop.win_count {
            if let Some(ref win) = self.desktop.windows[i] {
                if !win.visible {
                    continue;
                }
                let is_active = win.active && !win.minimized;
                draw_task_button(bx, btn_y, btn_w, btn_h, win.title, is_active);
                bx += btn_w + sc(4);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// `gui run` — interactive event loop
// ---------------------------------------------------------------------------

/// Run the interactive GUI desktop.  Polls input and redraws when dirty.
/// Returns when the user presses ESC or Ctrl+C on the UART serial console.
pub fn run_interactive(screen_w: usize, screen_h: usize) {
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write_line("gui: entering interactive mode (press ESC or Ctrl+C to exit)");

    // Interactive 4K composition at the ~708 MHz boot clock means a visible
    // freeze on every full redraw — raise the CPU to max once (same as the
    // `cpu clk max` console verb).
    crate::kernel::cli::cpu_boost_max_for_gui(&mut uart);

    // Set screen size for coordinate mapping BEFORE enabling the hardware
    // cursor, so the initial mouse coordinates are clamped to the actual
    // display resolution rather than the default 640x480 stub.
    crate::drivers::virtio_input::set_screen_size(screen_w, screen_h);

    // UI scale must be set BEFORE the hardware cursor is painted: the cursor
    // art is rasterized into the VOP2 surface at ui_scale(), and it is only
    // repainted when the edge-clamp offset changes — a stale scale here left
    // a small cursor that "grew" on first contact with the right/bottom edge.
    set_scale(screen_h);

    // Hardware cursor plane: set up BEFORE the render loop (window register
    // staging needs a quiescent display, same rule as hwbar_setup).
    // With the Smart0-aware probe fix, the live main plane is kept on VP2 and
    // the cursor is added as an Esmart0/Esmart1 overlay instead of replacing it.
    #[cfg(feature = "soc-rk3588")]
    {
        let m = crate::drivers::virtio_input::mouse_state();
        if hw_cursor_try_enable(m.x, m.y) {
            uart.write_line("gui: hardware cursor plane active (VOP2 overlay)");
        } else {
            uart.write_line("gui: hardware cursor unavailable, using software cursor");
        }
    }
    let mut session = GuiSession::new(screen_w, screen_h);
    session.setup_demo();

    // Seed screensaver activity timestamp so it doesn't trigger immediately.
    super::screensaver::record_activity();

    // Export session pointer for programmatic access from user code
    // Safety: publishes the live session for the GUI loop's duration; cleared before exit below.
    unsafe {
        GUI_SESSION_PTR = &raw mut session;
    }

    // Initial render
    session.process_input();

    loop {
        // 2026-09-29 (SVC / python-runtime-gui-02): a focused GUI used to take
        // SSH and every medical listener offline for its whole lifetime.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::GuiEventLoop);
        // Check UART for ESC / Ctrl+C to break out
        if let Some(byte) = uart.read_byte_nonblocking() {
            super::screensaver::record_activity();
            match byte {
                0x1B | 0x03 => {
                    // ESC or Ctrl+C — exit GUI mode
                    break;
                }
                _ => {}
            }
        }

        // Poll input and redraw if something changed.
        // process_input() re-queues non-shortcut key events back onto the
        // KEY_RING; while the GUI owns the console, cli::poll() is
        // busy-gated and drains (discards) them — GUI key consumers must
        // handle their keys inside process_input (as ESC/Ctrl+C above do).
        session.adapt_to_display();
        session.process_input();
        if session.exit_requested {
            // ESC or Ctrl+C from a USB/virtio keyboard.
            break;
        }
        crate::kernel::cli::poll();

        // Only yield the CPU when fully idle — skip WFE if a redraw is still
        // pending so we don't sleep through a deferred dirty frame.
        if !session.is_dirty() {
            crate::arch::aarch64::wait_for_event();
        }
    }

    // Clear session pointer before exiting
    // Safety: session is dropped right after; no accessor can run concurrently on the cooperative primary core.
    unsafe {
        GUI_SESSION_PTR = core::ptr::null_mut();
    }

    // Tear down the hardware cursor plane so the console/logo screen isn't
    // left with a floating cursor overlay.
    #[cfg(feature = "soc-rk3588")]
    if HW_CURSOR_ACTIVE.swap(false, WmOrdering::AcqRel) {
        crate::drivers::vop2_rk3588::hwcursor_off();
    }

    // Clear the screen and return to CLI
    vga::clear(COL_DESKTOP);
    uart.write_line("gui: exited interactive mode");
}

/// Temporary CLI compatibility shim for `gui run-capture` while the
/// interactive frame capture flow is being rebuilt.
pub fn capture_interactive_frame(
    _screen_w: usize,
    _screen_h: usize,
    _section_name: &str,
    _uart: &mut crate::drivers::uart::Uart,
) -> Result<(), &'static str> {
    Err("gui: interactive frame capture is currently unavailable")
}
