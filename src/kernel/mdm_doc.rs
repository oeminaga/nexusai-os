//! Device management profile `nxmdm 1` (2026-12-13) - pure leaf, host-tested.
//!
//! A management server (or an operator with the signing key) describes what
//! one device should be in ONE signed text file, and the device answers with
//! one report.  Three things travel in the profile:
//!
//! - settings: the startup app (more keys are added here, never free text);
//! - compliance: apps that must be installed (`require app`), checked and
//!   reported, never installed by the profile itself;
//! - commands: one-shot actions with an id, each run at most once.
//!
//! ```text
//! nxmdm 1
//! device *                # or this device's id
//! seq 7                   # a profile with a lower seq than the last is refused
//! startup app door-alert  # or: startup off
//! require app stock-count
//! command 12 run-app door-alert
//! command 13 reboot
//! end
//! ```
//!
//! The file is line-based and `end`-terminated so a cut-short upload is a
//! refusal, not a shorter profile.  An unknown line refuses the WHOLE
//! profile: a device never applies the half it understood.  Authenticity is
//! not decided here - the glue (`mdm_svc.rs`) only parses a body the NXSC
//! `ConfigVerify` signature check accepted.
//!
//! Commands are deliberately few.  `lock` and `wipe` are NOT in this
//! version: on a device that may be showing a patient they need an owner
//! decision first, and an unknown verb is refused (`MD03`).
//!
//! Host mirror `tools/nxmdm.py`, held to this parser by
//! `tests/fixtures/mdm/`.

use alloc::string::String;
use alloc::vec::Vec;

/// Most `command` lines in one profile.
pub const MAX_COMMANDS: usize = 8;
/// Most `require app` lines in one profile.
pub const MAX_REQUIRED: usize = 16;
/// Largest profile body accepted.
pub const MAX_BYTES: usize = 4096;
/// Longest device id / app name.
pub const NAME_MAX: usize = 24;
/// Seconds between a `reboot` command being accepted and the reboot.
pub const REBOOT_DELAY_S: u64 = 10;

/// Why a profile is not applied.  The code is stable: tools and reports
/// carry it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// MD01: first line is not `nxmdm 1`.
    Format,
    /// MD02: no `end` line, or text after it (cut short / appended to).
    Unterminated,
    /// MD03: a line this version does not know.
    UnknownLine,
    /// MD04: a value is not a valid name or number.
    BadValue,
    /// MD05: a required line is missing, repeated or out of order.
    Structure,
    /// MD06: too many commands / required apps, or the body is too large.
    TooMany,
    /// MD07: the profile is for another device.
    OtherDevice,
    /// MD08: the sequence number is lower than the last applied one.
    Rollback,
    /// MD09: the device could not record its state, so nothing was run.
    State,
    /// MD10: the signature check did not accept the file (set by the glue;
    /// the parser never sees such a body).
    Signature,
}

impl Refusal {
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::Format => "MD01",
            Self::Unterminated => "MD02",
            Self::UnknownLine => "MD03",
            Self::BadValue => "MD04",
            Self::Structure => "MD05",
            Self::TooMany => "MD06",
            Self::OtherDevice => "MD07",
            Self::Rollback => "MD08",
            Self::State => "MD09",
            Self::Signature => "MD10",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Startup {
    /// No `startup` line: the device's own choice stays.
    Unchanged,
    Off,
    App(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Reboot,
    RunApp(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub id: u32,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    /// `*` or one device id.
    pub device: String,
    pub seq: u64,
    pub startup: Startup,
    pub required: Vec<String>,
    pub commands: Vec<Command>,
}

/// A device id or app name: lower-case letters, digits, `-`, `_`.
#[must_use]
pub fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn number<T: core::str::FromStr>(text: &str) -> Result<T, Refusal> {
    // Digits only: no sign, no leading `+`, no spaces.
    if text.is_empty() || text.len() > 19 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Refusal::BadValue);
    }
    text.parse().map_err(|_| Refusal::BadValue)
}

fn name(text: &str) -> Result<String, Refusal> {
    if name_ok(text) {
        Ok(String::from(text))
    } else {
        Err(Refusal::BadValue)
    }
}

/// Parse a profile body.  Comments (`#` to the end of the line) and blank
/// lines are allowed before `end`.
pub fn parse(text: &str) -> Result<Profile, Refusal> {
    if text.len() > MAX_BYTES {
        return Err(Refusal::TooMany);
    }
    let mut lines = text.lines().map(|l| match l.find('#') {
        Some(i) => l[..i].trim(),
        None => l.trim(),
    });
    if lines.next() != Some("nxmdm 1") {
        return Err(Refusal::Format);
    }
    let (mut device, mut seq) = (None, None);
    let mut startup = Startup::Unchanged;
    let mut required: Vec<String> = Vec::new();
    let mut commands: Vec<Command> = Vec::new();
    let mut ended = false;
    for line in lines.by_ref() {
        if line.is_empty() {
            continue;
        }
        if line == "end" {
            ended = true;
            break;
        }
        let mut words = line.split_ascii_whitespace();
        let key = words.next().unwrap_or("");
        let rest: Vec<&str> = words.collect();
        match (key, rest.as_slice()) {
            ("device", [id]) => {
                if device.is_some() {
                    return Err(Refusal::Structure);
                }
                device = Some(if *id == "*" {
                    String::from("*")
                } else {
                    name(id)?
                });
            }
            ("seq", [n]) => {
                if seq.is_some() {
                    return Err(Refusal::Structure);
                }
                // 0 is the state of a device that has applied nothing.
                seq = Some(
                    number::<u64>(n)
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or(Refusal::BadValue)?,
                );
            }
            ("startup", ["off"]) | ("startup", ["app", _]) => {
                if startup != Startup::Unchanged {
                    return Err(Refusal::Structure);
                }
                startup = match rest.as_slice() {
                    ["app", app] => Startup::App(name(app)?),
                    _ => Startup::Off,
                };
            }
            ("require", ["app", app]) => {
                let app = name(app)?;
                if required.len() >= MAX_REQUIRED {
                    return Err(Refusal::TooMany);
                }
                if required.contains(&app) {
                    return Err(Refusal::Structure);
                }
                required.push(app);
            }
            ("command", [id, verb @ ..]) => {
                let id = number::<u32>(id)?;
                let action = match verb {
                    ["reboot"] => Action::Reboot,
                    ["run-app", app] => Action::RunApp(name(app)?),
                    _ => return Err(Refusal::UnknownLine),
                };
                // Ids start at 1 and rise through the file: "run everything
                // above the last one done" then needs no sorting, and 0
                // stays free as "none done yet".
                if id == 0 || commands.last().is_some_and(|c| c.id >= id) {
                    return Err(Refusal::Structure);
                }
                if commands.len() >= MAX_COMMANDS {
                    return Err(Refusal::TooMany);
                }
                commands.push(Command { id, action });
            }
            _ => return Err(Refusal::UnknownLine),
        }
    }
    if !ended || lines.any(|l| !l.is_empty()) {
        return Err(Refusal::Unterminated);
    }
    match (device, seq) {
        (Some(device), Some(seq)) => Ok(Profile {
            device,
            seq,
            startup,
            required,
            commands,
        }),
        _ => Err(Refusal::Structure),
    }
}

/// What the device remembers between profiles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// Sequence number of the last applied profile (0 = none).
    pub seq: u64,
    /// Id of the last command accepted for running (0 = none).
    pub last_cmd: u32,
}

/// `seq <n>` / `cmd <n>` / `end`.  `None` for anything else.
#[must_use]
pub fn parse_state(text: &str) -> Option<State> {
    let mut lines = text.lines();
    let seq = number::<u64>(lines.next()?.strip_prefix("seq ")?).ok()?;
    let last_cmd = number::<u32>(lines.next()?.strip_prefix("cmd ")?).ok()?;
    (lines.next()? == "end" && lines.next().is_none()).then_some(State { seq, last_cmd })
}

#[must_use]
pub fn serialize_state(state: State) -> String {
    alloc::format!("seq {}\ncmd {}\nend\n", state.seq, state.last_cmd)
}

/// May this device apply `profile` now?  The same sequence number again is
/// fine (the file is re-read at every boot); commands are then filtered by
/// id, so nothing runs twice.
pub fn accept(profile: &Profile, device_id: &str, state: State) -> Result<(), Refusal> {
    if profile.device != "*" && profile.device != device_id {
        return Err(Refusal::OtherDevice);
    }
    if profile.seq < state.seq {
        return Err(Refusal::Rollback);
    }
    Ok(())
}

/// Is `profile` one this device has not applied yet?  Only a NEW profile
/// changes a setting or runs a command.  The applied one, still lying in
/// the delivery folder (or put back there by anyone), is looked at again at
/// every boot and must do nothing: otherwise it would undo a setting an
/// Admin changed on the device afterwards, and a different file signed with
/// the same number could slip commands in.
#[must_use]
pub fn is_new(profile: &Profile, state: State) -> bool {
    profile.seq > state.seq
}

/// The commands not run yet, in order, and the state to RECORD BEFORE
/// running any of them (so a reboot command can never run again after the
/// reboot it caused).  Nothing for a profile that is not new.
#[must_use]
pub fn pending(profile: &Profile, state: State) -> (Vec<Command>, State) {
    if !is_new(profile, state) {
        return (Vec::new(), state);
    }
    let todo: Vec<Command> = profile
        .commands
        .iter()
        .filter(|c| c.id > state.last_cmd)
        .cloned()
        .collect();
    let last_cmd = todo.last().map_or(state.last_cmd, |c| c.id);
    (
        todo,
        State {
            seq: profile.seq,
            last_cmd,
        },
    )
}

/// What the report says about one installed app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledApp {
    pub name: String,
    pub wasm: bool,
}

/// The device's answer.  `end`-terminated like the profile; ids, names and
/// counts only - never a file's content, a log line or a patient value.
#[must_use]
pub fn report(
    device_id: &str,
    os_version: &str,
    state: State,
    profile_refusal: Option<Refusal>,
    startup: Option<&str>,
    apps: &[InstalledApp],
    required: &[String],
) -> String {
    use core::fmt::Write as _;
    let mut out = String::from("nxmdm-report 1\n");
    let _ = writeln!(out, "device {device_id}");
    let _ = writeln!(out, "os {os_version}");
    let _ = writeln!(out, "profile-seq {}", state.seq);
    let _ = writeln!(out, "last-command {}", state.last_cmd);
    if let Some(r) = profile_refusal {
        let _ = writeln!(out, "profile-refused {}", r.code());
    }
    let _ = writeln!(out, "startup {}", startup.unwrap_or("none"));
    for app in apps {
        let kind = if app.wasm { "wasm" } else { "python" };
        let _ = writeln!(out, "app {} {kind}", app.name);
    }
    let mut compliant = profile_refusal.is_none();
    for need in required {
        if !apps.iter().any(|a| &a.name == need) {
            compliant = false;
            let _ = writeln!(out, "missing {need}");
        }
    }
    let _ = writeln!(out, "compliant {}", if compliant { "yes" } else { "no" });
    out.push_str("end\n");
    out
}
