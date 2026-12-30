//! The Bluetooth policy of a management profile (2026-12-29): which sensors
//! staff may pair without an Admin, and how strict the device is.  Every
//! decision is made here; console, Python and the service ask the same rules.
//!
//! An address is a claim, not a proof: the list says which sensor is meant,
//! the six-digit code shows that it is the one in the hand.

use alloc::string::String;
use alloc::vec::Vec;

use crate::profile::{number, Refusal};

/// As many as the device can save pairings for.
pub const MAX_SENSORS: usize = 8;
/// Longest stored policy.
pub const MAX_STORED: usize = 1024;

/// In rising order of strictness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Staff may pair a listed sensor even without a code.
    Basic,
    #[default]
    Standard,
    /// Listed sensors only, paired with a code, also for an Admin.
    High,
}

impl Level {
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Basic => "basic",
            Self::Standard => "standard",
            Self::High => "high",
        }
    }

    pub(crate) fn from_word(word: &str) -> Option<Self> {
        [Self::Basic, Self::Standard, Self::High]
            .into_iter()
            .find(|l| l.word() == word)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sensor {
    /// A fixed random address; else a public one.
    pub random: bool,
    /// As people write it, first pair first.
    pub address: [u8; 6],
}

impl Sensor {
    fn parse(address: &str, random: bool) -> Result<Self, Refusal> {
        let mut out = [0u8; 6];
        let mut parts = address.split(':');
        for b in &mut out {
            let part = parts.next().ok_or(Refusal::BadValue)?.as_bytes();
            if part.len() != 2 {
                return Err(Refusal::BadValue);
            }
            for c in part {
                *b = *b << 4
                    | match c {
                        b'0'..=b'9' => c - b'0',
                        b'a'..=b'f' => c - b'a' + 10,
                        _ => return Err(Refusal::BadValue),
                    };
            }
        }
        // Any other random address changes, so a list cannot name it.
        if parts.next().is_some() || (random && out[0] & 0xC0 != 0xC0) {
            return Err(Refusal::BadValue);
        }
        Ok(Self {
            random,
            address: out,
        })
    }

    /// As written in a profile, without the kind.
    #[must_use]
    pub fn address_text(self) -> String {
        let [a, b, c, d, e, f] = self.address;
        alloc::format!("{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub on: bool,
    pub level: Level,
    pub sensors: Vec<Sensor>,
}

/// What the `bluetooth` lines of a profile ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// Replaces the whole policy.
    Set(Policy),
    /// Ends the policy; the radio goes off.
    Unmanaged,
}

/// Why the policy says no.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum No {
    NotListed,
    NeedsAdmin,
    NeedsCode,
    /// At this level an Admin can only switch the radio off.
    AdminOffOnly,
}

/// Whether a pairing has to show or ask for six digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    Required,
    Optional,
}

impl Policy {
    #[must_use]
    pub fn lists(&self, sensor: Sensor) -> bool {
        self.sensors.contains(&sensor)
    }

    /// # Errors
    /// Why this pairing is not allowed.  `admin`: an Admin signed in for it.
    pub fn may_pair(&self, sensor: Sensor, admin: bool) -> Result<Code, No> {
        match (self.level, self.lists(sensor), admin) {
            (Level::High, false, _) => Err(No::NotListed),
            (Level::High, true, _) | (Level::Standard, true, false) => Ok(Code::Required),
            (_, _, true) | (Level::Basic, true, false) => Ok(Code::Optional),
            (_, false, false) => Err(No::NeedsAdmin),
        }
    }

    /// # Errors
    /// `NotListed` at the level `high`.
    pub fn may_connect(&self, sensor: Sensor) -> Result<(), No> {
        if self.level == Level::High && !self.lists(sensor) {
            return Err(No::NotListed);
        }
        Ok(())
    }

    /// May a link with these properties be read from and written to?
    ///
    /// # Errors
    /// `NeedsCode` at the level `high`.
    pub fn may_use(&self, encrypted: bool, authenticated: bool) -> Result<(), No> {
        if self.level == Level::High && !(encrypted && authenticated) {
            return Err(No::NeedsCode);
        }
        Ok(())
    }

    /// May an Admin switch the radio on at the device?
    ///
    /// # Errors
    /// `AdminOffOnly` at the level `high`.
    pub fn may_switch_on(&self) -> Result<(), No> {
        if self.level == Level::High {
            return Err(No::AdminOffOnly);
        }
        Ok(())
    }
}

/// The `bluetooth` lines of one file, in any order.
#[derive(Default)]
pub(crate) struct Lines {
    on: Option<bool>,
    level: Option<Level>,
    sensors: Vec<Sensor>,
    unmanaged: bool,
}

impl Lines {
    /// One line, without the word `bluetooth`.
    pub(crate) fn add(&mut self, words: &[&str]) -> Result<(), Refusal> {
        let once = |free: bool| free.then_some(()).ok_or(Refusal::Structure);
        match words {
            ["on"] | ["off"] => {
                once(self.on.is_none())?;
                self.on = Some(words == ["on"]);
            }
            ["unmanaged"] => {
                once(!self.unmanaged)?;
                self.unmanaged = true;
            }
            ["level", word] => {
                let level = Level::from_word(word).ok_or(Refusal::UnknownLine)?;
                once(self.level.is_none())?;
                self.level = Some(level);
            }
            ["allow", address] => self.allow(Sensor::parse(address, false)?)?,
            ["allow", address, "random"] => self.allow(Sensor::parse(address, true)?)?,
            _ => return Err(Refusal::UnknownLine),
        }
        Ok(())
    }

    fn allow(&mut self, sensor: Sensor) -> Result<(), Refusal> {
        if self.sensors.contains(&sensor) {
            return Err(Refusal::Structure);
        }
        if self.sensors.len() >= MAX_SENSORS {
            return Err(Refusal::TooMany);
        }
        self.sensors.push(sensor);
        Ok(())
    }

    /// After the last line; `None` = there was none.
    pub(crate) fn finish(self) -> Result<Option<Change>, Refusal> {
        let none = self.level.is_none() && self.sensors.is_empty();
        match (self.on, self.unmanaged) {
            (None, false) if none => Ok(None),
            (None, true) if none => Ok(Some(Change::Unmanaged)),
            (Some(on), false) => Ok(Some(Change::Set(Policy {
                on,
                level: self.level.unwrap_or_default(),
                sensors: self.sensors,
            }))),
            _ => Err(Refusal::Structure),
        }
    }
}

/// The policy file on the device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    /// Of the profile it came with.
    pub seq: u64,
    pub policy: Policy,
}

impl Stored {
    #[must_use]
    pub fn serialize(&self) -> String {
        use core::fmt::Write as _;
        let mut out = alloc::format!(
            "nxbt-policy 1\nseq {}\nbluetooth {}\nbluetooth level {}\n",
            self.seq,
            switch_word(self.policy.on),
            self.policy.level.word()
        );
        for s in &self.policy.sensors {
            let kind = if s.random { " random" } else { "" };
            let _ = writeln!(out, "bluetooth allow {}{kind}", s.address_text());
        }
        out.push_str("end\n");
        out
    }

    /// `None` for anything but exactly what `serialize` writes.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let body = text.strip_prefix("nxbt-policy 1\n")?;
        let mut rows = body.strip_suffix("end\n")?.lines();
        let seq = number(rows.next()?.strip_prefix("seq ")?).ok()?;
        let mut lines = Lines::default();
        for row in rows {
            let words: Vec<&str> = row.strip_prefix("bluetooth ")?.split(' ').collect();
            lines.add(&words).ok()?;
        }
        let Ok(Some(Change::Set(policy))) = lines.finish() else {
            return None;
        };
        let stored = Self { seq, policy };
        (stored.serialize() == text).then_some(stored)
    }
}

fn switch_word(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

/// What a device with a policy says about it.  No address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InReport {
    InForce {
        /// The radio as it is now; an Admin may have changed it.
        on: bool,
        level: Level,
        listed: usize,
    },
    /// The policy cannot be read; nothing uses the radio.
    Damaged,
}

impl InReport {
    /// The report line without the word `bluetooth`.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::InForce { on, level, listed } => {
                alloc::format!("{} {} listed {listed}", switch_word(*on), level.word())
            }
            Self::Damaged => String::from("damaged"),
        }
    }

    pub(crate) fn from_words(words: &[&str]) -> Option<Self> {
        match words {
            ["damaged"] => Some(Self::Damaged),
            [on @ ("on" | "off"), level, "listed", n] => Some(Self::InForce {
                on: *on == "on",
                level: Level::from_word(level)?,
                listed: number(n).ok().filter(|n| *n <= MAX_SENSORS)?,
            }),
            _ => None,
        }
    }
}
