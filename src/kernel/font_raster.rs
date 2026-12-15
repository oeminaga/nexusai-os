//! Pure glyph rasterization math (host-testable, no vga/alloc deps).
//! `blend_color` + the sRGB tables + `glyph_pixel_argb` are moved/extracted
//! VERBATIM from font.rs so output is byte-identical. See
//! docs/superpowers/specs/2026-06-21-gui-render-optimization-design.md
#![allow(dead_code)]

// ---------------------------------------------------------------------------
// Gamma-correct blending (sRGB → linear → blend → linear → sRGB)
// ---------------------------------------------------------------------------
//
// sRGB is perceptually uniform but non-linear.  Blending directly in sRGB
// space makes AA fringes appear too heavy on light backgrounds and too thin
// on dark ones — the same problem Windows ClearType and FreeType solve with
// gamma-aware compositing.
//
// We use 256-entry lookup tables computed at compile time so there is zero
// runtime cost beyond two table reads and one inverse lookup per channel.

/// sRGB → linear (0–255 → 0–4095, 12-bit precision to avoid u16 overflow
/// during the blend multiply).
const fn build_srgb_to_linear() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i: usize = 0;
    while i < 256 {
        // Approximate: linear ≈ (i/255)^2.2 * 4095
        // Use a piecewise approximation that matches the sRGB spec:
        //   if sRGB <= 0.04045:  linear = sRGB / 12.92
        //   else:                linear = ((sRGB + 0.055) / 1.055)^2.4
        //
        // For integer-only const fn we use a quadratic approximation:
        //   linear ≈ i*i * 4095 / (255*255)
        // This closely matches gamma 2.0 which is a good practical fit
        // (Windows ClearType uses ~1.8, this is close enough and fast).
        table[i] = (i * i * 4095 / (255 * 255)) as u16;
        i += 1;
    }
    table
}

/// linear (0–4095) → sRGB (0–255).
/// Inverse of above: sRGB ≈ sqrt(linear/4095) * 255
const fn build_linear_to_srgb() -> [u8; 4096] {
    let mut table = [0u8; 4096];
    let mut i: usize = 0;
    while i < 4096 {
        // Integer square root of (i * 255 * 255 / 4095)
        let scaled = i * 255 * 255 / 4095;
        // Newton's method integer sqrt
        let mut x = scaled;
        if x > 0 {
            let mut x1 = x.div_ceil(2);
            while x1 < x {
                x = x1;
                x1 = x.midpoint(scaled / x);
            }
        } else {
            x = 0;
        }
        table[i] = if x > 255 { 255 } else { x as u8 };
        i += 1;
    }
    table
}

static SRGB_TO_LINEAR: [u16; 256] = build_srgb_to_linear();
static LINEAR_TO_SRGB: [u8; 4096] = build_linear_to_srgb();

/// Blend two ARGB colours with gamma-correct compositing.
/// `alpha` = 0..255 where 0 → pure `bg`, 255 → pure `fg`.
///
/// Converts both colours from sRGB to linear light, blends, then maps back
/// to sRGB.  This prevents AA fringes from appearing too heavy on light
/// backgrounds or too faint on dark ones.
#[inline]
pub fn blend_color(fg: u32, bg: u32, alpha: u32) -> u32 {
    let inv = 255 - alpha;

    let fg_r = u32::from(SRGB_TO_LINEAR[((fg >> 16) & 0xFF) as usize]);
    let fg_g = u32::from(SRGB_TO_LINEAR[((fg >> 8) & 0xFF) as usize]);
    let fg_b = u32::from(SRGB_TO_LINEAR[(fg & 0xFF) as usize]);

    let bg_r = u32::from(SRGB_TO_LINEAR[((bg >> 16) & 0xFF) as usize]);
    let bg_g = u32::from(SRGB_TO_LINEAR[((bg >> 8) & 0xFF) as usize]);
    let bg_b = u32::from(SRGB_TO_LINEAR[(bg & 0xFF) as usize]);

    let r = (fg_r * alpha + bg_r * inv) / 255;
    let g = (fg_g * alpha + bg_g * inv) / 255;
    let b = (fg_b * alpha + bg_b * inv) / 255;

    let sr = u32::from(LINEAR_TO_SRGB[r.min(4095) as usize]);
    let sg = u32::from(LINEAR_TO_SRGB[g.min(4095) as usize]);
    let sb = u32::from(LINEAR_TO_SRGB[b.min(4095) as usize]);

    0xFF_00_00_00 | (sr << 16) | (sg << 8) | sb
}

/// Color to write at glyph-output-relative (ox, oy), or None to skip.
///
/// `rows`/`gw`/`char_h` describe the glyph bitmap (bit `c` of `rows[r]` is
/// set iff that pixel is foreground, LSB = leftmost column); `bg_sample` is
/// the destination color the AA blends over (caller supplies it).
///
/// Encapsulates the exact `scale == 1` (8-direction AA) and `scale > 1`
/// (bilinear + sharpen) logic extracted VERBATIM from `draw_char_scaled` in
/// `font.rs`. Output is byte-identical to the original per-pixel code.
///
/// Mapping from the original loops to `(ox, oy)`:
/// - `scale == 1`: caller's loop is `for r in -1..=char_h { for c in -1..=gw { ... } }`;
///   pass `ox = c`, `oy = r`.
/// - `scale > 1`: caller's loop is `for sy in -(scale)..ih+scale { for sx ... }`;
///   pass `ox = sx`, `oy = sy`.
///   Coverage alpha (0..=255) at glyph-output-relative (ox, oy) — the same
///   value `glyph_pixel_argb` blends with, without the blend. 0 means "skip"
///   (fully transparent), 255 means "solid foreground". Used to build cached
///   per-glyph alpha maps so text rendering doesn't redo the AA/bilinear math
///   for every drawn pixel of every string every frame.
pub fn glyph_pixel_alpha(
    rows: &[u16],
    gw: usize,
    char_h: usize,
    scale: usize,
    ox: isize,
    oy: isize,
) -> u8 {
    let scale = if scale == 0 { 1 } else { scale };
    let is_fg = |r: isize, c: isize| -> bool {
        if r < 0 || r >= char_h as isize || c < 0 || c >= gw as isize {
            return false;
        }
        rows[r as usize] & (1u16 << c as usize) != 0
    };
    if scale == 1 {
        let c = ox;
        let r = oy;
        if is_fg(r, c) {
            return 255;
        }
        let mut card = 0;
        if is_fg(r - 1, c) {
            card += 1;
        }
        if is_fg(r + 1, c) {
            card += 1;
        }
        if is_fg(r, c - 1) {
            card += 1;
        }
        if is_fg(r, c + 1) {
            card += 1;
        }
        let mut diag = 0;
        if is_fg(r - 1, c - 1) {
            diag += 1;
        }
        if is_fg(r - 1, c + 1) {
            diag += 1;
        }
        if is_fg(r + 1, c - 1) {
            diag += 1;
        }
        if is_fg(r + 1, c + 1) {
            diag += 1;
        }
        if card == 0 && diag == 0 {
            return 0;
        }
        ((card * 24 + diag * 12).min(220)) as u8
    } else {
        let sx = ox;
        let sy = oy;
        let gx = (sx * 256) / scale as isize - 128;
        let gy = (sy * 256) / scale as isize - 128;
        let c0 = gx >> 8;
        let r0 = gy >> 8;
        let fx = gx & 255;
        let fy = gy & 255;
        let v00 = if is_fg(r0, c0) { 255 } else { 0 };
        let v01 = if is_fg(r0, c0 + 1) { 255 } else { 0 };
        let v10 = if is_fg(r0 + 1, c0) { 255 } else { 0 };
        let v11 = if is_fg(r0 + 1, c0 + 1) { 255 } else { 0 };
        let top = v00 * (256 - fx) + v01 * fx;
        let bot = v10 * (256 - fx) + v11 * fx;
        let mut val = (top * (256 - fy) + bot * fy) >> 16;
        val = if val < 80 {
            0
        } else if val > 176 {
            255
        } else {
            (val - 80) * 255 / 96
        };
        val as u8
    }
}

pub fn glyph_pixel_argb(
    rows: &[u16],
    gw: usize,
    char_h: usize,
    scale: usize,
    ox: isize,
    oy: isize,
    fg: u32,
    bg_sample: u32,
) -> Option<u32> {
    let scale = if scale == 0 { 1 } else { scale };

    let is_fg = |r: isize, c: isize| -> bool {
        if r < 0 || r >= char_h as isize || c < 0 || c >= gw as isize {
            return false;
        }
        rows[r as usize] & (1u16 << c as usize) != 0
    };

    if scale == 1 {
        // ox = c, oy = r in the original scale==1 loop
        let c = ox;
        let r = oy;

        if is_fg(r, c) {
            return Some(0xFF00_0000 | (fg & 0x00FF_FFFF));
        }

        let mut card = 0;
        if is_fg(r - 1, c) {
            card += 1;
        }
        if is_fg(r + 1, c) {
            card += 1;
        }
        if is_fg(r, c - 1) {
            card += 1;
        }
        if is_fg(r, c + 1) {
            card += 1;
        }

        let mut diag = 0;
        if is_fg(r - 1, c - 1) {
            diag += 1;
        }
        if is_fg(r - 1, c + 1) {
            diag += 1;
        }
        if is_fg(r + 1, c - 1) {
            diag += 1;
        }
        if is_fg(r + 1, c + 1) {
            diag += 1;
        }

        if card == 0 && diag == 0 {
            return None;
        }

        let alpha = (card * 24 + diag * 12).min(220);
        Some(blend_color(fg, bg_sample, alpha))
    } else {
        // ox = sx, oy = sy in the original scale>1 loop
        let sx = ox;
        let sy = oy;

        let gx = (sx * 256) / scale as isize - 128;
        let gy = (sy * 256) / scale as isize - 128;

        let c0 = gx >> 8;
        let r0 = gy >> 8;

        let fx = gx & 255;
        let fy = gy & 255;

        let v00 = if is_fg(r0, c0) { 255 } else { 0 };
        let v01 = if is_fg(r0, c0 + 1) { 255 } else { 0 };
        let v10 = if is_fg(r0 + 1, c0) { 255 } else { 0 };
        let v11 = if is_fg(r0 + 1, c0 + 1) { 255 } else { 0 };

        let top = v00 * (256 - fx) + v01 * fx;
        let bot = v10 * (256 - fx) + v11 * fx;
        let mut val = (top * (256 - fy) + bot * fy) >> 16;

        // Sharpen
        val = if val < 80 {
            0
        } else if val > 176 {
            255
        } else {
            (val - 80) * 255 / 96
        };

        let alpha = val as u32;
        if alpha > 0 {
            Some(blend_color(fg, bg_sample, alpha))
        } else {
            None
        }
    }
}
