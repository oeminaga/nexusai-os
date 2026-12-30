//! What the device remembers, and what becomes of each command.
//!
//! Every change is made here first and returned to the caller, which saves
//! the state BEFORE it acts.  A state that cannot be saved means nothing runs.

use alloc::string::String;
use alloc::vec::Vec;

use crate::profile::{self, Action, Command, Profile, Refusal, Required};
use crate::time;

/// Entries kept: those of the applied profile and what it replaced.
pub(crate) const MAX_ENTRIES: usize = 2 * profile::MAX_COMMANDS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Waiting,
    /// A restart that waits for a person, because the device is in use.
    NeedsPerson,
    /// Saved before the command runs.
    Started,
    Done,
    Failed,
    /// An app that was not run because the device is locked.
    FailedLocked,
    /// Its profile ran out or was replaced before it started.
    Expired,
    /// Started, then the power went: nobody knows, and it is not repeated.
    Unknown,
}

impl Status {
    const ALL: [Self; 8] = [
        Self::Waiting,
        Self::NeedsPerson,
        Self::Started,
        Self::Done,
        Self::Failed,
        Self::FailedLocked,
        Self::Expired,
        Self::Unknown,
    ];

    pub(crate) fn from_word(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.word() == word)
    }

    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::NeedsPerson => "needs-person",
            Self::Started => "started",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::FailedLocked => "failed-locked",
            Self::Expired => "expired",
            Self::Unknown => "unknown",
        }
    }

    /// Not begun and not given up.
    #[must_use]
    pub fn open(self) -> bool {
        matches!(self, Self::Waiting | Self::NeedsPerson)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub command: Command,
    pub status: Status,
}

/// Whether people at the device may use its console.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lock {
    #[default]
    Off,
    /// Lifted by an Admin at the device; the same profile does not set it
    /// again.
    OffLocal,
    On,
}

impl Lock {
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::OffLocal => "off local",
            Self::On => "on",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// Sequence number of the last applied profile (0 = none).
    pub seq: u64,
    /// Highest command id ever taken over (0 = none).
    pub last_cmd: u32,
    /// `expires` of the applied profile.
    pub expires: Option<u64>,
    pub lock: Lock,
    pub required: Vec<Required>,
    pub commands: Vec<Entry>,
}

/// What the device can say about itself when a profile arrives.
#[derive(Clone, Copy, Debug)]
pub struct Device<'a> {
    pub id: &'a str,
    /// UTC minutes since 1970; `None` while the clock is not set.
    pub now: Option<u64>,
    /// The state file is still there after a restart.
    pub keeps_state: bool,
    /// This image can enforce a Bluetooth policy.
    pub has_bluetooth: bool,
}

/// What the caller does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    Nothing,
    /// Save the state; nothing to run.
    Changed,
    /// Save the state; this app is not run, the device is locked.
    Locked(Command),
    /// Save the state, and only if that worked run this command.
    Start(Command),
}

impl State {
    /// May `profile` be applied now?  `Ok(false)`: it is the applied one,
    /// seen again (every boot does); it must do nothing, or it would undo a
    /// setting an Admin changed on the device since.
    ///
    /// # Errors
    /// Why the profile is not for this device, or not now.
    pub fn judge(&self, profile: &Profile, device: &Device) -> Result<bool, Refusal> {
        if profile.device != "*" && profile.device != device.id {
            return Err(Refusal::OtherDevice);
        }
        if profile.seq < self.seq {
            return Err(Refusal::Rollback);
        }
        if profile.seq == self.seq {
            return Ok(false);
        }
        // Before the clock: the answer does not depend on it, and on such an
        // image a restart command would run again after every restart.
        if !device.has_bluetooth && profile.bluetooth.is_some() {
            return Err(Refusal::NoBluetooth);
        }
        if !device.keeps_state
            && (!profile.commands.is_empty()
                || profile.lock.is_some()
                || profile.bluetooth.is_some())
        {
            return Err(Refusal::Forgets);
        }
        match device.now {
            None => Err(Refusal::NoClock),
            Some(now) if now >= profile.expires => Err(Refusal::Expired),
            Some(_) => Ok(true),
        }
    }

    /// The state after applying a profile `judge` accepted.  Commands of the
    /// one before that have not begun are given up.
    #[must_use]
    pub fn apply(&self, profile: &Profile) -> Self {
        let mut commands: Vec<Entry> = self
            .commands
            .iter()
            .filter(|e| {
                e.status.open()
                    || e.status == Status::Started
                    || profile.commands.iter().any(|c| c.id == e.command.id)
            })
            .cloned()
            .map(|mut e| {
                if e.status.open() {
                    e.status = Status::Expired;
                }
                e
            })
            .collect();
        for command in profile.commands.iter().filter(|c| c.id > self.last_cmd) {
            commands.push(Entry {
                command: command.clone(),
                status: Status::Waiting,
            });
        }
        let spare = commands.len().saturating_sub(MAX_ENTRIES);
        commands.drain(..spare);
        Self {
            seq: profile.seq,
            last_cmd: profile
                .commands
                .last()
                .map_or(self.last_cmd, |c| c.id.max(self.last_cmd)),
            expires: Some(profile.expires),
            lock: match profile.lock {
                None => self.lock,
                Some(true) => Lock::On,
                Some(false) => Lock::Off,
            },
            required: profile.required.clone(),
            commands,
        }
    }

    /// An Admin at the device lifts the lock.  False: it was not locked.
    pub fn unlock_here(&mut self) -> bool {
        let was = self.lock == Lock::On;
        if was {
            self.lock = Lock::OffLocal;
        }
        was
    }

    /// After both copies were lost: nothing at or below these numbers is
    /// taken again.
    #[must_use]
    pub fn start_over(seq: u64, last_cmd: u32) -> Self {
        Self {
            seq,
            last_cmd,
            ..Self::default()
        }
    }

    /// Once per boot, before anything runs.  True = save it.
    pub fn after_boot(&mut self) -> bool {
        let mut changed = false;
        for e in &mut self.commands {
            if e.status == Status::Started {
                e.status = match e.command.action {
                    Action::Reboot => Status::Done,
                    Action::RunApp(_) => Status::Unknown,
                };
                changed = true;
            }
        }
        changed
    }

    /// The next step.  `at_prompt`: nothing but the bare console prompt is
    /// open.  `idle`: the device is clearly idle (`idle.rs`).  In
    /// file order; one that waits holds back the later ones.  Without a clock
    /// nothing starts, because nobody can tell whether it is still wanted.
    pub fn step(&mut self, now: Option<u64>, at_prompt: bool, idle: bool) -> Next {
        let Some(now) = now else {
            return Next::Nothing;
        };
        if self.commands.iter().any(|e| e.status == Status::Started) {
            return Next::Nothing;
        }
        if self.expire(now) {
            return Next::Changed;
        }
        let Some(e) = self.commands.iter_mut().find(|e| e.status.open()) else {
            return Next::Nothing;
        };
        // Does not wait: it would hold back a later restart.
        if self.lock == Lock::On && e.command.action != Action::Reboot {
            e.status = Status::FailedLocked;
            return Next::Locked(e.command.clone());
        }
        if !at_prompt && e.command.action != Action::Reboot {
            return Next::Nothing;
        }
        if e.command.action == Action::Reboot && !idle {
            if e.status == Status::NeedsPerson {
                return Next::Nothing;
            }
            e.status = Status::NeedsPerson;
            return Next::Changed;
        }
        e.status = Status::Started;
        Next::Start(e.command.clone())
    }

    /// A person at the device agrees to the restart (`mdm reboot`).  `None`:
    /// no restart is next in line, or it has run out.
    pub fn person_agrees(&mut self, now: Option<u64>) -> Option<Command> {
        if self.expires.zip(now).is_none_or(|(end, now)| now >= end)
            || self.commands.iter().any(|e| e.status == Status::Started)
        {
            return None;
        }
        let e = self.commands.iter_mut().find(|e| e.status.open())?;
        if e.command.action != Action::Reboot {
            return None;
        }
        e.status = Status::Started;
        Some(e.command.clone())
    }

    fn expire(&mut self, now: u64) -> bool {
        if self.expires.is_some_and(|end| now < end) {
            return false;
        }
        let mut changed = false;
        for e in self.commands.iter_mut().filter(|e| e.status.open()) {
            e.status = Status::Expired;
            changed = true;
        }
        changed
    }

    /// The outcome of a command that was started.
    pub fn finish(&mut self, id: u32, status: Status) {
        if let Some(e) = self
            .commands
            .iter_mut()
            .find(|e| e.command.id == id && e.status == Status::Started)
        {
            e.status = status;
        }
    }

    /// `None` for anything but a whole state file.  A version 1 file
    /// (`seq`, `cmd`, `end`) keeps its two numbers.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines().peekable();
        let version_2 = lines.next_if_eq(&"nxmdm-state 2").is_some();
        let mut state = Self {
            seq: profile::number(lines.next()?.strip_prefix("seq ")?).ok()?,
            last_cmd: profile::number(lines.next()?.strip_prefix("cmd ")?).ok()?,
            ..Self::default()
        };
        loop {
            let words: Vec<&str> = lines.next()?.split(' ').collect();
            match words.as_slice() {
                ["end"] => return lines.next().is_none().then_some(state),
                _ if !version_2 => return None,
                ["expires", t] if state.expires.is_none() => {
                    state.expires = Some(time::parse_minutes(t)?);
                }
                ["lock", "on"] if state.lock == Lock::Off => state.lock = Lock::On,
                ["lock", "off", "local"] if state.lock == Lock::Off => {
                    state.lock = Lock::OffLocal;
                }
                ["require", rest @ ..] if state.required.len() < profile::MAX_REQUIRED => {
                    state.required.push(profile::required(rest).ok()?);
                }
                ["command", id, status, action @ ..] if state.commands.len() < MAX_ENTRIES => {
                    state.commands.push(Entry {
                        command: Command {
                            id: profile::number(id).ok()?,
                            action: Action::from_words(action).ok()?,
                        },
                        status: Status::from_word(status)?,
                    });
                }
                _ => return None,
            }
        }
    }

    #[must_use]
    pub fn serialize(&self) -> String {
        use core::fmt::Write as _;
        let mut out = alloc::format!("nxmdm-state 2\nseq {}\ncmd {}\n", self.seq, self.last_cmd);
        if let Some(end) = self.expires {
            let _ = writeln!(out, "expires {}", time::format_minutes(end));
        }
        if self.lock != Lock::Off {
            let _ = writeln!(out, "lock {}", self.lock.word());
        }
        for need in &self.required {
            let _ = write!(out, "require app {}", need.name);
            if let Some(digest) = &need.sha256 {
                let _ = write!(out, " sha256 {}", profile::hex(digest));
            }
            out.push('\n');
        }
        for e in &self.commands {
            let c = &e.command;
            let _ = writeln!(
                out,
                "command {} {} {}",
                c.id,
                e.status.word(),
                c.action.text()
            );
        }
        out.push_str("end\n");
        out
    }
}
