//! Emulated read-only exFAT volume (2026-11-21, USB read-only drive — spec
//! docs/superpowers/specs/2026-11-21-usb-readonly-drive-design.md "Volume
//! layout", plan docs/superpowers/plans/2026-11-21-usb-readonly-drive.md
//! Task 1).
//!
//! Why generated, not stored: the board shows recordings to a PC as a
//! write-protected USB stick, but nothing may be allocated on the card for it
//! (no exFAT partition, no image file, no reserved region).  This pure leaf
//! takes a file list and a volume size, describes an exFAT volume holding
//! those files, and produces any sector of it on demand: metadata sectors are
//! computed per `read` call, file sectors are handed to the caller's `fill`
//! (which reads EFS2 or the AES-CTR stream).  No I/O, no clock, no RNG.
//!
//! Format: Microsoft exFAT specification (2019).  Cited sections:
//! - §3.1 main boot sector, §3.2 extended boot sectors (0xAA550000
//!   signature), §3.3 OEM parameters (zero), §3.4 boot checksum sector,
//!   backup boot region at sector 12.
//! - §4.1 FAT.  Non-zero entries are exactly: entries 0/1
//!   (0xFFFFFFF8/0xFFFFFFFF), and the cluster chains of the allocation
//!   bitmap, the up-case table and the root directory — the three objects
//!   with no Stream Extension, which therefore cannot be marked NoFatChain
//!   (the root directory is reached through the FAT; newfs_exfat writes the
//!   same chains).  Every file and every sub-directory is one contiguous run
//!   marked NoFatChain (§7.6.2 GeneralSecondaryFlags bit 1); their FAT
//!   entries are never read and are zero.
//! - §7.1 allocation bitmap (cluster 2), §7.2 up-case table: the spec's
//!   recommended table in its compressed form, 5836 bytes, TableChecksum
//!   0xE619D30D (`UPCASE_COMPRESSED` below is byte-identical to the table
//!   macOS newfs_exfat writes; host tests re-check length and checksum).
//! - §7.3 volume label `NEXUSAI`, §7.4 File, §7.6 Stream Extension, §7.7 File
//!   Name; §6.3.3 SetChecksum, §7.6.4 NameHash (over up-cased UTF-16).
//!
//! Layout decisions (spec "Volume layout"):
//! - Cluster size from the Windows format table for the CARD size
//!   (`Params.volume_bytes`, `cluster_bytes_for`), so it never changes
//!   between sessions and the bitmap stays small (~128 KiB for 128 GB).
//!   FatLength and the heap offset are sized for the card too.
//! - Heap order: bitmap, up-case, root directory, then directories and file
//!   data in path order (pre-order walk of the sorted tree).  One free
//!   cluster after every non-empty file: host readahead past the end of one
//!   file reads zeros, never the next file — only a READ touching a file's
//!   own clusters is an audited read of that file (`files_in`).
//! - No allocated cluster is ever unowned (fsck would call it lost).  Free
//!   space shown = `free_bytes` rounded down to clusters by sizing the
//!   VOLUME: ClusterCount = owned clusters + wanted free clusters (the
//!   readahead gaps count as free), capped by the card.  When the cap
//!   binds, free shown is what remains; when fewer free clusters than the
//!   gaps alone are wanted, the gaps still show (a little more free).
//!   `sectors()` / VolumeLength / ClusterCount are this effective size.
//! - Names exFAT forbids (`"*/:<>?\|`, controls) get `_`; names that
//!   collide case-insensitively (up-case table) in one directory get ` (2)`,
//!   ` (3)`, … before the extension.  Never a corrupt directory.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

pub const SECTOR: usize = 512;
const SECTOR_SHIFT: u8 = 9;
/// Main boot region is sectors 0..12, backup 12..24 (§3).
const BOOT_REGION_SECTORS: u64 = 12;
/// FatOffset: 64 KiB in, past both boot regions, aligned like newfs_exfat.
const FAT_OFFSET: u32 = 128;
/// §7.4: 1 File + 1 Stream Extension + up to 17 File Name entries.
const MAX_SET_ENTRIES: usize = 19;
/// §7.6.3: names are at most 255 UTF-16 units.
const MAX_NAME_UNITS: usize = 255;
/// §6.2: a directory is at most 256 MiB.
const MAX_DIR_BYTES: u64 = 256 << 20;
/// Bounds the description's memory on the board (~100 B per entry plus the
/// name): far above any recording set, small next to the kernel heap.
const MAX_ENTRIES: usize = 65_536;
/// §7.2.2 checksum of `UPCASE_COMPRESSED`.
const UPCASE_CHECKSUM: u32 = 0xE619_D30D;
/// Volume label (§7.3), ASCII so its UTF-16 is the bytes widened.
const LABEL: &[u8] = b"NEXUSAI";
/// 1980-01-01 00:00:00 UTC and 2107-12-31 23:59:59 UTC: the exFAT timestamp
/// range (§7.4.8).
const EXFAT_EPOCH_UNIX: u64 = 315_532_800;
const EXFAT_MAX_UNIX: u64 = 4_354_819_199;

const ATTR_DIRECTORY: u16 = 0x10;
const ATTR_ARCHIVE: u16 = 0x20;
/// AllocationPossible | NoFatChain.
const STREAM_FLAGS: u8 = 0x03;
/// AllocationPossible only: Windows writes this for a zero-length file (no
/// clusters, so nothing for NoFatChain to describe).
const STREAM_FLAGS_EMPTY: u8 = 0x01;
/// §3.1.5 minimum VolumeLength: 2^20 bytes.
const MIN_VOLUME_SECTORS: u64 = (1 << 20) / SECTOR as u64;

/// One file to show.  `path` is `/`-separated relative to the volume root
/// (`"a.zip"`, `"rec/x.wav"`); `id` is the caller's key, handed back to
/// `fill` and by `files_in`.
#[derive(Clone, Debug)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub mtime_unix: u64,
    pub id: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Params {
    pub volume_bytes: u64,
    pub free_bytes: u64,
    pub serial: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewError {
    /// The files (plus metadata) do not fit in `volume_bytes`.
    VolumeTooSmall,
    /// More than `MAX_ENTRIES` files, or a directory past 256 MiB.
    TooManyEntries,
}

/// Windows' default exFAT cluster size for a volume size: 4 KiB up to
/// 256 MiB, 32 KiB up to 32 GiB, 128 KiB above.
#[must_use]
pub fn cluster_bytes_for(volume_bytes: u64) -> u32 {
    if volume_bytes <= 256 << 20 {
        4096
    } else if volume_bytes <= 32 << 30 {
        32 * 1024
    } else {
        128 * 1024
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RunKind {
    Bitmap,
    Upcase,
    Dir(u32),
    File(u32),
}

/// A contiguous cluster run owned by one object.
#[derive(Clone, Copy)]
struct Run {
    start: u32,
    len: u32,
    kind: RunKind,
}

impl Run {
    fn end(&self) -> u32 {
        self.start + self.len
    }
}

#[derive(Clone, Copy)]
enum ChildKind {
    Dir(u32),
    File(u32),
}

struct Child {
    /// Shown name, UTF-16.
    name: Vec<u16>,
    hash: u16,
    kind: ChildKind,
    /// First 32-byte slot of the entry set in the parent directory.
    slot: u32,
}

impl Child {
    fn slots(&self) -> u32 {
        2 + self.name.len().div_ceil(15) as u32
    }
}

struct Dir {
    first: u32,
    clusters: u32,
    mtime: u64,
    /// Slots before the first child (label, bitmap, up-case in the root).
    fixed_slots: u32,
    children: Vec<Child>,
}

struct File {
    id: u32,
    size: u64,
    first: u32,
    mtime: u64,
    shown: String,
}

/// The description of one exFAT volume.  Built once per presentation; the
/// volume never changes under a mounted medium (rebuild + new serial).
pub struct Volume {
    /// log2(sectors per cluster).
    spc_shift: u8,
    sectors: u64,
    fat_length: u32,
    heap_offset: u32,
    cluster_count: u32,
    bitmap_bytes: u64,
    /// Sorted by `start`, non-overlapping.
    runs: Vec<Run>,
    dirs: Vec<Dir>,
    files: Vec<File>,
    /// Main boot region (12 sectors); the backup is identical.
    boot: Vec<u8>,
}

/// Placeholder used while building the tree, before names are final.
enum Pending {
    Dir(String, u32),
    File(String, u32),
}

impl Volume {
    /// Describes a volume holding `entries`.
    ///
    /// # Errors
    /// `VolumeTooSmall` when the files and metadata do not fit, and
    /// `TooManyEntries` past `MAX_ENTRIES` or a 256 MiB directory.
    pub fn build(entries: &[Entry], p: &Params) -> Result<Volume, ViewError> {
        if entries.len() > MAX_ENTRIES {
            return Err(ViewError::TooManyEntries);
        }
        let cluster_bytes = cluster_bytes_for(p.volume_bytes);
        let cb = u64::from(cluster_bytes);
        let spc_shift = (cluster_bytes.trailing_zeros() - u32::from(SECTOR_SHIFT)) as u8;
        let spc = 1u64 << spc_shift;
        let total_clusters = p.volume_bytes / cb;
        let max_sectors = total_clusters * spc;
        // FAT sized for every cluster the CARD could hold, plus entries 0/1:
        // the cluster size, FatLength and heap offset then depend on the card
        // only, not on what is exported this session.  §3.1.6 allows a FAT
        // longer than ClusterCount needs.
        let fat_length = ((total_clusters + 2) * 4).div_ceil(SECTOR as u64);
        let heap_offset = (u64::from(FAT_OFFSET) + fat_length).div_ceil(spc) * spc;
        if heap_offset >= max_sectors {
            return Err(ViewError::VolumeTooSmall);
        }
        let max_clusters = (max_sectors - heap_offset) >> spc_shift;
        // §3.1.9: ClusterCount <= 0xFFFFFFF5; heap/FAT fields are 32-bit.
        if max_clusters > 0xFFFF_FFF5 || heap_offset > u64::from(u32::MAX) {
            return Err(ViewError::VolumeTooSmall);
        }
        let heap_end = max_clusters + 2;
        // §3.1.5: VolumeLength >= 2^20 bytes.  Grow ClusterCount to reach it
        // (still capped at the card); a card too small for it is refused.
        let min_clusters = (MIN_VOLUME_SECTORS.saturating_sub(heap_offset)).div_ceil(spc);
        if min_clusters > max_clusters {
            return Err(ViewError::VolumeTooSmall);
        }

        // --- Tree, in path order -------------------------------------
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by(|&a, &b| entries[a].path.cmp(&entries[b].path));
        let mut pending: Vec<Vec<Pending>> = vec![Vec::new()];
        let mut dir_mtime: Vec<u64> = vec![0];
        let mut files: Vec<File> = Vec::new();
        // (parent dir, component) -> dir index.  A linear scan of the
        // parent's list per component was quadratic: 65 536 files in one
        // `home` folder is ~2e9 comparisons on the board (2026-11-22).
        let mut dir_index: BTreeMap<(u32, &str), u32> = BTreeMap::new();
        for &i in &order {
            let e = &entries[i];
            let mut comps: Vec<&str> = e.path.split('/').filter(|c| !c.is_empty()).collect();
            if comps.is_empty() {
                comps.push("_");
            }
            let (leaf, parents) = comps.split_last().expect("non-empty");
            let mut d = 0u32;
            dir_mtime[0] = dir_mtime[0].max(e.mtime_unix);
            for comp in parents {
                d = if let Some(&idx) = dir_index.get(&(d, *comp)) {
                    idx
                } else {
                    let idx = pending.len() as u32;
                    pending.push(Vec::new());
                    dir_mtime.push(0);
                    pending[d as usize].push(Pending::Dir(String::from(*comp), idx));
                    dir_index.insert((d, *comp), idx);
                    idx
                };
                dir_mtime[d as usize] = dir_mtime[d as usize].max(e.mtime_unix);
            }
            let f = files.len() as u32;
            files.push(File {
                id: e.id,
                size: e.size,
                first: 0,
                mtime: e.mtime_unix,
                shown: String::new(),
            });
            pending[d as usize].push(Pending::File(String::from(*leaf), f));
        }

        // --- Shown names, entry slots ----------------------------------
        let upcase = upcase_pairs();
        let mut dirs: Vec<Dir> = Vec::with_capacity(pending.len());
        for (d, list) in pending.into_iter().enumerate() {
            let fixed_slots = if d == 0 { 3 } else { 0 };
            let mut taken: BTreeSet<Vec<u16>> = BTreeSet::new();
            let mut slot = fixed_slots;
            let mut children = Vec::with_capacity(list.len());
            for item in list {
                let (orig, kind) = match item {
                    Pending::Dir(n, idx) => (n, ChildKind::Dir(idx)),
                    Pending::File(n, idx) => (n, ChildKind::File(idx)),
                };
                let name = unique_name(&sanitize(&orig), &mut taken, &upcase);
                if let ChildKind::File(f) = kind {
                    files[f as usize].shown = String::from_utf16_lossy(&name);
                }
                let child = Child {
                    hash: name_hash(&name, &upcase),
                    name,
                    kind,
                    slot,
                };
                slot += child.slots();
                children.push(child);
            }
            let bytes = (u64::from(slot) * 32).max(1);
            if bytes > MAX_DIR_BYTES {
                return Err(ViewError::TooManyEntries);
            }
            dirs.push(Dir {
                first: 0,
                clusters: bytes.div_ceil(cb) as u32,
                mtime: dir_mtime[d],
                fixed_slots,
                children,
            });
        }

        // --- Cluster allocation + effective size -----------------------
        // Free space shown must equal EFS2's real free space (spec "Volume
        // layout") and no cluster may be allocated without an owner (a
        // checker calls those lost; controller ruling 2026-11-21).  So the
        // VOLUME is sized instead: ClusterCount = owned clusters + free
        // clusters wanted (the readahead gaps count as free), never past the
        // card.  The bitmap's own length depends on ClusterCount, so lay out
        // with a guess of its cluster count and repeat until it is exact;
        // the guess only grows, by at most a cluster per round.
        let free_wanted = p.free_bytes / cb;
        let mut bitmap_clusters: u64 = 1;
        let mut rounds = 0;
        let (runs, cluster_count) = loop {
            let mut runs: Vec<Run> = Vec::new();
            let mut cursor: u64 = 2;
            take(
                &mut cursor,
                heap_end,
                bitmap_clusters,
                RunKind::Bitmap,
                &mut runs,
            )?;
            take(
                &mut cursor,
                heap_end,
                (UPCASE_COMPRESSED.len() as u64 * 2).div_ceil(cb),
                RunKind::Upcase,
                &mut runs,
            )?;
            // Pre-order walk: a directory, then its files, then its
            // sub-directories (each recursively) in name order.
            let mut stack: Vec<u32> = vec![0];
            let mut last_end: u64 = 0;
            while let Some(d) = stack.pop() {
                let dir = &mut dirs[d as usize];
                dir.first = take(
                    &mut cursor,
                    heap_end,
                    u64::from(dir.clusters),
                    RunKind::Dir(d),
                    &mut runs,
                )?;
                last_end = cursor;
                let mut subdirs = Vec::new();
                for c in &dir.children {
                    match c.kind {
                        ChildKind::Dir(s) => subdirs.push(s),
                        ChildKind::File(fi) => {
                            let f = &mut files[fi as usize];
                            if f.size == 0 {
                                continue;
                            }
                            let n = f.size.div_ceil(cb);
                            if n > u64::from(u32::MAX) {
                                return Err(ViewError::VolumeTooSmall);
                            }
                            f.first = take(&mut cursor, heap_end, n, RunKind::File(fi), &mut runs)?;
                            last_end = cursor;
                            // The readahead gap: skipped, never allocated.
                            cursor = (cursor + 1).min(heap_end);
                        }
                    }
                }
                // Pushed reversed so they pop in name order.
                stack.extend(subdirs.into_iter().rev());
            }
            let used: u64 = runs.iter().map(|r| u64::from(r.len)).sum();
            // Every object must fit, even when fewer free clusters than the
            // gaps alone are wanted (then a little more free is shown).
            let cluster_count = (used + free_wanted)
                .max(last_end - 2)
                .max(min_clusters)
                .min(max_clusters);
            let need = cluster_count.div_ceil(8).div_ceil(cb);
            if need <= bitmap_clusters {
                break (runs, cluster_count);
            }
            // Never exit unconverged: a bitmap shorter than ClusterCount
            // would show clusters as free that the layout owns.
            if rounds > 64 {
                return Err(ViewError::VolumeTooSmall);
            }
            bitmap_clusters = need;
            rounds += 1;
        };
        let cluster_count = cluster_count as u32;
        let bitmap_bytes = u64::from(cluster_count).div_ceil(8);
        let sectors = heap_offset + (u64::from(cluster_count) << spc_shift);
        let used: u64 = runs.iter().map(|r| u64::from(r.len)).sum();
        let percent = (used * 100 / u64::from(cluster_count)) as u8;

        let mut v = Volume {
            spc_shift,
            sectors,
            fat_length: fat_length as u32,
            heap_offset: heap_offset as u32,
            cluster_count,
            bitmap_bytes,
            runs,
            dirs,
            files,
            boot: Vec::new(),
        };
        v.boot = v.boot_region(p.serial, percent);
        Ok(v)
    }

    /// Volume length in sectors.
    #[must_use]
    pub fn sectors(&self) -> u64 {
        self.sectors
    }

    #[must_use]
    pub fn cluster_bytes(&self) -> u32 {
        (SECTOR as u32) << self.spc_shift
    }

    /// The shown (sanitized, de-collided) leaf name of the file `id`.
    #[must_use]
    pub fn shown_name(&self, id: u32) -> Option<&str> {
        self.files
            .iter()
            .find(|f| f.id == id)
            .map(|f| f.shown.as_str())
    }

    /// Ids of the files whose own clusters intersect sectors
    /// `[lba, lba + count)`.  Readahead gaps and slack past the volume belong
    /// to no file.
    #[must_use]
    pub fn files_in(&self, lba: u64, count: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let heap = u64::from(self.heap_offset);
        let end = lba.saturating_add(u64::from(count)).min(self.sectors);
        let lo = lba.max(heap);
        if count == 0 || lo >= end {
            return out;
        }
        let c_lo = 2 + ((lo - heap) >> self.spc_shift);
        let c_hi = 2 + ((end - 1 - heap) >> self.spc_shift);
        let first = self.runs.partition_point(|r| u64::from(r.end()) <= c_lo);
        for r in &self.runs[first..] {
            if u64::from(r.start) > c_hi {
                break;
            }
            if let RunKind::File(f) = r.kind {
                let id = self.files[f as usize].id;
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
        out
    }

    /// Fills `out` (a multiple of `SECTOR`) with the sectors from `lba`.
    /// Metadata is generated here; file data comes from
    /// `fill(id, byte_offset, buf)`, never asked for bytes past the file's
    /// size; everything unmapped is zero.  Returns false if any `fill` did.
    pub fn read(
        &self,
        lba: u64,
        out: &mut [u8],
        fill: &mut dyn FnMut(u32, u64, &mut [u8]) -> bool,
    ) -> bool {
        debug_assert_eq!(out.len() % SECTOR, 0);
        let n = out.len() / SECTOR;
        let mut ok = true;
        let mut i = 0;
        while i < n {
            let s = lba + i as u64;
            let buf = &mut out[i * SECTOR..];
            let used = self.sector_into(s, buf, n - i, fill, &mut ok);
            i += used;
        }
        ok
    }

    /// Writes sector `s` (and, for file data, up to `max` contiguous
    /// sectors) into `buf`; returns the number of sectors written.
    fn sector_into(
        &self,
        s: u64,
        buf: &mut [u8],
        max: usize,
        fill: &mut dyn FnMut(u32, u64, &mut [u8]) -> bool,
        ok: &mut bool,
    ) -> usize {
        let sec = &mut buf[..SECTOR];
        sec.fill(0);
        if s >= self.sectors {
            return 1;
        }
        if s < 2 * BOOT_REGION_SECTORS {
            let k = (s % BOOT_REGION_SECTORS) as usize * SECTOR;
            sec.copy_from_slice(&self.boot[k..k + SECTOR]);
            return 1;
        }
        let fat0 = u64::from(FAT_OFFSET);
        if s >= fat0 && s < fat0 + u64::from(self.fat_length) {
            self.fat_sector(s - fat0, sec);
            return 1;
        }
        let heap = u64::from(self.heap_offset);
        if s < heap {
            return 1;
        }
        let rel = s - heap;
        let cluster = 2 + (rel >> self.spc_shift);
        let k = self.runs.partition_point(|r| u64::from(r.end()) <= cluster);
        let Some(run) = self.runs.get(k).filter(|r| u64::from(r.start) <= cluster) else {
            return 1;
        };
        let off = (rel - (u64::from(run.start - 2) << self.spc_shift)) * SECTOR as u64;
        match run.kind {
            RunKind::Bitmap => self.bitmap_sector(off, sec),
            RunKind::Upcase => upcase_sector(off, sec),
            RunKind::Dir(d) => self.dir_sector(&self.dirs[d as usize], off, sec),
            RunKind::File(f) => {
                let file = &self.files[f as usize];
                if off >= file.size {
                    return 1;
                }
                // Batch the contiguous sectors of this file into one fill.
                let run_end = (u64::from(run.end() - 2) << self.spc_shift) + heap;
                let left_in_file = (file.size - off).div_ceil(SECTOR as u64);
                let k = (max as u64).min(run_end - s).min(left_in_file) as usize;
                let bytes = (file.size - off).min((k * SECTOR) as u64) as usize;
                buf[SECTOR..k * SECTOR].fill(0);
                if !fill(file.id, off, &mut buf[..bytes]) {
                    *ok = false;
                }
                return k;
            }
        }
        1
    }

    /// FAT sector `k`: entries 0/1 plus the chains of the bitmap, up-case
    /// table and root directory (§4.1); NoFatChain runs stay zero.
    fn fat_sector(&self, k: u64, sec: &mut [u8]) {
        const PER: u64 = (SECTOR / 4) as u64;
        for j in 0..PER {
            let i = k * PER + j;
            let v: u32 = match i {
                0 => 0xFFFF_FFF8,
                1 => 0xFFFF_FFFF,
                // The chained objects are allocated first, so they are
                // exactly runs[0..3]; a FAT read never scans file runs.
                _ => self.runs[..3]
                    .iter()
                    .find(|r| u64::from(r.start) <= i && i < u64::from(r.end()))
                    .map_or(0, |r| {
                        if i + 1 == u64::from(r.end()) {
                            0xFFFF_FFFF
                        } else {
                            (i + 1) as u32
                        }
                    }),
            };
            let o = j as usize * 4;
            sec[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
    }

    /// Bitmap bytes `[off, off + 512)`: bit n = cluster n + 2 (§7.1.5).
    fn bitmap_sector(&self, off: u64, sec: &mut [u8]) {
        if off >= self.bitmap_bytes {
            return;
        }
        let lo = 2 + off * 8;
        let hi = (lo + SECTOR as u64 * 8).min(2 + u64::from(self.cluster_count));
        let mut set = |a: u64, b: u64| {
            for c in a.max(lo)..b.min(hi) {
                let bit = c - lo;
                sec[(bit / 8) as usize] |= 1 << (bit % 8);
            }
        };
        let first = self.runs.partition_point(|r| u64::from(r.end()) <= lo);
        for r in &self.runs[first..] {
            if u64::from(r.start) >= hi {
                break;
            }
            set(u64::from(r.start), u64::from(r.end()));
        }
    }

    /// Directory bytes `[off, off + 512)` of `d`.
    fn dir_sector(&self, d: &Dir, off: u64, sec: &mut [u8]) {
        let lo = off / 32;
        let hi = lo + (SECTOR / 32) as u64;
        let mut put = |slot: u64, e: &[u8]| {
            // `e` is whole 32-byte slots starting at `slot`.
            for (j, chunk) in e.chunks(32).enumerate() {
                let s = slot + j as u64;
                if s >= lo && s < hi {
                    let o = ((s - lo) * 32) as usize;
                    sec[o..o + 32].copy_from_slice(chunk);
                }
            }
        };
        if d.fixed_slots == 3 && lo < 3 {
            let mut fixed = [0u8; 96];
            self.root_fixed(&mut fixed);
            put(0, &fixed);
        }
        let first = d
            .children
            .partition_point(|c| u64::from(c.slot + c.slots()) <= lo);
        let mut set = [0u8; 32 * MAX_SET_ENTRIES];
        for c in &d.children[first..] {
            if u64::from(c.slot) >= hi {
                break;
            }
            let n = self.entry_set(c, &mut set);
            put(u64::from(c.slot), &set[..n * 32]);
        }
    }

    /// Volume label, allocation bitmap and up-case table entries.
    fn root_fixed(&self, out: &mut [u8; 96]) {
        // §7.3 Volume Label.
        out[0] = 0x83;
        out[1] = LABEL.len() as u8;
        for (k, &ch) in LABEL.iter().enumerate() {
            out[2 + 2 * k] = ch;
        }
        // §7.1 Allocation Bitmap (first bitmap, BitmapFlags 0).
        let b = &mut out[32..64];
        b[0] = 0x81;
        b[20..24].copy_from_slice(&2u32.to_le_bytes());
        b[24..32].copy_from_slice(&self.bitmap_bytes.to_le_bytes());
        // §7.2 Up-case Table.
        let up = self
            .runs
            .iter()
            .find(|r| r.kind == RunKind::Upcase)
            .expect("up-case run");
        let u = &mut out[64..96];
        u[0] = 0x82;
        u[4..8].copy_from_slice(&UPCASE_CHECKSUM.to_le_bytes());
        u[20..24].copy_from_slice(&up.start.to_le_bytes());
        u[24..32].copy_from_slice(&(UPCASE_COMPRESSED.len() as u64 * 2).to_le_bytes());
    }

    /// The File / Stream Extension / File Name set of `c` (§7.4, §7.6,
    /// §7.7) into `out`; returns the entry count.
    fn entry_set(&self, c: &Child, out: &mut [u8; 32 * MAX_SET_ENTRIES]) -> usize {
        let n = c.slots() as usize;
        out[..n * 32].fill(0);
        let (attrs, mtime, first, valid, data) = match c.kind {
            ChildKind::Dir(d) => {
                let d = &self.dirs[d as usize];
                let len = u64::from(d.clusters) * u64::from(self.cluster_bytes());
                (ATTR_DIRECTORY, d.mtime, d.first, len, len)
            }
            ChildKind::File(f) => {
                let f = &self.files[f as usize];
                (ATTR_ARCHIVE, f.mtime, f.first, f.size, f.size)
            }
        };
        let (ts, ms10) = exfat_timestamp(mtime);
        let e = &mut out[..32];
        e[0] = 0x85;
        e[1] = (n - 1) as u8;
        e[4..6].copy_from_slice(&attrs.to_le_bytes());
        for o in [8, 12, 16] {
            e[o..o + 4].copy_from_slice(&ts.to_le_bytes());
        }
        e[20] = ms10;
        e[21] = ms10;
        // UtcOffset valid (bit 7), offset 0: timestamps are UTC.
        e[22] = 0x80;
        e[23] = 0x80;
        e[24] = 0x80;
        let s = &mut out[32..64];
        s[0] = 0xC0;
        s[1] = match c.kind {
            ChildKind::File(f) if self.files[f as usize].size == 0 => STREAM_FLAGS_EMPTY,
            _ => STREAM_FLAGS,
        };
        s[3] = c.name.len() as u8;
        s[4..6].copy_from_slice(&c.hash.to_le_bytes());
        s[8..16].copy_from_slice(&valid.to_le_bytes());
        s[20..24].copy_from_slice(&first.to_le_bytes());
        s[24..32].copy_from_slice(&data.to_le_bytes());
        for (k, chunk) in c.name.chunks(15).enumerate() {
            let f = &mut out[64 + 32 * k..96 + 32 * k];
            f[0] = 0xC1;
            for (j, &u) in chunk.iter().enumerate() {
                f[2 + 2 * j..4 + 2 * j].copy_from_slice(&u.to_le_bytes());
            }
        }
        let sum = set_checksum(&out[..n * 32]);
        out[2..4].copy_from_slice(&sum.to_le_bytes());
        n
    }

    /// Sectors 0..12 (§3.1–§3.4).
    fn boot_region(&self, serial: u32, percent: u8) -> Vec<u8> {
        let mut r = vec![0u8; BOOT_REGION_SECTORS as usize * SECTOR];
        let b = &mut r[..SECTOR];
        b[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
        b[3..11].copy_from_slice(b"EXFAT   ");
        // 11..64 MustBeZero; 64 PartitionOffset 0.
        b[72..80].copy_from_slice(&self.sectors.to_le_bytes());
        b[80..84].copy_from_slice(&FAT_OFFSET.to_le_bytes());
        b[84..88].copy_from_slice(&self.fat_length.to_le_bytes());
        b[88..92].copy_from_slice(&self.heap_offset.to_le_bytes());
        b[92..96].copy_from_slice(&self.cluster_count.to_le_bytes());
        b[96..100].copy_from_slice(&self.dirs[0].first.to_le_bytes());
        b[100..104].copy_from_slice(&serial.to_le_bytes());
        b[104..106].copy_from_slice(&0x0100u16.to_le_bytes());
        // 106 VolumeFlags 0: clean, first FAT active.
        b[108] = SECTOR_SHIFT;
        b[109] = self.spc_shift;
        b[110] = 1;
        b[111] = 0x80;
        b[112] = percent;
        // BootCode: `hlt`-filler as newfs_exfat writes it.
        b[120..510].fill(0xF4);
        b[510] = 0x55;
        b[511] = 0xAA;
        for s in 1..=8 {
            r[s * SECTOR + 510] = 0x55;
            r[s * SECTOR + 511] = 0xAA;
        }
        // Sectors 9 (OEM parameters) and 10 (reserved) stay zero.
        let mut sum: u32 = 0;
        for (i, &x) in r[..11 * SECTOR].iter().enumerate() {
            if i == 106 || i == 107 || i == 112 {
                continue;
            }
            sum = sum.rotate_right(1).wrapping_add(u32::from(x));
        }
        for w in r[11 * SECTOR..].chunks_mut(4) {
            w.copy_from_slice(&sum.to_le_bytes());
        }
        r
    }
}

/// Allocates `len` clusters at `cursor` for `kind`.
fn take(
    cursor: &mut u64,
    heap_end: u64,
    len: u64,
    kind: RunKind,
    runs: &mut Vec<Run>,
) -> Result<u32, ViewError> {
    if *cursor + len > heap_end {
        return Err(ViewError::VolumeTooSmall);
    }
    let start = *cursor as u32;
    runs.push(Run {
        start,
        len: len as u32,
        kind,
    });
    *cursor += len;
    Ok(start)
}

/// §6.3.3 SetChecksum over a whole entry set, skipping its own field.
fn set_checksum(set: &[u8]) -> u16 {
    let mut c: u16 = 0;
    for (i, &b) in set.iter().enumerate() {
        if i == 2 || i == 3 {
            continue;
        }
        c = c.rotate_right(1).wrapping_add(u16::from(b));
    }
    c
}

/// §7.6.4 NameHash over the up-cased name, low byte first.
fn name_hash(name: &[u16], upcase: &[(u16, u16)]) -> u16 {
    let mut h: u16 = 0;
    for &u in name {
        for b in to_upper(u, upcase).to_le_bytes() {
            h = h.rotate_right(1).wrapping_add(u16::from(b));
        }
    }
    h
}

/// The non-identity mappings of the up-case table, sorted by source.
fn upcase_pairs() -> Vec<(u16, u16)> {
    let mut out = Vec::new();
    let mut idx: u32 = 0;
    let mut it = UPCASE_COMPRESSED.iter();
    while let Some(&w) = it.next() {
        if w == 0xFFFF {
            // §7.2.5.1 compression: 0xFFFF, n = n identity mappings.
            idx += u32::from(*it.next().unwrap_or(&0));
            continue;
        }
        if u32::from(w) != idx {
            out.push((idx as u16, w));
        }
        idx += 1;
    }
    out
}

fn to_upper(u: u16, upcase: &[(u16, u16)]) -> u16 {
    match upcase.binary_search_by_key(&u, |&(s, _)| s) {
        Ok(k) => upcase[k].1,
        Err(_) => u,
    }
}

/// UTF-16 of `name` with the characters exFAT forbids (§7.7.3: controls
/// and `"*/:<>?\|`) replaced by `_`, at most 255 units, never `.`/`..`/empty.
fn sanitize(name: &str) -> Vec<u16> {
    let mut out: Vec<u16> = name
        .encode_utf16()
        .map(|u| {
            if u < 0x20
                || matches!(
                    u,
                    0x22 | 0x2A | 0x2F | 0x3A | 0x3C | 0x3E | 0x3F | 0x5C | 0x7C
                )
            {
                u16::from(b'_')
            } else {
                u
            }
        })
        .collect();
    truncate_units(&mut out, MAX_NAME_UNITS);
    if out.is_empty() || out.iter().all(|&u| u == u16::from(b'.')) {
        for u in &mut out {
            *u = u16::from(b'_');
        }
        if out.is_empty() {
            out.push(u16::from(b'_'));
        }
    }
    out
}

/// Truncates to `max` units without splitting a surrogate pair.
fn truncate_units(v: &mut Vec<u16>, max: usize) {
    if v.len() > max {
        let mut n = max;
        if n > 0 && (0xD800..0xDC00).contains(&v[n - 1]) {
            n -= 1;
        }
        v.truncate(n);
    }
}

/// `name`, or `base (k)ext` for the first k >= 2 not yet taken
/// case-insensitively; records the choice in `taken`.
fn unique_name(name: &[u16], taken: &mut BTreeSet<Vec<u16>>, upcase: &[(u16, u16)]) -> Vec<u16> {
    let key = |n: &[u16]| -> Vec<u16> { n.iter().map(|&u| to_upper(u, upcase)).collect() };
    if taken.insert(key(name)) {
        return name.to_vec();
    }
    let dot = name
        .iter()
        .rposition(|&u| u == u16::from(b'.'))
        .filter(|&p| p > 0)
        .unwrap_or(name.len());
    let (base, ext) = name.split_at(dot);
    let mut k: u32 = 2;
    loop {
        let suffix: Vec<u16> = alloc::format!(" ({k})").encode_utf16().collect();
        let mut b = base.to_vec();
        let room = MAX_NAME_UNITS.saturating_sub(suffix.len() + ext.len());
        truncate_units(&mut b, room);
        b.extend_from_slice(&suffix);
        b.extend_from_slice(ext);
        truncate_units(&mut b, MAX_NAME_UNITS);
        if taken.insert(key(&b)) {
            return b;
        }
        k += 1;
    }
}

/// Up-case table bytes `[off, off + 512)`.
fn upcase_sector(off: u64, sec: &mut [u8]) {
    let len = UPCASE_COMPRESSED.len() as u64 * 2;
    if off >= len {
        return;
    }
    for (j, b) in sec.iter_mut().enumerate() {
        let i = off + j as u64;
        if i >= len {
            break;
        }
        let w = UPCASE_COMPRESSED[(i / 2) as usize];
        *b = w.to_le_bytes()[(i % 2) as usize];
    }
}

/// §7.4.8 timestamp (UTC) and §7.4.9 10 ms increment for a Unix time,
/// clamped to 1980..=2107.
fn exfat_timestamp(unix: u64) -> (u32, u8) {
    let t = unix.clamp(EXFAT_EPOCH_UNIX, EXFAT_MAX_UNIX);
    let days = t / 86_400;
    let secs = t % 86_400;
    // Civil-from-days (H. Hinnant), days since 1970-01-01.
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    let ts = ((year - 1980) << 25) | (month << 21) | (day << 16) | (h << 11) | (m << 5) | (s / 2);
    (ts as u32, ((s % 2) * 100) as u8)
}

/// The exFAT specification's recommended up-case table (§7.2.5.1) in its
/// compressed form: `0xFFFF, n` = n identity mappings.  5836 bytes,
/// TableChecksum 0xE619D30D.
#[rustfmt::skip]
static UPCASE_COMPRESSED: [u16; 2918] = [
    0x0000, 0x0001, 0x0002, 0x0003, 0x0004, 0x0005, 0x0006, 0x0007, 0x0008, 0x0009, 0x000A, 0x000B,
    0x000C, 0x000D, 0x000E, 0x000F, 0x0010, 0x0011, 0x0012, 0x0013, 0x0014, 0x0015, 0x0016, 0x0017,
    0x0018, 0x0019, 0x001A, 0x001B, 0x001C, 0x001D, 0x001E, 0x001F, 0x0020, 0x0021, 0x0022, 0x0023,
    0x0024, 0x0025, 0x0026, 0x0027, 0x0028, 0x0029, 0x002A, 0x002B, 0x002C, 0x002D, 0x002E, 0x002F,
    0x0030, 0x0031, 0x0032, 0x0033, 0x0034, 0x0035, 0x0036, 0x0037, 0x0038, 0x0039, 0x003A, 0x003B,
    0x003C, 0x003D, 0x003E, 0x003F, 0x0040, 0x0041, 0x0042, 0x0043, 0x0044, 0x0045, 0x0046, 0x0047,
    0x0048, 0x0049, 0x004A, 0x004B, 0x004C, 0x004D, 0x004E, 0x004F, 0x0050, 0x0051, 0x0052, 0x0053,
    0x0054, 0x0055, 0x0056, 0x0057, 0x0058, 0x0059, 0x005A, 0x005B, 0x005C, 0x005D, 0x005E, 0x005F,
    0x0060, 0x0041, 0x0042, 0x0043, 0x0044, 0x0045, 0x0046, 0x0047, 0x0048, 0x0049, 0x004A, 0x004B,
    0x004C, 0x004D, 0x004E, 0x004F, 0x0050, 0x0051, 0x0052, 0x0053, 0x0054, 0x0055, 0x0056, 0x0057,
    0x0058, 0x0059, 0x005A, 0x007B, 0x007C, 0x007D, 0x007E, 0x007F, 0x0080, 0x0081, 0x0082, 0x0083,
    0x0084, 0x0085, 0x0086, 0x0087, 0x0088, 0x0089, 0x008A, 0x008B, 0x008C, 0x008D, 0x008E, 0x008F,
    0x0090, 0x0091, 0x0092, 0x0093, 0x0094, 0x0095, 0x0096, 0x0097, 0x0098, 0x0099, 0x009A, 0x009B,
    0x009C, 0x009D, 0x009E, 0x009F, 0x00A0, 0x00A1, 0x00A2, 0x00A3, 0x00A4, 0x00A5, 0x00A6, 0x00A7,
    0x00A8, 0x00A9, 0x00AA, 0x00AB, 0x00AC, 0x00AD, 0x00AE, 0x00AF, 0x00B0, 0x00B1, 0x00B2, 0x00B3,
    0x00B4, 0x00B5, 0x00B6, 0x00B7, 0x00B8, 0x00B9, 0x00BA, 0x00BB, 0x00BC, 0x00BD, 0x00BE, 0x00BF,
    0x00C0, 0x00C1, 0x00C2, 0x00C3, 0x00C4, 0x00C5, 0x00C6, 0x00C7, 0x00C8, 0x00C9, 0x00CA, 0x00CB,
    0x00CC, 0x00CD, 0x00CE, 0x00CF, 0x00D0, 0x00D1, 0x00D2, 0x00D3, 0x00D4, 0x00D5, 0x00D6, 0x00D7,
    0x00D8, 0x00D9, 0x00DA, 0x00DB, 0x00DC, 0x00DD, 0x00DE, 0x00DF, 0x00C0, 0x00C1, 0x00C2, 0x00C3,
    0x00C4, 0x00C5, 0x00C6, 0x00C7, 0x00C8, 0x00C9, 0x00CA, 0x00CB, 0x00CC, 0x00CD, 0x00CE, 0x00CF,
    0x00D0, 0x00D1, 0x00D2, 0x00D3, 0x00D4, 0x00D5, 0x00D6, 0x00F7, 0x00D8, 0x00D9, 0x00DA, 0x00DB,
    0x00DC, 0x00DD, 0x00DE, 0x0178, 0x0100, 0x0100, 0x0102, 0x0102, 0x0104, 0x0104, 0x0106, 0x0106,
    0x0108, 0x0108, 0x010A, 0x010A, 0x010C, 0x010C, 0x010E, 0x010E, 0x0110, 0x0110, 0x0112, 0x0112,
    0x0114, 0x0114, 0x0116, 0x0116, 0x0118, 0x0118, 0x011A, 0x011A, 0x011C, 0x011C, 0x011E, 0x011E,
    0x0120, 0x0120, 0x0122, 0x0122, 0x0124, 0x0124, 0x0126, 0x0126, 0x0128, 0x0128, 0x012A, 0x012A,
    0x012C, 0x012C, 0x012E, 0x012E, 0x0130, 0x0131, 0x0132, 0x0132, 0x0134, 0x0134, 0x0136, 0x0136,
    0x0138, 0x0139, 0x0139, 0x013B, 0x013B, 0x013D, 0x013D, 0x013F, 0x013F, 0x0141, 0x0141, 0x0143,
    0x0143, 0x0145, 0x0145, 0x0147, 0x0147, 0x0149, 0x014A, 0x014A, 0x014C, 0x014C, 0x014E, 0x014E,
    0x0150, 0x0150, 0x0152, 0x0152, 0x0154, 0x0154, 0x0156, 0x0156, 0x0158, 0x0158, 0x015A, 0x015A,
    0x015C, 0x015C, 0x015E, 0x015E, 0x0160, 0x0160, 0x0162, 0x0162, 0x0164, 0x0164, 0x0166, 0x0166,
    0x0168, 0x0168, 0x016A, 0x016A, 0x016C, 0x016C, 0x016E, 0x016E, 0x0170, 0x0170, 0x0172, 0x0172,
    0x0174, 0x0174, 0x0176, 0x0176, 0x0178, 0x0179, 0x0179, 0x017B, 0x017B, 0x017D, 0x017D, 0x017F,
    0x0243, 0x0181, 0x0182, 0x0182, 0x0184, 0x0184, 0x0186, 0x0187, 0x0187, 0x0189, 0x018A, 0x018B,
    0x018B, 0x018D, 0x018E, 0x018F, 0x0190, 0x0191, 0x0191, 0x0193, 0x0194, 0x01F6, 0x0196, 0x0197,
    0x0198, 0x0198, 0x023D, 0x019B, 0x019C, 0x019D, 0x0220, 0x019F, 0x01A0, 0x01A0, 0x01A2, 0x01A2,
    0x01A4, 0x01A4, 0x01A6, 0x01A7, 0x01A7, 0x01A9, 0x01AA, 0x01AB, 0x01AC, 0x01AC, 0x01AE, 0x01AF,
    0x01AF, 0x01B1, 0x01B2, 0x01B3, 0x01B3, 0x01B5, 0x01B5, 0x01B7, 0x01B8, 0x01B8, 0x01BA, 0x01BB,
    0x01BC, 0x01BC, 0x01BE, 0x01F7, 0x01C0, 0x01C1, 0x01C2, 0x01C3, 0x01C4, 0x01C5, 0x01C4, 0x01C7,
    0x01C8, 0x01C7, 0x01CA, 0x01CB, 0x01CA, 0x01CD, 0x01CD, 0x01CF, 0x01CF, 0x01D1, 0x01D1, 0x01D3,
    0x01D3, 0x01D5, 0x01D5, 0x01D7, 0x01D7, 0x01D9, 0x01D9, 0x01DB, 0x01DB, 0x018E, 0x01DE, 0x01DE,
    0x01E0, 0x01E0, 0x01E2, 0x01E2, 0x01E4, 0x01E4, 0x01E6, 0x01E6, 0x01E8, 0x01E8, 0x01EA, 0x01EA,
    0x01EC, 0x01EC, 0x01EE, 0x01EE, 0x01F0, 0x01F1, 0x01F2, 0x01F1, 0x01F4, 0x01F4, 0x01F6, 0x01F7,
    0x01F8, 0x01F8, 0x01FA, 0x01FA, 0x01FC, 0x01FC, 0x01FE, 0x01FE, 0x0200, 0x0200, 0x0202, 0x0202,
    0x0204, 0x0204, 0x0206, 0x0206, 0x0208, 0x0208, 0x020A, 0x020A, 0x020C, 0x020C, 0x020E, 0x020E,
    0x0210, 0x0210, 0x0212, 0x0212, 0x0214, 0x0214, 0x0216, 0x0216, 0x0218, 0x0218, 0x021A, 0x021A,
    0x021C, 0x021C, 0x021E, 0x021E, 0x0220, 0x0221, 0x0222, 0x0222, 0x0224, 0x0224, 0x0226, 0x0226,
    0x0228, 0x0228, 0x022A, 0x022A, 0x022C, 0x022C, 0x022E, 0x022E, 0x0230, 0x0230, 0x0232, 0x0232,
    0x0234, 0x0235, 0x0236, 0x0237, 0x0238, 0x0239, 0x2C65, 0x023B, 0x023B, 0x023D, 0x2C66, 0x023F,
    0x0240, 0x0241, 0x0241, 0x0243, 0x0244, 0x0245, 0x0246, 0x0246, 0x0248, 0x0248, 0x024A, 0x024A,
    0x024C, 0x024C, 0x024E, 0x024E, 0x0250, 0x0251, 0x0252, 0x0181, 0x0186, 0x0255, 0x0189, 0x018A,
    0x0258, 0x018F, 0x025A, 0x0190, 0x025C, 0x025D, 0x025E, 0x025F, 0x0193, 0x0261, 0x0262, 0x0194,
    0x0264, 0x0265, 0x0266, 0x0267, 0x0197, 0x0196, 0x026A, 0x2C62, 0x026C, 0x026D, 0x026E, 0x019C,
    0x0270, 0x0271, 0x019D, 0x0273, 0x0274, 0x019F, 0x0276, 0x0277, 0x0278, 0x0279, 0x027A, 0x027B,
    0x027C, 0x2C64, 0x027E, 0x027F, 0x01A6, 0x0281, 0x0282, 0x01A9, 0x0284, 0x0285, 0x0286, 0x0287,
    0x01AE, 0x0244, 0x01B1, 0x01B2, 0x0245, 0x028D, 0x028E, 0x028F, 0x0290, 0x0291, 0x01B7, 0x0293,
    0x0294, 0x0295, 0x0296, 0x0297, 0x0298, 0x0299, 0x029A, 0x029B, 0x029C, 0x029D, 0x029E, 0x029F,
    0x02A0, 0x02A1, 0x02A2, 0x02A3, 0x02A4, 0x02A5, 0x02A6, 0x02A7, 0x02A8, 0x02A9, 0x02AA, 0x02AB,
    0x02AC, 0x02AD, 0x02AE, 0x02AF, 0x02B0, 0x02B1, 0x02B2, 0x02B3, 0x02B4, 0x02B5, 0x02B6, 0x02B7,
    0x02B8, 0x02B9, 0x02BA, 0x02BB, 0x02BC, 0x02BD, 0x02BE, 0x02BF, 0x02C0, 0x02C1, 0x02C2, 0x02C3,
    0x02C4, 0x02C5, 0x02C6, 0x02C7, 0x02C8, 0x02C9, 0x02CA, 0x02CB, 0x02CC, 0x02CD, 0x02CE, 0x02CF,
    0x02D0, 0x02D1, 0x02D2, 0x02D3, 0x02D4, 0x02D5, 0x02D6, 0x02D7, 0x02D8, 0x02D9, 0x02DA, 0x02DB,
    0x02DC, 0x02DD, 0x02DE, 0x02DF, 0x02E0, 0x02E1, 0x02E2, 0x02E3, 0x02E4, 0x02E5, 0x02E6, 0x02E7,
    0x02E8, 0x02E9, 0x02EA, 0x02EB, 0x02EC, 0x02ED, 0x02EE, 0x02EF, 0x02F0, 0x02F1, 0x02F2, 0x02F3,
    0x02F4, 0x02F5, 0x02F6, 0x02F7, 0x02F8, 0x02F9, 0x02FA, 0x02FB, 0x02FC, 0x02FD, 0x02FE, 0x02FF,
    0x0300, 0x0301, 0x0302, 0x0303, 0x0304, 0x0305, 0x0306, 0x0307, 0x0308, 0x0309, 0x030A, 0x030B,
    0x030C, 0x030D, 0x030E, 0x030F, 0x0310, 0x0311, 0x0312, 0x0313, 0x0314, 0x0315, 0x0316, 0x0317,
    0x0318, 0x0319, 0x031A, 0x031B, 0x031C, 0x031D, 0x031E, 0x031F, 0x0320, 0x0321, 0x0322, 0x0323,
    0x0324, 0x0325, 0x0326, 0x0327, 0x0328, 0x0329, 0x032A, 0x032B, 0x032C, 0x032D, 0x032E, 0x032F,
    0x0330, 0x0331, 0x0332, 0x0333, 0x0334, 0x0335, 0x0336, 0x0337, 0x0338, 0x0339, 0x033A, 0x033B,
    0x033C, 0x033D, 0x033E, 0x033F, 0x0340, 0x0341, 0x0342, 0x0343, 0x0344, 0x0345, 0x0346, 0x0347,
    0x0348, 0x0349, 0x034A, 0x034B, 0x034C, 0x034D, 0x034E, 0x034F, 0x0350, 0x0351, 0x0352, 0x0353,
    0x0354, 0x0355, 0x0356, 0x0357, 0x0358, 0x0359, 0x035A, 0x035B, 0x035C, 0x035D, 0x035E, 0x035F,
    0x0360, 0x0361, 0x0362, 0x0363, 0x0364, 0x0365, 0x0366, 0x0367, 0x0368, 0x0369, 0x036A, 0x036B,
    0x036C, 0x036D, 0x036E, 0x036F, 0x0370, 0x0371, 0x0372, 0x0373, 0x0374, 0x0375, 0x0376, 0x0377,
    0x0378, 0x0379, 0x037A, 0x03FD, 0x03FE, 0x03FF, 0x037E, 0x037F, 0x0380, 0x0381, 0x0382, 0x0383,
    0x0384, 0x0385, 0x0386, 0x0387, 0x0388, 0x0389, 0x038A, 0x038B, 0x038C, 0x038D, 0x038E, 0x038F,
    0x0390, 0x0391, 0x0392, 0x0393, 0x0394, 0x0395, 0x0396, 0x0397, 0x0398, 0x0399, 0x039A, 0x039B,
    0x039C, 0x039D, 0x039E, 0x039F, 0x03A0, 0x03A1, 0x03A2, 0x03A3, 0x03A4, 0x03A5, 0x03A6, 0x03A7,
    0x03A8, 0x03A9, 0x03AA, 0x03AB, 0x0386, 0x0388, 0x0389, 0x038A, 0x03B0, 0x0391, 0x0392, 0x0393,
    0x0394, 0x0395, 0x0396, 0x0397, 0x0398, 0x0399, 0x039A, 0x039B, 0x039C, 0x039D, 0x039E, 0x039F,
    0x03A0, 0x03A1, 0x03A3, 0x03A3, 0x03A4, 0x03A5, 0x03A6, 0x03A7, 0x03A8, 0x03A9, 0x03AA, 0x03AB,
    0x038C, 0x038E, 0x038F, 0x03CF, 0x03D0, 0x03D1, 0x03D2, 0x03D3, 0x03D4, 0x03D5, 0x03D6, 0x03D7,
    0x03D8, 0x03D8, 0x03DA, 0x03DA, 0x03DC, 0x03DC, 0x03DE, 0x03DE, 0x03E0, 0x03E0, 0x03E2, 0x03E2,
    0x03E4, 0x03E4, 0x03E6, 0x03E6, 0x03E8, 0x03E8, 0x03EA, 0x03EA, 0x03EC, 0x03EC, 0x03EE, 0x03EE,
    0x03F0, 0x03F1, 0x03F9, 0x03F3, 0x03F4, 0x03F5, 0x03F6, 0x03F7, 0x03F7, 0x03F9, 0x03FA, 0x03FA,
    0x03FC, 0x03FD, 0x03FE, 0x03FF, 0x0400, 0x0401, 0x0402, 0x0403, 0x0404, 0x0405, 0x0406, 0x0407,
    0x0408, 0x0409, 0x040A, 0x040B, 0x040C, 0x040D, 0x040E, 0x040F, 0x0410, 0x0411, 0x0412, 0x0413,
    0x0414, 0x0415, 0x0416, 0x0417, 0x0418, 0x0419, 0x041A, 0x041B, 0x041C, 0x041D, 0x041E, 0x041F,
    0x0420, 0x0421, 0x0422, 0x0423, 0x0424, 0x0425, 0x0426, 0x0427, 0x0428, 0x0429, 0x042A, 0x042B,
    0x042C, 0x042D, 0x042E, 0x042F, 0x0410, 0x0411, 0x0412, 0x0413, 0x0414, 0x0415, 0x0416, 0x0417,
    0x0418, 0x0419, 0x041A, 0x041B, 0x041C, 0x041D, 0x041E, 0x041F, 0x0420, 0x0421, 0x0422, 0x0423,
    0x0424, 0x0425, 0x0426, 0x0427, 0x0428, 0x0429, 0x042A, 0x042B, 0x042C, 0x042D, 0x042E, 0x042F,
    0x0400, 0x0401, 0x0402, 0x0403, 0x0404, 0x0405, 0x0406, 0x0407, 0x0408, 0x0409, 0x040A, 0x040B,
    0x040C, 0x040D, 0x040E, 0x040F, 0x0460, 0x0460, 0x0462, 0x0462, 0x0464, 0x0464, 0x0466, 0x0466,
    0x0468, 0x0468, 0x046A, 0x046A, 0x046C, 0x046C, 0x046E, 0x046E, 0x0470, 0x0470, 0x0472, 0x0472,
    0x0474, 0x0474, 0x0476, 0x0476, 0x0478, 0x0478, 0x047A, 0x047A, 0x047C, 0x047C, 0x047E, 0x047E,
    0x0480, 0x0480, 0x0482, 0x0483, 0x0484, 0x0485, 0x0486, 0x0487, 0x0488, 0x0489, 0x048A, 0x048A,
    0x048C, 0x048C, 0x048E, 0x048E, 0x0490, 0x0490, 0x0492, 0x0492, 0x0494, 0x0494, 0x0496, 0x0496,
    0x0498, 0x0498, 0x049A, 0x049A, 0x049C, 0x049C, 0x049E, 0x049E, 0x04A0, 0x04A0, 0x04A2, 0x04A2,
    0x04A4, 0x04A4, 0x04A6, 0x04A6, 0x04A8, 0x04A8, 0x04AA, 0x04AA, 0x04AC, 0x04AC, 0x04AE, 0x04AE,
    0x04B0, 0x04B0, 0x04B2, 0x04B2, 0x04B4, 0x04B4, 0x04B6, 0x04B6, 0x04B8, 0x04B8, 0x04BA, 0x04BA,
    0x04BC, 0x04BC, 0x04BE, 0x04BE, 0x04C0, 0x04C1, 0x04C1, 0x04C3, 0x04C3, 0x04C5, 0x04C5, 0x04C7,
    0x04C7, 0x04C9, 0x04C9, 0x04CB, 0x04CB, 0x04CD, 0x04CD, 0x04C0, 0x04D0, 0x04D0, 0x04D2, 0x04D2,
    0x04D4, 0x04D4, 0x04D6, 0x04D6, 0x04D8, 0x04D8, 0x04DA, 0x04DA, 0x04DC, 0x04DC, 0x04DE, 0x04DE,
    0x04E0, 0x04E0, 0x04E2, 0x04E2, 0x04E4, 0x04E4, 0x04E6, 0x04E6, 0x04E8, 0x04E8, 0x04EA, 0x04EA,
    0x04EC, 0x04EC, 0x04EE, 0x04EE, 0x04F0, 0x04F0, 0x04F2, 0x04F2, 0x04F4, 0x04F4, 0x04F6, 0x04F6,
    0x04F8, 0x04F8, 0x04FA, 0x04FA, 0x04FC, 0x04FC, 0x04FE, 0x04FE, 0x0500, 0x0500, 0x0502, 0x0502,
    0x0504, 0x0504, 0x0506, 0x0506, 0x0508, 0x0508, 0x050A, 0x050A, 0x050C, 0x050C, 0x050E, 0x050E,
    0x0510, 0x0510, 0x0512, 0x0512, 0x0514, 0x0515, 0x0516, 0x0517, 0x0518, 0x0519, 0x051A, 0x051B,
    0x051C, 0x051D, 0x051E, 0x051F, 0x0520, 0x0521, 0x0522, 0x0523, 0x0524, 0x0525, 0x0526, 0x0527,
    0x0528, 0x0529, 0x052A, 0x052B, 0x052C, 0x052D, 0x052E, 0x052F, 0x0530, 0x0531, 0x0532, 0x0533,
    0x0534, 0x0535, 0x0536, 0x0537, 0x0538, 0x0539, 0x053A, 0x053B, 0x053C, 0x053D, 0x053E, 0x053F,
    0x0540, 0x0541, 0x0542, 0x0543, 0x0544, 0x0545, 0x0546, 0x0547, 0x0548, 0x0549, 0x054A, 0x054B,
    0x054C, 0x054D, 0x054E, 0x054F, 0x0550, 0x0551, 0x0552, 0x0553, 0x0554, 0x0555, 0x0556, 0x0557,
    0x0558, 0x0559, 0x055A, 0x055B, 0x055C, 0x055D, 0x055E, 0x055F, 0x0560, 0x0531, 0x0532, 0x0533,
    0x0534, 0x0535, 0x0536, 0x0537, 0x0538, 0x0539, 0x053A, 0x053B, 0x053C, 0x053D, 0x053E, 0x053F,
    0x0540, 0x0541, 0x0542, 0x0543, 0x0544, 0x0545, 0x0546, 0x0547, 0x0548, 0x0549, 0x054A, 0x054B,
    0x054C, 0x054D, 0x054E, 0x054F, 0x0550, 0x0551, 0x0552, 0x0553, 0x0554, 0x0555, 0x0556, 0xFFFF,
    0x17F6, 0x2C63, 0x1D7E, 0x1D7F, 0x1D80, 0x1D81, 0x1D82, 0x1D83, 0x1D84, 0x1D85, 0x1D86, 0x1D87,
    0x1D88, 0x1D89, 0x1D8A, 0x1D8B, 0x1D8C, 0x1D8D, 0x1D8E, 0x1D8F, 0x1D90, 0x1D91, 0x1D92, 0x1D93,
    0x1D94, 0x1D95, 0x1D96, 0x1D97, 0x1D98, 0x1D99, 0x1D9A, 0x1D9B, 0x1D9C, 0x1D9D, 0x1D9E, 0x1D9F,
    0x1DA0, 0x1DA1, 0x1DA2, 0x1DA3, 0x1DA4, 0x1DA5, 0x1DA6, 0x1DA7, 0x1DA8, 0x1DA9, 0x1DAA, 0x1DAB,
    0x1DAC, 0x1DAD, 0x1DAE, 0x1DAF, 0x1DB0, 0x1DB1, 0x1DB2, 0x1DB3, 0x1DB4, 0x1DB5, 0x1DB6, 0x1DB7,
    0x1DB8, 0x1DB9, 0x1DBA, 0x1DBB, 0x1DBC, 0x1DBD, 0x1DBE, 0x1DBF, 0x1DC0, 0x1DC1, 0x1DC2, 0x1DC3,
    0x1DC4, 0x1DC5, 0x1DC6, 0x1DC7, 0x1DC8, 0x1DC9, 0x1DCA, 0x1DCB, 0x1DCC, 0x1DCD, 0x1DCE, 0x1DCF,
    0x1DD0, 0x1DD1, 0x1DD2, 0x1DD3, 0x1DD4, 0x1DD5, 0x1DD6, 0x1DD7, 0x1DD8, 0x1DD9, 0x1DDA, 0x1DDB,
    0x1DDC, 0x1DDD, 0x1DDE, 0x1DDF, 0x1DE0, 0x1DE1, 0x1DE2, 0x1DE3, 0x1DE4, 0x1DE5, 0x1DE6, 0x1DE7,
    0x1DE8, 0x1DE9, 0x1DEA, 0x1DEB, 0x1DEC, 0x1DED, 0x1DEE, 0x1DEF, 0x1DF0, 0x1DF1, 0x1DF2, 0x1DF3,
    0x1DF4, 0x1DF5, 0x1DF6, 0x1DF7, 0x1DF8, 0x1DF9, 0x1DFA, 0x1DFB, 0x1DFC, 0x1DFD, 0x1DFE, 0x1DFF,
    0x1E00, 0x1E00, 0x1E02, 0x1E02, 0x1E04, 0x1E04, 0x1E06, 0x1E06, 0x1E08, 0x1E08, 0x1E0A, 0x1E0A,
    0x1E0C, 0x1E0C, 0x1E0E, 0x1E0E, 0x1E10, 0x1E10, 0x1E12, 0x1E12, 0x1E14, 0x1E14, 0x1E16, 0x1E16,
    0x1E18, 0x1E18, 0x1E1A, 0x1E1A, 0x1E1C, 0x1E1C, 0x1E1E, 0x1E1E, 0x1E20, 0x1E20, 0x1E22, 0x1E22,
    0x1E24, 0x1E24, 0x1E26, 0x1E26, 0x1E28, 0x1E28, 0x1E2A, 0x1E2A, 0x1E2C, 0x1E2C, 0x1E2E, 0x1E2E,
    0x1E30, 0x1E30, 0x1E32, 0x1E32, 0x1E34, 0x1E34, 0x1E36, 0x1E36, 0x1E38, 0x1E38, 0x1E3A, 0x1E3A,
    0x1E3C, 0x1E3C, 0x1E3E, 0x1E3E, 0x1E40, 0x1E40, 0x1E42, 0x1E42, 0x1E44, 0x1E44, 0x1E46, 0x1E46,
    0x1E48, 0x1E48, 0x1E4A, 0x1E4A, 0x1E4C, 0x1E4C, 0x1E4E, 0x1E4E, 0x1E50, 0x1E50, 0x1E52, 0x1E52,
    0x1E54, 0x1E54, 0x1E56, 0x1E56, 0x1E58, 0x1E58, 0x1E5A, 0x1E5A, 0x1E5C, 0x1E5C, 0x1E5E, 0x1E5E,
    0x1E60, 0x1E60, 0x1E62, 0x1E62, 0x1E64, 0x1E64, 0x1E66, 0x1E66, 0x1E68, 0x1E68, 0x1E6A, 0x1E6A,
    0x1E6C, 0x1E6C, 0x1E6E, 0x1E6E, 0x1E70, 0x1E70, 0x1E72, 0x1E72, 0x1E74, 0x1E74, 0x1E76, 0x1E76,
    0x1E78, 0x1E78, 0x1E7A, 0x1E7A, 0x1E7C, 0x1E7C, 0x1E7E, 0x1E7E, 0x1E80, 0x1E80, 0x1E82, 0x1E82,
    0x1E84, 0x1E84, 0x1E86, 0x1E86, 0x1E88, 0x1E88, 0x1E8A, 0x1E8A, 0x1E8C, 0x1E8C, 0x1E8E, 0x1E8E,
    0x1E90, 0x1E90, 0x1E92, 0x1E92, 0x1E94, 0x1E94, 0x1E96, 0x1E97, 0x1E98, 0x1E99, 0x1E9A, 0x1E9B,
    0x1E9C, 0x1E9D, 0x1E9E, 0x1E9F, 0x1EA0, 0x1EA0, 0x1EA2, 0x1EA2, 0x1EA4, 0x1EA4, 0x1EA6, 0x1EA6,
    0x1EA8, 0x1EA8, 0x1EAA, 0x1EAA, 0x1EAC, 0x1EAC, 0x1EAE, 0x1EAE, 0x1EB0, 0x1EB0, 0x1EB2, 0x1EB2,
    0x1EB4, 0x1EB4, 0x1EB6, 0x1EB6, 0x1EB8, 0x1EB8, 0x1EBA, 0x1EBA, 0x1EBC, 0x1EBC, 0x1EBE, 0x1EBE,
    0x1EC0, 0x1EC0, 0x1EC2, 0x1EC2, 0x1EC4, 0x1EC4, 0x1EC6, 0x1EC6, 0x1EC8, 0x1EC8, 0x1ECA, 0x1ECA,
    0x1ECC, 0x1ECC, 0x1ECE, 0x1ECE, 0x1ED0, 0x1ED0, 0x1ED2, 0x1ED2, 0x1ED4, 0x1ED4, 0x1ED6, 0x1ED6,
    0x1ED8, 0x1ED8, 0x1EDA, 0x1EDA, 0x1EDC, 0x1EDC, 0x1EDE, 0x1EDE, 0x1EE0, 0x1EE0, 0x1EE2, 0x1EE2,
    0x1EE4, 0x1EE4, 0x1EE6, 0x1EE6, 0x1EE8, 0x1EE8, 0x1EEA, 0x1EEA, 0x1EEC, 0x1EEC, 0x1EEE, 0x1EEE,
    0x1EF0, 0x1EF0, 0x1EF2, 0x1EF2, 0x1EF4, 0x1EF4, 0x1EF6, 0x1EF6, 0x1EF8, 0x1EF8, 0x1EFA, 0x1EFB,
    0x1EFC, 0x1EFD, 0x1EFE, 0x1EFF, 0x1F08, 0x1F09, 0x1F0A, 0x1F0B, 0x1F0C, 0x1F0D, 0x1F0E, 0x1F0F,
    0x1F08, 0x1F09, 0x1F0A, 0x1F0B, 0x1F0C, 0x1F0D, 0x1F0E, 0x1F0F, 0x1F18, 0x1F19, 0x1F1A, 0x1F1B,
    0x1F1C, 0x1F1D, 0x1F16, 0x1F17, 0x1F18, 0x1F19, 0x1F1A, 0x1F1B, 0x1F1C, 0x1F1D, 0x1F1E, 0x1F1F,
    0x1F28, 0x1F29, 0x1F2A, 0x1F2B, 0x1F2C, 0x1F2D, 0x1F2E, 0x1F2F, 0x1F28, 0x1F29, 0x1F2A, 0x1F2B,
    0x1F2C, 0x1F2D, 0x1F2E, 0x1F2F, 0x1F38, 0x1F39, 0x1F3A, 0x1F3B, 0x1F3C, 0x1F3D, 0x1F3E, 0x1F3F,
    0x1F38, 0x1F39, 0x1F3A, 0x1F3B, 0x1F3C, 0x1F3D, 0x1F3E, 0x1F3F, 0x1F48, 0x1F49, 0x1F4A, 0x1F4B,
    0x1F4C, 0x1F4D, 0x1F46, 0x1F47, 0x1F48, 0x1F49, 0x1F4A, 0x1F4B, 0x1F4C, 0x1F4D, 0x1F4E, 0x1F4F,
    0x1F50, 0x1F59, 0x1F52, 0x1F5B, 0x1F54, 0x1F5D, 0x1F56, 0x1F5F, 0x1F58, 0x1F59, 0x1F5A, 0x1F5B,
    0x1F5C, 0x1F5D, 0x1F5E, 0x1F5F, 0x1F68, 0x1F69, 0x1F6A, 0x1F6B, 0x1F6C, 0x1F6D, 0x1F6E, 0x1F6F,
    0x1F68, 0x1F69, 0x1F6A, 0x1F6B, 0x1F6C, 0x1F6D, 0x1F6E, 0x1F6F, 0x1FBA, 0x1FBB, 0x1FC8, 0x1FC9,
    0x1FCA, 0x1FCB, 0x1FDA, 0x1FDB, 0x1FF8, 0x1FF9, 0x1FEA, 0x1FEB, 0x1FFA, 0x1FFB, 0x1F7E, 0x1F7F,
    0x1F88, 0x1F89, 0x1F8A, 0x1F8B, 0x1F8C, 0x1F8D, 0x1F8E, 0x1F8F, 0x1F88, 0x1F89, 0x1F8A, 0x1F8B,
    0x1F8C, 0x1F8D, 0x1F8E, 0x1F8F, 0x1F98, 0x1F99, 0x1F9A, 0x1F9B, 0x1F9C, 0x1F9D, 0x1F9E, 0x1F9F,
    0x1F98, 0x1F99, 0x1F9A, 0x1F9B, 0x1F9C, 0x1F9D, 0x1F9E, 0x1F9F, 0x1FA8, 0x1FA9, 0x1FAA, 0x1FAB,
    0x1FAC, 0x1FAD, 0x1FAE, 0x1FAF, 0x1FA8, 0x1FA9, 0x1FAA, 0x1FAB, 0x1FAC, 0x1FAD, 0x1FAE, 0x1FAF,
    0x1FB8, 0x1FB9, 0x1FB2, 0x1FBC, 0x1FB4, 0x1FB5, 0x1FB6, 0x1FB7, 0x1FB8, 0x1FB9, 0x1FBA, 0x1FBB,
    0x1FBC, 0x1FBD, 0x1FBE, 0x1FBF, 0x1FC0, 0x1FC1, 0x1FC2, 0x1FC3, 0x1FC4, 0x1FC5, 0x1FC6, 0x1FC7,
    0x1FC8, 0x1FC9, 0x1FCA, 0x1FCB, 0x1FC3, 0x1FCD, 0x1FCE, 0x1FCF, 0x1FD8, 0x1FD9, 0x1FD2, 0x1FD3,
    0x1FD4, 0x1FD5, 0x1FD6, 0x1FD7, 0x1FD8, 0x1FD9, 0x1FDA, 0x1FDB, 0x1FDC, 0x1FDD, 0x1FDE, 0x1FDF,
    0x1FE8, 0x1FE9, 0x1FE2, 0x1FE3, 0x1FE4, 0x1FEC, 0x1FE6, 0x1FE7, 0x1FE8, 0x1FE9, 0x1FEA, 0x1FEB,
    0x1FEC, 0x1FED, 0x1FEE, 0x1FEF, 0x1FF0, 0x1FF1, 0x1FF2, 0x1FF3, 0x1FF4, 0x1FF5, 0x1FF6, 0x1FF7,
    0x1FF8, 0x1FF9, 0x1FFA, 0x1FFB, 0x1FF3, 0x1FFD, 0x1FFE, 0x1FFF, 0x2000, 0x2001, 0x2002, 0x2003,
    0x2004, 0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200A, 0x200B, 0x200C, 0x200D, 0x200E, 0x200F,
    0x2010, 0x2011, 0x2012, 0x2013, 0x2014, 0x2015, 0x2016, 0x2017, 0x2018, 0x2019, 0x201A, 0x201B,
    0x201C, 0x201D, 0x201E, 0x201F, 0x2020, 0x2021, 0x2022, 0x2023, 0x2024, 0x2025, 0x2026, 0x2027,
    0x2028, 0x2029, 0x202A, 0x202B, 0x202C, 0x202D, 0x202E, 0x202F, 0x2030, 0x2031, 0x2032, 0x2033,
    0x2034, 0x2035, 0x2036, 0x2037, 0x2038, 0x2039, 0x203A, 0x203B, 0x203C, 0x203D, 0x203E, 0x203F,
    0x2040, 0x2041, 0x2042, 0x2043, 0x2044, 0x2045, 0x2046, 0x2047, 0x2048, 0x2049, 0x204A, 0x204B,
    0x204C, 0x204D, 0x204E, 0x204F, 0x2050, 0x2051, 0x2052, 0x2053, 0x2054, 0x2055, 0x2056, 0x2057,
    0x2058, 0x2059, 0x205A, 0x205B, 0x205C, 0x205D, 0x205E, 0x205F, 0x2060, 0x2061, 0x2062, 0x2063,
    0x2064, 0x2065, 0x2066, 0x2067, 0x2068, 0x2069, 0x206A, 0x206B, 0x206C, 0x206D, 0x206E, 0x206F,
    0x2070, 0x2071, 0x2072, 0x2073, 0x2074, 0x2075, 0x2076, 0x2077, 0x2078, 0x2079, 0x207A, 0x207B,
    0x207C, 0x207D, 0x207E, 0x207F, 0x2080, 0x2081, 0x2082, 0x2083, 0x2084, 0x2085, 0x2086, 0x2087,
    0x2088, 0x2089, 0x208A, 0x208B, 0x208C, 0x208D, 0x208E, 0x208F, 0x2090, 0x2091, 0x2092, 0x2093,
    0x2094, 0x2095, 0x2096, 0x2097, 0x2098, 0x2099, 0x209A, 0x209B, 0x209C, 0x209D, 0x209E, 0x209F,
    0x20A0, 0x20A1, 0x20A2, 0x20A3, 0x20A4, 0x20A5, 0x20A6, 0x20A7, 0x20A8, 0x20A9, 0x20AA, 0x20AB,
    0x20AC, 0x20AD, 0x20AE, 0x20AF, 0x20B0, 0x20B1, 0x20B2, 0x20B3, 0x20B4, 0x20B5, 0x20B6, 0x20B7,
    0x20B8, 0x20B9, 0x20BA, 0x20BB, 0x20BC, 0x20BD, 0x20BE, 0x20BF, 0x20C0, 0x20C1, 0x20C2, 0x20C3,
    0x20C4, 0x20C5, 0x20C6, 0x20C7, 0x20C8, 0x20C9, 0x20CA, 0x20CB, 0x20CC, 0x20CD, 0x20CE, 0x20CF,
    0x20D0, 0x20D1, 0x20D2, 0x20D3, 0x20D4, 0x20D5, 0x20D6, 0x20D7, 0x20D8, 0x20D9, 0x20DA, 0x20DB,
    0x20DC, 0x20DD, 0x20DE, 0x20DF, 0x20E0, 0x20E1, 0x20E2, 0x20E3, 0x20E4, 0x20E5, 0x20E6, 0x20E7,
    0x20E8, 0x20E9, 0x20EA, 0x20EB, 0x20EC, 0x20ED, 0x20EE, 0x20EF, 0x20F0, 0x20F1, 0x20F2, 0x20F3,
    0x20F4, 0x20F5, 0x20F6, 0x20F7, 0x20F8, 0x20F9, 0x20FA, 0x20FB, 0x20FC, 0x20FD, 0x20FE, 0x20FF,
    0x2100, 0x2101, 0x2102, 0x2103, 0x2104, 0x2105, 0x2106, 0x2107, 0x2108, 0x2109, 0x210A, 0x210B,
    0x210C, 0x210D, 0x210E, 0x210F, 0x2110, 0x2111, 0x2112, 0x2113, 0x2114, 0x2115, 0x2116, 0x2117,
    0x2118, 0x2119, 0x211A, 0x211B, 0x211C, 0x211D, 0x211E, 0x211F, 0x2120, 0x2121, 0x2122, 0x2123,
    0x2124, 0x2125, 0x2126, 0x2127, 0x2128, 0x2129, 0x212A, 0x212B, 0x212C, 0x212D, 0x212E, 0x212F,
    0x2130, 0x2131, 0x2132, 0x2133, 0x2134, 0x2135, 0x2136, 0x2137, 0x2138, 0x2139, 0x213A, 0x213B,
    0x213C, 0x213D, 0x213E, 0x213F, 0x2140, 0x2141, 0x2142, 0x2143, 0x2144, 0x2145, 0x2146, 0x2147,
    0x2148, 0x2149, 0x214A, 0x214B, 0x214C, 0x214D, 0x2132, 0x214F, 0x2150, 0x2151, 0x2152, 0x2153,
    0x2154, 0x2155, 0x2156, 0x2157, 0x2158, 0x2159, 0x215A, 0x215B, 0x215C, 0x215D, 0x215E, 0x215F,
    0x2160, 0x2161, 0x2162, 0x2163, 0x2164, 0x2165, 0x2166, 0x2167, 0x2168, 0x2169, 0x216A, 0x216B,
    0x216C, 0x216D, 0x216E, 0x216F, 0x2160, 0x2161, 0x2162, 0x2163, 0x2164, 0x2165, 0x2166, 0x2167,
    0x2168, 0x2169, 0x216A, 0x216B, 0x216C, 0x216D, 0x216E, 0x216F, 0x2180, 0x2181, 0x2182, 0x2183,
    0x2183, 0xFFFF, 0x034B, 0x24B6, 0x24B7, 0x24B8, 0x24B9, 0x24BA, 0x24BB, 0x24BC, 0x24BD, 0x24BE,
    0x24BF, 0x24C0, 0x24C1, 0x24C2, 0x24C3, 0x24C4, 0x24C5, 0x24C6, 0x24C7, 0x24C8, 0x24C9, 0x24CA,
    0x24CB, 0x24CC, 0x24CD, 0x24CE, 0x24CF, 0xFFFF, 0x0746, 0x2C00, 0x2C01, 0x2C02, 0x2C03, 0x2C04,
    0x2C05, 0x2C06, 0x2C07, 0x2C08, 0x2C09, 0x2C0A, 0x2C0B, 0x2C0C, 0x2C0D, 0x2C0E, 0x2C0F, 0x2C10,
    0x2C11, 0x2C12, 0x2C13, 0x2C14, 0x2C15, 0x2C16, 0x2C17, 0x2C18, 0x2C19, 0x2C1A, 0x2C1B, 0x2C1C,
    0x2C1D, 0x2C1E, 0x2C1F, 0x2C20, 0x2C21, 0x2C22, 0x2C23, 0x2C24, 0x2C25, 0x2C26, 0x2C27, 0x2C28,
    0x2C29, 0x2C2A, 0x2C2B, 0x2C2C, 0x2C2D, 0x2C2E, 0x2C5F, 0x2C60, 0x2C60, 0x2C62, 0x2C63, 0x2C64,
    0x2C65, 0x2C66, 0x2C67, 0x2C67, 0x2C69, 0x2C69, 0x2C6B, 0x2C6B, 0x2C6D, 0x2C6E, 0x2C6F, 0x2C70,
    0x2C71, 0x2C72, 0x2C73, 0x2C74, 0x2C75, 0x2C75, 0x2C77, 0x2C78, 0x2C79, 0x2C7A, 0x2C7B, 0x2C7C,
    0x2C7D, 0x2C7E, 0x2C7F, 0x2C80, 0x2C80, 0x2C82, 0x2C82, 0x2C84, 0x2C84, 0x2C86, 0x2C86, 0x2C88,
    0x2C88, 0x2C8A, 0x2C8A, 0x2C8C, 0x2C8C, 0x2C8E, 0x2C8E, 0x2C90, 0x2C90, 0x2C92, 0x2C92, 0x2C94,
    0x2C94, 0x2C96, 0x2C96, 0x2C98, 0x2C98, 0x2C9A, 0x2C9A, 0x2C9C, 0x2C9C, 0x2C9E, 0x2C9E, 0x2CA0,
    0x2CA0, 0x2CA2, 0x2CA2, 0x2CA4, 0x2CA4, 0x2CA6, 0x2CA6, 0x2CA8, 0x2CA8, 0x2CAA, 0x2CAA, 0x2CAC,
    0x2CAC, 0x2CAE, 0x2CAE, 0x2CB0, 0x2CB0, 0x2CB2, 0x2CB2, 0x2CB4, 0x2CB4, 0x2CB6, 0x2CB6, 0x2CB8,
    0x2CB8, 0x2CBA, 0x2CBA, 0x2CBC, 0x2CBC, 0x2CBE, 0x2CBE, 0x2CC0, 0x2CC0, 0x2CC2, 0x2CC2, 0x2CC4,
    0x2CC4, 0x2CC6, 0x2CC6, 0x2CC8, 0x2CC8, 0x2CCA, 0x2CCA, 0x2CCC, 0x2CCC, 0x2CCE, 0x2CCE, 0x2CD0,
    0x2CD0, 0x2CD2, 0x2CD2, 0x2CD4, 0x2CD4, 0x2CD6, 0x2CD6, 0x2CD8, 0x2CD8, 0x2CDA, 0x2CDA, 0x2CDC,
    0x2CDC, 0x2CDE, 0x2CDE, 0x2CE0, 0x2CE0, 0x2CE2, 0x2CE2, 0x2CE4, 0x2CE5, 0x2CE6, 0x2CE7, 0x2CE8,
    0x2CE9, 0x2CEA, 0x2CEB, 0x2CEC, 0x2CED, 0x2CEE, 0x2CEF, 0x2CF0, 0x2CF1, 0x2CF2, 0x2CF3, 0x2CF4,
    0x2CF5, 0x2CF6, 0x2CF7, 0x2CF8, 0x2CF9, 0x2CFA, 0x2CFB, 0x2CFC, 0x2CFD, 0x2CFE, 0x2CFF, 0x10A0,
    0x10A1, 0x10A2, 0x10A3, 0x10A4, 0x10A5, 0x10A6, 0x10A7, 0x10A8, 0x10A9, 0x10AA, 0x10AB, 0x10AC,
    0x10AD, 0x10AE, 0x10AF, 0x10B0, 0x10B1, 0x10B2, 0x10B3, 0x10B4, 0x10B5, 0x10B6, 0x10B7, 0x10B8,
    0x10B9, 0x10BA, 0x10BB, 0x10BC, 0x10BD, 0x10BE, 0x10BF, 0x10C0, 0x10C1, 0x10C2, 0x10C3, 0x10C4,
    0x10C5, 0xFFFF, 0xD21B, 0xFF21, 0xFF22, 0xFF23, 0xFF24, 0xFF25, 0xFF26, 0xFF27, 0xFF28, 0xFF29,
    0xFF2A, 0xFF2B, 0xFF2C, 0xFF2D, 0xFF2E, 0xFF2F, 0xFF30, 0xFF31, 0xFF32, 0xFF33, 0xFF34, 0xFF35,
    0xFF36, 0xFF37, 0xFF38, 0xFF39, 0xFF3A, 0xFF5B, 0xFF5C, 0xFF5D, 0xFF5E, 0xFF5F, 0xFF60, 0xFF61,
    0xFF62, 0xFF63, 0xFF64, 0xFF65, 0xFF66, 0xFF67, 0xFF68, 0xFF69, 0xFF6A, 0xFF6B, 0xFF6C, 0xFF6D,
    0xFF6E, 0xFF6F, 0xFF70, 0xFF71, 0xFF72, 0xFF73, 0xFF74, 0xFF75, 0xFF76, 0xFF77, 0xFF78, 0xFF79,
    0xFF7A, 0xFF7B, 0xFF7C, 0xFF7D, 0xFF7E, 0xFF7F, 0xFF80, 0xFF81, 0xFF82, 0xFF83, 0xFF84, 0xFF85,
    0xFF86, 0xFF87, 0xFF88, 0xFF89, 0xFF8A, 0xFF8B, 0xFF8C, 0xFF8D, 0xFF8E, 0xFF8F, 0xFF90, 0xFF91,
    0xFF92, 0xFF93, 0xFF94, 0xFF95, 0xFF96, 0xFF97, 0xFF98, 0xFF99, 0xFF9A, 0xFF9B, 0xFF9C, 0xFF9D,
    0xFF9E, 0xFF9F, 0xFFA0, 0xFFA1, 0xFFA2, 0xFFA3, 0xFFA4, 0xFFA5, 0xFFA6, 0xFFA7, 0xFFA8, 0xFFA9,
    0xFFAA, 0xFFAB, 0xFFAC, 0xFFAD, 0xFFAE, 0xFFAF, 0xFFB0, 0xFFB1, 0xFFB2, 0xFFB3, 0xFFB4, 0xFFB5,
    0xFFB6, 0xFFB7, 0xFFB8, 0xFFB9, 0xFFBA, 0xFFBB, 0xFFBC, 0xFFBD, 0xFFBE, 0xFFBF, 0xFFC0, 0xFFC1,
    0xFFC2, 0xFFC3, 0xFFC4, 0xFFC5, 0xFFC6, 0xFFC7, 0xFFC8, 0xFFC9, 0xFFCA, 0xFFCB, 0xFFCC, 0xFFCD,
    0xFFCE, 0xFFCF, 0xFFD0, 0xFFD1, 0xFFD2, 0xFFD3, 0xFFD4, 0xFFD5, 0xFFD6, 0xFFD7, 0xFFD8, 0xFFD9,
    0xFFDA, 0xFFDB, 0xFFDC, 0xFFDD, 0xFFDE, 0xFFDF, 0xFFE0, 0xFFE1, 0xFFE2, 0xFFE3, 0xFFE4, 0xFFE5,
    0xFFE6, 0xFFE7, 0xFFE8, 0xFFE9, 0xFFEA, 0xFFEB, 0xFFEC, 0xFFED, 0xFFEE, 0xFFEF, 0xFFF0, 0xFFF1,
    0xFFF2, 0xFFF3, 0xFFF4, 0xFFF5, 0xFFF6, 0xFFF7, 0xFFF8, 0xFFF9, 0xFFFA, 0xFFFB, 0xFFFC, 0xFFFD,
    0xFFFE, 0xFFFF,
];
