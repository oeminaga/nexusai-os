//! Reference ranges beside laboratory values (2026-12-23).
//!
//! Pure leaf.  The laboratory's own range, sent with the result, always comes
//! first; the device places the value in it by arithmetic, never the model.
//! Without one, a published general range for ADULTS is shown with its source
//! and nothing is concluded from it: the device may not know the age, a
//! pregnancy or the method of the test.
//! Data and source: `assets/medical/lab_ranges.txt`.

use alloc::string::String;
use core::fmt::Write as _;

const TABLE: &str = include_str!("../../assets/medical/lab_ranges.txt");

/// Label of the laboratory's own range in a record line.
pub const LAB: &str = "lab range";
/// Label of a range of the table.
pub const GENERAL: &str = "general adult range";
const SOURCE: &str = "ABIM 2026-01";

/// Shown once with every page that holds a range of the table.
pub const NOTICE: &str = "general adult range: American Board of Internal Medicine, Laboratory Tests Reference Ranges, January 2026 (abim.org); not this laboratory's own, and not reviewed for this device";

/// Do these record lines need [`NOTICE`]?
pub fn needs_notice<'a>(mut lines: impl Iterator<Item = &'a str>) -> bool {
    lines.any(|l| parts(l).any(|p| label(p) == GENERAL))
}

/// The labelled parts of a record line.
fn parts(line: &str) -> impl Iterator<Item = &str> {
    line.split("  ")
}

fn label(part: &str) -> &str {
    part.split_once('=').map_or("", |(k, _)| k)
}

#[must_use]
pub fn is_range(part: &str) -> bool {
    matches!(label(part), LAB | GENERAL)
}

/// A record line without its ranges.
#[must_use]
pub fn without(line: &str) -> String {
    let mut o = String::new();
    for p in parts(line).filter(|p| !is_range(p)) {
        if !o.is_empty() {
            o.push_str("  ");
        }
        o.push_str(p);
    }
    o
}

/// [`without`] for a page of records.
#[must_use]
pub fn without_all(lines: &str) -> String {
    let mut o = String::new();
    for l in lines.lines() {
        o.push_str(&without(l));
        o.push('\n');
    }
    o
}

/// Where the device placed the value of a record line, when it did.
#[must_use]
pub fn placed(line: &str) -> Option<&str> {
    let range = parts(line).find(|p| label(p) == LAB)?;
    let at = range.rsplit_once(": ")?.1;
    matches!(at, "below" | "within" | "above").then_some(at)
}

/// A plain decimal in millionths.  `None`: another form (`1e3`), not guessed.
fn millionths(s: &str) -> Option<i128> {
    let (neg, s) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    let digits = |t: &str| t.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || whole.len() > 18 || frac.len() > 6 || !digits(whole) || !digits(frac) {
        return None;
    }
    let mut n: i128 = whole.parse().ok()?;
    for i in 0..6 {
        n = n * 10 + i128::from(frac.as_bytes().get(i).map_or(0, |b| b - b'0'));
    }
    Some(if neg { -n } else { n })
}

/// Where `value` lies.  The limits belong to the range.
#[must_use]
pub fn place(value: &str, low: Option<&str>, high: Option<&str>) -> Option<&'static str> {
    let v = millionths(value)?;
    let (low, high) = (low.map(millionths), high.map(millionths));
    // A limit that cannot be read: no verdict.
    if low == Some(None) || high == Some(None) || (low.is_none() && high.is_none()) {
        return None;
    }
    Some(if low.flatten().is_some_and(|l| v < l) {
        "below"
    } else if high.flatten().is_some_and(|h| v > h) {
        "above"
    } else {
        "within"
    })
}

/// `3.5 to 5.0`, `up to 0.8`, `from 60`.
#[must_use]
pub fn span(low: Option<&str>, high: Option<&str>) -> Option<String> {
    match (low, high) {
        (Some(l), Some(h)) => Some(alloc::format!("{l} to {h}")),
        (None, Some(h)) => Some(alloc::format!("up to {h}")),
        (Some(l), None) => Some(alloc::format!("from {l}")),
        (None, None) => None,
    }
}

/// `mmol/l` is `mmol/L`, and there are two micro signs.
#[must_use]
pub fn same_unit(a: &str, b: &str) -> bool {
    let plain = |c: char| match c {
        'µ' | 'μ' => 'u',
        c => c.to_ascii_lowercase(),
    };
    !a.is_empty() && a.chars().map(plain).eq(b.chars().map(plain))
}

/// `s` times 10 to the `n`, by moving the point.
fn shift(s: &str, n: i32) -> String {
    if n == 0 {
        return s.into();
    }
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    let mut d = alloc::format!("{whole}{frac}");
    let mut point = whole.len() as i32 + n;
    while point < 1 {
        d.insert(0, '0');
        point += 1;
    }
    while (d.len() as i32) < point {
        d.push('0');
    }
    let (w, f) = d.split_at(point as usize);
    let w = w.trim_start_matches('0');
    let mut o = String::from(if w.is_empty() { "0" } else { w });
    if !f.is_empty() {
        o.push('.');
        o.push_str(f);
    }
    o
}

/// The general range for a LOINC code in the record's own unit, ready to
/// show.  `None`: no row, or a unit the row does not have.
#[must_use]
pub fn general(loinc: &str, unit: &str) -> Option<String> {
    let row = TABLE
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.split('|').map(str::trim))
        .find(|c| {
            c.clone()
                .next()
                .is_some_and(|codes| codes.split(' ').any(|k| k == loinc))
        })?;
    let mut c = row.skip(1);
    let (name, ranges, units) = (c.next()?, c.next()?, c.next()?);
    let by = units.split(' ').find_map(|u| {
        let (u, by) = u.split_once(':').unwrap_or((u, "0"));
        same_unit(u, unit).then(|| by.parse().ok()).flatten()
    })?;
    let one = |r: &str| {
        let (l, h) = r.trim().split_once("..")?;
        let lim = |s: &str| (!s.is_empty()).then(|| shift(s, by));
        span(lim(l).as_deref(), lim(h).as_deref())
    };
    let mut o = String::new();
    match ranges.split_once('/') {
        Some((w, m)) => {
            let _ = write!(o, "women {}, men {}", one(w)?, one(m)?);
        }
        None => o = one(ranges)?,
    }
    let _ = write!(o, " {unit}");
    if name.ends_with("fasting") {
        o.push_str(", fasting");
    }
    let _ = write!(o, " ({SOURCE})");
    Some(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_general_range_comes_in_the_records_unit() {
        for (code, unit, want) in [
            ("2823-3", "mmol/L", "3.5 to 5.0 mmol/L (ABIM 2026-01)"),
            (
                "718-7",
                "g/dl",
                "women 12 to 16, men 14 to 18 g/dl (ABIM 2026-01)",
            ),
            (
                "718-7",
                "g/L",
                "women 120 to 160, men 140 to 180 g/L (ABIM 2026-01)",
            ),
            (
                "4544-3",
                "L/L",
                "women 0.37 to 0.47, men 0.42 to 0.50 L/L (ABIM 2026-01)",
            ),
            ("1988-5", "mg/L", "up to 8 mg/L (ABIM 2026-01)"),
            ("6690-2", "/µL", "4000 to 11000 /µL (ABIM 2026-01)"),
            ("3255-7", "g/L", "2.00 to 4.00 g/L (ABIM 2026-01)"),
            ("1558-6", "mg/dL", "70 to 99 mg/dL, fasting (ABIM 2026-01)"),
        ] {
            assert_eq!(general(code, unit).as_deref(), Some(want));
        }
        // Another unit, no unit, a glucose that may not be fasting, no code.
        for (code, unit) in [
            ("2160-0", "umol/L"),
            ("2823-3", ""),
            ("2345-7", "mg/dL"),
            ("", ""),
        ] {
            assert_eq!(general(code, unit), None);
        }
    }

    #[test]
    fn every_row_reads() {
        let mut seen = std::vec::Vec::new();
        for l in TABLE.lines().filter(|l| !l.starts_with('#')) {
            let c: std::vec::Vec<&str> = l.split('|').map(str::trim).collect();
            assert_eq!(c.len(), 4, "{l}");
            for code in c[0].split(' ') {
                assert!(!seen.contains(&code), "{code} twice");
                seen.push(code);
                for u in c[3].split(' ') {
                    let u = u.split(':').next().unwrap();
                    assert!(general(code, u).is_some(), "{l}: {u}");
                }
            }
            for r in c[2].split('/') {
                let (lo, hi) = r.trim().split_once("..").unwrap();
                let hi = millionths(hi).unwrap();
                assert!(lo.is_empty() || millionths(lo).unwrap() < hi, "{l}");
            }
        }
        assert!(seen.len() > 40);
    }

    #[test]
    fn a_value_is_placed_by_arithmetic() {
        let k = |v| place(v, Some("3.5"), Some("5.0"));
        assert_eq!(k("3.49"), Some("below"));
        assert_eq!(k("3.50"), Some("within"));
        assert_eq!(k("5"), Some("within"));
        assert_eq!(k("5.01"), Some("above"));
        assert_eq!(k("10.0"), Some("above"), "not compared as text");
        for v in ["", "1e3", "abc", "4,1", "."] {
            assert_eq!(k(v), None, "{v}");
        }
        assert_eq!(place("-3", Some("-2"), Some("2")), Some("below"));
        assert_eq!(place("7", None, Some("8")), Some("within"));
        assert_eq!(place("7", Some("x"), Some("8")), None);
        assert_eq!(place("7", None, None), None);
    }

    #[test]
    fn ranges_are_told_from_the_record() {
        let l =
            "id=o1  Potassium  value=4.10 mmol/L  lab range=3.5 to 5.0 mmol/L: within  time=2026";
        assert_eq!(without(l), "id=o1  Potassium  value=4.10 mmol/L  time=2026");
        assert_eq!(placed(l), Some("within"));
        assert_eq!(placed("K  lab range=note: x"), None);
        assert!(!needs_notice([l].into_iter()));
        assert!(needs_notice(
            ["x  general adult range=1 to 2 g/L (ABIM 2026-01)"].into_iter()
        ));
    }
}
