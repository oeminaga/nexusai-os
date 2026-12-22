//! Example apps on the card (2026-12-12, feature `example-apps`).
//!
//! The RK3588 images stage no file tree and default to a per-boot FS key,
//! so an app pushed with `nxdev` is not there after a flash.  build.rs
//! embeds the Python apps of `examples/nxtools`, the Wasm `hello` app and the
//! Rattle examples that were built (`generate_example_apps`); this boot hook writes each one to the place
//! `nxdev` would have put it:
//!
//! - `/sandbox/<name>/main.py`  -> `python run /sandbox/<name>/main.py`
//! - `/opt/nxapps/<name>.wasm`  -> `app run <name>` (feature `wasm-apps`)
//!
//! An operator's own copy (or a newer push) outranks the image's example
//! and is never rewritten; an example nobody edited follows the image
//! (`decide`, marks in `/etc/agentic/example_apps.seed`, 2026-12-19).  A kernel-internal
//! writer like the other boot-created roots, so the operator FS ACL does not
//! apply.  No signed manifest is seeded: a Wasm example runs with no
//! capability grant (UCF SBX-001 is unchanged).
//!
//! The wording, steps and item lists in the examples are placeholders, not
//! clinical content.  Board-untested.

use crate::kernel::fs;

include!(concat!(env!("OUT_DIR"), "/example_apps.rs"));

/// `name` is one of the Python examples this image embedded.  The console
/// accepts only these as a bare-name command: the list is fixed at build
/// time, so nothing written to `/sandbox` later can add a word to it.
pub fn is_python_example(name: &[u8]) -> bool {
    PY_APPS.iter().any(|(n, _)| n.as_bytes() == name)
}

/// Create `dir` when it is absent.  `false` = it is still not there.
fn ensure_dir(dir: &str) -> bool {
    match fs::resolve_path(dir) {
        Ok(Some(_)) => true,
        Ok(None) => fs::create_dir_path(dir).is_ok(),
        Err(_) => false,
    }
}

/// Where the image notes what it seeded: one `<path> <sha256 hex>` line per
/// file.  Under `/etc/agentic`, which no operator or agent verb writes.
const MARKS: &str = "/etc/agentic/example_apps.seed";

/// The decision for a file that is already on the card (pure; host-testable
/// through its inline tests' twin in the QEMU scenario).
///
/// Board 2026-12-19: the full images keep their file system across a flash
/// (provisioned key, the flash stops below the FS base), so a card that once
/// ran an older image kept that image's `hdmi-overlay` for good and a new
/// image's example never showed.  An example the operator never touched now
/// follows the image; an operator's own copy still outranks it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Existing {
    /// Same bytes as the image's example, or the operator's own edit.
    Keep,
    /// An older example nobody edited: replace it.
    Replace,
    /// Seeded before marks existed, so nobody can tell an old example from
    /// an operator's copy: keep it beside the new one as `<file>.prev`.
    ReplaceKeepCopy,
}

fn decide(on_card: &[u8; 32], image: &[u8; 32], mark: Option<&[u8; 32]>) -> Existing {
    if on_card == image {
        return Existing::Keep;
    }
    match mark {
        None => Existing::ReplaceKeepCopy,
        // The image did not change since it seeded: the difference is the
        // operator's edit.
        Some(m) if m == image => Existing::Keep,
        Some(m) if m == on_card => Existing::Replace,
        Some(_) => Existing::Keep,
    }
}

fn hex(d: &[u8; 32]) -> alloc::string::String {
    let mut s = alloc::string::String::with_capacity(64);
    for b in d {
        s.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
        s.push(char::from(b"0123456789abcdef"[usize::from(b & 15)]));
    }
    s
}

fn unhex(t: &str) -> Option<[u8; 32]> {
    let t = t.as_bytes();
    if t.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        let hi = char::from(t[2 * i]).to_digit(16)?;
        let lo = char::from(t[2 * i + 1]).to_digit(16)?;
        *o = u8::try_from(hi * 16 + lo).ok()?;
    }
    Some(out)
}

type Marks = alloc::vec::Vec<(alloc::string::String, [u8; 32])>;

/// An unreadable or damaged marks file is "no marks": every differing file
/// is then kept as a `.prev` copy, never lost.
fn load_marks() -> Marks {
    let mut buf = alloc::vec![0u8; 8192];
    let n = fs::read_file_path(MARKS, &mut buf).unwrap_or(0);
    let mut out = Marks::new();
    if let Ok(text) = core::str::from_utf8(&buf[..n.min(buf.len())]) {
        for line in text.lines() {
            if let Some((path, h)) = line.split_once(' ') {
                if let Some(d) = unhex(h) {
                    out.push((path.into(), d));
                }
            }
        }
    }
    out
}

fn save_marks(marks: &Marks) -> bool {
    let mut text = alloc::string::String::new();
    for (path, d) in marks {
        text.push_str(path);
        text.push(' ');
        text.push_str(&hex(d));
        text.push('\n');
    }
    let _ = fs::delete_path(MARKS);
    fs::create_file_path(MARKS, text.as_bytes()).is_ok()
}

fn set_mark(marks: &mut Marks, path: &str, d: [u8; 32]) -> bool {
    if let Some(e) = marks.iter_mut().find(|(p, _)| p == path) {
        let changed = e.1 != d;
        e.1 = d;
        return changed;
    }
    marks.push((path.into(), d));
    true
}

/// Put `data` at `path`.  `Some(true)` = written (new or replaced),
/// `Some(false)` = kept the existing file, `None` = failed.
///
/// `may_replace` is false when the marks cannot be kept: a replacement that
/// leaves no mark would be taken for an unmarked file again at the next boot
/// and an operator's later edit would be moved aside every time.
fn seed_file(
    path: &str,
    data: &[u8],
    marks: &mut Marks,
    dirty: &mut bool,
    may_replace: bool,
) -> Option<bool> {
    let image = crate::kernel::crypto::sha256(data);
    match fs::resolve_path(path) {
        Ok(None) => {
            fs::create_file_path(path, data).ok()?;
            *dirty |= set_mark(marks, path, image);
            Some(true)
        }
        Ok(Some(_)) => {
            // One byte more than the example can hold: a longer file is not
            // the example and its hash only has to differ.
            let mut buf = alloc::vec![0u8; data.len().max(64 * 1024) + 1];
            let n = fs::read_file_path(path, &mut buf).ok()?.min(buf.len());
            let on_card = crate::kernel::crypto::sha256(&buf[..n]);
            let mark = marks.iter().find(|(p, _)| p == path).map(|(_, d)| *d);
            match decide(&on_card, &image, mark.as_ref()) {
                how if how == Existing::Keep || !may_replace => {
                    if on_card == image {
                        *dirty |= set_mark(marks, path, image);
                    }
                    Some(false)
                }
                how => {
                    if how == Existing::ReplaceKeepCopy {
                        let prev = alloc::format!("{path}.prev");
                        let _ = fs::delete_path(&prev);
                        fs::rename_path(path, &prev).ok()?;
                    } else {
                        fs::delete_path(path).ok()?;
                    }
                    fs::create_file_path(path, data).ok()?;
                    *dirty |= set_mark(marks, path, image);
                    Some(true)
                }
            }
        }
        Err(_) => None,
    }
}

/// Boot hook: put the embedded examples in place.  One status line with
/// the counts; a failure is reported and never fatal.
pub fn boot_seed() {
    let mut marks = load_marks();
    let mut dirty = false;
    // Proven before any file is touched: the marks file can be written.
    let may_replace = ensure_dir("/etc") && ensure_dir("/etc/agentic") && save_marks(&marks);
    let (mut written, mut kept, mut failed) = (0usize, 0usize, 0usize);
    let mut tally = |r: Option<bool>| match r {
        Some(true) => written += 1,
        Some(false) => kept += 1,
        None => failed += 1,
    };

    if !PY_APPS.is_empty() && ensure_dir("/sandbox") {
        for (name, body) in PY_APPS {
            let dir = alloc::format!("/sandbox/{name}");
            if !ensure_dir(&dir) {
                tally(None);
                continue;
            }
            tally(seed_file(
                &alloc::format!("{dir}/main.py"),
                body,
                &mut marks,
                &mut dirty,
                may_replace,
            ));
        }
    }

    // An example's data files (its stand-in models), beside its main.py.
    for (name, file, body) in PY_DATA {
        tally(seed_file(
            &alloc::format!("/sandbox/{name}/{file}"),
            body,
            &mut marks,
            &mut dirty,
            may_replace,
        ));
    }

    #[cfg(feature = "wasm-apps")]
    if !WASM_APPS.is_empty() && ensure_dir(crate::kernel::wasm_app::APP_DIR) {
        for (name, module) in WASM_APPS {
            let path = alloc::format!("{}/{name}.wasm", crate::kernel::wasm_app::APP_DIR);
            tally(seed_file(
                &path,
                module,
                &mut marks,
                &mut dirty,
                may_replace,
            ));
        }
        // A file an example reads, in the app's own folder.
        for (name, file, body) in WASM_DATA {
            if !WASM_APPS.iter().any(|(n, _)| n == name) {
                continue;
            }
            let dir = alloc::format!("/sandbox/{name}");
            if !ensure_dir("/sandbox") || !ensure_dir(&dir) {
                tally(None);
                continue;
            }
            tally(seed_file(
                &alloc::format!("{dir}/{file}"),
                body,
                &mut marks,
                &mut dirty,
                may_replace,
            ));
        }
    }

    if dirty {
        let _ = save_marks(&marks);
    }

    crate::kernel::console_log::status_note(&alloc::format!(
        "example apps: {written} written, {kept} already present, {failed} failed"
    ));
}
