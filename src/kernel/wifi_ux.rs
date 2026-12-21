//! What `wifi connect` tells the operator while a join runs (2026-12-20).
//!
//! Pure leaf: no radio, no console, no clock of its own.  Until this date
//! `wifi connect` printed one line and returned; whether the join worked,
//! and why not, had to be read from the counters of `wifi status`
//! (`last_fail=handshake-no-msg3(wrong-password?)`).  The console now waits,
//! prints each step once, and ends with the address or a sentence saying
//! what to do.  The same sentences reach device Python through
//! `wlan.WLAN.status()`.
//!
//! The texts never hold a password, a key or a certificate: they are built
//! from the station's state name and the stable loss names of
//! `wifi_sta::Loss::as_str`, which this file takes as strings so that it
//! stays mountable in the host test crate without the station.
//!
//! Host tests: inline, mounted by `tests/kernel_unit_tests.rs`.
//! BOARD-UNVERIFIED like the radio it describes.

/// How long the console waits for the join itself.
pub const JOIN_WAIT_MS: u64 = 30_000;
/// How long it then waits for an address (DHCP) once the link is up.
/// 30 s since the first board run (2026-12-20): the lease came about 20 s
/// after the join, six seconds after a 15 s wait had given up.
pub const ADDRESS_WAIT_MS: u64 = 30_000;

/// Where the station is, as the glue reads it from `wifi_sta::State`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Scanning,
    Backoff,
    Authenticating,
    Associating,
    Handshake,
    Connected,
}

impl Phase {
    /// From `wifi_sta::State::name()`.  An unknown name is `Idle`.
    pub fn from_state_name(s: &str) -> Phase {
        match s {
            "scanning" => Phase::Scanning,
            "backoff" => Phase::Backoff,
            "authenticating" => Phase::Authenticating,
            "associating" => Phase::Associating,
            "handshake" => Phase::Handshake,
            "connected" => Phase::Connected,
            _ => Phase::Idle,
        }
    }

    /// The line printed when the join enters this phase (`None` = no line).
    pub fn line(self) -> Option<&'static str> {
        match self {
            Phase::Scanning => Some("looking for the network ..."),
            Phase::Authenticating => Some("found it, checking the password ..."),
            Phase::Associating => Some("joining ..."),
            Phase::Handshake => Some("exchanging keys ..."),
            Phase::Connected => Some("joined"),
            Phase::Idle | Phase::Backoff => None,
        }
    }

    /// Number for `wlan.WLAN.status()['phase']` (stable; append only).
    pub fn code(self) -> u8 {
        match self {
            Phase::Idle => 0,
            Phase::Scanning => 1,
            Phase::Backoff => 2,
            Phase::Authenticating => 3,
            Phase::Associating => 4,
            Phase::Handshake => 5,
            Phase::Connected => 6,
        }
    }
}

/// Signal strength in a word.  Thresholds are the usual planning values
/// (-67 dBm = enough for every rate that matters), not a measurement of
/// this radio.
pub fn signal(rssi_dbm: i8) -> &'static str {
    match rssi_dbm {
        -55..=i8::MAX => "excellent",
        -67..=-56 => "good",
        -75..=-68 => "fair",
        _ => "weak",
    }
}

/// What the console (or a script) sees of one join at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snap {
    pub phase: Phase,
    /// Attempts that ENDED without a link since the wait began
    /// (`reconnects` + `not_found` now, minus their value at the start).
    pub attempts_ended: u32,
    /// The stack holds an address it can use off the link (DHCP or
    /// static), not a self-assigned one.
    pub has_address: bool,
    /// Since `wifi connect`.
    pub elapsed_ms: u64,
    /// Since the phase first read `Connected` (0 before).
    pub connected_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Keep waiting.
    Wait,
    /// Joined and an address is set: done.
    Online,
    /// Joined, but no address came in `ADDRESS_WAIT_MS`.
    NoAddress,
    /// An attempt ended without a link; the station retries by itself.
    Failed,
    /// Nothing ended and nothing joined in `JOIN_WAIT_MS`.
    TimedOut,
}

/// The one decision of the wait loop.  A failed attempt ends the wait at
/// once - the reason is known then, and the operator should not sit
/// through the retries of a wrong password - unless the link came up after
/// all.
pub fn verdict(s: &Snap) -> Verdict {
    if s.phase == Phase::Connected {
        if s.has_address {
            return Verdict::Online;
        }
        return if s.connected_ms >= ADDRESS_WAIT_MS {
            Verdict::NoAddress
        } else {
            Verdict::Wait
        };
    }
    if s.attempts_ended > 0 {
        return Verdict::Failed;
    }
    if s.elapsed_ms >= JOIN_WAIT_MS {
        return Verdict::TimedOut;
    }
    Verdict::Wait
}

/// Why a join ended, as a sentence with the next thing to try.
/// `loss` is `wifi_sta::Loss::as_str()`, or `"not-found"` when the scan
/// ended without a usable network of that name; `had_password` says
/// whether `wifi connect` was given one.  An unknown name gets the general
/// sentence, never a panic: the station may grow reasons.
pub fn why(loss: &str, had_password: bool) -> &'static str {
    match loss {
        "not-found" if had_password => {
            "the network was not heard. Check the name (capitals count) and the distance; `wifi scan` lists what the radio hears."
        }
        "not-found" => {
            "no network of that name accepts a join without a password. If it has one: wifi connect <name> <password>. `wifi scan` shows the security of each network."
        }
        "sae-bad-confirm(wrong-password?)"
        | "sae-no-confirm"
        | "handshake-no-msg3(wrong-password?)" => {
            "the access point did not accept the password, or its answer was not heard. Type it again (capitals count); if it is right, try once more."
        }
        "sae-no-answer" | "auth-no-answer" | "assoc-no-answer" | "handshake-no-msg1" => {
            "the access point did not answer. It may be too far away or busy; move closer or try again."
        }
        "sae-refused" | "auth-refused" | "assoc-refused" => {
            "the access point refused the join (it may be full, or allow only listed devices). `wifi status` shows its code after last_fail=."
        }
        "deauth" => {
            "the access point ended the connection. With a password just typed, a wrong password is the usual cause."
        }
        "beacon-loss" => "the network went out of range.",
        "eap" => "the sign-in to the network failed. `wifi status` shows eap_fail=.",
        _ => "the join did not complete. `wifi status` shows the step after last_fail= and last_join=.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(phase: Phase) -> Snap {
        Snap {
            phase,
            attempts_ended: 0,
            has_address: false,
            elapsed_ms: 1000,
            connected_ms: 0,
        }
    }

    #[test]
    fn a_join_with_an_address_is_online() {
        let mut s = snap(Phase::Connected);
        assert_eq!(verdict(&s), Verdict::Wait);
        s.has_address = true;
        assert_eq!(verdict(&s), Verdict::Online);
    }

    #[test]
    fn a_join_without_an_address_ends_after_the_address_wait() {
        let mut s = snap(Phase::Connected);
        s.connected_ms = ADDRESS_WAIT_MS - 1;
        assert_eq!(verdict(&s), Verdict::Wait);
        s.connected_ms = ADDRESS_WAIT_MS;
        assert_eq!(verdict(&s), Verdict::NoAddress);
    }

    #[test]
    fn a_failed_attempt_ends_the_wait_at_once_unless_the_link_is_up() {
        let mut s = snap(Phase::Backoff);
        s.attempts_ended = 1;
        assert_eq!(verdict(&s), Verdict::Failed);
        // An earlier failure, then a link: the link wins.
        s.phase = Phase::Connected;
        s.has_address = true;
        assert_eq!(verdict(&s), Verdict::Online);
    }

    #[test]
    fn a_join_that_never_ends_times_out() {
        let mut s = snap(Phase::Scanning);
        s.elapsed_ms = JOIN_WAIT_MS - 1;
        assert_eq!(verdict(&s), Verdict::Wait);
        s.elapsed_ms = JOIN_WAIT_MS;
        assert_eq!(verdict(&s), Verdict::TimedOut);
    }

    #[test]
    fn phases_come_from_the_station_names_and_unknown_is_idle() {
        for (name, p) in [
            ("idle", Phase::Idle),
            ("scanning", Phase::Scanning),
            ("backoff", Phase::Backoff),
            ("authenticating", Phase::Authenticating),
            ("associating", Phase::Associating),
            ("handshake", Phase::Handshake),
            ("connected", Phase::Connected),
        ] {
            assert_eq!(Phase::from_state_name(name), p);
        }
        assert_eq!(Phase::from_state_name("something-new"), Phase::Idle);
        assert!(Phase::Idle.line().is_none());
        assert_eq!(Phase::Connected.code(), 6);
    }

    #[test]
    fn a_wrong_password_is_named_as_one() {
        for loss in [
            "sae-bad-confirm(wrong-password?)",
            "sae-no-confirm",
            "handshake-no-msg3(wrong-password?)",
        ] {
            assert!(why(loss, true).contains("did not accept the password"));
        }
        assert!(why("not-found", true).contains("not heard"));
        assert!(why("not-found", false).contains("without a password"));
        assert!(why("a-reason-added-later", true).contains("last_fail="));
    }

    #[test]
    fn signal_words() {
        assert_eq!(signal(-40), "excellent");
        assert_eq!(signal(-60), "good");
        assert_eq!(signal(-70), "fair");
        assert_eq!(signal(-85), "weak");
    }
}
