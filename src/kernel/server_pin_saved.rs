// SPDX-License-Identifier: GPL-2.0-only
//! Server pins typed at the console, kept for the next boots (2026-12-28,
//! owner: a pin that was set must survive a restart): text form of
//! `/etc/agentic/server-pins.saved` and the edits to it.
//!
//! Pure leaf: no file system, no registry.  Glue: `server_pin`.
//!
//! The signed `server-pins.conf` stays what a provisioning tool writes.  This
//! file needs no signature because only the kernel writes it
//! (`fs_write_policy::KERNEL_ONLY_WRITE_FILES`), and only for a line typed by
//! a person.  It never holds a `strict` directive.
//!
//! Decoding is strict: anything unexpected, or a file cut short (no `end`),
//! means the list is unusable.  The glue then refuses all outbound TLS,
//! because a revocation may be missing.  Revocations are in the same file as the pins, so a pin
//! can never come back without the revocation typed after it.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub const PATH: &str = "/etc/agentic/server-pins.saved";
/// As many as the registry holds (`server_pin::MAX_SERVER_PINS`).
pub const ENTRIES_MAX: usize = 64;
const HOST_MAX: usize = 253;
/// Longest valid file: every line at its longest, plus magic and `end`.
pub const FILE_MAX: usize = 32 + ENTRIES_MAX * (HOST_MAX + 68);

const MAGIC: &str = "nxpins 1";
/// `ServerPinKind::RevokedCertSha256` and its host field.
const KIND_REVOKED: u8 = 4;
const REVOKED_HOST: &str = "*";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub host: String,
    /// `ServerPinKind` as a number: 1 leaf, 3 CA anchor, 4 revoked.
    pub kind: u8,
    pub hash: [u8; 32],
}

impl Entry {
    fn valid(&self) -> bool {
        let host_ok = !self.host.is_empty()
            && self.host.len() <= HOST_MAX
            && self.host.bytes().all(|b| b.is_ascii_graphic());
        host_ok
            && matches!(self.kind, 1 | 3 | KIND_REVOKED)
            && (self.kind == KIND_REVOKED) == (self.host == REVOKED_HOST)
    }

    fn same(&self, o: &Entry) -> bool {
        self.kind == o.kind && self.hash == o.hash && self.host.eq_ignore_ascii_case(&o.host)
    }
}

pub fn encode(list: &[Entry]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::from(MAGIC);
    s.push('\n');
    for e in list {
        s.push_str(&e.host);
        s.push(' ');
        s.push(char::from(b'0' + e.kind));
        s.push(' ');
        for b in e.hash {
            s.push(char::from(DIGITS[usize::from(b >> 4)]));
            s.push(char::from(DIGITS[usize::from(b & 15)]));
        }
        s.push('\n');
    }
    s.push_str("end\n");
    s
}

pub fn decode(file: &[u8]) -> Option<Vec<Entry>> {
    let text = core::str::from_utf8(file).ok()?;
    let body = text
        .strip_prefix(MAGIC)?
        .strip_prefix('\n')?
        .strip_suffix("end\n")?;
    let mut list = Vec::new();
    if body.is_empty() {
        return Some(list);
    }
    for line in body.strip_suffix('\n')?.split('\n') {
        let mut f = line.split(' ');
        let e = Entry {
            host: f.next()?.to_string(),
            kind: f.next()?.parse().ok()?,
            hash: hash_from_hex(f.next()?)?,
        };
        if f.next().is_some() || !e.valid() || list.len() == ENTRIES_MAX {
            return None;
        }
        list.push(e);
    }
    Some(list)
}

/// `Some(true)` = added, `Some(false)` = was there, `None` = does not fit.
pub fn add(list: &mut Vec<Entry>, e: Entry) -> Option<bool> {
    if list.iter().any(|x| x.same(&e)) {
        return Some(false);
    }
    if !e.valid() || list.len() >= ENTRIES_MAX {
        return None;
    }
    list.push(e);
    Some(true)
}

/// Remove every entry of `kind` for `host`; with `hash`, only that one.
/// Returns whether the list changed.
pub fn remove(list: &mut Vec<Entry>, host: &str, kind: u8, hash: Option<&[u8; 32]>) -> bool {
    let before = list.len();
    list.retain(|e| {
        !(e.kind == kind && e.host.eq_ignore_ascii_case(host) && hash.is_none_or(|h| *h == e.hash))
    });
    list.len() != before
}

fn hash_from_hex(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (o, p) in out.iter_mut().zip(b.chunks_exact(2)) {
        *o = digit(p[0])? << 4 | digit(p[1])?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(host: &str, kind: u8, b: u8) -> Entry {
        Entry {
            host: host.to_string(),
            kind,
            hash: [b; 32],
        }
    }

    #[test]
    fn saved_pins_round_trip_and_fit() {
        assert_eq!(decode(encode(&[]).as_bytes()), Some(Vec::new()));
        let l = [e("search.home.arpa", 3, 0x49), e("a.b", 1, 7), e("*", 4, 9)];
        assert_eq!(decode(encode(&l).as_bytes()).as_deref(), Some(&l[..]));
        let host = "h".repeat(HOST_MAX);
        let full: Vec<Entry> = (0..ENTRIES_MAX).map(|i| e(&host, 1, i as u8)).collect();
        assert!(encode(&full).len() <= FILE_MAX);
        assert_eq!(decode(encode(&full).as_bytes()), Some(full.clone()));
        let mut full = full;
        assert_eq!(add(&mut full, e("x", 1, 200)), None);
    }

    #[test]
    fn a_damaged_or_foreign_file_saves_nothing() {
        let good = encode(&[e("a.b", 3, 0x49), e("*", 4, 9)]);
        for cut in 0..good.len() {
            assert_eq!(decode(&good.as_bytes()[..cut]), None, "cut at {cut}");
        }
        let h = "49".repeat(32);
        for body in [
            "strict off".to_string(),
            alloc::format!("* 3 {h}"),
            alloc::format!("a.b 4 {h}"),
            alloc::format!("a.b 2 {h}"),
            alloc::format!("a.b 3 {}", &h[..62]),
            alloc::format!("a.b 3 {h} x"),
            alloc::format!(" 3 {h}"),
            String::new(),
        ] {
            let f = alloc::format!("{MAGIC}\n{body}\nend\n");
            assert_eq!(decode(f.as_bytes()), None, "{body}");
        }
    }

    #[test]
    fn edits_touch_only_what_was_named() {
        let mut l = Vec::new();
        assert_eq!(add(&mut l, e("a.b", 3, 1)), Some(true));
        assert_eq!(add(&mut l, e("A.B", 3, 1)), Some(false));
        assert_eq!(add(&mut l, e("a.b", 1, 2)), Some(true));
        assert_eq!(add(&mut l, e("*", 4, 3)), Some(true));
        assert_eq!(add(&mut l, e("*", 4, 4)), Some(true));
        assert_eq!(add(&mut l, e("bad host", 1, 4)), None);
        assert!(remove(&mut l, "*", 4, Some(&[3; 32])));
        assert!(!remove(&mut l, "*", 4, Some(&[3; 32])));
        assert!(remove(&mut l, "A.b", 3, None));
        assert_eq!(l, [e("a.b", 1, 2), e("*", 4, 4)]);
    }
}
