//! Startup app choice (2026-12-13) - pure leaf, host-tested.
//!
//! One app may run by itself when the device has booted: the same thing as
//! the operator typing `app run <name>` at the first prompt.  A custom
//! script is an app too (`/sandbox/<name>/main.py`, pushed with
//! `nxdev tool push`), so "run my script at startup" needs no second form
//! and no free command line is ever stored.
//!
//! Two sources, the saved one first:
//!
//! - `/etc/agentic/startup.conf`, written only by the `startup` verb:
//!   `app <name>` or `off`, then `end`.  The `end` line makes a cut-short
//!   file a refusal instead of a shorter name.
//! - the name baked into the image (`make flash STARTUP_APP=<name>`).  The
//!   board images default to a per-boot FS key, so a saved choice does not
//!   survive a reboot there; the baked one does.
//!
//! A saved `off` beats the baked name, so an operator can always switch a
//! baked startup app off for as long as the file lasts.

/// Longest app name (the `wasi_shim` / example-app rule: EFS2 path
/// components are 32 bytes).
pub const NAME_MAX: usize = 24;

/// Seconds the console waits before the startup app runs; any key cancels.
pub const CANCEL_WINDOW_S: u64 = 5;

/// A saved choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Saved<'a> {
    App(&'a str),
    Off,
}

/// An app name: lower-case letters, digits, `-` and `_`, 1..=24 bytes.
#[must_use]
pub fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Parse the saved file.  `None` for anything that is not exactly one
/// choice line followed by `end` (a cut-short, edited or foreign file).
#[must_use]
pub fn parse(text: &str) -> Option<Saved<'_>> {
    let mut lines = text.lines();
    let choice = lines.next()?;
    if lines.next()? != "end" || lines.next().is_some() {
        return None;
    }
    if choice == "off" {
        return Some(Saved::Off);
    }
    let name = choice.strip_prefix("app ")?;
    name_ok(name).then_some(Saved::App(name))
}

/// The file text for a choice, `None` for a name [`name_ok`] refuses.
#[must_use]
pub fn serialize(choice: Saved<'_>) -> Option<alloc::string::String> {
    match choice {
        Saved::Off => Some(alloc::string::String::from("off\nend\n")),
        Saved::App(name) if name_ok(name) => Some(alloc::format!("app {name}\nend\n")),
        Saved::App(_) => None,
    }
}

/// The app to run at startup: the saved choice, else the baked name.  A
/// baked name that is not a valid app name counts as none.
#[must_use]
pub fn effective<'a>(saved: Option<Saved<'a>>, baked: Option<&'a str>) -> Option<&'a str> {
    match saved {
        Some(Saved::App(name)) => Some(name),
        Some(Saved::Off) => None,
        None => baked.map(str::trim).filter(|n| name_ok(n)),
    }
}
