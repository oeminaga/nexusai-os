//! `_gui.screenshot(path=None)` FFI (2026-11-30).  Synchronous on purpose:
//! a script expects the file to exist when the call returns, and a Python
//! caller already owns the GUI thread (no background job needed).  Same
//! gates as a Python `open()` write (security review 2026-12-01): the
//! script's FsWrite capability, the traversal / per-app sandbox path check
//! and the operator FS ACL, all through `nexusai_fs_write_precheck` (which
//! writes the CapabilityDeny row on refusal) — applied to the default path
//! too — plus the persistence policy and a `DataWrite` row on success.

use crate::kernel::screen_capture as cap;

const EACCES: i32 = 13;
const ENODEV: i32 = 19;
const EIO: i32 = 5;
const EINVAL: i32 = 22;

/// Writes the saved path into `out` and returns its length, or -errno.
///
/// # Safety
/// `path`/`out` must be valid for `path_len`/`out_cap` bytes (or null/0).
#[no_mangle]
pub unsafe extern "C" fn nexusai_capture_screenshot(
    path: *const u8,
    path_len: u32,
    out: *mut u8,
    out_cap: u32,
) -> i32 {
    let given = if path.is_null() || path_len == 0 {
        ""
    } else {
        // SAFETY: caller contract.
        match core::str::from_utf8(unsafe { core::slice::from_raw_parts(path, path_len as usize) })
        {
            Ok(s) => s,
            Err(_) => return -EINVAL,
        }
    };
    if !given.is_empty() && !given.starts_with('/') {
        return -EINVAL;
    }
    if crate::kernel::persistence_policy::refused(
        crate::kernel::persistence_policy::PersistOp::Recording,
        crate::kernel::fs::persist_state(),
    ) {
        return -EIO;
    }
    let auto;
    let p = if given.is_empty() {
        auto = cap::next_path(cap::SHOT_DIR, "shot-screen", "png");
        auto.as_str()
    } else {
        given
    };
    // SAFETY: `p` is a live &str for the duration of the call.
    let pre = unsafe {
        crate::kernel::python::mp_ffi::nexusai_fs_write_precheck(p.as_ptr(), p.len() as u32)
    };
    // 0 = allowed; -2 = allowed but the folder is missing (the capture
    // creates it); anything else is a refusal already audited.
    if pre != 0 && pre != -2 {
        return -EACCES;
    }
    match cap::shot_screen_blocking(p) {
        Ok(_) => {
            if let Some(n) = cap::overlay_note() {
                crate::kernel::console_log::status_note(n);
            }
            let n = p.len().min(out_cap as usize);
            if !out.is_null() {
                // SAFETY: caller contract, n <= out_cap.
                unsafe { core::ptr::copy_nonoverlapping(p.as_ptr(), out, n) };
            }
            n as i32
        }
        Err(cap::CaptureError::NoDisplay) => -ENODEV,
        Err(_) => -EIO,
    }
}
