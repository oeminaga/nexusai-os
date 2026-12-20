//! EFS2 scanner and correction rules (`fs check`, `fs repair`), 2026-12-18.
//!
//! Pure leaf: no I/O, no globals.  `fs.rs` reads the device and the live
//! tables and hands this file plain numbers; this file decides what is
//! wrong, what a repair may do about it and what the console prints.  A
//! child of `fs` by `#[path]` (as `efs2_salvage.rs`), so every host crate
//! that mounts the real `fs.rs` gets it without a new shim.
//!
//! Why it exists (Orange Pi 5 Plus, 2026-12-18): a boot ran without
//! persistence because the superblock could not be read, and the only
//! tools were `fs` (what happened at mount) and `fs salvage` (read a volume
//! that did not mount).  Nothing could say, on a MOUNTED volume, "a log
//! record no longer reads back - the next boot will degrade", and nothing
//! could put that right while the truth was still in RAM.
//!
//! What the scanner covers, and what it cannot:
//! * superblock: read back and authenticated, same generation and volume.
//! * log: every committed record of this generation read back and
//!   authenticated at its own slot.  This is the metadata the NEXT mount
//!   depends on; one bad slot there is a degraded boot.
//! * tree: the live tables against themselves (names, link counts,
//!   reachability, extents, free list).
//! * data (`fs check data`, slow): every extent of every file read once.
//!   READABILITY ONLY: extent data carries no integrity tag (the same limit
//!   `fs salvage` states), so a sector that reads back wrong bytes is not
//!   detected.  Never describe this as a data integrity check.
//!
//! What a repair does (mounted volume, local console, typed CONFIRM):
//! tree findings are corrected in RAM without deleting any file or
//! directory (entries that name nothing are dropped, nameless files and
//! detached directories go to `/lost+found`, counts and the free list are
//! recomputed), then the whole log is written again from the live state as a
//! new generation (the log-wrap checkpoint), which rewrites the superblock
//! and every metadata record on the medium, and the log is read back.  A
//! power cut inside that rewrite is the same exposure as inside any log
//! wrap: the next mount reports an incomplete checkpoint.
//!
//! What no repair here does (owner decision 2, 2026-11-26, "never destroy
//! what the user depends on"): it never writes to a volume that did not
//! mount, never drops records to make a log replay, never decides between
//! two files that claim the same sectors, and never invents data for an
//! unreadable extent.  Those are reported with what the operator can do.
extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// One inode slot, as the scanner sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Node {
    pub used: bool,
    pub dir: bool,
    pub links: u8,
}

/// One live directory entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Name {
    pub parent: u16,
    pub child: u16,
}

/// What is wrong with one directory entry (`None`: nothing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameFault {
    /// It names an inode slot that is out of range or not in use.
    Dangling,
    /// Its parent is out of range, not in use or not a directory.
    BadParent,
}

/// THE rule for one entry, used by the scan and by the repair so the two
/// can never disagree about which entries go.
pub fn name_fault(nodes: &[Node], n: Name) -> Option<NameFault> {
    let child = nodes.get(usize::from(n.child));
    if !child.is_some_and(|c| c.used) {
        return Some(NameFault::Dangling);
    }
    let parent = nodes.get(usize::from(n.parent));
    if !parent.is_some_and(|p| p.used && p.dir) {
        return Some(NameFault::BadParent);
    }
    None
}

/// Tree findings.  Counts and inode ids only: names can be PHI and the
/// console line is tee'd to the persisted console log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TreeFindings {
    /// Entries that name nothing.
    pub dangling: u32,
    /// Entries under something that is not a directory.
    pub bad_parent: u32,
    /// Files or directories in use that no sound entry names.
    pub orphans: u32,
    /// Inodes whose link count differs from the entries naming them.
    pub link_mismatch: u32,
    /// A directory named by more than one entry (never legal here).
    pub dir_multi_named: u32,
    /// Directories with a name that no path from the root reaches.
    pub detached_dirs: u32,
    /// Extents outside the data area or not on an extent-unit boundary.
    pub bad_extents: u32,
    /// Pairs of extents that claim the same sectors.
    pub extent_overlaps: u32,
    /// Files whose size exceeds what their extents (or inline bytes) hold.
    pub size_over_content: u32,
    /// The free list is not exactly the data area minus the used extents.
    pub free_mismatch: bool,
    /// The root is missing or not a directory.
    pub root_bad: bool,
    /// The first inode a finding names, for the operator's `fs` follow-up.
    pub first_inode: Option<u16>,
}

impl TreeFindings {
    fn note(&mut self, inode: u16) {
        if self.first_inode.is_none() {
            self.first_inode = Some(inode);
        }
    }

    /// Findings a repair corrects in RAM without deleting anything real.
    pub fn correctable(&self) -> u32 {
        self.dangling
            .saturating_add(self.bad_parent)
            .saturating_add(self.orphans)
            .saturating_add(self.link_mismatch)
            .saturating_add(self.detached_dirs)
            .saturating_add(u32::from(self.free_mismatch))
    }

    /// Findings no rule here can decide: the repair refuses and writes
    /// nothing.
    pub fn blocking(&self) -> u32 {
        self.dir_multi_named
            .saturating_add(self.bad_extents)
            .saturating_add(self.extent_overlaps)
            .saturating_add(self.size_over_content)
            .saturating_add(u32::from(self.root_bad))
    }
}

/// Names, link counts and orphans.  `nodes[root]` is the root directory,
/// which has no name and one link.  Bounded: one pass over each slice.
pub fn check_names(nodes: &[Node], names: &[Name], root: u16) -> TreeFindings {
    let mut f = TreeFindings::default();
    if !nodes
        .get(usize::from(root))
        .is_some_and(|r| r.used && r.dir)
    {
        f.root_bad = true;
    }
    let mut named: Vec<u32> = alloc::vec![0; nodes.len()];
    for &n in names {
        match name_fault(nodes, n) {
            Some(NameFault::Dangling) => {
                f.dangling += 1;
                f.note(n.child);
            }
            Some(NameFault::BadParent) => {
                f.bad_parent += 1;
                f.note(n.child);
            }
            None => named[usize::from(n.child)] += 1,
        }
    }
    for (i, node) in nodes.iter().enumerate() {
        let Ok(id) = u16::try_from(i) else { break };
        if !node.used || id == root {
            continue;
        }
        let have = named[i];
        if have == 0 {
            f.orphans += 1;
            f.note(id);
            continue;
        }
        if node.dir && have > 1 {
            f.dir_multi_named += 1;
            f.note(id);
            continue;
        }
        // `links` is a saturating u8 in the tables.
        if u32::from(node.links) != have.min(255) {
            f.link_mismatch += 1;
            f.note(id);
        }
    }
    f
}

/// Extents of all files against the data area and against each other.
/// `extents` = `(start, len)` in data-area sectors, any order; sorted here.
/// Returns `(bad, overlaps)`.
pub fn check_extents(extents: &mut [(u32, u32)], data_sectors: u64, unit: u32) -> (u32, u32) {
    let unit = unit.max(1);
    let mut bad = 0u32;
    for &(start, len) in extents.iter() {
        let end = u64::from(start) + u64::from(len);
        if len == 0 || start % unit != 0 || len % unit != 0 || end > data_sectors {
            bad += 1;
        }
    }
    extents.sort_unstable();
    let mut overlaps = 0u32;
    let mut reach = 0u64;
    for &(start, len) in extents.iter() {
        if u64::from(start) < reach {
            overlaps += 1;
        }
        reach = reach.max(u64::from(start) + u64::from(len));
    }
    (bad, overlaps)
}

/// The committed log of the mounted generation, read back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LogHealth {
    /// Records the live state says this generation holds.
    pub expected: u32,
    /// Of those, slots that read back and verified.
    pub records: u32,
    /// Slots that read but hold no record of this volume and generation.
    pub lost: u32,
    /// Slots the device refused to read.
    pub unreadable: u32,
    /// The first slot that is not a sound record.
    pub first_bad: Option<u32>,
}

impl LogHealth {
    pub fn damaged(&self) -> u32 {
        self.lost.saturating_add(self.unreadable)
    }
}

/// What one committed slot held (`fs` decides with `read_record`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotRead {
    Record,
    NotRecord,
    Unreadable,
}

/// Read back slots `0..expected`.  Unlike the mount's replay this does not
/// stop at the first bad slot: the operator wants the whole count.
pub fn scan_committed(expected: u32, mut slot: impl FnMut(u32) -> SlotRead) -> LogHealth {
    let mut h = LogHealth {
        expected,
        ..LogHealth::default()
    };
    for i in 0..expected {
        let bad = match slot(i) {
            SlotRead::Record => {
                h.records += 1;
                false
            }
            SlotRead::NotRecord => {
                h.lost += 1;
                true
            }
            SlotRead::Unreadable => {
                h.unreadable += 1;
                true
            }
        };
        if bad && h.first_bad.is_none() {
            h.first_bad = Some(i);
        }
    }
    h
}

/// Records the live state says the current generation holds.  A generation
/// starts at a seq that is a multiple of `log_records` and never holds more
/// than one lap, so the count is `next_seq % log_records` - except that a
/// multiple of `log_records` is both "empty" (fresh format) and "full" (the
/// wrap is next); `full` says which (the last replay or the writes since
/// filled every slot).
pub fn committed_records(next_seq: u64, log_records: u32, full: bool) -> u32 {
    if log_records == 0 {
        return 0;
    }
    let r = u32::try_from(next_seq % u64::from(log_records)).unwrap_or(0);
    if r == 0 && full && next_seq != 0 {
        log_records
    } else {
        r
    }
}

/// The superblock, read back now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Superblock {
    /// Reads, authenticates, same generation and volume as the live state.
    Sound,
    /// The device refused the read.
    Unreadable,
    /// Reads, but does not authenticate or decode as this volume's.
    Invalid,
    /// Authenticates as another generation or volume than the one mounted.
    Differs,
}

/// `fs check data`: one read of every extent.  Readability only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DataHealth {
    pub files: u32,
    /// 64 KiB units read.
    pub units: u64,
    pub unreadable_units: u64,
    pub files_affected: u32,
    pub first_inode: Option<u16>,
}

/// A volume that did not mount this boot, looked at again now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DegradedLook {
    /// Stage name the boot's mount failed at.
    pub stage: &'static str,
    /// The boot failed READING the superblock (not judging it).
    pub was_read_failure: bool,
    /// Stage name the same look fails at now; `None` = the superblock reads
    /// and verifies now.
    pub now: Option<&'static str>,
    /// The log, when the superblock verified: committed prefix, valid
    /// records after the first hole, unreadable slots.
    pub log: Option<(u32, u32, u32)>,
}

/// One scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    Mounted {
        /// The store is the in-RAM one by design (no device behind it).
        volatile: bool,
        superblock: Superblock,
        log: LogHealth,
        tree: TreeFindings,
        data: Option<DataHealth>,
    },
    Degraded(DegradedLook),
    /// The boot medium itself did not come up: nothing to look at.
    NoMedium,
}

/// What the scan amounts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing found.
    Clean,
    /// Everything found is something `fs repair CONFIRM` corrects.
    Repairable,
    /// Something was found that no repair here corrects.
    NeedsOperator,
}

impl Report {
    pub fn verdict(&self) -> Verdict {
        match self {
            Report::Mounted {
                superblock,
                log,
                tree,
                data,
                ..
            } => {
                let unreadable_data = data.is_some_and(|d| d.unreadable_units != 0);
                if tree.blocking() != 0 || unreadable_data {
                    Verdict::NeedsOperator
                } else if *superblock != Superblock::Sound
                    || log.damaged() != 0
                    || tree.correctable() != 0
                {
                    Verdict::Repairable
                } else {
                    Verdict::Clean
                }
            }
            Report::Degraded(_) | Report::NoMedium => Verdict::NeedsOperator,
        }
    }
}

/// May `fs repair CONFIRM` run on this scan, and must it write?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepairPlan {
    /// Nothing to correct: nothing is written.
    Nothing,
    /// Correct the tree in RAM (when it has findings), rewrite the log,
    /// read it back.
    Rewrite,
    /// Refused; nothing is written.
    Refused(&'static str),
}

pub const REFUSE_BLOCKING: &str = "the tree has findings no rule can decide (two files on the same sectors, an extent outside the data area, a size beyond its content, a directory with two names, or no root): nothing written. Copy what you need off the volume; `format fs CONFIRM` is the only reset";
pub const REFUSE_DEGRADED: &str = "the volume did not mount this boot and is left untouched (nothing written). `fs check` says whether it reads now; `fs salvage status` reads a volume whose log did not replay";
pub const REFUSE_NO_MEDIUM: &str =
    "the boot medium did not come up: there is no volume to repair. Power off and check the card";

/// The repair decision for a scan.  Unreadable DATA does not block the
/// metadata repair (it is reported again afterwards): the rewrite touches
/// only the superblock and the log.
pub fn repair_plan(r: &Report) -> RepairPlan {
    match r {
        Report::NoMedium => RepairPlan::Refused(REFUSE_NO_MEDIUM),
        Report::Degraded(_) => RepairPlan::Refused(REFUSE_DEGRADED),
        Report::Mounted {
            superblock,
            log,
            tree,
            ..
        } => {
            if tree.blocking() != 0 {
                RepairPlan::Refused(REFUSE_BLOCKING)
            } else if *superblock != Superblock::Sound
                || log.damaged() != 0
                || tree.correctable() != 0
            {
                RepairPlan::Rewrite
            } else {
                RepairPlan::Nothing
            }
        }
    }
}

/// What a repair did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RepairDone {
    /// Entries that named nothing, dropped.
    pub names_dropped: u32,
    /// Nameless files / directories given a name under `/lost+found`.
    pub attached: u32,
    /// Detached directories moved under `/lost+found`.
    pub reattached: u32,
    /// Link counts set to the number of names.
    pub links_fixed: u32,
    /// The free list was recomputed.
    pub free_rebuilt: bool,
    /// Metadata records written by the log rewrite.
    pub records_written: u32,
}

// ---------------------------------------------------------------------------
// Console
// ---------------------------------------------------------------------------

pub const USAGE: &str = "usage: fs check [data] | fs repair CONFIRM";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Check { data: bool },
    Repair,
    RepairUnconfirmed,
    Usage,
}

/// `sub` = the word after `fs` (`check` or `repair`), `rest` = what follows.
pub fn parse_verb(sub: &[u8], rest: &[u8]) -> Verb {
    let rest = trim(rest);
    match sub {
        b"check" => match rest {
            b"" => Verb::Check { data: false },
            b"data" => Verb::Check { data: true },
            _ => Verb::Usage,
        },
        b"repair" => match rest {
            b"CONFIRM" => Verb::Repair,
            b"" => Verb::RepairUnconfirmed,
            _ => Verb::Usage,
        },
        _ => Verb::Usage,
    }
}

fn trim(mut b: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', tail @ ..] = b {
        b = tail;
    }
    while let [head @ .., b' ' | b'\t'] = b {
        b = head;
    }
    b
}

/// A repair writes the whole log: a person at the local console only.
pub fn repair_may_run(local_console: bool, agent_origin: bool) -> bool {
    local_console && !agent_origin
}

fn id(i: Option<u16>) -> String {
    i.map_or_else(|| String::from("-"), |v| format!("{v}"))
}

fn slot(i: Option<u32>) -> String {
    i.map_or_else(|| String::from("-"), |v| format!("{v}"))
}

/// The console lines of one scan.  Counts and ids, never a name.
pub fn report_lines(r: &Report) -> Vec<String> {
    let mut out = Vec::new();
    match r {
        Report::NoMedium => {
            out.push(String::from(
                "fs check: the boot medium did not come up - nothing to scan. Power off and check the card",
            ));
        }
        Report::Degraded(d) => {
            out.push(format!(
                "fs check: the volume did NOT mount this boot (stage={}); nothing was written to it",
                d.stage
            ));
            match d.now {
                Some(now) => out.push(format!(
                    "fs check: looked again now: still fails (stage={now})"
                )),
                None => {
                    out.push(String::from(
                        "fs check: looked again now: the superblock reads and verifies",
                    ));
                    if let Some((prefix, after, unreadable)) = d.log {
                        out.push(format!(
                            "fs check: log prefix={prefix} records_after_hole={after} unreadable_slots={unreadable}"
                        ));
                    }
                }
            }
            let advice = if d.now.is_none() && d.was_read_failure {
                "fs check: the medium reads now, so the failure at boot was the read, not the volume: restart to mount it (do NOT format)"
            } else if d.now.is_none() {
                "fs check: the volume is there but its log does not replay: `fs salvage status` reads what is committed (do NOT format before copying what you need)"
            } else if d.was_read_failure {
                "fs check: the medium still does not read: power off, reseat or replace the card; see `dwmmc`"
            } else {
                "fs check: no repair applies to a volume that does not mount; see `fs` and `fs salvage status`"
            };
            out.push(String::from(advice));
        }
        Report::Mounted {
            volatile,
            superblock,
            log,
            tree,
            data,
        } => {
            if *volatile {
                out.push(String::from(
                    "fs check: this is the in-RAM store (nothing is persisted this boot)",
                ));
            }
            let sb = match superblock {
                Superblock::Sound => "ok",
                Superblock::Unreadable => "UNREADABLE",
                Superblock::Invalid => "INVALID",
                Superblock::Differs => "DIFFERS",
            };
            out.push(format!(
                "fs check: superblock={sb} log records={}/{} lost={} unreadable={} first_bad_slot={}",
                log.records,
                log.expected,
                log.lost,
                log.unreadable,
                slot(log.first_bad)
            ));
            out.push(format!(
                "fs check: tree dangling={} bad_parent={} orphans={} link_mismatch={} detached_dirs={} free_list={} first_inode={}",
                tree.dangling,
                tree.bad_parent,
                tree.orphans,
                tree.link_mismatch,
                tree.detached_dirs,
                if tree.free_mismatch { "WRONG" } else { "ok" },
                id(tree.first_inode)
            ));
            if tree.blocking() != 0 {
                out.push(format!(
                    "fs check: tree UNDECIDABLE extent_overlaps={} bad_extents={} size_over_content={} dir_two_names={} root={}",
                    tree.extent_overlaps,
                    tree.bad_extents,
                    tree.size_over_content,
                    tree.dir_multi_named,
                    if tree.root_bad { "BAD" } else { "ok" }
                ));
            }
            match data {
                Some(d) => out.push(format!(
                    "fs check: data files={} units={} unreadable_units={} files_affected={} first_inode={} (readability only: extent data has no integrity tag)",
                    d.files,
                    d.units,
                    d.unreadable_units,
                    d.files_affected,
                    id(d.first_inode)
                )),
                None => out.push(String::from(
                    "fs check: data not read (`fs check data` reads every extent once; slow)",
                )),
            }
            out.push(String::from(match r.verdict() {
                Verdict::Clean => "fs check: clean",
                Verdict::Repairable => {
                    "fs check: FINDINGS - all correctable: `fs repair CONFIRM` at the local console (rewrites the metadata log from the live state)"
                }
                Verdict::NeedsOperator => {
                    if tree.blocking() != 0 {
                        "fs check: FINDINGS - not correctable here: copy what you need off the volume; `format fs CONFIRM` is the only reset"
                    } else {
                        "fs check: FINDINGS - unreadable file data cannot be corrected (no second copy): copy the affected files while they still read in part, then replace the card"
                    }
                }
            }));
        }
    }
    out
}

/// The console lines of one repair.
pub fn repair_lines(done: &RepairDone, after: &Report) -> Vec<String> {
    let mut out = Vec::new();
    out.push(format!(
        "fs repair: names_dropped={} attached_to_lost+found={} dirs_reattached={} link_counts_fixed={} free_list_rebuilt={} metadata_records_written={}",
        done.names_dropped,
        done.attached,
        done.reattached,
        done.links_fixed,
        if done.free_rebuilt { "yes" } else { "no" },
        done.records_written
    ));
    out.push(String::from(match after.verdict() {
        Verdict::Clean => "fs repair: done - the scan after the repair is clean",
        Verdict::Repairable => {
            "fs repair: the scan after the repair STILL has findings (the medium did not keep the rewrite): replace the card; see `fs check`"
        }
        Verdict::NeedsOperator => {
            "fs repair: metadata rewritten; findings remain that no repair corrects, see `fs check`"
        }
    }));
    out
}

/// Audit `data_hash` for `fs/check` and `fs/repair` rows: verdict in the
/// top byte (0 clean, 1 repairable, 2 needs operator, 0xFF refused), then
/// two 12-bit counts capped at 0xFFF.  check: a = damaged log slots, b =
/// tree findings.  repair: a = records written, b = tree corrections.
pub fn pack_audit(verdict: u8, a: u32, b: u32) -> u32 {
    (u32::from(verdict) << 24) | (a.min(0xFFF) << 12) | b.min(0xFFF)
}

pub fn verdict_code(v: Verdict) -> u8 {
    match v {
        Verdict::Clean => 0,
        Verdict::Repairable => 1,
        Verdict::NeedsOperator => 2,
    }
}
