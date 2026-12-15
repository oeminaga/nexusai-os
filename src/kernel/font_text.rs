//! Font-pack text layout walk and font-selection policy (pure leaf,
//! 2026-11-28).
//!
//! `layout` decides, character by character, whether a glyph comes from a
//! font pack strike (`font_pack.rs`) or falls back to the builtin Edge Neo /
//! Unifont path, and where each one sits.  `font::draw_text` and
//! `font::text_width` both run THIS walk, so the measured width is the drawn
//! extent by construction — the property the NXUI cut-with-ellipsis and
//! right/centre alignment depend on.  No vga, no fs, no alloc; host tests in
//! `tests/font_pack_tests.rs`.  Spec:
//! docs/superpowers/specs/2026-11-28-font-library-design.md
#![allow(dead_code)]

use super::font_pack::Strike;

/// One positioned character.  `x` is the pen position in pixels from the
/// start of the string (never negative).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Run {
    /// Draw the pack glyph for `cp` (the strike is known to carry it).
    Pack { cp: u32, x: i32 },
    /// The pack has no glyph: draw `ch` with the builtin font at the same
    /// text scale, advancing by its own cell width.
    Builtin { ch: char, x: i32 },
}

/// Walk `s`, calling `emit` for every character, and return the total
/// advance in pixels.
///
/// * A character the strike carries advances by its glyph advance, adjusted
///   by the pair kerning with the PREVIOUS pack glyph.  A kern can pull a
///   glyph left but never past the start of the string (`x` saturates at 0):
///   a hostile or sloppy pack must not make text draw left of where the
///   caller placed it, over a neighbouring widget.
/// * Any other character is a builtin fallback advancing by
///   `builtin_advance(ch)`; kerning does not carry across it.
/// * `strike == None` (no pack, or no strike small enough) makes every
///   character a fallback, i.e. exactly the builtin layout.
pub fn layout(
    strike: Option<&Strike<'_>>,
    s: &str,
    builtin_advance: impl Fn(char) -> usize,
    mut emit: impl FnMut(Run),
) -> usize {
    let mut pen: i32 = 0;
    let mut prev: Option<u32> = None;
    for ch in s.chars() {
        let cp = ch as u32;
        let glyph = strike.and_then(|st| st.glyph(cp));
        if let (Some(st), Some(g)) = (strike, glyph) {
            if let Some(p) = prev {
                pen = pen.saturating_add(i32::from(st.kern(p, cp))).max(0);
            }
            emit(Run::Pack { cp, x: pen });
            pen = pen.saturating_add(i32::from(g.advance));
            prev = Some(cp);
        } else {
            emit(Run::Builtin { ch, x: pen });
            let adv = i32::try_from(builtin_advance(ch)).unwrap_or(i32::MAX);
            pen = pen.saturating_add(adv);
            prev = None;
        }
    }
    usize::try_from(pen).unwrap_or(0)
}

/// Clip a `w`-pixel span placed at `x` against `[0, limit)`.
/// Returns `(dst_start, src_start, len)` — where to start writing, how many
/// source pixels to skip, how many to copy — or `None` when nothing is
/// visible.  Used on both axes of the glyph blit, so text that straddles a
/// screen edge draws its visible part and never writes outside the mode.
pub fn clip_span(x: i32, w: usize, limit: usize) -> Option<(usize, usize, usize)> {
    let x = i64::from(x);
    let end = x + i64::try_from(w).ok()?;
    let limit = i64::try_from(limit).ok()?;
    let lo = x.max(0);
    let hi = end.min(limit);
    if hi <= lo {
        return None;
    }
    Some((
        usize::try_from(lo).ok()?,
        usize::try_from(lo - x).ok()?,
        usize::try_from(hi - lo).ok()?,
    ))
}

/// The name that always means the builtin Edge Neo font.
pub const BUILTIN_NAME: &str = "builtin";

/// The UI font to use given the persisted choice.  Anything that is not a
/// currently available family — empty, malformed, or a family whose pack
/// did not survive the reboot (board images run a per-boot FS key by
/// default) — is the builtin font: a stale setting must never leave the GUI
/// without text or retry a missing pack on every draw.
pub fn resolve_default(persisted: &str, has_family: impl Fn(&str) -> bool) -> &str {
    let name = persisted.trim();
    if name != BUILTIN_NAME && super::font_pack::valid_family(name.as_bytes()) && has_family(name) {
        name
    } else {
        BUILTIN_NAME
    }
}

/// The family the GUI uses when the operator has not chosen one
/// (2026-11-28, owner decision "use the font").  It is the family
/// `build.rs` embeds in the kernel image, so it is there on every boot of
/// an image built after `make font-packs`.
pub const PREFERRED_FAMILY: &str = "inter";

/// The UI font at boot.
///
/// * A saved choice wins — an available family, or an explicit `builtin`
///   (the way to keep the bitmap font).
/// * Nothing saved, or a saved family that is gone: the preferred family
///   when this image has it, else the builtin font.
///
/// Windows with medical widgets are unaffected whatever this returns: they
/// are always drawn in the builtin font (`ui_markup::window_is_medical`).
pub fn initial_default(persisted: Option<&str>, has_family: impl Fn(&str) -> bool) -> &str {
    let saved = persisted.map_or("", str::trim);
    if saved == BUILTIN_NAME {
        return BUILTIN_NAME;
    }
    let chosen = resolve_default(saved, &has_family);
    if chosen != BUILTIN_NAME {
        chosen
    } else if has_family(PREFERRED_FAMILY) {
        PREFERRED_FAMILY
    } else {
        BUILTIN_NAME
    }
}

/// The default after `removed`'s pack files were deleted.
/// `still_available` = the family can still be drawn (an embedded pack of
/// the same name takes over).
pub fn default_after_remove<'a>(default: &'a str, removed: &str, still_available: bool) -> &'a str {
    if default != removed || still_available {
        default
    } else {
        BUILTIN_NAME
    }
}
