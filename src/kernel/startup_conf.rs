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
//!   `app <name>`, `keep <name>` (started again whenever it ends, 2026-12-25)
//!   or `off`, then `end`.  The `end` line makes a cut-short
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
    /// Started again whenever it ends, for whatever reason.
    Keep(&'a str),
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
    if let Some(name) = choice.strip_prefix("keep ") {
        return name_ok(name).then_some(Saved::Keep(name));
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
        Saved::Keep(name) if name_ok(name) => Some(alloc::format!("keep {name}\nend\n")),
        Saved::App(_) | Saved::Keep(_) => None,
    }
}

/// When the startup app starts again by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Restart {
    pub on_exit: bool,
    pub on_crash: bool,
}

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Closed, or its last line was reached.
    Exit,
    Crash,
    /// No sign of life for as long as its profile allows.
    Hang,
}

impl Restart {
    /// `keep` is the word of the hospital, the Admin or the image and comes
    /// before `profile`, the app's own (`on-exit`, `on-crash`).
    #[must_use]
    pub fn of(keep: bool, profile: Option<(bool, bool)>) -> Self {
        let (on_exit, on_crash) = if keep {
            (true, true)
        } else {
            profile.unwrap_or((false, false))
        };
        Self { on_exit, on_crash }
    }

    #[must_use]
    pub fn after(self, end: End) -> bool {
        match end {
            End::Exit => self.on_exit,
            End::Crash => self.on_crash,
            // It was stopped in order to be started again.
            End::Hang => true,
        }
    }
}

/// The app to run at startup and whether to keep it running: the saved
/// choice, else the baked one.  A baked name that is not a valid app name
/// counts as none.
#[must_use]
pub fn effective<'a>(
    saved: Option<Saved<'a>>,
    baked: Option<&'a str>,
    baked_keep: bool,
) -> Option<(&'a str, bool)> {
    match saved {
        Some(Saved::App(name)) => Some((name, false)),
        Some(Saved::Keep(name)) => Some((name, true)),
        Some(Saved::Off) => None,
        None => baked
            .map(str::trim)
            .filter(|n| name_ok(n))
            .map(|n| (n, baked_keep)),
    }
}

/// A run shorter than this counts as a failed start.
pub const SHORT_RUN_S: u64 = 60;

/// Seconds until a kept app starts again after `short_runs` failed starts in a
/// row.  It never gives up; it only stops filling the log and the processor.
#[must_use]
pub fn restart_delay_s(short_runs: u32) -> u64 {
    match short_runs {
        0 | 1 => CANCEL_WINDOW_S,
        2 => 10,
        3 => 20,
        4 => 40,
        _ => 60,
    }
}

/// How long nobody may have touched a key before a kept app takes the console
/// back: 2 minutes after Ctrl-C, 10 seconds for a line or question left open.
#[must_use]
pub fn quiet_needed_s(held: bool, line_open: bool) -> u64 {
    match (held, line_open) {
        (true, _) => 120,
        (false, true) => 10,
        (false, false) => 0,
    }
}
