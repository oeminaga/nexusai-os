//! `YYYY-MM-DDTHH:MMZ`, UTC, held as minutes since 1970.  One spelling only.

use alloc::string::String;

const FORM: &[u8; 17] = b"dddd-dd-ddTdd:ddZ";

fn days_in_month(year: u64, month: u64) -> u64 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a date from 1970 on (Howard Hinnant's
/// `days_from_civil`).
fn days(year: u64, month: u64, day: u64) -> u64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y / 400;
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

#[must_use]
pub fn parse_minutes(text: &str) -> Option<u64> {
    let b = text.as_bytes();
    let fits = b.len() == FORM.len()
        && b.iter().zip(FORM).all(|(c, f)| match f {
            b'd' => c.is_ascii_digit(),
            _ => c == f,
        });
    if !fits {
        return None;
    }
    let n =
        |r: core::ops::Range<usize>| b[r].iter().fold(0u64, |a, c| a * 10 + u64::from(c - b'0'));
    let (y, mo, d, h, mi) = (n(0..4), n(5..7), n(8..10), n(11..13), n(14..16));
    if y < 1970
        || !(1..=12).contains(&mo)
        || d == 0
        || d > days_in_month(y, mo)
        || h > 23
        || mi > 59
    {
        return None;
    }
    Some(days(y, mo, d) * 1440 + h * 60 + mi)
}

#[must_use]
pub fn format_minutes(minutes: u64) -> String {
    let z = minutes / 1440 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    alloc::format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}Z",
        minutes / 60 % 24,
        minutes % 60
    )
}
