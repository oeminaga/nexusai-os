//! The signed file: strict, line-based, `end`-terminated.  A cut-short upload
//! is a refusal, not a shorter profile, and an unknown line refuses the WHOLE
//! file: a device never applies the half it understood.

use alloc::string::String;
use alloc::vec::Vec;

use crate::bluetooth;
use crate::time;

/// Most `command` lines in one profile.
pub const MAX_COMMANDS: usize = 8;
/// Most `require app` lines in one profile.
pub const MAX_REQUIRED: usize = 16;
/// Largest profile body accepted.
pub const MAX_BYTES: usize = 4096;
/// Longest device id / app name.
pub const NAME_MAX: usize = 24;
/// Seconds between the notice of a restart and the restart.
pub const REBOOT_DELAY_S: u64 = 10;

/// Why a profile is not applied.  The codes are stable: tools and reports
/// carry them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// MD01: first line is not `nxmdm 2`.
    Format,
    /// MD02: no `end` line, or text after it (cut short / appended to).
    Unterminated,
    /// MD03: a line this version does not know.
    UnknownLine,
    /// MD04: a value is not a valid name, number, digest or time.
    BadValue,
    /// MD05: a required line is missing, repeated or out of order.
    Structure,
    /// MD06: too many commands / required apps, or the body is too large.
    TooMany,
    /// MD07: the profile is for another device.
    OtherDevice,
    /// MD08: the sequence number is lower than the last applied one.
    Rollback,
    /// MD09: the device could not read or record its state.
    State,
    /// MD10: the signature check did not accept the file (set by the caller).
    Signature,
    /// MD11: past its `expires`.
    Expired,
    /// MD11 too: the device's clock is not set.  Not lasting: look again.
    NoClock,
    /// MD12: `device *` with a command, a lock line or a Bluetooth line.
    EveryDevice,
    /// MD13: a command, a lock line or a Bluetooth line, on an image that forgets its state at every restart.
    Forgets,
    /// MD14: a Bluetooth line, for an image without Bluetooth.
    NoBluetooth,
}

impl Refusal {
    const ALL: [Self; 15] = [
        Self::Format,
        Self::Unterminated,
        Self::UnknownLine,
        Self::BadValue,
        Self::Structure,
        Self::TooMany,
        Self::OtherDevice,
        Self::Rollback,
        Self::State,
        Self::Signature,
        Self::Expired,
        Self::NoClock,
        Self::EveryDevice,
        Self::Forgets,
        Self::NoBluetooth,
    ];

    /// As a report carries it.
    pub(crate) fn from_words(code: &str, word: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|r| r.code() == code && r.word() == word)
    }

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
            Self::Expired | Self::NoClock => "MD11",
            Self::EveryDevice => "MD12",
            Self::Forgets => "MD13",
            Self::NoBluetooth => "MD14",
        }
    }

    /// One word on what the code means, for the report and the console.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Format => "format",
            Self::Unterminated => "cut-short",
            Self::UnknownLine => "unknown-line",
            Self::BadValue => "bad-value",
            Self::Structure => "structure",
            Self::TooMany => "too-many",
            Self::OtherDevice => "other-device",
            Self::Rollback => "older-seq",
            Self::State => "device-state",
            Self::Signature => "signature",
            Self::Expired => "expired",
            Self::NoClock => "clock-not-set",
            Self::EveryDevice => "every-device",
            Self::Forgets => "state-not-kept",
            Self::NoBluetooth => "no-bluetooth",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Startup {
    /// No `startup` line: the device's own choice stays.
    Unchanged,
    Off,
    App(String),
    /// Started again whenever it ends.
    Keep(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Reboot,
    RunApp(String),
}

impl Action {
    pub(crate) fn from_words(words: &[&str]) -> Result<Self, Refusal> {
        match words {
            ["reboot"] => Ok(Self::Reboot),
            ["run-app", app] => Ok(Self::RunApp(name(app)?)),
            _ => Err(Refusal::UnknownLine),
        }
    }

    /// As written in a profile.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::Reboot => String::from("reboot"),
            Self::RunApp(app) => alloc::format!("run-app {app}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub id: u32,
    pub action: Action,
}

/// An app that must be installed, if wanted with exactly this content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Required {
    pub name: String,
    pub sha256: Option<[u8; 32]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    /// `*` or one device id.
    pub device: String,
    pub seq: u64,
    /// UTC minutes since 1970.
    pub expires: u64,
    pub startup: Startup,
    /// `None`: no `lock` line, unchanged.
    pub lock: Option<bool>,
    /// `None`: no `bluetooth` line, unchanged.
    pub bluetooth: Option<bluetooth::Change>,
    pub required: Vec<Required>,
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

pub(crate) fn number<T: core::str::FromStr>(text: &str) -> Result<T, Refusal> {
    // Digits only: no sign, no spaces.
    if text.is_empty() || text.len() > 19 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Refusal::BadValue);
    }
    text.parse().map_err(|_| Refusal::BadValue)
}

pub(crate) fn name(text: &str) -> Result<String, Refusal> {
    if name_ok(text) {
        Ok(String::from(text))
    } else {
        Err(Refusal::BadValue)
    }
}

/// 64 lower-case hex digits.
#[must_use]
pub fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    let b = text.as_bytes();
    if b.len() != 64 || !b.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let nibble = |c: u8| if c <= b'9' { c - b'0' } else { c - b'a' + 10 };
    let mut out = [0u8; 32];
    for (o, pair) in out.iter_mut().zip(b.chunks_exact(2)) {
        *o = nibble(pair[0]) << 4 | nibble(pair[1]);
    }
    Some(out)
}

#[must_use]
pub fn hex(bytes: &[u8; 32]) -> String {
    use core::fmt::Write as _;
    let mut out = String::with_capacity(64);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// `app <name> [sha256 <hex>]`, shared with the state file.
pub(crate) fn required(words: &[&str]) -> Result<Required, Refusal> {
    match words {
        ["app", app] => Ok(Required {
            name: name(app)?,
            sha256: None,
        }),
        ["app", app, "sha256", digest] => Ok(Required {
            name: name(app)?,
            sha256: Some(parse_sha256(digest).ok_or(Refusal::BadValue)?),
        }),
        _ => Err(Refusal::UnknownLine),
    }
}

fn once<T>(slot: &mut Option<T>, value: T) -> Result<(), Refusal> {
    if slot.is_some() {
        return Err(Refusal::Structure);
    }
    *slot = Some(value);
    Ok(())
}

/// Parse a profile body.  Comments (`#` to the end of the line) and blank
/// lines are allowed before `end`.
///
/// # Errors
/// The `MD..` code of the first rule the text breaks.
pub fn parse(text: &str) -> Result<Profile, Refusal> {
    if text.len() > MAX_BYTES {
        return Err(Refusal::TooMany);
    }
    // ASCII white space only, so that tools/nxmdm.py cannot read a line
    // differently.
    let mut lines = text.split('\n').map(|l| match l.find('#') {
        Some(i) => l[..i].trim_ascii(),
        None => l.trim_ascii(),
    });
    if lines.next() != Some("nxmdm 2") {
        return Err(Refusal::Format);
    }
    let (mut device, mut seq, mut expires, mut startup) = (None, None, None, None);
    let mut lock = None;
    let mut radio = bluetooth::Lines::default();
    let mut needs: Vec<Required> = Vec::new();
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
        let words: Vec<&str> = line.split_ascii_whitespace().collect();
        match words.as_slice() {
            ["device", "*"] => once(&mut device, String::from("*"))?,
            ["device", id] => once(&mut device, name(id)?)?,
            ["seq", n] => {
                // 0 is the state of a device that has applied nothing.
                let n = number::<u64>(n)?;
                if n == 0 {
                    return Err(Refusal::BadValue);
                }
                once(&mut seq, n)?;
            }
            ["expires", t] => {
                once(
                    &mut expires,
                    time::parse_minutes(t).ok_or(Refusal::BadValue)?,
                )?;
            }
            ["startup", "off"] => once(&mut startup, Startup::Off)?,
            ["startup", "app", app] => once(&mut startup, Startup::App(name(app)?))?,
            ["startup", "keep", app] => once(&mut startup, Startup::Keep(name(app)?))?,
            ["lock", "on"] => once(&mut lock, true)?,
            ["lock", "off"] => once(&mut lock, false)?,
            ["bluetooth", rest @ ..] => radio.add(rest)?,
            ["require", rest @ ..] => {
                let need = required(rest)?;
                if needs.iter().any(|n| n.name == need.name) {
                    return Err(Refusal::Structure);
                }
                if needs.len() >= MAX_REQUIRED {
                    return Err(Refusal::TooMany);
                }
                needs.push(need);
            }
            ["command", id, verb @ ..] => {
                let id = number::<u32>(id)?;
                let action = Action::from_words(verb)?;
                // Ids start at 1 and rise through the file; 0 is "none yet".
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
    let (Some(device), Some(seq), Some(expires)) = (device, seq, expires) else {
        return Err(Refusal::Structure);
    };
    let bluetooth = radio.finish()?;
    if device == "*" && (!commands.is_empty() || lock.is_some() || bluetooth.is_some()) {
        return Err(Refusal::EveryDevice);
    }
    Ok(Profile {
        device,
        seq,
        expires,
        startup: startup.unwrap_or(Startup::Unchanged),
        lock,
        bluetooth,
        required: needs,
        commands,
    })
}
