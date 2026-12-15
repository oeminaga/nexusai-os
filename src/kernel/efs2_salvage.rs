//! EFS2 salvage decisions (pure leaf, 2026-11-27; `PRODUCTION_READINESS`
//! blocker 9, binding final review I-1).
//!
//! Replay rule 3 (`fs::FileSystem::replay_log`) refuses a log whose
//! current generation has a lost record in the MIDDLE (a later record of
//! the same volume and generation is intact within the look-ahead).  The
//! boot then degrades on the RAM store and, before this leaf, the only way
//! out was `format fs CONFIRM`, which destroys the volume.  `fs salvage`
//! lets the local operator read back the COMMITTED PREFIX — the run of
//! records from slot 0 up to the first hole — read-only.
//!
//! This leaf decides, with no I/O and no names (fs.rs feeds it slot
//! verdicts and counts; the strings it builds reach the persisted console
//! tee and the audit row, so they carry ids and counts ONLY):
//!
//! - which failed-mount stages a prefix is meaningful for (`eligibility`):
//!   only when the superblock verified under this key and the log's
//!   records are bound to this volume.  Never under another key, a foreign
//!   or newer format, an unauthenticated superblock or unbound records —
//!   guessing at data there could show wrong data as valid;
//! - the prefix / post-hole split of a log scan (`scan_log`);
//! - verb parsing and the mount/off state rule;
//! - the status line and the audit `data_hash` packing.
//!
//! Records after the hole are COUNTED, never merged: applying a later
//! record over a missing one can resurrect deleted or superseded state.
//!
//! Lives as a child module of `fs` (`#[path]` in fs.rs) rather than in
//! `kernel/mod.rs`: every host crate that mounts the real fs.rs then gets
//! it with no shim of its own (the shared `kernel_unit_tests` crate carries
//! fs.rs's whole `crate::kernel::*` shim set).

use alloc::format;
use alloc::string::String;

/// What the failed mount says about the volume, as far as salvage cares.
/// fs.rs maps every `MountStage` onto one of these with an exhaustive
/// `match`, so a new stage forces a decision here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageClass {
    /// The superblock verified under this key; the replay (or the
    /// replayed-state validation) rejected the log — `log-replay`.  A
    /// committed prefix exists.
    ReplayRejected,
    /// The whole log replayed under this key, a LATER step failed — the
    /// in-place v5 -> v6 `migration` that could not finish.  The prefix is
    /// the whole committed log.
    ReplayedThenFailed,
    /// Nothing under this key can be trusted as the map: the superblock was
    /// unreadable, its HMAC failed, or its geometry is impossible.
    NoTrustedSuperblock,
    /// Another key, a foreign filesystem or a NEWER on-disk format
    /// (`foreign-or-rekeyed`, `newer-version`, `no-volume`).
    ForeignOrNewer,
    /// The records are not bound to this volume (`v6-pre-binding`) or the
    /// superblock's format does not match its log (`v5-superblock-over-v6`).
    Unbound,
    /// No boot medium (`medium-unavailable`).
    NoMedium,
}

/// Why salvage is refused (console text; ids/counts only, never a name).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Eligibility {
    Allowed,
    Refused(&'static str),
}

/// May the committed prefix be salvaged after a mount that failed as `c`?
pub const fn eligibility(c: StageClass) -> Eligibility {
    match c {
        StageClass::ReplayRejected | StageClass::ReplayedThenFailed => Eligibility::Allowed,
        StageClass::NoTrustedSuperblock => Eligibility::Refused(
            "the superblock did not verify (unreadable, bad tag or impossible geometry): there is no trusted map of the volume",
        ),
        StageClass::ForeignOrNewer => Eligibility::Refused(
            "the volume is under another key or in a foreign or newer format: nothing is guessed at under a wrong key or an unknown format",
        ),
        StageClass::Unbound => Eligibility::Refused(
            "the log records are not bound to this volume (pre-binding v6, or a v5 superblock over a v6 log): a prefix cannot be told apart from foreign records",
        ),
        StageClass::NoMedium => Eligibility::Refused("the boot medium is unavailable"),
    }
}

/// One pass over the log's slots (`fs` decides per slot whether it holds a
/// record of this volume and generation, `read_record`).
/// What one log slot holds, as `fs` read it for salvage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// A record of this volume and generation at its own slot.
    Record,
    /// Readable, but not such a record (zeros, torn, another generation or
    /// volume, a MAC that does not verify).
    NotRecord,
    /// The device returned an error reading it.
    Unreadable,
}

/// Why the committed prefix ends where it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoleKind {
    /// The slot reads but holds no valid record (integrity hole / tail).
    Integrity,
    /// The slot could not be read (fix round 1 I-1, 2026-11-27): for a
    /// READ-ONLY prefix stopping at an unreadable slot is exactly as safe as
    /// stopping at an integrity hole — the "an I/O error is never read as
    /// not-a-record" rule protects WRITABLE mounts (truncate, then overwrite
    /// acknowledged records), which salvage never is.
    Unreadable,
}

/// One pass over the log's slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogScan {
    /// Slots in the log.
    pub log_records: u32,
    /// Consecutive records from slot 0 (the committed prefix).
    pub prefix: u32,
    /// The first slot that is not a record, and why (`None`: every slot is
    /// one, a full generation).
    pub hole_at: Option<(u32, HoleKind)>,
    /// Records of this volume and generation past the hole, anywhere in
    /// the log (reported, never applied).
    pub after_hole: u32,
    /// Unreadable slots past the hole (counted only).
    pub unreadable_after: u32,
}

/// Split the log at the first slot that is not a record.  `slot(i)` is
/// called once per slot, in order.  Salvage only: the normal mount keeps
/// failing on an unreadable slot.
pub fn scan_log(log_records: u32, mut slot: impl FnMut(u32) -> Slot) -> LogScan {
    let mut scan = LogScan {
        log_records,
        prefix: 0,
        hole_at: None,
        after_hole: 0,
        unreadable_after: 0,
    };
    for i in 0..log_records {
        let s = slot(i);
        match (scan.hole_at, s) {
            (None, Slot::Record) => scan.prefix += 1,
            (None, Slot::NotRecord) => scan.hole_at = Some((i, HoleKind::Integrity)),
            (None, Slot::Unreadable) => scan.hole_at = Some((i, HoleKind::Unreadable)),
            (Some(_), Slot::Record) => scan.after_hole += 1,
            (Some(_), Slot::Unreadable) => scan.unreadable_after += 1,
            (Some(_), Slot::NotRecord) => {}
        }
    }
    scan
}

/// Fix round 1 H-1 (2026-11-27): paths salvage NEVER reads out (`cat`,
/// `copy` source), whatever the ACL says — salvage is for operator data,
/// not for extracting secrets or system state from an older volume: all of
/// `/etc` (keystore material, ssh keys and ACLs, users, server pins,
/// revocation lists, the fs ACL, the trust bundle, cloud mount credentials,
/// agentic configuration), `/ota`, `/var/lib` (time floor and other kernel
/// state), `/var/log` (audit chain + seed, structured logs) and the
/// encrypted AI memory.  A FIXED rule: the live ACL on a degraded boot is the
/// defaults, and ACLs are never loaded from the view.  `path` must be the
/// canonical (normalized) path.
pub fn read_forbidden(path: &str) -> bool {
    const TREES: [&str; 4] = ["/etc", "/ota", "/var/lib", "/var/log"];
    const FILES: [&str; 1] = ["/var/ai-memory.enc"];
    TREES.iter().any(|t| {
        path.strip_prefix(t)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }) || FILES.contains(&path)
}

/// Fix round 1 m-3: every copy out of the view ends in this, so an older
/// state can never be mistaken for a live saved file.
pub const COPY_SUFFIX: &str = ".SALVAGED";

/// The destination name a copy really gets.
pub fn salvaged_name(dest: &str) -> String {
    if dest.ends_with(COPY_SUFFIX) {
        String::from(dest)
    } else {
        format!("{dest}{COPY_SUFFIX}")
    }
}

/// Fix round 1 m-6, round 2 (automated security review): salvaged bytes
/// (file contents and `ls` names) are shown with every terminal control
/// escaped as `\xNN`, so a file cannot rewrite the operator's screen.  The
/// input is validated as UTF-8 first: EVERY byte of an invalid sequence is
/// escaped (a raw 0x9B is CSI on an 8-bit terminal; lone continuation
/// bytes, overlong forms and truncated tails are invalid too), and of the
/// decoded text the C0 controls except TAB and LF, DEL and the C1 range
/// U+0080..U+009F are escaped (all bytes of their encoding).  LF becomes
/// CR LF.  Valid printable text (umlauts, CJK, ...) passes unchanged.
pub fn escape_for_terminal(bytes: &[u8]) -> alloc::vec::Vec<u8> {
    fn esc(out: &mut alloc::vec::Vec<u8>, raw: &[u8]) {
        for b in raw {
            out.extend_from_slice(format!("\\x{b:02X}").as_bytes());
        }
    }
    let mut out = alloc::vec::Vec::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            let cp = c as u32;
            let mut buf = [0u8; 4];
            let enc = c.encode_utf8(&mut buf).as_bytes();
            if c == '\n' {
                out.extend_from_slice(b"\r\n");
            } else if (cp < 0x20 && c != '\t') || cp == 0x7F || (0x80..=0x9F).contains(&cp) {
                esc(&mut out, enc);
            } else {
                out.extend_from_slice(enc);
            }
        }
        esc(&mut out, chunk.invalid());
    }
    out
}

/// Fix round 2 (2026-11-27): does a console line run, wrap or name the
/// `fs salvage` family?  Tokens split on whitespace, the shell operators
/// `| ; &` and quotes (round 3: a quoted stored line, `write f "fs salvage
/// cat /x"`), compared case-insensitively; true for the adjacent pair `fs`
/// `salvage` anywhere (a pipeline, `watch …`, `nexusos-agent shell …`), and
/// for a line STARTING `fs` whose second token begins with `salv` (the
/// common typo of a sub-verb that carries a path).  Such a line is never
/// stored in history, and every wrapper refuses it.
pub fn mentions_salvage(line: &[u8]) -> bool {
    let toks: alloc::vec::Vec<&[u8]> = line
        .split(|&b| {
            b.is_ascii_whitespace() || matches!(b, b'|' | b';' | b'&' | b'"' | b'\'' | b'`')
        })
        .filter(|t| !t.is_empty())
        .collect();
    let typo = toks.len() >= 2
        && toks[0].eq_ignore_ascii_case(b"fs")
        && toks[1].len() >= 4
        && toks[1][..4].eq_ignore_ascii_case(b"salv");
    typo || toks
        .windows(2)
        .any(|w| w[0].eq_ignore_ascii_case(b"fs") && w[1].eq_ignore_ascii_case(b"salvage"))
}

/// The fixed refusal for `fs salvage` inside a pipeline or a wrapper verb
/// (the typed line is not echoed: it can carry a path).
pub const WRAPPED_REFUSAL: &str = "fs salvage: refused - not in a pipeline or under another verb (its output would be captured and logged); run it on its own at the local console";

/// The `fs salvage` sub-verbs (paths are the operator's arguments, never
/// logged).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb<'a> {
    Status,
    /// `mount CONFIRM`.
    Mount,
    /// `mount` without the literal CONFIRM (usage, nothing happens).
    MountUnconfirmed,
    Off,
    /// `ls [path]` (default `/`): a directory of the salvage view.
    Ls(&'a [u8]),
    /// `cat <path>`: a file of the salvage view.
    Cat(&'a [u8]),
    /// `copy <view path> <RAM store path>`: an explicit copy out of the view
    /// into the live store (the normal, gated write path).
    Copy(&'a [u8], &'a [u8]),
    Usage,
}

pub const USAGE: &str = "usage: fs salvage status | mount CONFIRM (read-only) | ls [path] | cat <path> | copy <path> <dest> | off";

fn trim(b: &[u8]) -> &[u8] {
    let start = b.iter().position(|&c| c != b' ').unwrap_or(b.len());
    let end = b.iter().rposition(|&c| c != b' ').map_or(start, |e| e + 1);
    &b[start..end.max(start)]
}

fn split(b: &[u8]) -> (&[u8], &[u8]) {
    let b = trim(b);
    match b.iter().position(|&c| c == b' ') {
        Some(i) => (&b[..i], trim(&b[i + 1..])),
        None => (b, &b""[..]),
    }
}

/// Parse the arguments after `fs salvage`.
pub fn parse_verb(args: &[u8]) -> Verb<'_> {
    let (sub, rest) = split(args);
    match (sub, rest) {
        (b"status", b"") => Verb::Status,
        (b"mount", b"CONFIRM") => Verb::Mount,
        (b"mount", _) => Verb::MountUnconfirmed,
        (b"off", b"") => Verb::Off,
        (b"ls", b"") => Verb::Ls(b"/"),
        (b"ls", p) if !p.contains(&b' ') => Verb::Ls(p),
        (b"cat", p) if !p.is_empty() && !p.contains(&b' ') => Verb::Cat(p),
        (b"copy", r) => match split(r) {
            (src, dst) if !src.is_empty() && !dst.is_empty() && !dst.contains(&b' ') => {
                Verb::Copy(src, dst)
            }
            _ => Verb::Usage,
        },
        _ => Verb::Usage,
    }
}

/// Security review (2026-11-27): the salvage view — possibly an OLDER state
/// of the volume, PHI included — is read ONLY at the local console, never
/// over SSH/SFTP, from an agent, a tool or Python.  The same rule as
/// `format fs CONFIRM`.
pub const fn console_may_use(local_console: bool, agent_origin: bool) -> bool {
    local_console && !agent_origin
}

/// Fix round 3 (2026-11-27): the verb runs only as a line typed DIRECTLY at
/// the console: no UART output capture active (`capture_active`) and no
/// nesting under another command (`command_depth` == 1, the CLI's
/// `execute_command_impl` depth).
///
/// # Errors
/// The fixed refusal text (no path echoed).
pub const fn direct_run(capture_active: bool, command_depth: u32) -> Result<(), &'static str> {
    if capture_active || command_depth != 1 {
        Err(WRAPPED_REFUSAL)
    } else {
        Ok(())
    }
}

/// The mount/off state rule.  `status` is always allowed (it reads the
/// device even while a salvage view is up — the same read-only scan);
/// `ls`/`cat`/`copy` need a mounted view.
///
/// # Errors
/// The refusal text.
pub const fn transition(mounted: bool, verb: Verb<'_>) -> Result<(), &'static str> {
    match (verb, mounted) {
        (Verb::Mount, true) => Err("a salvage view is already mounted (`fs salvage off` first)"),
        (Verb::Off | Verb::Ls(_) | Verb::Cat(_) | Verb::Copy(..), false) => {
            Err("no salvage view is mounted (`fs salvage mount CONFIRM` first)")
        }
        _ => Ok(()),
    }
}

/// What the committed prefix holds, counted from the replayed tree
/// (reachable from the root).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TreeCounts {
    /// Directories reachable from the root (root excluded).
    pub dirs: u32,
    /// Files reachable from the root.
    pub files: u32,
    /// Of those, files whose bytes live inline in a (MAC'd) log record or
    /// that are empty: readable in salvage.
    pub inline_files: u32,
    /// Files whose bytes live in data extents: REFUSED in salvage (no
    /// per-sector integrity tag, and a unit freed and reused by a lost or
    /// later record now holds another file's bytes — see `fs` doc).
    pub extent_files: u32,
}

/// One `fs salvage status` / `mount` line.  Ids and counts only.
pub fn status_line(stage: &str, scan: &LogScan, tree: Option<&TreeCounts>) -> String {
    let hole = match scan.hole_at {
        Some((slot, HoleKind::Integrity)) => format!("{slot} (integrity)"),
        Some((slot, HoleKind::Unreadable)) => format!("{slot} (unreadable)"),
        None => String::from("none"),
    };
    let tree = match tree {
        Some(t) => format!(
            "dirs={} files={} (inline readable={} extent refused={})",
            t.dirs, t.files, t.inline_files, t.extent_files
        ),
        None => String::from("tree=not-replayed"),
    };
    format!(
        "fs salvage: stage={stage} log_slots={} prefix_records={} first_hole_slot={hole} valid_after_hole={} unreadable_after_hole={} (counted, NOT merged) {tree}",
        scan.log_records, scan.prefix, scan.after_hole, scan.unreadable_after
    )
}

/// Audit `data_hash` for a salvage row: `stage << 24 | a << 12 | b`, each
/// count capped at 0xFFF (the chain row has one u32; the full counts are on
/// the console line).
pub const fn pack_audit(stage: u8, a: u32, b: u32) -> u32 {
    let a = if a > 0xFFF { 0xFFF } else { a };
    let b = if b > 0xFFF { 0xFFF } else { b };
    ((stage as u32) << 24) | (a << 12) | b
}
