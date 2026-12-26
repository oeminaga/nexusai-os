//! Which bytes are a signed Python app (2026-12-24, UCF SBX-001).
//!
//! An app is the folder `/sandbox/<name>/` with `main.py`.  Its manifest
//! signs one digest over all code in that folder, so the device can tell
//! before and during a run that no imported file was changed after signing.
//! Data files (settings, pictures) are outside it on purpose: the app writes
//! them itself.  Pure: the caller walks the folder, reads and hashes, and
//! hashes [`Code::text`] for the manifest's `source_hash`.
//! `tools/py_app.py` computes the same bytes; `tests/fixtures/py_app/` holds
//! the two together.  Spec section 4 of
//! `docs/superpowers/specs/2026-12-24-app-medical-access-design.md`.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

/// Spec section 4: what one app may hold.  Both bound the work and memory
/// the device spends before it knows whether a signature fits.
pub const MAX_FILES: usize = 64;
pub const MAX_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PATH: usize = 255;

/// How the OS treats the app (`app_profile`).  Signed with the code when it is
/// there, so a changed setting is a changed app; never code itself.  The text
/// of an app without one is what it was before 2026-12-25.
pub const PROFILE: &str = "app.profile";

/// First line of the signed text; a change of the form needs a new word, so
/// that no old signature covers a new meaning.
const HEADER: &str = "nxapp-py-1";

/// One code file, as the caller found and hashed it.
pub struct CodeFile {
    /// Relative to the app folder.
    pub path: String,
    pub size: u32,
    pub sha256: [u8; 32],
}

/// Why a folder has no digest.  Refused whole: a file left out of the text
/// would be a file nobody signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadCode {
    NoMain,
    TooMany,
    TooLarge,
    BadPath,
}

/// The code of one app: its name and files, sorted by path bytes.
pub struct Code {
    name: String,
    files: Vec<CodeFile>,
}

/// The names an app may have: the rule of `wasi_shim::valid_app_name`, which
/// exists only with feature `wasm-apps` (moved here from `cli.rs` 2026-12-24).
pub fn valid_name(name: &str) -> bool {
    (1..=24).contains(&name.len())
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

/// What counts as code, i.e. what the signature covers.
// Case-sensitive on purpose: the interpreter imports `.py` and `.mpy` only,
// and `tools/py_app.py` must list the same files.
#[allow(clippy::case_sensitive_file_extension_comparisons)]
pub fn is_code(path: &str) -> bool {
    path.ends_with(".py") || path.ends_with(".mpy")
}

/// What the signature covers: code anywhere in the folder and the one profile
/// at its top.
pub fn is_signed(path: &str) -> bool {
    is_code(path) || path == PROFILE
}

/// Printable ASCII without space and backslash, so that no path can forge or
/// blur a line of the signed text, and only plain relative components, so
/// that no listed path leaves the folder or names one file twice.
fn good_path(path: &str) -> bool {
    path.len() <= MAX_PATH
        && path.bytes().all(|b| b.is_ascii_graphic() && b != b'\\')
        && path.split('/').all(|c| !matches!(c, "" | "." | ".."))
}

impl Code {
    /// `name` is trusted: the caller has checked it as an app name.
    pub fn new(name: &str, mut files: Vec<CodeFile>) -> Result<Code, BadCode> {
        if files.len() > MAX_FILES {
            return Err(BadCode::TooMany);
        }
        if !files
            .iter()
            .all(|f| good_path(&f.path) && is_signed(&f.path))
        {
            return Err(BadCode::BadPath);
        }
        // u64: at most 64 sizes of 32 bits cannot wrap it.
        if files.iter().map(|f| u64::from(f.size)).sum::<u64>() > MAX_BYTES {
            return Err(BadCode::TooLarge);
        }
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        if files
            .windows(2)
            .any(|w| matches!(w, [a, b] if a.path == b.path))
        {
            return Err(BadCode::BadPath);
        }
        if !files.iter().any(|f| f.path == "main.py") {
            return Err(BadCode::NoMain);
        }
        Ok(Code {
            name: String::from(name),
            files,
        })
    }

    /// The signed form (spec section 4).
    pub fn text(&self) -> String {
        let mut out = String::new();
        // Writing to a `String` cannot fail.
        let _ = write!(out, "{HEADER}\n{}\n", self.name);
        for f in &self.files {
            let _ = write!(out, "{} {} ", f.path, f.size);
            for b in f.sha256 {
                let _ = write!(out, "{b:02x}");
            }
            out.push('\n');
        }
        out
    }

    /// May an import run these bytes: only under the path they were signed at.
    pub fn allows(&self, rel_path: &str, sha256: &[u8; 32]) -> bool {
        is_code(rel_path) && self.lists(rel_path, sha256)
    }

    /// Are these the signed bytes of that file?
    pub fn lists(&self, rel_path: &str, sha256: &[u8; 32]) -> bool {
        self.files
            .iter()
            .any(|f| f.path == rel_path && f.sha256 == *sha256)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::string::ToString;
    use std::{format, vec};

    fn sha(b: &[u8]) -> [u8; 32] {
        Sha256::digest(b).into()
    }

    fn hex_of(d: &[u8; 32]) -> String {
        d.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// SHA-256 of `b` as hex, the form of one line in the signed text.
    fn hex(b: &[u8]) -> String {
        hex_of(&sha(b))
    }

    fn f(path: &str, bytes: &[u8]) -> CodeFile {
        CodeFile {
            path: path.to_string(),
            size: bytes.len() as u32,
            sha256: sha(bytes),
        }
    }

    fn sized(path: &str, size: u32) -> CodeFile {
        CodeFile {
            path: path.to_string(),
            size,
            sha256: [0; 32],
        }
    }

    fn refusal(files: Vec<CodeFile>) -> Option<BadCode> {
        Code::new("ward", files).err()
    }

    #[test]
    fn text_is_the_signed_form() {
        let c = Code::new("ward", vec![f("main.py", b"a"), f("lib/x.py", b"bb")]).unwrap();
        let want = format!(
            "nxapp-py-1\nward\nlib/x.py 2 {}\nmain.py 1 {}\n",
            hex(b"bb"),
            hex(b"a")
        );
        assert_eq!(c.text(), want);
    }

    #[test]
    fn a_profile_is_signed_and_never_code() {
        let c = Code::new("ward", vec![f("main.py", b"a"), f(PROFILE, b"p")]).unwrap();
        let want = format!(
            "nxapp-py-1\nward\napp.profile 1 {}\nmain.py 1 {}\n",
            hex(b"p"),
            hex(b"a")
        );
        assert_eq!(c.text(), want);
        assert!(c.lists(PROFILE, &sha(b"p")) && !c.lists(PROFILE, &sha(b"q")));
        assert!(!c.allows(PROFILE, &sha(b"p")));
        // Only the one at the top of the folder.
        assert_eq!(
            refusal(vec![f("main.py", b"a"), f("lib/app.profile", b"p")]),
            Some(BadCode::BadPath)
        );
    }

    #[test]
    fn app_names() {
        for n in ["a", "door-alert", "x_1", "abcdefghijklmnopqrstuvwx"] {
            assert!(valid_name(n), "{n}");
        }
        for n in [
            "",
            "A",
            "a b",
            "a/b",
            "..",
            "a.py",
            "\u{e9}",
            "abcdefghijklmnopqrstuvwxy",
        ] {
            assert!(!valid_name(n), "{n}");
        }
    }

    #[test]
    fn code_is_py_and_mpy() {
        assert!(is_code("main.py"));
        assert!(is_code("lib/x.mpy"));
        for p in ["settings.json", "main.pyc", "a.PY", "py", "x.py/data"] {
            assert!(!is_code(p), "{p}");
        }
    }

    #[test]
    fn no_main_is_refused() {
        assert_eq!(refusal(vec![]), Some(BadCode::NoMain));
        assert_eq!(refusal(vec![f("lib/main.py", b"a")]), Some(BadCode::NoMain));
        assert_eq!(refusal(vec![f("main.mpy", b"a")]), Some(BadCode::NoMain));
    }

    #[test]
    fn limits() {
        let many = |n: usize| {
            let mut v = vec![sized("main.py", 1)];
            v.extend((1..n).map(|i| sized(&format!("m{i}.py"), 1)));
            v
        };
        assert_eq!(refusal(many(64)), None);
        assert_eq!(refusal(many(65)), Some(BadCode::TooMany));

        const TWO_MIB: u32 = 2 * 1024 * 1024;
        let two = |other: u32| vec![sized("main.py", TWO_MIB - 1), sized("b.py", other)];
        assert_eq!(refusal(two(1)), None);
        assert_eq!(refusal(two(2)), Some(BadCode::TooLarge));
        // A sum that does not fit u32 is still too large, not wrapped to small.
        assert_eq!(refusal(two(u32::MAX)), Some(BadCode::TooLarge));
    }

    #[test]
    fn bad_paths() {
        let long = |n: usize| format!("{}.py", "a".repeat(n - 3));
        for p in [
            "../x.py",
            "/x.py",
            "a b.py",
            "a\nb.py",
            "",
            "./x.py",
            "a//x.py",
            "a/../x.py",
            "a/./x.py",
            "a\\b.py",
            "a\tb.py",
            "a\u{7f}.py",
            "\u{e9}.py",
            "x.py/",
            "data.json",
            &long(256),
        ] {
            assert_eq!(
                refusal(vec![sized("main.py", 1), sized(p, 1)]),
                Some(BadCode::BadPath),
                "{p:?}"
            );
        }
        assert_eq!(
            refusal(vec![sized("main.py", 1), sized(&long(255), 1)]),
            None
        );
        assert_eq!(
            refusal(vec![
                sized("main.py", 1),
                sized("x.py", 1),
                sized("x.py", 2)
            ]),
            Some(BadCode::BadPath)
        );
    }

    #[test]
    fn only_listed_bytes_load() {
        let c = Code::new("ward", vec![f("main.py", b"a"), f("lib/x.py", b"bb")]).unwrap();
        assert!(c.allows("main.py", &sha(b"a")));
        assert!(c.allows("lib/x.py", &sha(b"bb")));
        assert!(!c.allows("main.py", &sha(b"changed")));
        assert!(!c.allows("main.py", &sha(b"bb")));
        assert!(!c.allows("other.py", &sha(b"a")));
    }

    /// The same two constants are in `tests/python/test_py_app.py`: the
    /// signing tool and the device must agree on the bytes of a real folder.
    #[test]
    fn fixtures_match_the_tool() {
        macro_rules! fx {
            ($app:literal, $rel:literal) => {
                f(
                    $rel,
                    include_bytes!(concat!("../../tests/fixtures/py_app/", $app, "/", $rel)),
                )
            };
        }
        let one = Code::new("one", vec![fx!("one", "main.py")]).unwrap();
        assert_eq!(
            hex(one.text().as_bytes()),
            "910f00b97ef38d162af8222ea70a0e8c1e6884c07c7f5879694930fbd60d2a16"
        );
        let helpers = Code::new(
            "helpers",
            vec![
                fx!("helpers", "util/extra.py"),
                fx!("helpers", "main.py"),
                fx!("helpers", "util.py"),
                fx!("helpers", "Zed.py"),
            ],
        )
        .unwrap();
        assert_eq!(
            hex(helpers.text().as_bytes()),
            "fe9cdb791daf9474f31f203747ffdab3cb757966327098d569b122e2d9b19c99"
        );
        let ward = Code::new(
            "ward",
            vec![fx!("ward", "main.py"), fx!("ward", "app.profile")],
        )
        .unwrap();
        assert_eq!(
            hex(ward.text().as_bytes()),
            "27edd27f232818fdc81efd0c31acbb7b825a7e56744f31e138be60d202f384a0"
        );
    }
}
