//! Interaction log backup region — pure leaf (2026-12-09; UCF LOG-007,
//! owner decision "several layers and a backup").
//!
//! A second copy of every interaction-log row in a small RAW area of the
//! boot medium, outside the filesystem, so the rows survive what the file
//! does not: a failed file write, a filesystem re-keyed at boot (the default
//! per-boot random key), a format.  Glue and all device I/O are in
//! `interaction_svc.rs`; this file is the layout and the ring arithmetic.
//!
//! Layout (512-byte sectors).  The backup region is `REGION_SECTORS`
//! (8 MiB); a COLLECTOR region (same format, vendor-sized, same day) names
//! its own size in the marker:
//!
//! ```text
//! [ marker | checkpoint | ring sector 0 | ... | ring sector n-1 ]
//! ring sector: magic(4) seq(8, LE) used(2, LE) crc32(4, LE)
//!              written(8, LE unix seconds, 0 = clock unset) data(486)
//! checkpoint:  magic(4) newest(8, LE) floor(8, LE) crc32(4, LE)
//! ```
//!
//! The checkpoint is a HINT rewritten every `CHECKPOINT_EVERY` sectors: the
//! newest sequence number then (so a large ring is not read end to end at
//! boot - the reader walks forward from it) and the `floor`, the oldest
//! sequence number still kept (retention purges move it up).  A missing or
//! torn checkpoint costs a full scan, never data.
//!
//! The ring is a byte stream of log lines cut into sectors.  Each sector
//! carries a sequence number that only grows; sector `seq` lives at ring
//! index `seq % n`, so the newest sector is the valid one with the highest
//! `seq` and everything older in the same lap is `seq-1`, `seq-2`, ...  The
//! sector being filled is rewritten in place with the same `seq` and a
//! larger `used`.  A torn write fails its CRC and reads as a gap: the reader
//! drops the partial line on either side of it, nothing else.
//!
//! WHERE IT LIVES.  On the 5B it is the LAST 8 MiB of the KV raw region
//! (`kv_raw_region`), whose reservation by the image build already proves no
//! model pack lies there; the last KV slot was shortened to make room.  A
//! new raw writer to the boot medium, so the same rule applies as there: the
//! kernel writes only where a reservation says it may.
//!
//! INTEGRITY is the lines' own chain (`prev=` / `h=`); the sector CRC only
//! finds torn or foreign sectors.  Like the KV region, the area is not
//! encrypted and not authenticated — rows hold metadata only, and offline
//! writes to the card are out of scope (`SECURITY.md`).
//!
//! Pure and alloc-free: host tests `#[path]`-mount it.

pub const SECTOR: usize = 512;
/// 8 MiB.
pub const REGION_SECTORS: u64 = 16_384;
/// Marker and checkpoint; the ring is the rest.
pub const HEAD_SECTORS: u64 = 2;
/// Ring length of the fixed-size backup region.
pub const RING_SECTORS: u64 = REGION_SECTORS - HEAD_SECTORS;
/// Smallest region a marker may name.
pub const MIN_REGION_SECTORS: u64 = 64;
/// The checkpoint is rewritten after this many new ring sectors.
pub const CHECKPOINT_EVERY: u64 = 64;
/// A reader walking forward from the checkpoint looks this far past a bad
/// sector before deciding the stream ended (a failed write leaves a gap).
pub const WALK_LOOKAHEAD: u64 = 8;
const HEADER: usize = 26;
/// Log bytes per ring sector.
pub const DATA: usize = SECTOR - HEADER;
const SECTOR_MAGIC: [u8; 4] = *b"IOB2";
const CHECKPOINT_MAGIC: [u8; 4] = *b"IOBC";
const MARKER_MAGIC: [u8; 8] = *b"NXIOBKR1";
const VERSION: u32 = 2;

/// CRC-32 supplied by the caller (the leaf stays dependency-free).
pub type Crc32Fn = fn(&[u8]) -> u32;

/// First LBA of the backup region inside a KV raw region that starts at
/// `kv_region_base` and is `kv_region_sectors` long.
pub const fn base_in_kv_region(kv_region_base: u64, kv_region_sectors: u64) -> u64 {
    kv_region_base + kv_region_sectors - REGION_SECTORS
}

/// The marker sector: constant bytes, so a host tool can write it and the
/// kernel can compare it without sharing a checksum implementation.
pub fn marker_sector(region_sectors: u64) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[0..8].copy_from_slice(&MARKER_MAGIC);
    s[8..12].copy_from_slice(&VERSION.to_le_bytes());
    s[12..20].copy_from_slice(&region_sectors.to_le_bytes());
    s
}

/// The region size a marker names; `None` when the sector is not a marker.
pub fn marker_sectors(sector: &[u8; SECTOR]) -> Option<u64> {
    let sectors = u64::from_le_bytes(sector[12..20].try_into().ok()?);
    (sectors >= MIN_REGION_SECTORS && *sector == marker_sector(sectors)).then_some(sectors)
}

/// Is this the marker of the fixed-size backup region?
pub fn is_marker(sector: &[u8; SECTOR]) -> bool {
    marker_sectors(sector) == Some(REGION_SECTORS)
}

pub fn encode_checkpoint(newest: u64, floor: u64, crc: Crc32Fn) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[0..4].copy_from_slice(&CHECKPOINT_MAGIC);
    s[4..12].copy_from_slice(&newest.to_le_bytes());
    s[12..20].copy_from_slice(&floor.to_le_bytes());
    let c = crc(&s[..20]);
    s[20..24].copy_from_slice(&c.to_le_bytes());
    s
}

/// `(newest, floor)` of a valid checkpoint.
pub fn decode_checkpoint(s: &[u8; SECTOR], crc: Crc32Fn) -> Option<(u64, u64)> {
    if s[0..4] != CHECKPOINT_MAGIC {
        return None;
    }
    let stored = u32::from_le_bytes(s[20..24].try_into().ok()?);
    if crc(&s[..20]) != stored {
        return None;
    }
    Some((
        u64::from_le_bytes(s[4..12].try_into().ok()?),
        u64::from_le_bytes(s[12..20].try_into().ok()?),
    ))
}

/// Retention: is a sector last written at `written` older than `days`?
/// Never when either clock value is unknown (0) or no limit is set - a
/// sector written before the clock was set is only ever lost to the wrap.
pub const fn expired(written: u64, now: u64, days: u32) -> bool {
    days != 0 && written != 0 && now > written && now - written > days as u64 * 86_400
}

/// Ring index of sector `seq` in a ring of `n` sectors.
pub const fn index_of(seq: u64, n: u64) -> u64 {
    seq % n
}

pub fn encode_sector(seq: u64, written: u64, data: &[u8], crc: Crc32Fn) -> [u8; SECTOR] {
    let used = data.len().min(DATA);
    let mut s = [0u8; SECTOR];
    s[0..4].copy_from_slice(&SECTOR_MAGIC);
    s[4..12].copy_from_slice(&seq.to_le_bytes());
    // `used` <= DATA (494), so it always fits.
    s[12..14].copy_from_slice(&u16::try_from(used).unwrap_or(0).to_le_bytes());
    s[18..26].copy_from_slice(&written.to_le_bytes());
    s[HEADER..HEADER + used].copy_from_slice(&data[..used]);
    let c = crc_of(&s, crc);
    s[14..18].copy_from_slice(&c.to_le_bytes());
    s
}

/// CRC over everything but the CRC field itself.
fn crc_of(s: &[u8; SECTOR], crc: Crc32Fn) -> u32 {
    let mut covered = [0u8; SECTOR - 4];
    covered[..14].copy_from_slice(&s[..14]);
    covered[14..].copy_from_slice(&s[18..]);
    crc(&covered)
}

/// When a sector [`decode_sector`] accepted was last written (unix seconds).
pub fn sector_written(s: &[u8; SECTOR]) -> u64 {
    u64::from_le_bytes(s[18..26].try_into().unwrap_or([0; 8]))
}

/// `(seq, used)` of a valid ring sector; `None` for blank, foreign or torn.
pub fn decode_sector(s: &[u8; SECTOR], crc: Crc32Fn) -> Option<(u64, usize)> {
    if s[0..4] != SECTOR_MAGIC {
        return None;
    }
    let seq = u64::from_le_bytes(s[4..12].try_into().ok()?);
    let used = usize::from(u16::from_le_bytes(s[12..14].try_into().ok()?));
    let stored = u32::from_le_bytes(s[14..18].try_into().ok()?);
    if seq == 0 || used > DATA || crc_of(s, crc) != stored {
        return None;
    }
    Some((seq, used))
}

/// The log bytes of a sector [`decode_sector`] accepted.
pub fn sector_data(s: &[u8; SECTOR], used: usize) -> &[u8] {
    &s[HEADER..HEADER + used.min(DATA)]
}

/// What a scan of the whole ring found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    /// Highest sequence number on a valid sector (0 = the ring is empty).
    pub newest: u64,
    /// Lowest sequence number on a valid sector.
    pub oldest: u64,
    pub valid_sectors: u64,
}

impl Scan {
    pub const fn new() -> Self {
        Self {
            newest: 0,
            oldest: 0,
            valid_sectors: 0,
        }
    }

    /// Feed the sector read from ring index `index`.  A valid sector whose
    /// sequence number does not belong at that index is foreign (a ring of
    /// another size, a stray copy) and is ignored.
    pub fn feed(&mut self, index: u64, n: u64, sector: &[u8; SECTOR], crc: Crc32Fn) {
        let Some((seq, _)) = decode_sector(sector, crc) else {
            return;
        };
        if index_of(seq, n) != index {
            return;
        }
        self.valid_sectors += 1;
        self.newest = self.newest.max(seq);
        self.oldest = if self.oldest == 0 {
            seq
        } else {
            self.oldest.min(seq)
        };
    }

    /// First sequence number a reader should start from: nothing older than
    /// one lap behind the newest can be current.
    pub fn read_from(&self, n: u64) -> u64 {
        self.oldest.max(self.newest.saturating_sub(n - 1)).max(1)
    }
}

/// Newest sequence number in a ring of `n` sectors, found by walking
/// forward from a checkpoint's `start` instead of reading the whole ring.
/// `valid(seq)` = the sector at `seq`'s index holds exactly `seq`.  A bad
/// sector does not end the walk at once: a failed write leaves a gap with
/// newer sectors after it, so the walk looks `WALK_LOOKAHEAD` further.
pub fn walk_forward(start: u64, n: u64, mut valid: impl FnMut(u64) -> bool) -> u64 {
    let mut newest = start;
    let mut misses = 0u64;
    let mut seq = start + 1;
    while misses <= WALK_LOOKAHEAD && seq - start <= n {
        if valid(seq) {
            newest = seq;
            misses = 0;
        } else {
            misses += 1;
        }
        seq += 1;
    }
    newest
}

/// The writer: the sector being filled.
#[derive(Clone)]
pub struct Ring {
    n: u64,
    /// Sequence number of the sector being filled.
    seq: u64,
    used: usize,
    buf: [u8; DATA],
}

impl Ring {
    /// A writer for a ring whose newest sector is `newest` (0 = empty ring).
    /// `tail` is that sector's data when it is not full — the writer carries
    /// on inside it; pass an empty slice to start a fresh sector.
    pub fn resume(n: u64, newest: u64, tail: &[u8]) -> Self {
        let mut ring = Self {
            n: n.max(1),
            seq: newest.max(1),
            used: 0,
            buf: [0; DATA],
        };
        if newest != 0 {
            if tail.len() < DATA {
                ring.buf[..tail.len()].copy_from_slice(tail);
                ring.used = tail.len();
            } else {
                // The newest sector is full: the next byte opens a new one.
                ring.seq = newest + 1;
            }
        }
        ring
    }

    /// Sequence number of the sector being filled.
    pub const fn seq(&self) -> u64 {
        self.seq
    }

    /// Newest sequence number that holds data (0 = nothing written yet).
    pub const fn newest(&self) -> u64 {
        if self.used == 0 {
            self.seq - 1
        } else {
            self.seq
        }
    }

    /// Append `bytes`; `write(index, sector)` is called for every sector
    /// that changed, oldest first, and returns whether the device took it.
    /// On a failed write the ring state has still advanced (the bytes are
    /// in the stream, the sector is a gap) and `false` is returned.
    pub fn append(
        &mut self,
        mut bytes: &[u8],
        written: u64,
        crc: Crc32Fn,
        mut write: impl FnMut(u64, &[u8; SECTOR]) -> bool,
    ) -> bool {
        let mut ok = true;
        while !bytes.is_empty() {
            let take = bytes.len().min(DATA - self.used);
            self.buf[self.used..self.used + take].copy_from_slice(&bytes[..take]);
            self.used += take;
            bytes = &bytes[take..];
            let sector = encode_sector(self.seq, written, &self.buf[..self.used], crc);
            ok &= write(index_of(self.seq, self.n), &sector);
            if self.used == DATA {
                self.seq += 1;
                self.used = 0;
            }
        }
        ok
    }
}

/// Does the stream break after this sector?  The writer only opens a new
/// sector when the current one is full, so a sector that is NOT full and
/// is followed by a newer one is an older copy left by a failed rewrite (or
/// a sector the writer gave up on at boot): its tail is missing.
pub const fn breaks_after(used: usize, seq: u64, newest: u64) -> bool {
    used < DATA && seq < newest
}

/// Reassembles the byte stream from sectors fed in sequence order and hands
/// out complete lines.  A missing or torn sector ([`Self::gap`]) drops the
/// partial line before it and the partial line after it.
pub struct LineReader {
    len: usize,
    buf: [u8; LINE_MAX],
    /// Skip bytes up to and including the next newline.
    skipping: bool,
}

/// Longest line kept (longer ones are dropped as damage).
pub const LINE_MAX: usize = 640;

impl LineReader {
    /// `mid_stream`: the first sector fed is not the start of the stream
    /// (the ring has wrapped), so its leading bytes belong to a lost line.
    pub const fn new(mid_stream: bool) -> Self {
        Self {
            len: 0,
            buf: [0; LINE_MAX],
            skipping: mid_stream,
        }
    }

    pub fn gap(&mut self) {
        self.len = 0;
        self.skipping = true;
    }

    pub fn feed(&mut self, data: &[u8], mut line: impl FnMut(&str)) {
        for &b in data {
            if b == b'\n' {
                if !self.skipping {
                    if let Ok(text) = core::str::from_utf8(&self.buf[..self.len]) {
                        if !text.is_empty() {
                            line(text);
                        }
                    }
                }
                self.len = 0;
                self.skipping = false;
            } else if !self.skipping {
                if self.len == LINE_MAX {
                    self.len = 0;
                    self.skipping = true;
                } else {
                    self.buf[self.len] = b;
                    self.len += 1;
                }
            }
        }
    }
}
