//! The signed Bluetooth policy on the device (2026-12-29, feature
//! `bluetooth`): which file it is in, and what is in force.
//!
//! Lines and rules are `nxmdm::bluetooth`; the policy arrives with a
//! management profile (`mdm_svc::check`) and is enforced in `bt_svc`.
//!
//! - Order: policy file, `mdm.state`, in force.  After a power cut in between
//!   the same profile is applied again.
//! - Not part of `mdm.state`: an older image could not read that file any
//!   more and would lose the console lock after a rollback.
//! - A file that is there and cannot be read is `Damaged`: nothing uses the
//!   radio.  It never counts as "no policy".

use alloc::vec::Vec;

use nxmdm::bluetooth::{Change, InReport, Policy, Stored, MAX_STORED};
use spin::Mutex;

use crate::kernel::{bt_svc, fs};

/// In a folder only the kernel writes (`fs_write_policy`).
pub const POLICY_PATH: &str = "/etc/agentic/bt/policy.conf";

pub enum InForce {
    /// Not managed: an Admin decides at the device.
    None,
    Damaged,
    Policy(Stored),
}

/// Asked with the lock of `bt_svc` held, so nothing here takes that one
/// inside this one.
static IN_FORCE: Mutex<InForce> = Mutex::new(InForce::None);

/// Ask the policy in force.  No I/O.
pub fn ask<R>(f: impl FnOnce(&InForce) -> R) -> R {
    f(&IN_FORCE.lock())
}

/// The policy in force, if there is a readable one.
pub fn policy() -> Option<Policy> {
    ask(|p| match p {
        InForce::Policy(s) => Some(s.policy.clone()),
        _ => None,
    })
}

pub fn damaged() -> bool {
    ask(|p| matches!(p, InForce::Damaged))
}

fn read() -> InForce {
    match fs::resolve_path(POLICY_PATH) {
        Ok(None) => return InForce::None,
        Ok(Some(_)) => {}
        Err(_) => return InForce::Damaged,
    }
    let mut buf = [0u8; MAX_STORED + 1];
    fs::read_file_path(POLICY_PATH, &mut buf)
        .ok()
        .and_then(|n| core::str::from_utf8(buf.get(..n)?).ok())
        .and_then(Stored::parse)
        .map_or(InForce::Damaged, InForce::Policy)
}

/// Before `mdm_svc::boot_init`, whose report names the policy.
pub fn boot_load() {
    *IN_FORCE.lock() = read();
    bt_svc::load_switch();
}

/// A file as it was before a change.
enum Old {
    Absent,
    Bytes(Vec<u8>),
    Unreadable,
}

impl Old {
    fn of(path: &str) -> Self {
        match fs::resolve_path(path) {
            Ok(None) => return Self::Absent,
            Ok(Some(_)) => {}
            Err(_) => return Self::Unreadable,
        }
        let mut buf = alloc::vec![0u8; MAX_STORED + 1];
        match fs::read_file_path(path, &mut buf) {
            Ok(n) if n <= MAX_STORED => {
                buf.truncate(n);
                Self::Bytes(buf)
            }
            _ => Self::Unreadable,
        }
    }

    fn put_back(&self, path: &str) {
        let _ = match self {
            Self::Absent => remove(path),
            Self::Bytes(b) => write(path, b),
            // Still not a policy, and still not "none".
            Self::Unreadable => write(path, b"unreadable\n"),
        };
    }
}

fn write(path: &str, data: &[u8]) -> Result<(), ()> {
    bt_svc::ensure_dir();
    fs::upsert_file_path(path, data).map(|_| ()).map_err(|_| ())
}

fn remove(path: &str) -> Result<(), ()> {
    match fs::resolve_path(path) {
        Ok(None) => Ok(()),
        Ok(Some(_)) => fs::delete_path(path).map_err(|_| ()),
        Err(_) => Err(()),
    }
}

/// What `store` replaced.
pub struct Undo {
    policy: Old,
    switch: Old,
}

/// Write what a profile asks for; in force only after `activate`.  `Err`: the
/// files are as they were.
pub fn store(change: &Change, seq: u64) -> Result<Undo, ()> {
    let old = Undo {
        policy: Old::of(POLICY_PATH),
        switch: Old::of(bt_svc::CONF_PATH),
    };
    let done = match change {
        Change::Set(policy) => {
            write_policy(policy, seq).and_then(|()| bt_svc::save_switch(policy.on))
        }
        // The switch first: a cut in between must not leave the radio on with
        // the policy gone.
        Change::Unmanaged => bt_svc::save_switch(false).and_then(|()| remove(POLICY_PATH)),
    };
    match done {
        Ok(()) => Ok(old),
        Err(()) => {
            undo(old);
            Err(())
        }
    }
}

fn write_policy(policy: &Policy, seq: u64) -> Result<(), ()> {
    let stored = Stored {
        seq,
        policy: policy.clone(),
    };
    write(POLICY_PATH, stored.serialize().as_bytes())
}

pub fn undo(old: Undo) {
    old.policy.put_back(POLICY_PATH);
    old.switch.put_back(bt_svc::CONF_PATH);
}

/// `change` is recorded: from here on it counts.
pub fn activate(change: &Change, seq: u64) {
    let (now, on) = match change {
        Change::Set(policy) => (
            InForce::Policy(Stored {
                seq,
                policy: policy.clone(),
            }),
            policy.on,
        ),
        Change::Unmanaged => (InForce::None, false),
    };
    bt_svc::keep_links_in_use();
    *IN_FORCE.lock() = now;
    bt_svc::policy_changed(on);
}

/// The applied profile, seen again, brings back a policy that cannot be read.
/// The switch stays as an Admin left it.  True when it did.
pub fn repair(change: &Change, seq: u64) -> bool {
    let Change::Set(policy) = change else {
        return false;
    };
    if !damaged() || write_policy(policy, seq).is_err() {
        return false;
    }
    let on = bt_svc::saved_switch().unwrap_or(policy.on);
    bt_svc::keep_links_in_use();
    *IN_FORCE.lock() = InForce::Policy(Stored {
        seq,
        policy: policy.clone(),
    });
    bt_svc::policy_changed(on);
    true
}

pub fn in_report() -> Option<InReport> {
    ask(|p| match p {
        InForce::None => None,
        InForce::Damaged => Some(InReport::Damaged),
        InForce::Policy(s) => Some(InReport::InForce {
            // Off is said once it is off, not while an app still uses it.
            on: bt_svc::switched_on() || bt_svc::enabled(),
            level: s.policy.level,
            listed: s.policy.sensors.len(),
        }),
    })
}

/// TEST ONLY: `fault inject bt-policy-damage`; counts from the next boot.
#[cfg(feature = "fault-injection")]
pub fn fault_damage() {
    let _ = write(POLICY_PATH, b"nxbt-policy 1\nseq 1\n");
}
