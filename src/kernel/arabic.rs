//! Minimal Arabic text shaping + bidi reordering for the framebuffer renderer.
//!
//! Arabic letters change shape by position (isolated / initial / medial / final)
//! and the script runs right-to-left.  Unicode's Arabic Presentation Forms-B
//! block (U+FE70..FEFF) already contains the connected glyphs and GNU Unifont
//! ships them, so shaping here is: (1) pick each letter's positional form from
//! its joining context, (2) fuse lam+alef into its ligature, (3) reorder to
//! visual order (RTL run reversal with a simple base-direction bidi pass).
//!
//! Scope: contextual forms + lam-alef + RTL/LTR run reordering.  NOT done:
//! full UAX#9 bidi (nested levels, neutral resolution), combining-mark stacking
//! (unvocalized text has none), Arabic-Indic digit LTR handling.

use alloc::vec::Vec;

// 2026-10-29 (IEC 62304 §5.5.2): variant names follow the Unicode Arabic
// joining-type vocabulary (Dual/Right/NonJoining) — keep the spec names.
#[allow(clippy::enum_variant_names)]
#[derive(Clone, Copy, PartialEq)]
enum Joining {
    Dual,
    Right,
    NonJoining,
}

/// Returns `(joining, [isolated, final, initial, medial])` for an Arabic base
/// letter.  For Right-joining letters the initial/medial slots mirror
/// isolated/final (those forms are never selected).
fn letter_info(cp: u32) -> Option<(Joining, [u32; 4])> {
    use Joining::{Dual, NonJoining, Right};
    // Dual-joining: the 4 forms are 4 consecutive codepoints (iso, fin, ini, med).
    let d = |iso: u32| (Dual, [iso, iso + 1, iso + 2, iso + 3]);
    // Right-joining: only isolated + final exist.
    let r = |iso: u32, fin: u32| (Right, [iso, fin, iso, fin]);
    Some(match cp {
        0x0621 => (NonJoining, [0xFE80, 0xFE80, 0xFE80, 0xFE80]), // hamza
        0x0622 => r(0xFE81, 0xFE82),                              // alef madda
        0x0623 => r(0xFE83, 0xFE84),                              // alef hamza above
        0x0624 => r(0xFE85, 0xFE86),                              // waw hamza
        0x0625 => r(0xFE87, 0xFE88),                              // alef hamza below
        0x0626 => d(0xFE89),                                      // yeh hamza
        0x0627 => r(0xFE8D, 0xFE8E),                              // alef
        0x0628 => d(0xFE8F),                                      // beh
        0x0629 => r(0xFE93, 0xFE94),                              // teh marbuta
        0x062A => d(0xFE95),                                      // teh
        0x062B => d(0xFE99),                                      // theh
        0x062C => d(0xFE9D),                                      // jeem
        0x062D => d(0xFEA1),                                      // hah
        0x062E => d(0xFEA5),                                      // khah
        0x062F => r(0xFEA9, 0xFEAA),                              // dal
        0x0630 => r(0xFEAB, 0xFEAC),                              // thal
        0x0631 => r(0xFEAD, 0xFEAE),                              // reh
        0x0632 => r(0xFEAF, 0xFEB0),                              // zain
        0x0633 => d(0xFEB1),                                      // seen
        0x0634 => d(0xFEB5),                                      // sheen
        0x0635 => d(0xFEB9),                                      // sad
        0x0636 => d(0xFEBD),                                      // dad
        0x0637 => d(0xFEC1),                                      // tah
        0x0638 => d(0xFEC5),                                      // zah
        0x0639 => d(0xFEC9),                                      // ain
        0x063A => d(0xFECD),                                      // ghain
        0x0641 => d(0xFED1),                                      // feh
        0x0642 => d(0xFED5),                                      // qaf
        0x0643 => d(0xFED9),                                      // kaf
        0x0644 => d(0xFEDD),                                      // lam
        0x0645 => d(0xFEE1),                                      // meem
        0x0646 => d(0xFEE5),                                      // noon
        0x0647 => d(0xFEE9),                                      // heh
        0x0648 => r(0xFEED, 0xFEEE),                              // waw
        0x0649 => r(0xFEEF, 0xFEF0),                              // alef maksura
        0x064A => d(0xFEF1),                                      // yeh
        _ => return None,
    })
}

fn joining_of(cp: u32) -> Joining {
    letter_info(cp).map_or(Joining::NonJoining, |(j, _)| j)
}

/// Can connect on its LEFT side (to the following letter) — dual-joining only.
fn connects_left(j: Joining) -> bool {
    j == Joining::Dual
}

/// Can connect on its RIGHT side (to the preceding letter) — dual or right.
fn connects_right(j: Joining) -> bool {
    matches!(j, Joining::Dual | Joining::Right)
}

/// Isolated lam-alef ligature codepoint for `lam + <alef variant>` (the final
/// form is +1).  None if the following char is not an alef that ligates.
fn lam_alef_ligature(alef: u32) -> Option<u32> {
    Some(match alef {
        0x0627 => 0xFEFB, // lam + alef
        0x0622 => 0xFEF5, // lam + alef madda
        0x0623 => 0xFEF7, // lam + alef hamza above
        0x0625 => 0xFEF9, // lam + alef hamza below
        _ => return None,
    })
}

/// Arabic combining marks (harakat etc.) — transparent to joining.
fn is_transparent(cp: u32) -> bool {
    matches!(cp, 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06ED | 0x0610..=0x061A)
}

/// Nearest previous Arabic letter codepoint (skipping transparent marks), or
/// None if the previous non-mark character is not an Arabic letter.
fn prev_letter(chars: &[char], i: usize) -> Option<u32> {
    let mut k = i;
    while k > 0 {
        k -= 1;
        let cp = chars[k] as u32;
        if is_transparent(cp) {
            continue;
        }
        return letter_info(cp).map(|_| cp);
    }
    None
}

fn next_letter(chars: &[char], i: usize) -> Option<u32> {
    let mut k = i + 1;
    while k < chars.len() {
        let cp = chars[k] as u32;
        if is_transparent(cp) {
            k += 1;
            continue;
        }
        return letter_info(cp).map(|_| cp);
    }
    None
}

pub fn contains_arabic(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        (0x0600..=0x06FF).contains(&u) || (0xFB50..=0xFEFF).contains(&u)
    })
}

fn is_rtl_char(c: char) -> bool {
    let u = c as u32;
    (0x0600..=0x06FF).contains(&u)
        || (0x0750..=0x077F).contains(&u)
        || (0xFB50..=0xFEFF).contains(&u)
        || (0x0590..=0x05FF).contains(&u) // Hebrew
}

fn is_ltr_char(c: char) -> bool {
    matches!(c, 'a'..='z' | 'A'..='Z' | '0'..='9')
}

fn strong_is_rtl(chars: &[char]) -> bool {
    for &c in chars {
        if is_rtl_char(c) {
            return true;
        }
        if c.is_ascii_alphabetic() {
            return false;
        }
    }
    false
}

/// Apply positional forms + lam-alef ligatures in LOGICAL order.
fn shape_logical(s: &str) -> Vec<char> {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out: Vec<char> = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        let cp = chars[i] as u32;

        // lam + alef ligature.
        if cp == 0x0644 && i + 1 < n {
            if let Some(lig_iso) = lam_alef_ligature(chars[i + 1] as u32) {
                let right_join =
                    prev_letter(&chars, i).is_some_and(|p| connects_left(joining_of(p)));
                let form = if right_join { lig_iso + 1 } else { lig_iso };
                out.push(char::from_u32(form).unwrap_or(chars[i]));
                i += 2;
                continue;
            }
        }

        if let Some((j, forms)) = letter_info(cp) {
            let right_join = prev_letter(&chars, i).is_some_and(|p| connects_left(joining_of(p)))
                && connects_right(j);
            let left_join = next_letter(&chars, i).is_some_and(|nx| connects_right(joining_of(nx)))
                && connects_left(j);
            let idx = match (right_join, left_join) {
                (true, true) => 3,   // medial
                (true, false) => 1,  // final
                (false, true) => 2,  // initial
                (false, false) => 0, // isolated
            };
            out.push(char::from_u32(forms[idx]).unwrap_or(chars[i]));
        } else {
            out.push(chars[i]);
        }
        i += 1;
    }
    out
}

/// Reverse each maximal run of characters matching `pred`, in place.
fn reverse_runs(v: &mut [char], pred: impl Fn(char) -> bool) {
    let mut i = 0;
    while i < v.len() {
        if pred(v[i]) {
            let start = i;
            while i < v.len() && pred(v[i]) {
                i += 1;
            }
            v[start..i].reverse();
        } else {
            i += 1;
        }
    }
}

/// Shape `s` and return the glyph codepoints in VISUAL (left-to-right) order,
/// ready to render with a left-to-right advance.
pub fn shape(s: &str) -> Vec<char> {
    let logical = shape_logical(s);
    if strong_is_rtl(&logical) {
        // Base RTL: reverse everything, then restore embedded LTR runs.
        let mut out: Vec<char> = logical.iter().rev().copied().collect();
        reverse_runs(&mut out, is_ltr_char);
        out
    } else {
        // Base LTR: keep order, reverse embedded RTL (Arabic) runs.
        let mut out = logical;
        reverse_runs(&mut out, is_rtl_char);
        out
    }
}
