// SPDX-License-Identifier: GPL-2.0-only
//! The Wi-Fi network joined again at every boot (2026-12-28, owner: Wi-Fi
//! must survive a restart once it is configured): text form of
//! `/etc/agentic/wifi.conf` and the rule when a typed join is saved.
//!
//! Pure leaf: no file system, no radio, no clock.  Glue: `wifi_svc`.
//!
//! The file holds the password (WPA3 needs it, a derived key is not
//! enough), so it is a `fs_write_policy::KERNEL_ONLY_PATHS` file: no console
//! verb, SFTP or script reads it, and on the card it lies under the file
//! system's key.  Name and password are hex: both may hold any byte.
//!
//! Decoding is strict: anything unexpected, or a file cut short (no `end`),
//! means "nothing saved", never half a password.
//!
//! Host tests: inline, mounted by `tests/kernel_unit_tests.rs`.

use alloc::string::String;
use alloc::vec::Vec;
use zeroize::Zeroize;

pub const PATH: &str = "/etc/agentic/wifi.conf";
/// SSID limit of 802.11.
pub const SSID_MAX: usize = 32;
/// `wifi_sta` holds no longer password.
pub const PASS_MAX: usize = 128;
/// Longest valid file: the fixed lines and two hex fields.
pub const FILE_MAX: usize = 64 + 2 * (SSID_MAX + PASS_MAX);

const MAGIC: &str = "nxwifi 1";

/// One network with its password.  Wiped when dropped; no `Debug`, so it
/// cannot be printed by accident.
#[derive(Clone, PartialEq, Eq)]
pub struct Network {
    pub ssid: Vec<u8>,
    /// Empty = open or Enhanced Open network.
    pub pass: Vec<u8>,
    /// Typed with `--wpa3`: the join at boot refuses WPA2 as well.
    pub wpa3_only: bool,
}

impl Drop for Network {
    fn drop(&mut self) {
        self.pass.zeroize();
    }
}

impl Network {
    pub fn new(ssid: &[u8], pass: &[u8], wpa3_only: bool) -> Option<Network> {
        if ssid.is_empty() || ssid.len() > SSID_MAX || pass.len() > PASS_MAX {
            return None;
        }
        Some(Network {
            ssid: ssid.to_vec(),
            pass: pass.to_vec(),
            wpa3_only,
        })
    }

    /// The caller wipes the text after the write.
    pub fn encode(&self) -> String {
        // Full capacity at once: a growing string would leave copies of the
        // password behind in freed memory.
        let mut s = String::with_capacity(FILE_MAX);
        s.push_str(MAGIC);
        s.push_str("\nssid=");
        push_hex(&mut s, &self.ssid);
        s.push_str("\npass=");
        push_hex(&mut s, &self.pass);
        s.push_str(if self.wpa3_only {
            "\nwpa3-only=1\nend\n"
        } else {
            "\nwpa3-only=0\nend\n"
        });
        s
    }

    pub fn decode(file: &[u8]) -> Option<Network> {
        let text = core::str::from_utf8(file).ok()?.strip_suffix('\n')?;
        let mut lines = text.split('\n');
        if lines.next()? != MAGIC {
            return None;
        }
        let ssid = from_hex(lines.next()?.strip_prefix("ssid=")?, SSID_MAX)?;
        let mut pass = from_hex(lines.next()?.strip_prefix("pass=")?, PASS_MAX)?;
        let wpa3_only = match lines.next() {
            Some("wpa3-only=0") => Some(false),
            Some("wpa3-only=1") => Some(true),
            _ => None,
        };
        let whole = lines.next() == Some("end") && lines.next().is_none();
        match wpa3_only {
            Some(wpa3_only) if whole && !ssid.is_empty() => Some(Network {
                ssid,
                pass,
                wpa3_only,
            }),
            _ => {
                pass.zeroize();
                None
            }
        }
    }
}

/// A typed join is saved once the station is connected to that very
/// network: a mistyped password must not replace one that works, and a join
/// started by something else in the meantime is not the operator's choice.
pub fn save_now(pending_ssid: &[u8], connected: bool, joined_ssid: &[u8]) -> bool {
    connected && !pending_ssid.is_empty() && pending_ssid == joined_ssid
}

fn push_hex(s: &mut String, bytes: &[u8]) {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    for b in bytes {
        s.push(char::from(DIGITS[usize::from(b >> 4)]));
        s.push(char::from(DIGITS[usize::from(b & 15)]));
    }
}

fn from_hex(s: &str, max: usize) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if !b.len().is_multiple_of(2) || b.len() / 2 > max {
        return None;
    }
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    // Checked before anything is stored, so no partial password is dropped
    // without being wiped.
    if !b.iter().all(|&c| digit(c).is_some()) {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 2);
    for p in b.chunks_exact(2) {
        out.push(digit(p[0])? << 4 | digit(p[1])?);
    }
    Some(out)
}

/// Wi-Fi passwords the device used since the restart, so that none leaves in
/// a prompt for a REMOTE model (owner, 2026-12-30: "remote should not be
/// allowed to access to password").  RAM only, the newest eight; one more
/// copy of a secret, wiped when it is pushed out.  One shorter than 8 bytes
/// counts only as a whole word.
pub struct UsedPasswords {
    slots: [([u8; 128], u8); 8],
    next: usize,
}

impl UsedPasswords {
    pub const fn new() -> Self {
        Self {
            slots: [([0; 128], 0); 8],
            next: 0,
        }
    }

    pub fn note(&mut self, pass: &[u8]) {
        let known = self.slots.iter().any(|(b, n)| &b[..*n as usize] == pass);
        if pass.is_empty() || pass.len() > 128 || known {
            return;
        }
        let slot = &mut self.slots[self.next % 8];
        slot.0.zeroize();
        slot.0[..pass.len()].copy_from_slice(pass);
        slot.1 = pass.len() as u8;
        self.next = (self.next + 1) % 8;
    }

    /// Is one of them in these texts, byte for byte?
    pub fn holds(&self, parts: &[&[u8]]) -> bool {
        self.slots.iter().any(|(buf, len)| {
            let pw = &buf[..*len as usize];
            // A short one (no WPA password, SAE allows it) only as a whole
            // word: it would match ordinary text otherwise.
            let word = |t: &[u8], at: usize| {
                let edge = |b: Option<&u8>| b.is_none_or(|b| !b.is_ascii_alphanumeric());
                pw.len() >= 8
                    || (edge(at.checked_sub(1).and_then(|i| t.get(i)))
                        && edge(t.get(at + pw.len())))
            };
            !pw.is_empty()
                && parts.iter().any(|t| {
                    t.windows(pw.len())
                        .enumerate()
                        .any(|(at, w)| w == pw && word(t, at))
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_network_comes_back_as_it_was_saved() {
        for (ssid, pass, wpa3) in [
            (&b"Home net"[..], &b"pass word=\n#1"[..], false),
            (b"open", b"", false),
            (&[0xff, 0, b'\n'], &[0x80; PASS_MAX], true),
            (&[b's'; SSID_MAX], &[b'p'; PASS_MAX], true),
        ] {
            let n = Network::new(ssid, pass, wpa3).unwrap();
            let text = n.encode();
            assert!(text.len() <= FILE_MAX);
            assert!(Network::decode(text.as_bytes()) == Some(n));
        }
    }

    #[test]
    fn limits_are_those_of_the_station() {
        assert!(Network::new(b"", b"x", false).is_none());
        assert!(Network::new(&[b's'; SSID_MAX + 1], b"", false).is_none());
        assert!(Network::new(b"s", &[b'p'; PASS_MAX + 1], false).is_none());
    }

    #[test]
    fn a_file_cut_short_or_changed_is_nothing_saved() {
        let text = Network::new(b"net", b"password", false).unwrap().encode();
        for n in 0..text.len() {
            assert!(Network::decode(&text.as_bytes()[..n]).is_none(), "{n}");
        }
        for bad in [
            text.replace("nxwifi 1", "nxwifi 2"),
            text.replace("ssid=6e6574", "ssid="),
            text.replace("ssid=6e", "ssid=6E"),
            text.replace("ssid=6e", "ssid=6"),
            text.replace("wpa3-only=0", "wpa3-only=2"),
            format!("{text}more\n"),
            text.replace("pass=", &format!("pass={}", "00".repeat(PASS_MAX))),
        ] {
            assert!(Network::decode(bad.as_bytes()).is_none(), "{bad}");
        }
    }

    #[test]
    fn saved_only_when_joined_to_the_network_that_was_typed() {
        assert!(save_now(b"net", true, b"net"));
        assert!(!save_now(b"net", false, b"net"));
        assert!(!save_now(b"net", true, b"other"));
        assert!(!save_now(b"", true, b""));
    }

    #[test]
    fn a_used_password_is_found_in_any_text_and_short_ones_are_ignored() {
        let mut u = UsedPasswords::new();
        assert!(!u.holds(&[b"anything"]));
        u.note(b"hunter22");
        u.note(b"short");
        assert!(
            u.holds(&[b"the key is short."]),
            "a short one as a whole word"
        );
        assert!(!u.holds(&[b"shortly after"]));
        assert!(u.holds(&[b"system", b"earlier: wifi connect LabNet hunter22\n"]));
        assert!(u.holds(&[b"join LabNet using hunter22"]));
        assert!(!u.holds(&[b"what is the weather", b"shorter hunter2"]));
        for p in [
            &b"aaaaaaa1"[..],
            b"aaaaaaa2",
            b"aaaaaaa3",
            b"aaaaaaa4",
            b"aaaaaaa5",
            b"aaaaaaa6",
        ] {
            u.note(p);
        }
        assert!(u.holds(&[b"hunter22"]));
        u.note(b"dddddddd");
        assert!(!u.holds(&[b"hunter22"]), "the oldest is pushed out");
        assert!(u.holds(&[b"dddddddd"]));
    }
}
