//! When a root port whose device does not enumerate is tried again (pure).
//!
//! 2027-01-01 (board: typing on the UART and on a working USB keyboard was
//! slow while a device on a front port looped on "ohci: control timeout").
//! A failed enumeration blocks the console core for the port reset plus one
//! control-transfer timeout (over half a second), and the hotplug scan tried
//! again every 1 s in the first minute after boot and every 4 s afterwards,
//! for as long as the device stayed plugged in.  Now the scan gives a port
//! [`TRIES`] attempts in a row and then leaves the controller alone until
//! every port reads disconnected (the unplug) or the operator starts USB by
//! hand.  A boot-time miss still recovers: it has the same attempts as before,
//! only not without end.

/// Failed enumerations in a row after which the scan waits for the unplug.
pub const TRIES: u8 = 3;

/// What the hotplug scan does after a failed enumeration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterFail {
    /// Try again after this many seconds.
    RetryIn(u64),
    /// Leave the controller alone until every port reads disconnected.
    WaitForUnplug,
}

/// Failures in a row of one controller's device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fails(u8);

impl Fails {
    pub const fn new() -> Self {
        Self(0)
    }

    /// One more failed enumeration; `cooldown_s` is the wait the scan uses
    /// between attempts.
    pub fn failed(&mut self, cooldown_s: u64) -> AfterFail {
        self.0 = self.0.saturating_add(1);
        if self.0 >= TRIES {
            AfterFail::WaitForUnplug
        } else {
            AfterFail::RetryIn(cooldown_s)
        }
    }

    /// The device enumerated, every port reads disconnected, or the operator
    /// started USB by hand: the next device has all its attempts.
    pub fn reset(&mut self) {
        self.0 = 0;
    }

    /// The scan waits for the unplug.
    pub const fn gave_up(self) -> bool {
        self.0 >= TRIES
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_then_waits_for_the_unplug() {
        let mut f = Fails::new();
        assert_eq!(f.failed(4), AfterFail::RetryIn(4));
        assert_eq!(f.failed(1), AfterFail::RetryIn(1));
        assert!(!f.gave_up());
        assert_eq!(f.failed(4), AfterFail::WaitForUnplug);
        assert!(f.gave_up());
        // It stays so, however often it is asked.
        assert_eq!(f.failed(4), AfterFail::WaitForUnplug);
    }

    #[test]
    fn an_unplug_or_a_success_gives_all_attempts_back() {
        let mut f = Fails::new();
        for _ in 0..TRIES {
            f.failed(4);
        }
        f.reset();
        assert!(!f.gave_up());
        assert_eq!(f.failed(4), AfterFail::RetryIn(4));
    }

    #[test]
    fn the_count_never_wraps_back_to_retrying() {
        let mut f = Fails::new();
        for _ in 0..1000 {
            f.failed(4);
        }
        assert!(f.gave_up());
    }
}
