//! The device's answer.  `end`-terminated like the profile; identifiers only,
//! never a file's content, a log line, a user name or a patient value.

use alloc::string::String;
use alloc::vec::Vec;

use crate::bluetooth::InReport;
use crate::profile::{self, hex, name_ok, number, Action, Command, Refusal};
use crate::state::{Entry, Lock, State, Status, MAX_ENTRIES};
use crate::time;

/// Two folders of 64 entries each on the device.
const MAX_APPS: usize = 128;

/// One installed app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledApp {
    pub name: String,
    pub wasm: bool,
    /// `None`: its files could not be read whole.
    pub sha256: Option<[u8; 32]>,
}

pub struct Facts<'a> {
    pub device: &'a str,
    pub os: &'a str,
    pub refused: Option<Refusal>,
    /// The app's name, followed by ` keep` when it is kept running.
    pub startup: Option<&'a str>,
    pub apps: &'a [InstalledApp],
    /// `None`: no policy, and no line.
    pub bluetooth: Option<InReport>,
}

#[must_use]
pub fn text(state: &State, facts: &Facts) -> String {
    use core::fmt::Write as _;
    let mut out = String::from("nxmdm-report 2\n");
    let _ = writeln!(out, "device {}", facts.device);
    let _ = writeln!(out, "os {}", facts.os);
    let _ = writeln!(out, "profile-seq {}", state.seq);
    if let Some(end) = state.expires {
        let _ = writeln!(out, "profile-expires {}", time::format_minutes(end));
    }
    let _ = writeln!(out, "last-command {}", state.last_cmd);
    if let Some(r) = facts.refused {
        let _ = writeln!(out, "profile-refused {} {}", r.code(), r.word());
    }
    let _ = writeln!(out, "lock {}", state.lock.word());
    let _ = writeln!(out, "startup {}", facts.startup.unwrap_or("none"));
    if let Some(policy) = &facts.bluetooth {
        let _ = writeln!(out, "bluetooth {}", policy.text());
    }
    for e in &state.commands {
        let c = &e.command;
        let _ = writeln!(
            out,
            "command {} {} {}",
            c.id,
            e.status.word(),
            c.action.text()
        );
    }
    for app in facts.apps {
        let kind = if app.wasm { "wasm" } else { "python" };
        let digest = app
            .sha256
            .as_ref()
            .map_or_else(|| String::from("unreadable"), hex);
        let _ = writeln!(out, "app {} {kind} {digest}", app.name);
    }
    let mut compliant = facts.refused.is_none() && facts.bluetooth != Some(InReport::Damaged);
    for need in &state.required {
        let same_name = || facts.apps.iter().filter(|a| a.name == need.name);
        let line = if same_name().next().is_none() {
            "missing"
        } else if need.sha256.is_some() && !same_name().any(|a| a.sha256 == need.sha256) {
            "different"
        } else {
            continue;
        };
        compliant = false;
        let _ = writeln!(out, "{line} {}", need.name);
    }
    let _ = writeln!(out, "compliant {}", if compliant { "yes" } else { "no" });
    out.push_str("end\n");
    out
}

/// A report as the service reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub device: String,
    pub os: String,
    pub seq: u64,
    /// UTC minutes since 1970, of the applied profile.
    pub expires: Option<u64>,
    pub last_cmd: u32,
    pub refused: Option<Refusal>,
    pub lock: Lock,
    /// The app's name and whether it is kept running.
    pub startup: Option<(String, bool)>,
    pub bluetooth: Option<InReport>,
    pub commands: Vec<Entry>,
    pub apps: Vec<InstalledApp>,
    pub missing: Vec<String>,
    pub different: Vec<String>,
    pub compliant: bool,
}

fn version_ok(text: &str) -> bool {
    text.len() <= 32
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

fn put<T>(slot: &mut Option<T>, value: Option<T>) -> Option<()> {
    if slot.is_some() {
        return None;
    }
    *slot = Some(value?);
    Some(())
}

/// Read what `text` writes.  `None` for anything else: one unknown, repeated
/// or missing line and the whole file is not a report.
#[must_use]
pub fn parse(report: &str) -> Option<Report> {
    if report.len() > crate::sync::MAX_REPORT {
        return None;
    }
    let mut lines = report.strip_suffix("\nend\n")?.split('\n');
    if lines.next()? != "nxmdm-report 2" {
        return None;
    }
    let app_name = |n: &str| name_ok(n).then(|| String::from(n));
    let (mut device, mut os, mut seq, mut expires) = (None, None, None, None);
    let (mut last_cmd, mut refused, mut lock) = (None, None, None);
    let (mut startup, mut compliant, mut bluetooth) = (None, None, None);
    let (mut commands, mut apps) = (Vec::new(), Vec::new());
    let (mut missing, mut different) = (Vec::new(), Vec::new());
    for line in lines {
        let words: Vec<&str> = line.split(' ').collect();
        match words.as_slice() {
            ["device", id] => put(&mut device, app_name(id))?,
            ["os", v] => put(&mut os, version_ok(v).then(|| String::from(*v)))?,
            ["profile-seq", n] => put(&mut seq, number(n).ok())?,
            ["profile-expires", t] => put(&mut expires, time::parse_minutes(t))?,
            ["last-command", n] => put(&mut last_cmd, number(n).ok())?,
            ["profile-refused", code, word] => {
                put(&mut refused, Refusal::from_words(code, word))?;
            }
            ["lock", "off"] => put(&mut lock, Some(Lock::Off))?,
            ["lock", "off", "local"] => put(&mut lock, Some(Lock::OffLocal))?,
            ["lock", "on"] => put(&mut lock, Some(Lock::On))?,
            ["startup", app] => put(&mut startup, app_name(app).map(|a| (a, false)))?,
            ["startup", app, "keep"] => put(&mut startup, app_name(app).map(|a| (a, true)))?,
            ["bluetooth", words @ ..] => put(&mut bluetooth, InReport::from_words(words))?,
            ["command", id, status, verb @ ..] => commands.push(Entry {
                command: Command {
                    id: number(id).ok()?,
                    action: Action::from_words(verb).ok()?,
                },
                status: Status::from_word(status)?,
            }),
            ["app", app, kind @ ("wasm" | "python"), digest] => apps.push(InstalledApp {
                name: app_name(app)?,
                wasm: *kind == "wasm",
                sha256: match *digest {
                    "unreadable" => None,
                    d => Some(profile::parse_sha256(d)?),
                },
            }),
            ["missing", app] => missing.push(app_name(app)?),
            ["different", app] => different.push(app_name(app)?),
            ["compliant", "yes"] => put(&mut compliant, Some(true))?,
            ["compliant", "no"] => put(&mut compliant, Some(false))?,
            _ => return None,
        }
    }
    if commands.len() > MAX_ENTRIES || apps.len() > MAX_APPS {
        return None;
    }
    Some(Report {
        device: device?,
        os: os?,
        seq: seq?,
        expires,
        last_cmd: last_cmd?,
        refused,
        lock: lock?,
        // An app cannot be told from no app if it is called `none`; the
        // device writes the word for both.
        startup: Some(startup?).filter(|(app, keep)| *keep || app != "none"),
        bluetooth,
        commands,
        apps,
        missing,
        different,
        compliant: compliant?,
    })
}
