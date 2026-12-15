//! Pure SSH session deadline policy (2026-09-29, SVC — reliability-
//! resilience-13, networking-24; UCF AC-005 "15 min idle, 12 h absolute").
//!
//! WHY: sshd had auth-failure throttling only.  A peer that connected and
//! never authenticated, or an authenticated session left open, held one of
//! the 4 session/TCP slots forever — two idle peers (per-IP cap 2) could lock
//! administrators out of the only remote recovery path.
//!
//! Leaf module (`core` only) — host-mounted by `tests/kernel_unit_tests.rs`.

pub const PREAUTH_TIMEOUT_SECS: u64 = 30;
pub const IDLE_TIMEOUT_SECS: u64 = 15 * 60;
pub const ABSOLUTE_TIMEOUT_SECS: u64 = 12 * 60 * 60;

/// Operator-settable ranges.  The upper bounds ARE the AC-005 ceilings: a
/// runtime override may shorten a deadline, never lengthen it past policy.
pub const PREAUTH_RANGE: (u64, u64) = (5, 120);
pub const IDLE_RANGE: (u64, u64) = (60, IDLE_TIMEOUT_SECS);
pub const ABSOLUTE_RANGE: (u64, u64) = (600, ABSOLUTE_TIMEOUT_SECS);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionTimeouts {
    pub preauth_secs: u64,
    pub idle_secs: u64,
    pub absolute_secs: u64,
}

impl SessionTimeouts {
    pub const DEFAULT: SessionTimeouts = SessionTimeouts {
        preauth_secs: PREAUTH_TIMEOUT_SECS,
        idle_secs: IDLE_TIMEOUT_SECS,
        absolute_secs: ABSOLUTE_TIMEOUT_SECS,
    };

    pub fn clamped(preauth: u64, idle: u64, absolute: u64) -> Self {
        Self {
            preauth_secs: preauth.clamp(PREAUTH_RANGE.0, PREAUTH_RANGE.1),
            idle_secs: idle.clamp(IDLE_RANGE.0, IDLE_RANGE.1),
            absolute_secs: absolute.clamp(ABSOLUTE_RANGE.0, ABSOLUTE_RANGE.1),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionVerdict {
    Keep = 0,
    PreauthExpired = 1,
    IdleExpired = 2,
    AbsoluteExpired = 3,
}

impl SessionVerdict {
    pub const fn label(self) -> &'static str {
        match self {
            SessionVerdict::Keep => "keep",
            SessionVerdict::PreauthExpired => "preauth-timeout",
            SessionVerdict::IdleExpired => "idle-timeout",
            SessionVerdict::AbsoluteExpired => "absolute-timeout",
        }
    }
}

/// All arguments are monotonic seconds (`sshd::monotonic_seconds`).
/// `authenticated_s` is the time auth succeeded, `None` while pre-auth.
pub fn session_verdict(
    now_s: u64,
    opened_s: u64,
    last_rx_s: u64,
    authenticated_s: Option<u64>,
    t: &SessionTimeouts,
) -> SessionVerdict {
    match authenticated_s {
        None => {
            if now_s.saturating_sub(opened_s) >= t.preauth_secs {
                SessionVerdict::PreauthExpired
            } else {
                SessionVerdict::Keep
            }
        }
        Some(auth_s) => {
            if now_s.saturating_sub(auth_s) >= t.absolute_secs {
                SessionVerdict::AbsoluteExpired
            } else if now_s.saturating_sub(last_rx_s) >= t.idle_secs {
                SessionVerdict::IdleExpired
            } else {
                SessionVerdict::Keep
            }
        }
    }
}
