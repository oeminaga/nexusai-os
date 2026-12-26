//! `app.profile` (2026-12-25): how the OS treats a vendor's app - pure leaf.
//!
//! A text file beside the app's `main.py`, written by the vendor and covered
//! by the app's signature when it has one (`app_code`).  It says what happens
//! when the app ends, crashes or hangs and how much state is kept for it.  It
//! gives NO rights (those are in the signed manifest) and cannot make its app
//! the startup app.  An unknown line is a refusal, as in `nxmdm`: a misspelt
//! setting must not be a silent default.  `build.rs` compiles this file too, so
//! an image with a bad profile is not built; `tools/app_profile.py` is the host
//! mirror, `tests/fixtures/app_profile/` holds the two together.  Spec
//! `docs/superpowers/specs/2026-12-25-app-profile-design.md`.

/// In the app's folder; the same name in the signed text.
pub const FILE: &str = "app.profile";
pub const MAX_BYTES: usize = 2048;
/// Shorter would stop an app that only loads something.
pub const HANG_MIN_S: u32 = 5;
pub const HANG_MAX_S: u32 = 3600;
pub const STATE_MAX_KIB: u32 = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// `app.save` is refused.
    None,
    /// Survives the end of the app, not a restart of the device.
    Memory,
    /// Also a restart, once an Admin allowed it.
    Disk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Profile<'a> {
    pub name: &'a str,
    pub version: &'a str,
    /// Somebody closed it, or it reached its last line.
    pub restart_on_exit: bool,
    /// It ended with an error.
    pub restart_on_crash: bool,
    /// Seconds without `app.alive()` until it is stopped and started again.
    pub hang_s: Option<u32>,
    pub keep: Keep,
    /// At most this many KiB of state; 0 with [`Keep::None`].
    pub state_kib: u32,
    pub screensaver: bool,
}

/// Line (from 1) and reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bad {
    pub line: usize,
    pub why: &'static str,
}

fn name_ok(s: &str) -> bool {
    (1..=24).contains(&s.len())
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn version_ok(s: &str) -> bool {
    (1..=24).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// Plain digits: `parse` alone would also take `+5`.
fn number(s: &str, min: u32, max: u32) -> Option<u32> {
    s.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| s.parse().ok())
        .flatten()
        .filter(|n| (min..=max).contains(n))
}

fn word(value: &str, yes: &str, no: &str, why: &'static str) -> Result<bool, &'static str> {
    if value == yes {
        Ok(true)
    } else if value == no {
        Ok(false)
    } else {
        Err(why)
    }
}

/// `Some` twice is a refusal.
fn once<T>(slot: &mut Option<T>, value: T) -> Result<(), &'static str> {
    if slot.replace(value).is_some() {
        return Err("setting given twice");
    }
    Ok(())
}

/// The profile of the app in folder `folder`.
pub fn parse<'a>(text: &'a str, folder: &str) -> Result<Profile<'a>, Bad> {
    if text.len() > MAX_BYTES {
        return Err(Bad {
            line: 1,
            why: "larger than 2048 bytes",
        });
    }
    let (mut name, mut version) = (None, None);
    let (mut exit, mut crash, mut hang, mut state, mut saver) = (None, None, None, None, None);
    let (mut head, mut ended, mut last) = (false, false, 0);
    for (i, raw) in text.split('\n').enumerate() {
        let bad = |why| Bad { line: i + 1, why };
        if !raw
            .bytes()
            .all(|b| matches!(b, b' '..=b'~' | b'\t' | b'\r'))
        {
            return Err(bad("only plain ASCII text"));
        }
        // A `#` starts a comment, also behind a setting.
        let line = raw.split('#').next().unwrap_or("").trim_ascii();
        if line.is_empty() {
            continue;
        }
        last = i + 1;
        if ended {
            return Err(bad("text after `end`"));
        }
        let (key, value) = line
            .split_once([' ', '\t'])
            .map_or((line, ""), |(k, v)| (k, v.trim_ascii()));
        if !head {
            if (key, value) != ("nxapp", "1") {
                return Err(bad("the first line must be `nxapp 1`"));
            }
            head = true;
            continue;
        }
        match key {
            "end" if value.is_empty() => {
                ended = true;
                Ok(())
            }
            "name" if !name_ok(value) => Err("not an app name"),
            "name" if value != folder => Err("not the name of the app's folder"),
            "name" => once(&mut name, value),
            "version" if !version_ok(value) => Err("version: 1 to 24 of a-z A-Z 0-9 . - _"),
            "version" => once(&mut version, value),
            "on-exit" => word(value, "restart", "stop", "on-exit: restart or stop")
                .and_then(|v| once(&mut exit, v)),
            "on-crash" => word(value, "restart", "stop", "on-crash: restart or stop")
                .and_then(|v| once(&mut crash, v)),
            "on-hang" => number(value, HANG_MIN_S, HANG_MAX_S)
                .ok_or("on-hang: 5 to 3600 seconds")
                .and_then(|n| once(&mut hang, n)),
            "state" => match value.split_once([' ', '\t']) {
                None if value == "none" => Ok((Keep::None, 0)),
                Some(("memory", n)) => number(n.trim_ascii(), 1, STATE_MAX_KIB)
                    .map(|n| (Keep::Memory, n))
                    .ok_or("state: 1 to 256 KiB"),
                Some(("disk", n)) => number(n.trim_ascii(), 1, STATE_MAX_KIB)
                    .map(|n| (Keep::Disk, n))
                    .ok_or("state: 1 to 256 KiB"),
                _ => Err("state: none, memory <KiB> or disk <KiB>"),
            }
            .and_then(|v| once(&mut state, v)),
            "screensaver" => {
                word(value, "on", "off", "screensaver: on or off").and_then(|v| once(&mut saver, v))
            }
            _ => Err("unknown line"),
        }
        .map_err(bad)?;
    }
    let end = |why| Bad {
        line: last.max(1),
        why,
    };
    if !ended {
        return Err(end("no `end` line"));
    }
    let (keep, state_kib) = state.unwrap_or((Keep::None, 0));
    Ok(Profile {
        name: name.ok_or(end("no `name` line"))?,
        version: version.ok_or(end("no `version` line"))?,
        restart_on_exit: exit.unwrap_or(false),
        restart_on_crash: crash.unwrap_or(false),
        hang_s: hang,
        keep,
        state_kib,
        screensaver: saver.unwrap_or(true),
    })
}
