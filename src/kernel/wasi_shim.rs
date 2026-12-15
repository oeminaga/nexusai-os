//! WASI preview-1 shim rules for the Wasm app sandbox — pure, alloc-only leaf.
//!
//! Frameworks: UCF SBX-001, SOC 2 CC8.1, IEC 81001-5-1 §5.4.4.
//!
//! Everything the sandbox decides about a guest-supplied value (a pointer, a
//! length, an iovec table, an app name, a path) lives here so it is proven by
//! host tests (`tests/wasi_shim_tests.rs`) with no kernel image.  The guest is
//! untrusted input: a wrong answer here would let it read past its linear
//! memory, escape its preopen directory, or panic the kernel.  Every failure
//! is therefore an `Err(errno)` the host import returns to the guest — never
//! a panic, never a kernel-visible fault.
//!
//! `wasm_app.rs` owns wasmi and the kernel I/O; this file never touches either.
//! Spec: docs/superpowers/specs/2026-11-04-wasm-rust-apps-design.md.

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

// WASI preview-1 errno values (wasi_snapshot_preview1 `errno` enum).
pub const ERRNO_SUCCESS: u16 = 0;
pub const ERRNO_ACCES: u16 = 2;
pub const ERRNO_BADF: u16 = 8;
pub const ERRNO_EXIST: u16 = 20;
pub const ERRNO_FAULT: u16 = 21;
pub const ERRNO_INVAL: u16 = 28;
pub const ERRNO_IO: u16 = 29;
pub const ERRNO_ISDIR: u16 = 31;
pub const ERRNO_NOENT: u16 = 44;
pub const ERRNO_NOSYS: u16 = 52;
pub const ERRNO_NOTDIR: u16 = 54;
pub const ERRNO_NOTCAPABLE: u16 = 76;

/// EFS2 path components are 32 bytes; the agentic-data rule caps names at 24
/// so `<name>.wasm` / `<name>.nsmf` still fit one component.
pub const APP_NAME_MAX: usize = 24;
/// App manifests own script ids 32..=63 so an app grant can never
/// `revoke_script` a Python script's slot (ids 1..=31, DEFAULT_SCRIPT_ID = 1).
pub const APP_ID_MIN: u32 = 32;
pub const APP_ID_MAX: u32 = 63;
/// Default guest linear-memory cap.  A guest that grows past it sees
/// `memory.grow` fail (guest OOM); the kernel heap is never at risk.
pub const DEFAULT_MEM_LIMIT: usize = 64 << 20;
/// Module file cap, checked before wasmi parses anything.
pub const MODULE_SIZE_MAX: usize = 16 << 20;
/// Fuel per resumable slice: between slices the runtime pets the watchdog and
/// polls Ctrl-C, so this bounds how long the cooperative console is blind.
pub const FUEL_SLICE: u64 = 10_000_000;
pub const DEFAULT_TIME_LIMIT_S: u32 = 60;
pub const MAX_TIME_LIMIT_S: u32 = 3600;
/// The single preopened directory (`/sandbox/<app>/`, guest-visible as `/`).
/// fds 0..=2 are stdio, so the first preopen is 3 as in every WASI host.
pub const PREOPEN_FD: u32 = 3;
/// Upper bound on one iovec table — `fd_write` with millions of entries would
/// otherwise turn into a kernel allocation the guest controls.
pub const MAX_IOVECS: u32 = 1024;

/// `[a-z0-9_-]{1,24}` — no dots, so no `..` and no extension games.
pub fn valid_app_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= APP_NAME_MAX
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

pub fn app_id_in_range(id: u32) -> bool {
    (APP_ID_MIN..=APP_ID_MAX).contains(&id)
}

/// Bounds-check a guest `(ptr, len)` against linear memory of `mem_len`
/// bytes.  Overflow of `ptr + len` is a fault, not a wrap.
pub fn checked_range(mem_len: usize, ptr: u32, len: u32) -> Result<Range<usize>, u16> {
    let start = ptr as usize;
    let end = start.checked_add(len as usize).ok_or(ERRNO_FAULT)?;
    if end > mem_len {
        return Err(ERRNO_FAULT);
    }
    Ok(start..end)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoVec {
    pub ptr: u32,
    pub len: u32,
}

fn read_u32(mem: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([mem[at], mem[at + 1], mem[at + 2], mem[at + 3]])
}

/// Parse a guest `ciovec`/`iovec` table (8 bytes each: ptr u32 LE, len u32
/// LE).  Every entry's target range is validated here, so callers can index
/// `mem` with the result without further checks.
pub fn parse_iovecs(mem: &[u8], iovs_ptr: u32, iovs_len: u32) -> Result<Vec<IoVec>, u16> {
    if iovs_len > MAX_IOVECS {
        return Err(ERRNO_INVAL);
    }
    let table = checked_range(mem.len(), iovs_ptr, iovs_len * 8)?;
    let mut out = Vec::with_capacity(iovs_len as usize);
    for i in 0..iovs_len as usize {
        let at = table.start + i * 8;
        let iov = IoVec {
            ptr: read_u32(mem, at),
            len: read_u32(mem, at + 4),
        };
        checked_range(mem.len(), iov.ptr, iov.len)?;
        out.push(iov);
    }
    Ok(out)
}

/// Concatenate the bytes the iovecs name (fd_write).
pub fn gather(mem: &[u8], iovs: &[IoVec]) -> Result<Vec<u8>, u16> {
    let mut out = Vec::new();
    for iov in iovs {
        out.extend_from_slice(&mem[checked_range(mem.len(), iov.ptr, iov.len)?]);
    }
    Ok(out)
}

/// Spread `data` across the iovecs in order (fd_read); returns bytes written.
pub fn scatter(mem: &mut [u8], iovs: &[IoVec], data: &[u8]) -> Result<usize, u16> {
    let mut done = 0usize;
    for iov in iovs {
        if done == data.len() {
            break;
        }
        let r = checked_range(mem.len(), iov.ptr, iov.len)?;
        let n = r.len().min(data.len() - done);
        mem[r.start..r.start + n].copy_from_slice(&data[done..done + n]);
        done += n;
    }
    Ok(done)
}

/// `(count, total bytes incl. one NUL each)` for args/environ_sizes_get.
pub fn strings_sizes(items: &[&str]) -> (u32, u32) {
    let bytes: usize = items.iter().map(|s| s.len() + 1).sum();
    (items.len() as u32, bytes as u32)
}

/// args_get / environ_get layout: a u32 LE pointer table at `ptrs_ptr`, the
/// NUL-terminated strings packed from `buf_ptr`.  Both ranges are checked
/// before anything is written, so a fault leaves guest memory untouched.
pub fn write_strings(
    mem: &mut [u8],
    ptrs_ptr: u32,
    buf_ptr: u32,
    items: &[&str],
) -> Result<(), u16> {
    let (count, bytes) = strings_sizes(items);
    let table = checked_range(
        mem.len(),
        ptrs_ptr,
        count.checked_mul(4).ok_or(ERRNO_FAULT)?,
    )?;
    let buf = checked_range(mem.len(), buf_ptr, bytes)?;
    let mut at = buf.start;
    for (i, s) in items.iter().enumerate() {
        let p = table.start + i * 4;
        mem[p..p + 4].copy_from_slice(&(at as u32).to_le_bytes());
        mem[at..at + s.len()].copy_from_slice(s.as_bytes());
        mem[at + s.len()] = 0;
        at += s.len() + 1;
    }
    Ok(())
}

/// Map a guest path under the preopen to the kernel path
/// `/sandbox/<app>/<normalised>`.  Absolute guest paths are rooted at the
/// preopen (the guest sees it as `/`); `.` is dropped; `..` pops a segment
/// and may never pop past the root.  EFS2 has no symlinks, so lexical
/// normalisation is the whole containment proof.
pub fn resolve_guest_path(app: &str, dirfd: u32, guest: &str) -> Result<String, u16> {
    if dirfd != PREOPEN_FD {
        return Err(ERRNO_BADF);
    }
    if guest.is_empty() || guest.contains('\0') {
        return Err(ERRNO_INVAL);
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in guest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(ERRNO_NOTCAPABLE);
                }
            }
            s => parts.push(s),
        }
    }
    let mut out = String::from("/sandbox/");
    out.push_str(app);
    for p in parts {
        out.push('/');
        out.push_str(p);
    }
    Ok(out)
}

/// clock_time_get: 0 realtime, 1 monotonic, 2/3 process/thread CPU time
/// (reported as monotonic — one app runs at a time on the console core).
/// Realtime without a wallclock anchor is `EINVAL` rather than a fake 1970.
pub fn clock_ns(clock_id: u32, monotonic_ms: u64, unix_ms: Option<u64>) -> Result<u64, u16> {
    let ms = match clock_id {
        0 => unix_ms.ok_or(ERRNO_INVAL)?,
        1..=3 => monotonic_ms,
        _ => return Err(ERRNO_INVAL),
    };
    Ok(ms.saturating_mul(1_000_000))
}

// ---------------------------------------------------------------------------
// Signed manifests and file access (capability-gated, SBX-001)
// ---------------------------------------------------------------------------

/// NSMF v1 total size (src/kernel/sandbox/manifest.rs).
pub const NSMF_BYTES: usize = 116;
/// NSMF v2 total size: header + Ed25519 + ML-DSA-65.
pub const NSMF_HYBRID_BYTES: usize = 52 + 64 + 3309;

/// The `script_id` a manifest claims, read before `install` so the app range
/// and collision rules can refuse it first. `None` for an unknown format or
/// a length that does not exactly match the declared NSMF version.
pub fn manifest_script_id(bytes: &[u8]) -> Option<u32> {
    let expected_len = match (bytes.get(4), bytes.get(5)) {
        (Some(1), Some(0)) => NSMF_BYTES,
        (Some(2), Some(0)) => NSMF_HYBRID_BYTES,
        _ => return None,
    };
    if bytes.len() != expected_len || bytes.get(0..4)? != b"NSMF" {
        return None;
    }
    Some(u32::from_le_bytes([
        bytes[12], bytes[13], bytes[14], bytes[15],
    ]))
}

// WASI preview-1 `oflags`, `fdflags`, `rights` and `filetype` values.
pub const OFLAGS_CREAT: u16 = 1;
pub const OFLAGS_DIRECTORY: u16 = 2;
pub const OFLAGS_EXCL: u16 = 4;
pub const OFLAGS_TRUNC: u16 = 8;
pub const FDFLAGS_APPEND: u16 = 1;
pub const RIGHTS_FD_READ: u64 = 1 << 1;
pub const RIGHTS_FD_WRITE: u64 = 1 << 6;
pub const FILETYPE_CHARACTER_DEVICE: u8 = 2;
pub const FILETYPE_DIRECTORY: u8 = 3;
pub const FILETYPE_REGULAR_FILE: u8 = 4;

/// What a `path_open` actually asks for.  `write` is true whenever the open
/// can change the file system (write right, create, truncate, append) so the
/// FsWrite capability and the ACL write gate are never skipped by an open
/// that "only" creates or truncates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenIntent {
    pub read: bool,
    pub write: bool,
    pub create: bool,
    pub trunc: bool,
    pub excl: bool,
    pub append: bool,
    pub directory: bool,
}

pub fn open_intent(oflags: u16, rights_base: u64, fdflags: u16) -> OpenIntent {
    let create = oflags & OFLAGS_CREAT != 0;
    let trunc = oflags & OFLAGS_TRUNC != 0;
    let append = fdflags & FDFLAGS_APPEND != 0;
    let write = rights_base & RIGHTS_FD_WRITE != 0 || create || trunc || append;
    OpenIntent {
        read: rights_base & RIGHTS_FD_READ != 0 || !write,
        write,
        create,
        trunc,
        excl: oflags & OFLAGS_EXCL != 0,
        append,
        directory: oflags & OFLAGS_DIRECTORY != 0,
    }
}

/// WASI `filestat` (64 bytes): dev u64, ino u64, filetype u8 (+7 pad),
/// nlink u64, size u64, atim, mtim, ctim (u64 ns, reported 0 — EFS2 keeps no
/// per-file timestamps the guest could rely on).
pub fn encode_filestat(filetype: u8, size: u64) -> [u8; 64] {
    let mut s = [0u8; 64];
    s[16] = filetype;
    s[24..32].copy_from_slice(&1u64.to_le_bytes());
    s[32..40].copy_from_slice(&size.to_le_bytes());
    s
}

/// `fd_readdir` payload from entry index `cookie` on: per entry a 24-byte
/// dirent (d_next u64 = index + 1, d_ino u64, d_namlen u32, d_type u8, 3 pad)
/// followed by the name.  Output is cut at `buf_len`, possibly mid-entry — a
/// full buffer is how WASI tells the guest to call again with the last
/// complete entry's d_next.
pub fn encode_dirents(entries: &[(&str, u8)], cookie: u64, buf_len: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, (name, ty)) in entries.iter().enumerate().skip(cookie as usize) {
        let next = i as u64 + 1;
        out.extend_from_slice(&next.to_le_bytes());
        out.extend_from_slice(&next.to_le_bytes());
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend_from_slice(&[*ty, 0, 0, 0]);
        out.extend_from_slice(name.as_bytes());
        if out.len() >= buf_len {
            break;
        }
    }
    out.truncate(buf_len);
    out
}

pub const ERRNO_NAMETOOLONG: u16 = 37;
pub const ERRNO_NOTEMPTY: u16 = 55;

/// A guest `(ptr, len)` string; bounds-checked, UTF-8 or `EINVAL`.
pub fn guest_str(mem: &[u8], ptr: u32, len: u32) -> Result<&str, u16> {
    let r = checked_range(mem.len(), ptr, len)?;
    core::str::from_utf8(&mem[r]).map_err(|_| ERRNO_INVAL)
}

/// The EFS2 error classes the WASI layer distinguishes (wasm_app maps
/// `fs::FsError` onto these so the errno table stays host-testable).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FsErrorKind {
    NotFound,
    AlreadyExists,
    NotDirectory,
    NotFile,
    NotEmpty,
    NameTooLong,
    Other,
}

pub fn fs_errno(kind: FsErrorKind) -> u16 {
    match kind {
        FsErrorKind::NotFound => ERRNO_NOENT,
        FsErrorKind::AlreadyExists => ERRNO_EXIST,
        FsErrorKind::NotDirectory => ERRNO_NOTDIR,
        FsErrorKind::NotFile => ERRNO_ISDIR,
        FsErrorKind::NotEmpty => ERRNO_NOTEMPTY,
        FsErrorKind::NameTooLong => ERRNO_NAMETOOLONG,
        FsErrorKind::Other => ERRNO_IO,
    }
}

// `app_run_end` audit word (AuditAction::AppRun): outcome kind in the top
// byte, exit code in the low 24 bits.  The values are wire format — append
// only, never renumber.
pub const OUTCOME_EXITED: u8 = 0;
pub const OUTCOME_TRAPPED: u8 = 1;
pub const OUTCOME_INTERRUPTED: u8 = 2;
pub const OUTCOME_TIMED_OUT: u8 = 3;
pub const OUTCOME_LOAD_FAILED: u8 = 4;
pub const OUTCOME_REFUSED: u8 = 5;

pub fn run_end_word(kind: u8, exit_code: u32) -> u32 {
    (u32::from(kind) << 24) | (exit_code & 0x00FF_FFFF)
}

// ---------------------------------------------------------------------------
// Final-review hardening (2026-11-04)
// ---------------------------------------------------------------------------

pub const ERRNO_NOSPC: u16 = 51;
/// Most bytes one `fd_write` moves.  Each iovec only has to lie inside linear
/// memory, so 1024 of them can all name the same 64 MiB: concatenating them
/// asked the kernel for 64 GiB and OOM-panicked it (final review C1,
/// QEMU-reproduced).  A short write is legal WASI and std's `write_all` loops,
/// and it bounds how long one host call can hold the console.
pub const WRITE_CHUNK: usize = 16 * 1024;
/// Kernel heap all of one run's open-file buffers may hold together (I3:
/// 32 open files x 16 MiB each was 512 MiB of kernel heap, past the guest's
/// 64 MiB linear-memory cap).
pub const RUN_FILE_BUDGET: usize = 32 << 20;

/// The leading part of `iovs` that totals at most `cap` bytes (the last kept
/// entry is shortened).  Callers then gather or scatter only that much.
pub fn bounded_iovecs(iovs: &[IoVec], cap: usize) -> Vec<IoVec> {
    let mut left = cap;
    let mut out = Vec::new();
    for iov in iovs {
        if left == 0 {
            break;
        }
        let len = (iov.len as usize).min(left);
        out.push(IoVec {
            ptr: iov.ptr,
            len: len as u32,
        });
        left -= len;
    }
    out
}

/// `path_rename` guard over resolved kernel paths (I1): the preopen root
/// (`/sandbox/<app>`) is neither a source nor a target, and a directory may
/// not move into its own subtree — EFS2 would commit the move and leave the
/// subtree unreachable (its inodes and extents never reclaimed).
pub fn rename_check(app: &str, from: &str, to: &str) -> Result<(), u16> {
    let mut root = String::from("/sandbox/");
    root.push_str(app);
    if from == root || to == root {
        return Err(ERRNO_ACCES);
    }
    if to.len() > from.len() && to.starts_with(from) && to.as_bytes()[from.len()] == b'/' {
        return Err(ERRNO_INVAL);
    }
    Ok(())
}

/// Charge `add` bytes against a run's file budget; the new total, or NOSPC.
pub fn budget_take(used: usize, add: usize, cap: usize) -> Result<usize, u16> {
    match used.checked_add(add) {
        Some(total) if total <= cap => Ok(total),
        _ => Err(ERRNO_NOSPC),
    }
}
