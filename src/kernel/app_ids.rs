//! Whose script id is it (2026-12-24, UCF SBX-001).
//!
//! A signed manifest names the id its rights are kept under.  Two owners of
//! one id would share rights and blame, so an id belongs to the first one
//! that installs under it: a Wasm app (`wasm:<name>`), a Python app
//! (`py:<name>`) or a driver (`driver:<name>`).  Whoever installs asks
//! [`may_claim`] first and claims only after the signature was accepted, so
//! that a file nobody signed takes no id.  Pure but for the one table.

use super::sandbox::capability::{CapabilitySet, ScriptId};
use alloc::string::String;
use alloc::vec::Vec;

/// The ids of apps, Wasm and Python; drivers may use any id but 0.
pub const APP_ID_MIN: u32 = 32;
pub const APP_ID_MAX: u32 = 63;

/// `app run` showed these two for Wasm apps before the table existed.
pub const OTHER_APP: &str = "manifest script id already used by another app";
pub const NOT_AN_APP: &str = "manifest script id owned by a non-app grant";

/// Who is running, as its manifest says (`app_identity`; here because the
/// pure rules of `med_app` are about it).
#[derive(Clone)]
pub struct Running {
    pub name: String,
    pub script: ScriptId,
    pub caps: CapabilitySet,
    /// SHA-256 of the signed text: this code and no other.
    pub digest: [u8; 32],
}

/// Few entries (at most one per capability slot): a list is enough.
static OWNERS: spin::Mutex<Vec<(u32, String)>> = spin::Mutex::new(Vec::new());

pub fn app_id(id: u32) -> bool {
    (APP_ID_MIN..=APP_ID_MAX).contains(&id)
}

fn check(owners: &[(u32, String)], id: u32, owner: &str) -> Result<(), &'static str> {
    match owners.iter().find(|(i, _)| *i == id) {
        Some((_, o)) if o != owner => Err(if o.starts_with("driver:") {
            NOT_AN_APP
        } else {
            OTHER_APP
        }),
        _ => Ok(()),
    }
}

/// Could `owner` have `id`?  Changes nothing.
pub fn may_claim(id: u32, owner: &str) -> Result<(), &'static str> {
    check(&OWNERS.lock(), id, owner)
}

/// `id` belongs to `owner` from here on; the owner itself may ask again.
pub fn claim_id(id: u32, owner: &str) -> Result<(), &'static str> {
    let mut owners = OWNERS.lock();
    check(&owners, id, owner)?;
    if !owners.iter().any(|(i, _)| *i == id) {
        owners.push((id, String::from(owner)));
    }
    Ok(())
}

/// Give `id` back; nothing happens when it is not `owner`'s.
pub fn release_id(id: u32, owner: &str) {
    OWNERS.lock().retain(|(i, o)| *i != id || o != owner);
}

pub fn owns(id: u32, owner: &str) -> bool {
    OWNERS.lock().iter().any(|(i, o)| *i == id && o == owner)
}

/// The number an audit row carries as its user when an app acted: above
/// every device user (`user_store_codec::MAX_USER_ID`), so that no row of an
/// app can be read as a person's.
pub const fn audit_user(script: u32) -> u32 {
    0x8000_0000 + script
}

/// Whom an audit row names, for a person to read.
pub fn actor(user: u32) -> String {
    match user {
        0 => "kernel".into(),
        // "No user": a refused caller nobody could name.
        u32::MAX => "system".into(),
        n if n < audit_user(0) => alloc::format!("user{n}"),
        n if n == audit_user(0) => "agent".into(),
        n => alloc::format!("app:{}", n - audit_user(0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The table is one static and tests run in parallel: every test uses ids
    // of its own.
    #[test]
    fn one_id_has_one_owner() {
        assert_eq!(claim_id(33, "py:ward"), Ok(()));
        assert_eq!(claim_id(33, "py:ward"), Ok(()), "the same owner again");
        assert_eq!(claim_id(33, "py:other"), Err(OTHER_APP));
        // The same name as a Wasm app is another program.
        assert_eq!(claim_id(33, "wasm:ward"), Err(OTHER_APP));
        assert!(owns(33, "py:ward") && !owns(33, "py:other"));
    }

    #[test]
    fn asking_takes_nothing() {
        assert_eq!(may_claim(34, "py:a"), Ok(()));
        assert!(!owns(34, "py:a"));
        assert_eq!(claim_id(34, "py:b"), Ok(()));
        assert_eq!(may_claim(34, "py:a"), Err(OTHER_APP));
    }

    #[test]
    fn a_released_id_is_free_and_only_its_owner_releases_it() {
        assert_eq!(claim_id(35, "driver:probe"), Ok(()));
        assert_eq!(claim_id(35, "py:ward"), Err(NOT_AN_APP));
        release_id(35, "py:ward");
        assert_eq!(claim_id(35, "py:ward"), Err(NOT_AN_APP));
        release_id(35, "driver:probe");
        assert_eq!(claim_id(35, "py:ward"), Ok(()));
    }

    #[test]
    fn an_audited_app_is_no_device_user() {
        assert_eq!(audit_user(40), 0x8000_0028);
        // `user_store_codec::MAX_USER_ID`; the kernel asserts it at compile
        // time in `app_identity`.
        assert!(audit_user(0) > 0x7FFF_FFFF);
        // The mark of "no user" in the audit rows is another number.
        assert_ne!(audit_user(APP_ID_MAX), u32::MAX);
    }

    #[test]
    fn a_row_names_its_app() {
        for (user, name) in [
            (0, "kernel"),
            (2, "user2"),
            (0x7FFF_FFFF, "user2147483647"),
            (0x8000_0000, "agent"),
            (audit_user(49), "app:49"),
            (u32::MAX, "system"),
        ] {
            assert_eq!(actor(user), name);
        }
    }

    #[test]
    fn app_range() {
        for (id, app) in [(0, false), (31, false), (32, true), (63, true), (64, false)] {
            assert_eq!(app_id(id), app, "{id}");
        }
    }
}
