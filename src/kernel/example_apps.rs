//! Example apps on the card (2026-12-12, feature `example-apps`).
//!
//! The RK3588 images stage no file tree and default to a per-boot FS key,
//! so an app pushed with `nxdev` is not there after a flash.  build.rs
//! embeds the Python apps of `examples/nxtools` and the Wasm `hello` app
//! (`generate_example_apps`); this boot hook writes each one to the place
//! `nxdev` would have put it:
//!
//! - `/sandbox/<name>/main.py`  -> `python run /sandbox/<name>/main.py`
//! - `/opt/nxapps/<name>.wasm`  -> `app run <name>` (feature `wasm-apps`)
//!
//! A file that already exists is NEVER rewritten: an operator's own copy
//! (or a newer push) outranks the image's example.  A kernel-internal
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

/// Write `data` to `path` only when nothing is there.  `Some(true)` =
/// written, `Some(false)` = kept the existing file, `None` = failed.
fn seed_file(path: &str, data: &[u8]) -> Option<bool> {
    match fs::resolve_path(path) {
        Ok(Some(_)) => Some(false),
        Ok(None) => fs::create_file_path(path, data).ok().map(|_| true),
        Err(_) => None,
    }
}

/// Boot hook: put the embedded examples in place.  One status line with
/// the counts; a failure is reported and never fatal.
pub fn boot_seed() {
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
            tally(seed_file(&alloc::format!("{dir}/main.py"), body));
        }
    }

    #[cfg(feature = "wasm-apps")]
    if !WASM_APPS.is_empty() && ensure_dir(crate::kernel::wasm_app::APP_DIR) {
        for (name, module) in WASM_APPS {
            let path = alloc::format!("{}/{name}.wasm", crate::kernel::wasm_app::APP_DIR);
            tally(seed_file(&path, module));
        }
    }

    crate::kernel::console_log::status_note(&alloc::format!(
        "example apps: {written} written, {kept} already present, {failed} failed"
    ));
}
