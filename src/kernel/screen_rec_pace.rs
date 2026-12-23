//! `rec screen` pacing, and the start arguments of `rec screen|source` (2026-12-22, owner request:
//! follow the screen's own rate, and stop after a given time).  Pure leaf,
//! host tested in `tests/capture_tests.rs`.
//!
//! `auto` asks the recorder what it saw: a frame equal to the one before is
//! not stored and the next look waits longer; a changed frame brings the
//! short interval back.  No drawing path has to report "I drew", so a new
//! one can never be missed.  The encoder's tick budget is still the real
//! limit (a few frames per second at 1080p); `AUTO_MAX_FPS` is only a ceiling.

/// Most frames one recording stores.
pub const MAX_FRAMES: u32 = 3600;
/// Highest fixed rate.
pub const MAX_FPS: u16 = 10;
/// `rec source` without a rate.
pub const SOURCE_FPS: u16 = 2;
pub const AUTO_MAX_FPS: u16 = 30;
/// Longest wait between two looks at a screen that does not change: the
/// first change after a quiet spell shows at most this late.
pub const AUTO_IDLE_MS: u64 = 500;
pub const MAX_SECS: u32 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rate {
    Auto,
    Fixed(u16),
}

impl Rate {
    /// The nominal rate for the file header.
    #[must_use]
    pub fn nominal(self) -> u16 {
        match self {
            Rate::Auto => AUTO_MAX_FPS,
            Rate::Fixed(f) => f.clamp(1, MAX_FPS),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgError {
    /// Not a rate, not a time, or one of them given twice.
    Usage,
    /// 0, or over `MAX_SECS`.
    Duration,
    /// This fixed rate reaches `MAX_FRAMES` after the given seconds.
    TooLong(u32),
}

/// `30s`, `5m`, `1h` -> seconds.  `None` = not a time.
fn secs(tok: &str) -> Option<u32> {
    let unit = match tok.as_bytes().last()? {
        b's' => 1,
        b'm' => 60,
        b'h' => 3600,
        _ => return None,
    };
    let n = &tok[..tok.len() - 1];
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(n.parse::<u32>().unwrap_or(u32::MAX).saturating_mul(unit))
}

/// `[auto|<fps>] [<n>s|<n>m|<n>h]`, either order; nothing = `auto`, no end.
/// A rate above `MAX_FPS` is lowered to it, as before.
///
/// # Errors
/// See `ArgError`.
pub fn parse_start(args: &str) -> Result<(Rate, Option<u32>), ArgError> {
    parse(args, Rate::Auto)
}

/// `rec source start`: the same, but a fixed rate only (it already takes new
/// camera frames only); nothing = `SOURCE_FPS`, no end.
///
/// # Errors
/// See `ArgError`.
pub fn parse_source_start(args: &str) -> Result<(u16, Option<u32>), ArgError> {
    match parse(args, Rate::Fixed(SOURCE_FPS))? {
        (Rate::Fixed(f), secs) => Ok((f, secs)),
        (Rate::Auto, _) => Err(ArgError::Usage),
    }
}

fn parse(args: &str, default: Rate) -> Result<(Rate, Option<u32>), ArgError> {
    let (mut rate, mut dur) = (None, None);
    for tok in args.split_ascii_whitespace() {
        if let Some(s) = secs(tok) {
            if dur.replace(s).is_some() {
                return Err(ArgError::Usage);
            }
            continue;
        }
        let r = if tok == "auto" {
            Rate::Auto
        } else if tok.bytes().all(|b| b.is_ascii_digit()) {
            // All digits, so the only error is "too large".
            Rate::Fixed(tok.parse().unwrap_or(u16::MAX).clamp(1, MAX_FPS))
        } else {
            return Err(ArgError::Usage);
        };
        if rate.replace(r).is_some() {
            return Err(ArgError::Usage);
        }
    }
    let rate = rate.unwrap_or(default);
    if let Some(s) = dur {
        if s == 0 || s > MAX_SECS {
            return Err(ArgError::Duration);
        }
        if let Rate::Fixed(f) = rate {
            let most = MAX_FRAMES / u32::from(f);
            if s > most {
                return Err(ArgError::TooLong(most));
            }
        }
    }
    Ok((rate, dur))
}

/// `auto`: wait from the start of one look to the start of the next.
/// `left_ms` = time to the set end; the frames still allowed are spread over
/// it, so a long recording of a busy screen reaches its end.
#[must_use]
pub fn auto_wait(prev_ms: u64, changed: bool, left_ms: Option<u64>, frames: u32) -> u64 {
    let left = u64::from(MAX_FRAMES.saturating_sub(frames)).max(1);
    let floor = left_ms
        .map_or(0, |ms| ms.div_ceil(left))
        .max(1000 / u64::from(AUTO_MAX_FPS));
    if changed {
        floor
    } else {
        (prev_ms * 2).clamp(floor, AUTO_IDLE_MS.max(floor))
    }
}
