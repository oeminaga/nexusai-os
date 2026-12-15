//! Display text made on the MCU side (spec section 7, "display token").
//!
//! On the ICU monitor the MCU sends numbers as ready-to-draw strings and the
//! host draws them verbatim, so what the host reports having drawn can be
//! compared with what was sent.  Formatting and unit conversion therefore
//! live here, as no-alloc ports of the kernel leaves:
//!
//! - [`fmt_x10`]      = `vitals_bus::fmt_x10`
//! - [`convert`]      = `medical_units::UnitView::convert`
//! - [`display_safe`] = `vitals_bus::display_safe`
//!
//! They must stay equal bit for bit: `tests/medical_gui_tests.rs`
//! (`safety_link_parity`) sweeps them against the real kernel functions.  If
//! you change one side, change the other in the same commit.

use crate::table::AltDef;

/// Longest output of [`fmt_x10`] is `-214748364.800` (14 bytes).
pub const TEXT_BUF: usize = 16;

/// Longest alarm text on the wire (`msg::MAX_ALARM_TEXT`).
pub const ALARM_TEXT_BUF: usize = 32;

struct Out<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl Out<'_> {
    /// Appends if there is room; returns whether it did.
    fn push(&mut self, bytes: &[u8]) -> bool {
        let end = self.len + bytes.len();
        match self.buf.get_mut(self.len..end) {
            Some(slot) => {
                slot.copy_from_slice(bytes);
                self.len = end;
                true
            }
            None => false,
        }
    }

    fn push_u32(&mut self, v: u32) {
        let mut div = 1_000_000_000u32;
        let mut started = false;
        while div > 0 {
            let digit = (v / div) % 10;
            if digit != 0 || started || div == 1 {
                // `digit` is 0..=9.
                self.push(&[b'0' + u8::try_from(digit).unwrap_or(0)]);
                started = true;
            }
            div /= 10;
        }
    }
}

fn as_str(buf: &[u8], len: usize) -> &str {
    core::str::from_utf8(buf.get(..len).unwrap_or(&[])).unwrap_or("")
}

/// x10 fixed point -> text with `digits` decimals.  The value carries one
/// decimal: zero digits round half away from zero (`72.5` -> `73`), more
/// digits print trailing zeros.  `digits` above 3 is treated as 3 (the
/// catalog uses 0 and 1) so the buffer can never overflow.
pub fn fmt_x10(v_x10: i32, digits: u8, out: &mut [u8; TEXT_BUF]) -> &str {
    let mut o = Out {
        buf: out.as_mut_slice(),
        len: 0,
    };
    fmt_into(&mut o, v_x10, digits);
    let len = o.len;
    as_str(out, len)
}

fn fmt_into(o: &mut Out<'_>, v_x10: i32, digits: u8) {
    let neg = v_x10 < 0;
    let a = v_x10.unsigned_abs();
    if digits == 0 {
        let rounded = (a + 5) / 10;
        if neg && rounded != 0 {
            o.push(b"-");
        }
        o.push_u32(rounded);
    } else {
        if neg {
            o.push(b"-");
        }
        o.push_u32(a / 10);
        o.push(b".");
        o.push_u32(a % 10);
        for _ in 1..digits.min(3) {
            o.push(b"0");
        }
    }
}

/// One alarm-bar entry, `SpO2 LOW 86 < 90` (= `vitals_bus::alarm_text`).
/// With a unit alternative both numbers are converted and its label is
/// appended (`NIBP LOW 10.7 < 12.0 kPa`), and the alternative's digits are
/// used instead of `digits`.  Text beyond the wire cap is cut at a character
/// boundary; a cut text still names the signal and the direction first.
pub fn alarm_text<'a>(
    label: &str,
    value_x10: i32,
    limit_x10: i32,
    low: bool,
    digits: u8,
    alt: Option<&AltDef>,
    out: &'a mut [u8; ALARM_TEXT_BUF],
) -> &'a str {
    let (value, limit, digits) = match alt {
        Some(a) => (convert(value_x10, a), convert(limit_x10, a), a.digits),
        None => (value_x10, limit_x10, digits),
    };
    let mut o = Out {
        buf: out.as_mut_slice(),
        len: 0,
    };
    push_str(&mut o, label);
    o.push(if low { b" LOW " } else { b" HIGH " });
    fmt_into(&mut o, value, digits);
    o.push(if low { b" < " } else { b" > " });
    fmt_into(&mut o, limit, digits);
    if let Some(a) = alt {
        o.push(b" ");
        push_str(&mut o, a.label);
    }
    let len = o.len;
    as_str(out, len)
}

/// Appends as many whole characters of `s` as fit.
fn push_str(o: &mut Out<'_>, s: &str) {
    for c in s.chars() {
        let mut utf8 = [0u8; 4];
        if !o.push(c.encode_utf8(&mut utf8).as_bytes()) {
            break;
        }
    }
}

/// Catalog-unit x10 value -> display-unit x10 value: half away from zero,
/// saturating at the `i32` range.  A table entry with a zero denominator
/// (which the generator never emits) leaves the value unchanged.
pub fn convert(v_x10: i32, alt: &AltDef) -> i32 {
    if alt.den == 0 {
        return v_x10;
    }
    let n = i64::from(v_x10).saturating_mul(alt.num);
    let half = alt.den / 2;
    let q = if n >= 0 {
        n.saturating_add(half) / alt.den
    } else {
        (n.saturating_neg().saturating_add(half) / alt.den).saturating_neg()
    };
    let out = q.saturating_add(i64::from(alt.add_x10));
    i32::try_from(out).unwrap_or(if out < 0 { i32::MIN } else { i32::MAX })
}

/// The kernel's one mapping for glyphs a device font may lack: the degree
/// sign is dropped, micro (either code point) becomes `u`, the middle dot
/// `-`.  Output longer than the buffer is cut at a character boundary.
pub fn display_safe<'a>(s: &str, out: &'a mut [u8; TEXT_BUF]) -> &'a str {
    let mut o = Out {
        buf: out.as_mut_slice(),
        len: 0,
    };
    for c in s.chars() {
        let mapped = match c {
            '\u{b0}' => continue,
            '\u{b5}' | '\u{3bc}' => 'u',
            '\u{b7}' => '-',
            c => c,
        };
        let mut utf8 = [0u8; 4];
        if !o.push(mapped.encode_utf8(&mut utf8).as_bytes()) {
            break;
        }
    }
    let len = o.len;
    as_str(out, len)
}
