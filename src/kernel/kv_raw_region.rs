//! Raw-region store for persisted KV prefix snapshots (2026-10-29).
//!
//! The KV vectors of a fixed system prompt are what lets a request skip the
//! ~1.4k-token cold prefill.  `llm_engine` persists them as EFS2 files, but
//! under the DEFAULT per-boot random FS key the volume cannot be decrypted
//! next boot, so persisting was skipped and every boot paid the prefill
//! again.  This module lays out a small RAW region of the boot microSD, just
//! below the EFS2 volume, that survives the key change.
//!
//! Layout (sectors of 512 B), `REGION_SECTORS` = 384 MiB ending exactly at
//! the EFS2 base (`fs::FS_SD_BASE_LBA`), so it can never overlap the volume:
//!
//! ```text
//! [ reserve 1 sector | synth-gui 100 MiB | synth-plain 40 | gate 64 | gate-planner 48 | plan 64 | gate-gui 60 | interaction-log backup 8 ]
//! each slot: sector 0 = header, sectors 1.. = the serialized snapshot
//! ```
//!
//! The payload is the unchanged `kv_snapshot_persist` format, which already
//! carries its own CRC-32C and a key (model-card hash, manifest, backend tag,
//! token SHA-256) that `validate_key` pins on restore.  The slot header adds
//! only a magic, a length and its own CRC so a torn or foreign slot is
//! rejected before any large read.  INTEGRITY IS CHECKSUM-ONLY: with a
//! per-boot random key there is no stable secret to authenticate with, and
//! tampering needs offline write access to the card (physical access is out
//! of scope in `SECURITY.md`).  Provisioned-key builds keep using the
//! authenticated EFS2 file path; this store is only the fallback for the
//! ephemeral-key default.
//!
//! RESERVATION: the first sector of the region is written by the IMAGE BUILD
//! (`tools/reserve_kv_region.py`, after the Makefile has proven no model pack
//! overlaps).  The kernel uses the region only when that exact sector is
//! present, so a card flashed from an older image -- or one with a pack
//! registered at an LBA inside the region (`llm model register`, e.g.
//! `QWEN25_LBA=8000000`) -- is never written.  Raw-writing over an unreserved
//! range could silently destroy a model pack; this makes placement a
//! build-time contract instead of a runtime guess.
//!
//! Pure, alloc-free leaf: host tests `#[path]`-mount
//! it.  All device I/O lives in `llm_engine`.

pub const SECTOR: usize = 512;
/// 384 MiB (was 256 until the planner-prefix slot was added, 2026-10-30).
pub const REGION_SECTORS: u64 = 786_432;
/// Sectors at the region start holding the reservation marker.
pub const RESERVE_SECTORS: u64 = 1;
const MAGIC: [u8; 8] = *b"NXKVRAW1";
const RESERVE_MAGIC: [u8; 8] = *b"NXKVRSV1";
const VERSION: u32 = 1;

/// One snapshot slot.
pub struct Slot {
    /// File-name stem this slot serves (the persisted-snapshot path's last
    /// component), so the engine's existing per-consumer paths map 1:1.
    pub file: &'static str,
    pub offset_sectors: u64,
    pub sectors: u64,
}

const MIB: u64 = 1024 * 1024 / SECTOR as u64;

pub const SLOTS: [Slot; 6] = [
    Slot {
        file: "kv-snapshot-synth.bin",
        offset_sectors: RESERVE_SECTORS,
        sectors: 100 * MIB,
    },
    Slot {
        file: "kv-snapshot-synth-plain.bin",
        offset_sectors: RESERVE_SECTORS + 100 * MIB,
        sectors: 40 * MIB,
    },
    Slot {
        file: "kv-snapshot-gate.bin",
        offset_sectors: RESERVE_SECTORS + 140 * MIB,
        // 64 -> 96 MiB, gate-planner 32 -> 48 (2026-11-02): the gate prompt now
        // carries the GUI template catalog, measured 79.9 MiB on the 1.5B and
        // too big for the old slot, so the gate could not persist or seed.
        // 96 -> 64 MiB (2026-12-01): the catalog moved to the focused
        // gate-gui prompt; the gate measured 49.9 MiB, and the freed 32 MiB
        // went to gate-gui, which had no headroom left.  Later offsets moved:
        // a card written with the old layout misses once (headers sit at
        // different sectors) and is rewritten by the next warm or flash.
        sectors: 64 * MIB,
    },
    Slot {
        file: "kv-snapshot-gate-planner.bin",
        offset_sectors: RESERVE_SECTORS + 204 * MIB,
        sectors: 48 * MIB,
    },
    // The plan-serving model's stable prefix (planner 0.5B when resident,
    // else the primary): system + schema + rules + tools head.  ~1000 tokens
    // = ~25 MiB on the 0.5B, ~56 MiB on the 1.5B.
    Slot {
        file: "kv-snapshot.bin",
        offset_sectors: RESERVE_SECTORS + 252 * MIB,
        sectors: 64 * MIB,
    },
    // The focused GUI gate prompt (2026-11-02): ~710 tokens = ~16 MiB on the
    // 0.5B that serves it.  Too small for the 1.5B (~40 MiB), which is fine: a
    // planner-less image then keeps it in RAM and otherwise uses the keywords.
    Slot {
        file: "kv-snapshot-gate-gui.bin",
        offset_sectors: RESERVE_SECTORS + 316 * MIB,
        // 32 -> 35 MiB (2026-11-28): with 24 templates in the catalog the
        // 0.5B snapshot measured 33.4 MiB and the seed bake refused it.  The
        // slot is the last one and grows into the spare, so no other offset
        // moves and a card written with the old size still restores.
        // -> region end, 68 MiB less the reserve sector (2026-12-01): the bake
        // with the coder slot loaded measured 35.75 MiB; space came from `gate`.
        // 68 -> 60 MiB (2026-12-09): the last 8 MiB of the region are the
        // interaction log's backup ring (`interaction_backup`), covered by
        // the same reservation.  No offset moves; a snapshot over 60 MiB no
        // longer fits (the largest measured is 35.75).
        sectors: 60 * MIB - RESERVE_SECTORS,
    },
];

/// First LBA of the region for an EFS2 volume starting at `fs_base_lba`.
pub fn region_base(fs_base_lba: u64) -> Option<u64> {
    fs_base_lba.checked_sub(REGION_SECTORS)
}

/// Slot serving `path` (matched on its last component).
pub fn slot_for_path(path: &str) -> Option<&'static Slot> {
    let file = path.rsplit('/').next()?;
    SLOTS.iter().find(|s| s.file == file)
}

impl Slot {
    /// Absolute LBA of this slot's header sector.
    pub fn start_lba(&self, region_base_lba: u64) -> u64 {
        region_base_lba + self.offset_sectors
    }

    /// Payload sectors needed for `len` bytes.
    pub fn payload_sectors(len: usize) -> u64 {
        len.div_ceil(SECTOR) as u64
    }

    /// True when a `len`-byte payload plus the header sector fits the slot.
    pub fn fits(&self, len: usize) -> bool {
        len != 0 && 1 + Self::payload_sectors(len) <= self.sectors
    }
}

/// Encode the header sector for a `payload_len`-byte payload.
pub fn encode_header(payload_len: u64, crc32c: &dyn Fn(&[u8]) -> u32) -> [u8; SECTOR] {
    let mut h = [0u8; SECTOR];
    h[0..8].copy_from_slice(&MAGIC);
    h[8..12].copy_from_slice(&VERSION.to_le_bytes());
    h[12..20].copy_from_slice(&payload_len.to_le_bytes());
    let c = crc32c(&h[0..20]);
    h[20..24].copy_from_slice(&c.to_le_bytes());
    h
}

/// Decode a header sector; `None` for blank / foreign / torn / wrong-version.
pub fn decode_header(h: &[u8; SECTOR], crc32c: &dyn Fn(&[u8]) -> u32) -> Option<u64> {
    if h[0..8] != MAGIC {
        return None;
    }
    if u32::from_le_bytes(h[8..12].try_into().ok()?) != VERSION {
        return None;
    }
    let stored = u32::from_le_bytes(h[20..24].try_into().ok()?);
    if crc32c(&h[0..20]) != stored {
        return None;
    }
    Some(u64::from_le_bytes(h[12..20].try_into().ok()?))
}

/// The exact reservation sector the image build writes at the region base:
/// magic, version, region size in sectors, zero padding.  No checksum on
/// purpose -- the host tool and the kernel compare constant bytes, so no CRC
/// implementation has to match across Rust and Python.
pub fn reservation_sector() -> [u8; SECTOR] {
    let mut h = [0u8; SECTOR];
    h[0..8].copy_from_slice(&RESERVE_MAGIC);
    h[8..12].copy_from_slice(&VERSION.to_le_bytes());
    h[12..20].copy_from_slice(&REGION_SECTORS.to_le_bytes());
    h
}

/// True when `sector` is exactly the reservation marker.
pub fn is_reserved(sector: &[u8; SECTOR]) -> bool {
    *sector == reservation_sector()
}
