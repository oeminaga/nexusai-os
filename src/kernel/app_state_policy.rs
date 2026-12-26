//! Saved state of an app (2026-12-25) - pure leaf: the record on storage, the
//! list of apps an Admin allowed to use it, and when a state is set aside.
//! The glue is `app_state.rs`.  Spec
//! `docs/superpowers/specs/2026-12-25-app-profile-design.md`.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

const MAGIC: &[u8; 8] = b"NXAPPST1";
const HEAD: usize = 8 + 32 + 8;
/// Bytes a record needs beside the state.
pub const OVERHEAD: usize = HEAD + 32;

/// A run shorter than this, after a restore, counts against the state.
pub const QUICK_END_S: u64 = 60;
pub const QUICK_ENDS: u8 = 3;
/// Storage is written at most this often per app; the newest state is always
/// in memory.
pub const DISK_EVERY_S: u64 = 5;
/// Apps an Admin can allow.
pub const MAX_ALLOWED: usize = 32;

pub type Sha = fn(&[u8]) -> [u8; 32];

/// The state as it lies on storage.  `code` = digest of the app's code: other
/// code may read another form, so it starts empty.
#[must_use]
pub fn encode(code: &[u8; 32], saved_at: u64, state: &[u8], sha: Sha) -> Vec<u8> {
    let mut out = Vec::with_capacity(OVERHEAD + state.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(code);
    out.extend_from_slice(&saved_at.to_le_bytes());
    out.extend_from_slice(state);
    let sum = sha(&out);
    out.extend_from_slice(&sum);
    out
}

/// (code digest, time of saving, state); `None` for a damaged record.
#[must_use]
pub fn decode(record: &[u8], sha: Sha) -> Option<([u8; 32], u64, &[u8])> {
    let (body, sum) = record.split_at_checked(record.len().checked_sub(32)?)?;
    if sha(body) != sum || body.get(..8)? != MAGIC {
        return None;
    }
    let code = body.get(8..40)?.try_into().ok()?;
    let at = u64::from_le_bytes(body.get(40..HEAD)?.try_into().ok()?);
    Some((code, at, body.get(HEAD..)?))
}

/// How many quick ends in a row the state has now, and whether that makes it
/// one to set aside.  Only a crash or a hang counts: a person may close an app
/// three times without its state being bad.
#[must_use]
pub fn after_run(before: u8, restored: bool, failed: bool, ran_s: u64) -> (u8, bool) {
    if !(restored && failed && ran_s < QUICK_END_S) {
        return (0, false);
    }
    let now = before.saturating_add(1);
    if now >= QUICK_ENDS {
        (0, true)
    } else {
        (now, false)
    }
}

/// The apps whose state may lie on storage, each with the code it was allowed
/// for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Allowed(Vec<(String, [u8; 32])>);

impl Allowed {
    /// Everything or nothing: a cut-short file allows nobody.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let body = text.strip_suffix("end\n")?;
        let mut list = Self::default();
        for line in body.lines() {
            let (name, hex) = line.split_once(' ')?;
            if !super::app_code::valid_name(name) || list.has(name) || hex.len() != 64 {
                return None;
            }
            let mut digest = [0u8; 32];
            for (d, pair) in digest.iter_mut().zip(hex.as_bytes().chunks_exact(2)) {
                let digit = |b: u8| char::from(b).to_digit(16);
                *d = u8::try_from(digit(pair[0])? * 16 + digit(pair[1])?).ok()?;
            }
            list.0.push((String::from(name), digest));
        }
        (list.0.len() <= MAX_ALLOWED).then_some(list)
    }

    #[must_use]
    pub fn text(&self) -> String {
        let mut out = String::new();
        for (name, digest) in &self.0 {
            let _ = write!(out, "{name} ");
            for b in digest {
                let _ = write!(out, "{b:02x}");
            }
            out.push('\n');
        }
        out.push_str("end\n");
        out
    }

    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.0.iter().any(|(n, _)| n == name)
    }

    #[must_use]
    pub fn covers(&self, name: &str, code: &[u8; 32]) -> bool {
        self.0.iter().any(|(n, c)| n == name && c == code)
    }

    /// `false`: the list is full.
    #[must_use]
    pub fn allow(&mut self, name: &str, code: [u8; 32]) -> bool {
        self.deny(name);
        if self.0.len() >= MAX_ALLOWED {
            return false;
        }
        self.0.push((String::from(name), code));
        true
    }

    pub fn deny(&mut self, name: &str) {
        self.0.retain(|(n, _)| n != name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn sha(b: &[u8]) -> [u8; 32] {
        Sha256::digest(b).into()
    }

    #[test]
    fn a_record_comes_back_whole_or_not_at_all() {
        let r = encode(&[7; 32], 1_798_000_000, b"{\"bed\":2}", sha);
        assert_eq!(r.len(), OVERHEAD + 9);
        assert_eq!(
            decode(&r, sha),
            Some(([7; 32], 1_798_000_000, &b"{\"bed\":2}"[..]))
        );
        for cut in 0..r.len() {
            assert_eq!(decode(&r[..cut], sha), None, "cut at {cut}");
        }
        for i in 0..r.len() {
            let mut bad = r.clone();
            bad[i] ^= 1;
            assert_eq!(decode(&bad, sha), None, "byte {i}");
        }
    }

    #[test]
    fn three_quick_failures_after_a_restore_set_the_state_aside() {
        assert_eq!(after_run(0, true, true, 3), (1, false));
        assert_eq!(after_run(1, true, true, 59), (2, false));
        assert_eq!(after_run(2, true, true, 0), (0, true));
        // A longer run, a close by a person or a start without a restore ends
        // the row.
        assert_eq!(after_run(2, true, true, 60), (0, false));
        assert_eq!(after_run(2, true, false, 3), (0, false));
        assert_eq!(after_run(2, false, true, 3), (0, false));
    }

    #[test]
    fn the_permission_is_for_one_code_and_a_damaged_list_allows_nobody() {
        let mut l = Allowed::default();
        assert!(l.allow("ward", [0xab; 32]));
        assert!(l.allow("bed", [1; 32]));
        assert_eq!(Allowed::parse(&l.text()), Some(l.clone()));
        assert!(l.covers("ward", &[0xab; 32]) && !l.covers("ward", &[1; 32]));
        // The same app again replaces its line.
        assert!(l.allow("ward", [2; 32]));
        assert!(!l.covers("ward", &[0xab; 32]) && l.covers("ward", &[2; 32]));
        l.deny("ward");
        assert!(!l.has("ward") && l.has("bed"));
        let text = l.text();
        for cut in 0..text.len() {
            assert_eq!(Allowed::parse(&text[..cut]), None, "cut at {cut}");
        }
        assert_eq!(Allowed::parse("../x 00\nend\n"), None);
        assert_eq!(Allowed::parse("end\n"), Some(Allowed::default()));
        for i in 0..MAX_ALLOWED - 1 {
            assert!(l.allow(&alloc::format!("a{i}"), [0; 32]));
        }
        assert!(!l.allow("one-more", [0; 32]));
    }
}
