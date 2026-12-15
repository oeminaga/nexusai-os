//! Barcode rendering onto the framebuffer (2026-11-03) — the one drawing
//! path behind `_gui.draw_barcode`, the NXUI `barcode` widget and the
//! `barcode` console verb.  Encoding and placement are the pure, host-tested
//! `kernel::barcode`; this layer only fills rectangles.
//!
//! Always dark modules on a light ground, whatever the theme: scanners and
//! phone cameras expect dark-on-light, and an inverted QR fails on many of
//! them.  The symbol's own area (quiet zone included) is painted light
//! first so the quiet zone exists even on a dark window.

use crate::kernel::barcode::{self, Format, Symbol};
use crate::kernel::font;

/// Module colour (opaque black) and ground (opaque white).
pub const DARK: u32 = 0xFF00_0000;
pub const LIGHT: u32 = 0xFFFF_FFFF;

/// Why nothing was drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawError {
    UnknownFormat,
    Encode(barcode::Error),
    /// The box is smaller than one pixel per module plus quiet zone.
    TooSmall,
}

impl DrawError {
    /// Stable kebab code (`barcode::Error::code` for encode failures).
    pub fn code(self) -> &'static str {
        match self {
            DrawError::UnknownFormat => "unknown-format",
            DrawError::Encode(e) => e.code(),
            DrawError::TooSmall => "too-small",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            DrawError::UnknownFormat => "unknown barcode format (qr|code128|ean13|upca|datamatrix)",
            DrawError::Encode(e) => e.message(),
            DrawError::TooSmall => "box too small for this barcode",
        }
    }

    /// Small integer for the C ABI (negative return values).
    pub fn number(self) -> i32 {
        match self {
            DrawError::UnknownFormat => 1,
            DrawError::Encode(barcode::Error::Empty) => 2,
            DrawError::Encode(barcode::Error::TooLong) => 3,
            DrawError::Encode(barcode::Error::BadChar) => 4,
            DrawError::Encode(barcode::Error::BadLength) => 5,
            DrawError::Encode(barcode::Error::BadCheckDigit) => 6,
            DrawError::TooSmall => 7,
        }
    }
}

/// Text-line height under a linear symbol.
pub const LINE_H: usize = font::CHAR_H + 2;

/// Encode `data` as the format `name` names.
pub fn encode_named(name: &str, data: &[u8]) -> Result<Symbol, DrawError> {
    let fmt = Format::from_name(name).ok_or(DrawError::UnknownFormat)?;
    barcode::encode(fmt, data).map_err(DrawError::Encode)
}

/// Draw `sym` centred in the `w` x `h` box at (`x`, `y`).
pub fn draw_symbol(sym: &Symbol, x: usize, y: usize, w: usize, h: usize) -> Result<(), DrawError> {
    let place = barcode::fit(sym, w, h, LINE_H).ok_or(DrawError::TooSmall)?;
    let ox = x + place.x;
    let oy = y + place.y;
    // Light ground under the symbol and its quiet zone only, so a widget
    // on a dark theme keeps its look around the code.
    let quiet = sym.quiet * place.scale;
    let ground_w = sym.total_width() * place.scale;
    let (ground_y, ground_h) = if sym.format.is_linear() {
        (
            oy.saturating_sub(quiet.min(place.y)),
            place.bar_h + place.text_h + 2 * quiet.min(place.y),
        )
    } else {
        (oy - quiet, sym.total_height() * place.scale)
    };
    let ground_h = ground_h.min(y + h - ground_y);
    crate::drivers::vga::fill_rect(ox - quiet, ground_y, ground_w, ground_h, LIGHT);
    if sym.format.is_linear() {
        for (start, len) in sym.runs(0) {
            crate::drivers::vga::fill_rect(
                ox + start * place.scale,
                oy,
                len * place.scale,
                place.bar_h,
                DARK,
            );
        }
        if place.text_h > 0 {
            let tw = font::str_width(&sym.text, 1);
            let tx = x + w.saturating_sub(tw) / 2;
            font::draw_str_scaled(tx, oy + place.bar_h + 2, &sym.text, DARK, Some(LIGHT), 1);
        }
    } else {
        for row in 0..sym.height {
            for (start, len) in sym.runs(row) {
                crate::drivers::vga::fill_rect(
                    ox + start * place.scale,
                    oy + row * place.scale,
                    len * place.scale,
                    place.scale,
                    DARK,
                );
            }
        }
    }
    Ok(())
}

/// Encode and draw in one step.
pub fn draw(
    name: &str,
    data: &[u8],
    x: usize,
    y: usize,
    w: usize,
    h: usize,
) -> Result<(), DrawError> {
    let sym = encode_named(name, data)?;
    draw_symbol(&sym, x, y, w, h)
}

/// Full-screen presentation for the `barcode` console verb: white screen,
/// optional caption on top, the symbol as large as fits, a close hint at
/// the bottom.  `false` when there is no display mode (headless / serial
/// only) — the caller still printed the terminal preview.
pub fn show_fullscreen(sym: &Symbol, caption: &str) -> Result<bool, DrawError> {
    let st = crate::drivers::vga::status();
    let (sw, sh) = (st.mode_width, st.mode_height);
    if sw == 0 || sh == 0 {
        return Ok(false);
    }
    crate::drivers::vga::begin_frame();
    crate::drivers::vga::clear(LIGHT);
    let mut top = 24;
    if !caption.is_empty() {
        let cw = font::str_width(caption, 3);
        font::draw_str_scaled(
            sw.saturating_sub(cw) / 2,
            top,
            caption,
            DARK,
            Some(LIGHT),
            3,
        );
        top += font::CHAR_H * 3 + 24;
    }
    let bottom = font::CHAR_H * 2 + 24;
    let avail_h = sh.saturating_sub(top + bottom);
    let (bx, by, bw, bh) = if sym.format.is_linear() {
        let bw = sw * 3 / 4;
        let bh = avail_h.min(sh / 3);
        (
            sw.saturating_sub(bw) / 2,
            top + avail_h.saturating_sub(bh) / 2,
            bw,
            bh,
        )
    } else {
        let side = sw.saturating_sub(64).min(avail_h);
        (sw.saturating_sub(side) / 2, top, side, side)
    };
    let drawn = draw_symbol(sym, bx, by, bw, bh);
    let hint = "press any key to close";
    let hw = font::str_width(hint, 2);
    font::draw_str_scaled(
        sw.saturating_sub(hw) / 2,
        sh.saturating_sub(font::CHAR_H * 2 + 12),
        hint,
        0xFF60_6060,
        Some(LIGHT),
        2,
    );
    crate::drivers::vga::end_frame();
    drawn.map(|()| true)
}
