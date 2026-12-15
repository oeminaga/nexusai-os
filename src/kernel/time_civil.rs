//! Pure proleptic-Gregorian UTC calendar math and wire formatters for the
//! kernel time service (UCF TIME-001).
//!
//! Why one module (gap review 2026-09-29, platform-boot-time-power-03/-v02):
//! four private calendars had drifted apart — ntp.rs walked years from 1970
//! with a dead "leap seconds" line, hl7.rs and mllp.rs walked from a fake
//! 2026-01-01 boot epoch, `https_client.rs` used Hinnant's algorithm.  This
//! file is the single tested implementation (Howard Hinnant,
//! "chrono-Compatible Low-Level Date Algorithms", `days_from_civil` /
//! `civil_from_days`).  No kernel imports: `tests/kernel_unit_tests.rs` mounts it.

/// Seconds in a civil day (UTC, no leap seconds — POSIX time).
pub const SECS_PER_DAY: u64 = 86_400;
/// Largest year the fixed-width formatters can render (4 digits).
pub const MAX_YEAR: u32 = 9999;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: u32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

pub const fn is_leap(year: u32) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

pub const fn days_in_month(year: u32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Days since 1970-01-01 → (year, month 1..=12, day 1..=31).
pub fn civil_from_days(days: u64) -> (u32, u8, u8) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let y = (era * 400 + yoe + u64::from(m <= 2)) as u32;
    (y, m, d)
}

/// (year ≥ 1970, month, day) → days since 1970-01-01; `None` for any
/// impossible date (Feb 29 in a common year, month 13, day 0, …).
pub fn days_from_civil(year: u32, month: u8, day: u8) -> Option<u64> {
    if year < 1970 || month == 0 || month > 12 || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let y = u64::from(year) - u64::from(month <= 2);
    let era = y / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 {
        u64::from(month) - 3
    } else {
        u64::from(month) + 9
    };
    let doy = (153 * mp + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

pub fn civil_from_unix(secs: u64) -> Civil {
    let (year, month, day) = civil_from_days(secs / SECS_PER_DAY);
    let sod = secs % SECS_PER_DAY;
    Civil {
        year,
        month,
        day,
        hour: (sod / 3_600) as u8,
        minute: ((sod % 3_600) / 60) as u8,
        second: (sod % 60) as u8,
    }
}

pub fn unix_from_civil(c: &Civil) -> Option<u64> {
    if c.hour > 23 || c.minute > 59 || c.second > 59 {
        return None;
    }
    let days = days_from_civil(c.year, c.month, c.day)?;
    Some(
        days * SECS_PER_DAY
            + u64::from(c.hour) * 3_600
            + u64::from(c.minute) * 60
            + u64::from(c.second),
    )
}

/// Day of week, 0 = Sunday (Linux `tm_wday`; the HYM8563 WEEKDAY register).
pub fn weekday(secs: u64) -> u8 {
    ((secs / SECS_PER_DAY + 4) % 7) as u8
}

fn put_digits(out: &mut [u8], mut v: u32) {
    let mut i = out.len();
    while i > 0 {
        i -= 1;
        out[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` (RFC 3339 / ISO 8601, UTC).
pub fn iso8601_utc(secs: u64) -> [u8; 20] {
    let c = civil_from_unix(secs);
    let mut o = *b"0000-00-00T00:00:00Z";
    put_digits(&mut o[0..4], c.year.min(MAX_YEAR));
    put_digits(&mut o[5..7], u32::from(c.month));
    put_digits(&mut o[8..10], u32::from(c.day));
    put_digits(&mut o[11..13], u32::from(c.hour));
    put_digits(&mut o[14..16], u32::from(c.minute));
    put_digits(&mut o[17..19], u32::from(c.second));
    o
}

/// HL7 v2.5.1 DTM `YYYYMMDDHHMMSS+0000`.  The explicit UTC offset stops a
/// receiver from interpreting the value as local time.
pub fn hl7_dtm_utc(secs: u64) -> [u8; 19] {
    let c = civil_from_unix(secs);
    let mut o = *b"00000000000000+0000";
    put_digits(&mut o[0..4], c.year.min(MAX_YEAR));
    put_digits(&mut o[4..6], u32::from(c.month));
    put_digits(&mut o[6..8], u32::from(c.day));
    put_digits(&mut o[8..10], u32::from(c.hour));
    put_digits(&mut o[10..12], u32::from(c.minute));
    put_digits(&mut o[12..14], u32::from(c.second));
    o
}

/// AWS `SigV4` / GCS pair: (`YYYYMMDD`, `YYYYMMDDTHHMMSSZ`).
pub fn sigv4_datetime(secs: u64) -> ([u8; 8], [u8; 16]) {
    let c = civil_from_unix(secs);
    let mut d = *b"00000000";
    put_digits(&mut d[0..4], c.year.min(MAX_YEAR));
    put_digits(&mut d[4..6], u32::from(c.month));
    put_digits(&mut d[6..8], u32::from(c.day));
    let mut dt = *b"00000000T000000Z";
    dt[..8].copy_from_slice(&d);
    put_digits(&mut dt[9..11], u32::from(c.hour));
    put_digits(&mut dt[11..13], u32::from(c.minute));
    put_digits(&mut dt[13..15], u32::from(c.second));
    (d, dt)
}

fn digits(s: &[u8]) -> Option<u32> {
    let mut v = 0u32;
    for &c in s {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v * 10 + u32::from(c - b'0');
    }
    Some(v)
}

/// Parse exactly `YYYY-MM-DDTHH:MM:SSZ` (the operator `time set` format).
/// Anything else — offsets, missing `Z`, trailing bytes, impossible dates —
/// is refused rather than guessed.
pub fn parse_iso8601_utc(s: &[u8]) -> Option<u64> {
    if s.len() != 20
        || s[4] != b'-'
        || s[7] != b'-'
        || s[10] != b'T'
        || s[13] != b':'
        || s[16] != b':'
        || s[19] != b'Z'
    {
        return None;
    }
    let c = Civil {
        year: digits(&s[0..4])?,
        month: digits(&s[5..7])? as u8,
        day: digits(&s[8..10])? as u8,
        hour: digits(&s[11..13])? as u8,
        minute: digits(&s[14..16])? as u8,
        second: digits(&s[17..19])? as u8,
    };
    unix_from_civil(&c)
}
