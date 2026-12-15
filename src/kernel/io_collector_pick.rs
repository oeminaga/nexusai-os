//! Which storage device holds the interaction-log collector — pure leaf
//! (2026-12-09, owner decision: products carry an SSD or eMMC, be ready for
//! every storage they may have).
//!
//! The vendor marks a region on each device it designates with
//! `tools/iolog_tool.py mark`; the kernel probes every device it has a
//! driver for and uses the marked ones.  The marker (version 3) names the
//! region size and a KEY ID = the first 16 bytes of sha256 of the sealing
//! public key the build carries (zeros for a build without one), so a disk
//! marked for another product is refused.  The id is public: it stops an
//! accidental foreign disk, not a deliberate one — planting a marker needs
//! physical access, which SECURITY.md puts out of scope, and the kernel
//! only ever writes inside the region the disk's own marker claims.
//!
//! One marked device is ACTIVE, the others STANDBY; when the active one
//! stops taking writes the log moves to the next standby (`failover`).
//!
//! No dependencies: shared by the kernel and `tests/interaction_log_tests.rs`.

/// Sector size of every raw region.
pub const SECTOR: usize = 512;
/// Same magic as the backup marker; the version tells them apart.
const MAGIC: [u8; 8] = *b"NXIOBKR1";
pub const VERSION: u32 = 3;
pub const KEY_ID_LEN: usize = 16;
/// Smallest region a collector marker may name (marker + checkpoint + ring).
pub const MIN_SECTORS: u64 = 64;
/// Default first LBA of the region on a whole secondary device (eMMC, SSD):
/// leaves the first MiB to a partition table.
pub const DEFAULT_DEV_LBA: u64 = 2048;
/// Consecutive refused batches before the active collector is given up.
pub const FAILOVER_AFTER: u32 = 3;

/// A storage device the collector may live on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dev {
    Boot,
    Emmc,
    Nvme,
}

impl Dev {
    pub const ALL: [Self; 3] = [Self::Nvme, Self::Emmc, Self::Boot];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::Emmc => "emmc",
            Self::Nvme => "nvme",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|d| d.name() == s)
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Nvme => 0,
            Self::Emmc => 1,
            Self::Boot => 2,
        }
    }
}

/// Preference order from `NEXUSAI_IO_COLLECTOR_ORDER` (comma list).  Unknown
/// names are skipped, duplicates dropped; an empty or absent list = the
/// default `nvme,emmc,boot`.
pub fn order(spec: Option<&str>) -> ([Dev; 3], usize) {
    let mut out = [Dev::Boot; 3];
    let mut n = 0;
    for word in spec.unwrap_or("").split(',').map(str::trim) {
        if let Some(d) = Dev::parse(word) {
            if !out[..n].contains(&d) {
                out[n] = d;
                n += 1;
            }
        }
    }
    if n == 0 {
        return (Dev::ALL, 3);
    }
    (out, n)
}

/// The collector marker sector.
pub fn marker(region_sectors: u64, key_id: &[u8; KEY_ID_LEN]) -> [u8; SECTOR] {
    let mut s = [0u8; SECTOR];
    s[0..8].copy_from_slice(&MAGIC);
    s[8..12].copy_from_slice(&VERSION.to_le_bytes());
    s[12..20].copy_from_slice(&region_sectors.to_le_bytes());
    s[20..36].copy_from_slice(key_id);
    s
}

/// What a probed device offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// No driver in this build, or the device did not answer.
    Absent,
    /// The device answered but the marker sector could not be read.
    Unreadable,
    /// No collector marker at the expected LBA.
    Unmarked,
    /// A marker for another sealing key.
    ForeignKey,
    /// The marker names a region past the end of the device.
    TooLarge,
    /// Usable: the region size in sectors.
    Marked(u64),
}

impl Verdict {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Unreadable => "unreadable",
            Self::Unmarked => "unmarked",
            Self::ForeignKey => "foreign-key",
            Self::TooLarge => "region-past-end",
            Self::Marked(_) => "marked",
        }
    }
}

/// Judge the sector read at the region's first LBA.  `capacity` = device
/// sectors (`None` = unknown: refused, a region must provably fit).
pub fn judge(
    sector: &[u8; SECTOR],
    base_lba: u64,
    capacity: Option<u64>,
    key_id: &[u8; KEY_ID_LEN],
) -> Verdict {
    if sector[0..8] != MAGIC || sector[8..12] != VERSION.to_le_bytes() {
        return Verdict::Unmarked;
    }
    let mut size = [0u8; 8];
    size.copy_from_slice(&sector[12..20]);
    let sectors = u64::from_le_bytes(size);
    if sectors < MIN_SECTORS || sector[36..].iter().any(|&b| b != 0) {
        return Verdict::Unmarked;
    }
    if sector[20..36] != key_id[..] {
        return Verdict::ForeignKey;
    }
    match capacity {
        Some(cap) if base_lba.checked_add(sectors).is_some_and(|end| end <= cap) => {
            Verdict::Marked(sectors)
        }
        _ => Verdict::TooLarge,
    }
}

/// Key id of a sealing public key, given its sha256.
pub fn key_id(pub_sha256: &[u8; 32]) -> [u8; KEY_ID_LEN] {
    let mut id = [0u8; KEY_ID_LEN];
    id.copy_from_slice(&pub_sha256[..KEY_ID_LEN]);
    id
}

/// The candidates in preference order with their verdicts; picks the first
/// marked one that has not failed.  `failed[d.index()]` = given up this boot.
pub fn pick(order: &[Dev], verdicts: &[Verdict; 3], failed: &[bool; 3]) -> Option<(Dev, u64)> {
    order.iter().find_map(|&d| match verdicts[d.index()] {
        Verdict::Marked(n) if !failed[d.index()] => Some((d, n)),
        _ => None,
    })
}

/// Counts refused batches of the active collector; `true` once it should be
/// given up for a standby.
#[derive(Clone, Copy, Debug, Default)]
pub struct Failover {
    streak: u32,
}

impl Failover {
    pub const fn new() -> Self {
        Self { streak: 0 }
    }

    /// Record one batch.  Returns `true` when the device has refused
    /// `FAILOVER_AFTER` batches in a row.
    pub fn record(&mut self, ok: bool) -> bool {
        if ok {
            self.streak = 0;
            false
        } else {
            self.streak = self.streak.saturating_add(1);
            self.streak >= FAILOVER_AFTER
        }
    }
}
