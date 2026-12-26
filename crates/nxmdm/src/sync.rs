//! The check-in with the hospital's certificate service: what is asked, how
//! an answer is read and when the next one is due.  No I/O.

use alloc::string::String;
use alloc::vec::Vec;

use crate::profile;

/// Check-in period while the device sits at its idle prompt.
pub const PERIOD_PROMPT_S: u64 = 15 * 60;
/// Check-in period while an app is open: a slow server holds the screen.
pub const PERIOD_APP_S: u64 = 6 * 60 * 60;
/// First wait after a failure; it doubles up to `BACKOFF_CAP_S`.
pub const BACKOFF_START_S: u64 = 60;
pub const BACKOFF_CAP_S: u64 = 6 * 60 * 60;
/// A changed report waits this long, so that several changes are one report.
pub const REPORT_SETTLE_S: u64 = 30;
/// An unchanged report is sent again after this.
pub const REPORT_REPEAT_S: u64 = 24 * 60 * 60;
/// Largest report the service takes.
pub const MAX_REPORT: usize = 32 * 1024;
/// Largest signature file of a profile.
pub const MAX_SIGNATURE: usize = 8 * 1024;

pub const REPORT_PATH: &str = "/v1/boards/self/report";

#[must_use]
pub fn profile_path(after: u64) -> String {
    alloc::format!("/v1/boards/self/profile?after={after}")
}

const MAGIC: &[u8; 8] = b"NXMP0001";
const HEAD: usize = 16;
/// Largest body of a 200 answer.
pub const MAX_PARCEL: usize = HEAD + profile::MAX_BYTES + MAX_SIGNATURE;

/// Profile and signature as one body; `None` when a part has no legal size.
#[must_use]
pub fn pack(profile: &[u8], signature: &[u8]) -> Option<Vec<u8>> {
    if !sizes_ok(profile.len(), signature.len()) {
        return None;
    }
    let mut out = Vec::with_capacity(HEAD + profile.len() + signature.len());
    out.extend_from_slice(MAGIC);
    for part in [profile, signature] {
        out.extend_from_slice(&u32::try_from(part.len()).ok()?.to_le_bytes());
    }
    out.extend_from_slice(profile);
    out.extend_from_slice(signature);
    Some(out)
}

fn sizes_ok(profile: usize, signature: usize) -> bool {
    (1..=profile::MAX_BYTES).contains(&profile) && (1..=MAX_SIGNATURE).contains(&signature)
}

/// The two parts of `pack`; `None` for anything that is not exactly that.
#[must_use]
pub fn unpack(body: &[u8]) -> Option<(&[u8], &[u8])> {
    let rest = body.strip_prefix(MAGIC)?;
    let len = |at: usize| -> Option<usize> {
        let bytes: [u8; 4] = rest.get(at..at + 4)?.try_into().ok()?;
        usize::try_from(u32::from_le_bytes(bytes)).ok()
    };
    let (profile, signature) = (len(0)?, len(4)?);
    let parts = rest.get(8..)?;
    if !sizes_ok(profile, signature) || parts.len() != profile + signature {
        return None;
    }
    Some(parts.split_at(profile))
}

/// The service's answer to either request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// 200 with a body.
    Parcel,
    /// 204: nothing newer, or the report is stored.
    Done,
    /// 404: no profile yet, or this device is not set up for management.
    NotYet,
    Refused,
    BadRequest,
    TooLarge,
    Unavailable,
    Unexpected,
}

impl Answer {
    #[must_use]
    pub fn read(status: u16, body_len: usize) -> Self {
        match status {
            200 if body_len > 0 => Self::Parcel,
            204 if body_len == 0 => Self::Done,
            404 => Self::NotYet,
            403 => Self::Refused,
            400 => Self::BadRequest,
            413 => Self::TooLarge,
            500..=599 => Self::Unavailable,
            _ => Self::Unexpected,
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Parcel => "profile",
            Self::Done => "up-to-date",
            Self::NotYet => "none-yet",
            Self::Refused => "server-refused-403",
            Self::BadRequest => "bad-request-400",
            Self::TooLarge => "too-large-413",
            Self::Unavailable => "unavailable-5xx",
            Self::Unexpected => "unexpected-status",
        }
    }
}

/// When the next check-in is due, in seconds since the start of the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timetable {
    /// End of the last check-in that worked; `None` = none since the start.
    last: Option<u64>,
    retry_at: Option<u64>,
    backoff: u64,
    /// 0..1000: where in the four to six fifths of a period this one falls.
    spread: u16,
}

impl Default for Timetable {
    fn default() -> Self {
        Self::new()
    }
}

impl Timetable {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last: None,
            retry_at: None,
            backoff: BACKOFF_START_S,
            spread: 500,
        }
    }

    /// `None`: as soon as there is a network.
    #[must_use]
    pub fn next_at(&self, app_open: bool, report_changed: bool) -> Option<u64> {
        if self.retry_at.is_some() {
            return self.retry_at;
        }
        let period = if app_open {
            PERIOD_APP_S
        } else {
            PERIOD_PROMPT_S
        };
        let mut wait = period * 4 / 5 + period * 2 / 5 * u64::from(self.spread) / 1000;
        if report_changed && !app_open {
            wait = REPORT_SETTLE_S;
        }
        self.last.map(|t| t.saturating_add(wait))
    }

    #[must_use]
    pub fn is_due(&self, now: u64, app_open: bool, report_changed: bool) -> bool {
        self.next_at(app_open, report_changed)
            .is_none_or(|at| now >= at)
    }

    /// `random`: any number, so that devices started together part ways.
    pub fn on_success(&mut self, now: u64, random: u16) {
        *self = Self {
            last: Some(now),
            spread: random % 1000,
            ..Self::new()
        };
    }

    pub fn on_failure(&mut self, now: u64) {
        self.retry_at = Some(now.saturating_add(self.backoff));
        self.backoff = self.backoff.saturating_mul(2).min(BACKOFF_CAP_S);
    }

    /// Stopped by a person: later, without counting as a failure.
    pub fn on_cancel(&mut self, now: u64) {
        self.retry_at = Some(now.saturating_add(self.backoff));
    }
}
