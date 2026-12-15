//! Compiled-in agent data (tools, skills, planner templates, router.json)
//! packed by `tools/build_agentic_bundle.py` and overlaid onto /etc/agentic at
//! boot. Boards wipe the filesystem every boot (see handbook.rs), so defaults
//! must travel in the image; operator edits are detected by the seed marker
//! and are never clobbered.
//! Spec: docs/superpowers/specs/2026-10-11-agent-router-skills-design.md §8.
//!
//! Seed markers live in ONE file, `<root>/.seed-shas` — lines of
//! `<64 lower-hex sha256> <relative path>`, sorted by path — naming the seed
//! bytes last installed at each path. Per-file `<file>.seed-sha` sidecars
//! (the first design) cannot exist on EFS2: every path component is capped
//! at 32 bytes (`fs.rs MAX_NAME_LEN`), and `agent_workflow_firewall.json`
//! plus a 9-byte suffix is 38 (2026-10-11 controller ruling).
//!
//! A line may instead read `tombstone <relative path>`: the operator
//! removed that file with `agent tool|skill rm`, and the seed must never
//! re-install it (final review 2026-10-11 — before this, a removed built-in
//! came back at the next boot, so `rm` of a seeded tool was a no-op across
//! reboots). `agent tool|skill add` of the same name clears it
//! (`forget_marker`).
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// The marker file, relative to the install root.
pub const MARKER_FILE: &str = ".seed-shas";
/// Read cap for the marker file. One line is 64 + 1 + path + 1 bytes; a
/// full catalog (128 tools + skills + templates) is ~15 KiB.
const MARKER_MAX_BYTES: usize = 65536;

/// The value a tombstoned path maps to in [`Markers`] (and the first word
/// of its line in the marker file). Never a valid digest (not 64 hex), so
/// no digest comparison can ever match it.
pub const TOMBSTONE: &str = "tombstone";

/// relative path -> 64-hex seed digest, or [`TOMBSTONE`].
pub type Markers = BTreeMap<String, String>;

pub const SEED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/agentic_seed.bin"));
const MAGIC: &[u8] = b"NXAS1\0";

pub struct Entry<'a> {
    pub path: &'a str,
    pub bytes: &'a [u8],
}

#[derive(Debug, PartialEq, Eq)]
pub enum SeedError {
    BadMagic,
    Truncated,
    BadHash,
    BadUtf8,
}

#[derive(Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    Written,
    Refreshed,
    KeptOperatorEdit,
    Unchanged,
    WriteFailed,
    /// The path carries a [`TOMBSTONE`] line: the operator removed it, so
    /// it is neither read nor written. Counted under `kept` in the boot
    /// line (the operator's decision is what was kept).
    Tombstoned,
}

/// `Ok(None)` = the path does not exist; `Ok(Some(n))` = read `n` bytes into
/// the caller's buffer; `Err(())` = the path exists but could not be read
/// (e.g. too large for the buffer) — distinct from "absent" so a file this
/// cannot read is never mistaken for one that can safely be written fresh.
pub type ReadFn<'a> = dyn Fn(&str, &mut [u8]) -> Result<Option<usize>, ()> + 'a;
/// Writes `bytes` to `path`, returning whether the write succeeded.
pub type WriteFn<'a> = dyn Fn(&str, &[u8]) -> bool + 'a;

fn u16le(b: &[u8]) -> Option<u16> {
    Some(u16::from_le_bytes([*b.first()?, *b.get(1)?]))
}
fn u32le(b: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes([
        *b.first()?,
        *b.get(1)?,
        *b.get(2)?,
        *b.get(3)?,
    ]))
}

pub fn sha_hex(bytes: &[u8]) -> String {
    let d = crate::kernel::crypto::sha256(bytes);
    let mut s = String::with_capacity(64);
    for b in d {
        let _ = core::fmt::write(&mut s, format_args!("{b:02x}"));
    }
    s
}

/// Parses a `NXAS1` archive into its entries, verifying the SHA-256 trailer
/// before trusting any path or byte count it encodes — a corrupted or
/// truncated seed (e.g. a bad OTA artifact) must never be installed over an
/// operator's `/etc/agentic` tree.
pub fn entries(seed: &[u8]) -> Result<Vec<Entry<'_>>, SeedError> {
    if !seed.starts_with(MAGIC) {
        return Err(SeedError::BadMagic);
    }
    if seed.len() < MAGIC.len() + 4 + 32 {
        return Err(SeedError::Truncated);
    }
    let (body, trailer) = seed.split_at(seed.len() - 32);
    if crate::kernel::crypto::sha256(body) != trailer {
        return Err(SeedError::BadHash);
    }
    let mut i = MAGIC.len();
    let count = u32le(&body[i..]).ok_or(SeedError::Truncated)? as usize;
    i += 4;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let pl = u16le(&body[i..]).ok_or(SeedError::Truncated)? as usize;
        i += 2;
        let path = core::str::from_utf8(body.get(i..i + pl).ok_or(SeedError::Truncated)?)
            .map_err(|_| SeedError::BadUtf8)?;
        i += pl;
        let len = u32le(&body[i..]).ok_or(SeedError::Truncated)? as usize;
        i += 4;
        let bytes = body.get(i..i + len).ok_or(SeedError::Truncated)?;
        i += len;
        out.push(Entry { path, bytes });
    }
    Ok(out)
}

pub fn lookup<'a>(seed: &'a [u8], path: &str) -> Option<&'a [u8]> {
    entries(seed)
        .ok()?
        .into_iter()
        .find(|e| e.path == path)
        .map(|e| e.bytes)
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Parses the marker file. A malformed line (bad digest, missing path) is
/// dropped: its path then has NO marker, which the install rule reads as
/// "operator edit, keep" — a corrupt marker can only ever protect a file,
/// never get it overwritten. A `tombstone <path>` line maps the path to
/// [`TOMBSTONE`].
pub fn parse_markers(text: &str) -> Markers {
    let mut out = Markers::new();
    for line in text.lines() {
        // `lines()` already drops a trailing `\r`.
        let Some((hex, path)) = line.split_once(' ') else {
            continue;
        };
        if (is_hex64(hex) || hex == TOMBSTONE) && !path.is_empty() {
            out.insert(String::from(path), String::from(hex));
        }
    }
    out
}

/// Serializes `m` as `<hex> <path>\n` lines; `BTreeMap` order = sorted by
/// path, so the file is deterministic.
pub fn render_markers(m: &Markers) -> String {
    let mut out = String::new();
    for (path, hex) in m {
        out.push_str(hex);
        out.push(' ');
        out.push_str(path);
        out.push('\n');
    }
    out
}

/// Installs one seed entry at `<root>/<path>`, given `marker` — the digest
/// the marker file records for this path (None = no line). Returns the
/// outcome and, when the file was (re)written, the new digest to record.
/// The marker is how an operator edit survives a reseed: if the on-disk
/// file's hash no longer matches the marker, the operator changed it since
/// the last install and this entry is left alone.
///
///   * absent → write (`Written`)
///   * marker == sha(seed) and file == seed → `Unchanged`
///   * NO marker and file == seed → `Unchanged`, and the marker is returned
///     for recording: the crash window between the data writes and the
///     single `.seed-shas` write (power loss on a board) heals on the next
///     boot without overwriting anything — the bytes ARE the seed's
///   * marker == sha(on-disk) (an older, unmodified seed copy) → overwrite
///     (`Refreshed`)
///   * anything else (no marker on a file that differs, or a marker that
///     matches neither) → `KeptOperatorEdit`
///   * a [`TOMBSTONE`] marker → `Tombstoned`, checked FIRST and without
///     touching the file: the operator removed it on purpose, so absent
///     must stay absent (and a file re-created there by hand is theirs)
///
/// `read`'s contract distinguishes "file does not exist" from "file exists
/// but could not be read" (e.g. it no longer fits the caller's buffer —
/// `kernel::fs::read_file_path` returns `BufferTooSmall` for an operator
/// file bigger than the seed entry it's shadowing): `Ok(None)` is the
/// former and takes the `Written` path; `Err(())` is the latter and fails
/// CLOSED into `KeptOperatorEdit` — a file this code cannot read is never
/// overwritten, because it might be exactly the oversized operator edit the
/// marker exists to protect.
pub fn install_entry(
    root: &str,
    e: &Entry<'_>,
    marker: Option<&str>,
    write: &WriteFn<'_>,
    read: &ReadFn<'_>,
) -> (InstallOutcome, Option<String>) {
    if marker == Some(TOMBSTONE) {
        return (InstallOutcome::Tombstoned, None);
    }
    let file = alloc::format!("{}/{}", root, e.path);
    let seed_sha = sha_hex(e.bytes);

    let mut cur = alloc::vec![0u8; e.bytes.len().max(65536)];
    let n = match read(&file, &mut cur) {
        Ok(None) => {
            return if write(&file, e.bytes) {
                (InstallOutcome::Written, Some(seed_sha))
            } else {
                (InstallOutcome::WriteFailed, None)
            };
        }
        Ok(Some(n)) => n,
        // Exists but unreadable (e.g. too large for `cur`) — fail closed:
        // never treat an unreadable file as absent, and never overwrite it.
        Err(()) => return (InstallOutcome::KeptOperatorEdit, None),
    };
    let on_disk = &cur[..n];
    match marker {
        Some(m) if m == seed_sha && on_disk == e.bytes => (InstallOutcome::Unchanged, None),
        None if on_disk == e.bytes => (InstallOutcome::Unchanged, Some(seed_sha)),
        Some(m) if m == sha_hex(on_disk) => {
            if write(&file, e.bytes) {
                (InstallOutcome::Refreshed, Some(seed_sha))
            } else {
                (InstallOutcome::WriteFailed, None)
            }
        }
        _ => (InstallOutcome::KeptOperatorEdit, None),
    }
}

/// Production FS adapters for `install_entry` (shared by `install_all` and
/// `forget_marker`).
fn fs_write(p: &str, b: &[u8]) -> bool {
    if let Some(dir) = p.rfind('/') {
        let _ = crate::kernel::fs::create_dir_path(&p[..dir]);
    }
    crate::kernel::fs::upsert_file_path(p, b).is_ok()
}

fn fs_read(p: &str, out: &mut [u8]) -> Result<Option<usize>, ()> {
    match crate::kernel::fs::read_file_path(p, out) {
        Ok(n) => Ok(Some(n)),
        Err(_) => match crate::kernel::fs::resolve_path(p) {
            Ok(None) => Ok(None),
            // Resolves (directory, or a file whose read failed for a
            // reason other than "missing") or the resolve itself failed —
            // either way this is not a clean "absent" signal, so fail
            // closed rather than risk clobbering a real file.
            _ => Err(()),
        },
    }
}

/// Reads `<root>/.seed-shas`: `Ok(empty)` when absent, `Err(())` when it
/// exists but cannot be read or decoded.
fn read_markers(root: &str) -> Result<Markers, ()> {
    let path = alloc::format!("{root}/{MARKER_FILE}");
    let mut buf = alloc::vec![0u8; MARKER_MAX_BYTES];
    match fs_read(&path, &mut buf)? {
        None => Ok(Markers::new()),
        Some(n) => core::str::from_utf8(&buf[..n])
            .map(parse_markers)
            .map_err(|_| ()),
    }
}

fn write_markers(root: &str, m: &Markers) -> bool {
    let path = alloc::format!("{root}/{MARKER_FILE}");
    fs_write(&path, render_markers(m).as_bytes())
}

/// Overlays the whole compiled-in seed onto `root` (production call site:
/// boot, root = "/etc/agentic") using the real `kernel::fs` backend.
/// Returns `(written, refreshed, kept, failed)` so the boot log can report
/// how many of each outcome occurred.
///
/// The marker file is read once and written once. Only entries this run
/// wrote or refreshed change their line; a kept operator edit keeps its old
/// line (or none). If the marker file exists but cannot be read, every
/// existing file is treated as unmarked (kept) and the marker file is NOT
/// rewritten — the same never-overwrite-what-you-cannot-read rule as the
/// data files; that, like a failed marker write, counts as one `failed`.
pub fn install_all(root: &str) -> (usize, usize, usize, usize) {
    install_seed(root, SEED)
}

/// `install_all` over an explicit archive (host tests feed corrupt ones).
/// An archive that fails its magic/length/SHA-256 checks installs nothing
/// and reports ONE failure, so the boot line shows `failed=1` instead of a
/// silent all-zero line followed by a mysterious registry load error.
pub fn install_seed(root: &str, seed: &[u8]) -> (usize, usize, usize, usize) {
    let (mut w, mut r, mut k, mut f) = (0, 0, 0, 0);
    let Ok(es) = entries(seed) else {
        return (0, 0, 0, 1);
    };
    let (mut markers, markers_writable) = match read_markers(root) {
        Ok(m) => (m, true),
        Err(()) => (Markers::new(), false),
    };
    let mut changed = false;
    for e in &es {
        let marker = markers.get(e.path).map(String::as_str);
        let (outcome, new_marker) = install_entry(root, e, marker, &fs_write, &fs_read);
        match outcome {
            InstallOutcome::Written => w += 1,
            InstallOutcome::Refreshed => r += 1,
            InstallOutcome::KeptOperatorEdit | InstallOutcome::Tombstoned => k += 1,
            InstallOutcome::WriteFailed => f += 1,
            InstallOutcome::Unchanged => {}
        }
        if let Some(hex) = new_marker {
            markers.insert(String::from(e.path), hex);
            changed = true;
        }
    }
    // An unreadable marker file is left alone; a failed rewrite leaves this
    // run's new files unmarked (kept, never refreshed, next boot). Either
    // way the boot line must show it.
    let marker_failed = if markers_writable {
        changed && !write_markers(root, &markers)
    } else {
        true
    };
    if marker_failed {
        f += 1;
    }
    (w, r, k, f)
}

/// Drops `rel_path`'s line from `<root>/.seed-shas` — digest or
/// [`TOMBSTONE`] alike — called by every runtime WRITE path
/// (`agent_registry::write_*`, `set_config`) BEFORE it touches the file, so
/// from then on the seed installer treats the file as operator-owned (kept,
/// never refreshed); re-adding a removed name thereby clears its tombstone.
/// A path with no line is a no-op; an unreadable marker file is an error
/// (the caller must not proceed as if the marker were gone).
pub fn forget_marker(root: &str, rel_path: &str) -> Result<(), &'static str> {
    let mut markers = read_markers(root).map_err(|()| "seed marker file unreadable")?;
    if markers.remove(rel_path).is_none() {
        return Ok(());
    }
    if write_markers(root, &markers) {
        Ok(())
    } else {
        Err("seed marker file write failed")
    }
}

/// Replaces `rel_path`'s line with a [`TOMBSTONE`] — called by the runtime
/// REMOVE paths (`agent_registry::remove_*`) BEFORE the file is deleted, so
/// the seed never re-installs what the operator removed. Written first for
/// the same reason as `forget_marker`: if the delete then fails, the file
/// is merely kept (an operator file either way), never resurrected. An
/// unreadable marker file is an error.
pub fn tombstone_marker(root: &str, rel_path: &str) -> Result<(), &'static str> {
    let mut markers = read_markers(root).map_err(|()| "seed marker file unreadable")?;
    if markers.get(rel_path).map(String::as_str) == Some(TOMBSTONE) {
        return Ok(());
    }
    markers.insert(String::from(rel_path), String::from(TOMBSTONE));
    if write_markers(root, &markers) {
        Ok(())
    } else {
        Err("seed marker file write failed")
    }
}
