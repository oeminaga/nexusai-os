//! What a locked device still takes from its own console.

/// A typed line on a locked device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Typed {
    Help,
    Status,
    Reboot,
    /// With or without its sign-in; the caller checks that.
    Unlock,
    /// Start the startup app again (owner, 2026-12-25): that app and no other.
    StartApp,
    Refused,
}

/// Exact words only: no typo correction, no pipe, no second command, so that
/// nothing but these can be reached through the line.
#[must_use]
pub fn typed(line: &str) -> Typed {
    let mut words = line.split_ascii_whitespace();
    let first = (words.next(), words.next());
    let more = words.next().is_some();
    match first {
        (Some("help"), None) => Typed::Help,
        (Some("mdm"), None) => Typed::Status,
        (Some("mdm"), Some("status")) if !more => Typed::Status,
        (Some("mdm"), Some("reboot")) if !more => Typed::Reboot,
        (Some("startup"), Some("run")) if !more => Typed::StartApp,
        (Some("mdm"), Some("unlock")) => Typed::Unlock,
        _ => Typed::Refused,
    }
}
