// boot/rk3588-skeleton/src/bootctl.rs — A/B boot-control block (RFC 0002 Phase 3)
//
// One 512-byte sector at a fixed LBA carrying the slot bookkeeping the
// first stage needs BEFORE the kernel runs: which kernel slot to load,
// whether a freshly-staged slot is on probation, and how many boot tries
// it has left.  This is the "ROM-side complement" the kernel OTA machine
// has always documented (src/kernel/ota.rs:1-27) — the kernel's own
// 72-byte persistent blob lives in the kernel filesystem, which the
// skeleton cannot parse, so this sector is the shared contract.
//
// This file is the SINGLE SOURCE OF TRUTH for the format: the skeleton
// includes it as `mod bootctl`, the kernel includes it via #[path] from
// src/kernel/mod.rs, and the host test suite includes it the same way.
// It is pure (`core` only) and total — no panics, no allocation.
//
// Layout (512-byte sector, little-endian):
//
//   offset  size  field
//   0       4     magic "NXBC"
//   4       1     format_version = 1
//   5       1     active_slot      — 0 = A, 1 = B
//   6       1     pending_slot     — slot on probation, SLOT_NONE (0xFF) = none
//   7       1     tries_remaining  — boots left for pending_slot before
//                                    automatic rollback
//   8       4     slot_version[0]  — manifest version staged in slot A
//   12      4     slot_version[1]  — manifest version staged in slot B
//   16      4     boot_counter     — incremented on every skeleton boot
//                                    (diagnostics / wear insight)
//   20      4     crc32 (IEEE, zlib polynomial) over bytes 0..20
//   24      488   zero padding
//
// Slot regions (matching tools/rk3588_make_sdimage.py --ab):
//   BCB sector      LBA 16383  (last sector before slot A, was zero padding)
//   slot A header   LBA 16384  (8 MiB)   — the historical single-slot position
//   slot B header   LBA 81920  (40 MiB)  — 32 MiB slot stride
//
// State machine (chosen deliberately simple; the kernel ota.rs machine stays
// authoritative for versions, this block only mirrors what boot needs):
//
//   stage(slot, version)   kernel staged a candidate: pending=slot,
//                          tries=TRIES_DEFAULT, slot_version updated.
//   choose(bcb)            skeleton per boot:
//                            pending set & tries>0  → boot pending slot,
//                              write back tries-1, boot_counter+1;
//                            pending set & tries==0 → ROLLBACK: clear
//                              pending, boot the OTHER slot, write back;
//                            no pending             → boot active slot.
//   confirm(bcb)           kernel confirmed a good boot: active=pending,
//                          pending cleared, tries reset.
//
// --- OTA-3 (2026-10-10): format v2 — mirrored, sequence-numbered, guarded ---
//
// A single BCB copy has no defence against a torn write landing exactly on
// the sector that a boot in the next few milliseconds needs to read: the
// skeleton has no journal, and a power cut mid-`write_block` can leave the
// sector with a bad CRC (safe — decode() just fails) OR, in the worst case
// of a drive that reorders internal flash writes, with a CRC that
// coincidentally still validates over stale bytes. Two independent copies,
// chosen by the highest `seq` that still decodes, close that gap: a write
// always targets the copy that is NOT the one just read as current, so the
// copy that was current before the write is untouched by a torn write to
// its sibling.
//
// Format v2 layout (little-endian), format_version byte @4 becomes 2:
//
//   offset  size  field
//   0       4     magic "NXBC"               (unchanged)
//   4       1     format_version = 2
//   5       1     active_slot                 (unchanged)
//   6       1     pending_slot                (unchanged)
//   7       1     tries_remaining              (unchanged)
//   8       4     slot_version[0]              (unchanged)
//   12      4     slot_version[1]              (unchanged)
//   16      4     boot_counter                 (unchanged)
//   20      4     seq               — NEW: monotonic write counter, used to
//                                      pick the newest valid copy and to
//                                      pick the write target (the stale
//                                      copy gets seq+1). Wrapping u32.
//   24      1     flags             — NEW: reserved bit flags (OTA-11 may
//                                      use this for a "failed to load"
//                                      marker; no bit is assigned yet).
//   28      4     crc32 (IEEE, zlib polynomial) over bytes 0..28
//   32      480   zero padding
//
// `decode()` keeps accepting a v1 sector (format_version==1, CRC over
// bytes 0..20 at offset 20, as above) for migration: a v1 sector decodes
// with seq=0, flags=0, so a legacy card that has never seen OTA-3 software
// still boots — read_pair() below then treats it as the valid copy and the
// mirror sector (all zeros, BadMagic) as the stale write target, so the
// very first v2 write claims the mirror sector without disturbing the v1
// original until a second write cycle lands.  `encode()` always produces
// v2 output; there is no code path left in this file that writes v1.
//
// Two copies, not one:
//   copy 0  BCB_LBA         LBA 16383  (unchanged — the original position)
//   copy 1  BCB_MIRROR_LBA  LBA 16382  (NEW — one sector earlier, also zero
//                                       padding before slot A's header)
//
// BCB_MIRROR_LBA (16382) MUST equal `block_dev::OTA_WINDOW_START_LBA`
// (src/kernel/block_dev.rs) and `ota_doorbell_plan::OTA_WINDOW_LO_LBA`.
// The three are still separately-written constants (block_dev.rs must
// stay import-free of `crate::kernel`, so it cannot import this file);
// the host test `window_matches_bootctl` pins all three equal (final
// whole-branch review, 2026-10-10) so they cannot silently diverge.

pub const BCB_MAGIC: u32 = 0x4342_584E; // "NXBC" little-endian
pub const BCB_FORMAT_VERSION_V1: u8 = 1;
pub const BCB_FORMAT_VERSION: u8 = 2;
pub const BCB_LBA: u64 = 16383;
/// OTA-3 (2026-10-10): the mirror copy. Must stay numerically equal to
/// `block_dev::OTA_WINDOW_START_LBA` in `src/kernel/block_dev.rs` — pinned by
/// the host test `window_matches_bootctl`; see the format-v2 block comment
/// above.
pub const BCB_MIRROR_LBA: u64 = 16382;
pub const SLOT_A_HDR_LBA: u64 = 16384;
pub const SLOT_B_HDR_LBA: u64 = 81920;
pub const SLOT_A: u8 = 0;
pub const SLOT_B: u8 = 1;
pub const SLOT_NONE: u8 = 0xFF;
/// Mirrors `ota::DEFAULT_TRIES_REMAINING`.
pub const TRIES_DEFAULT: u8 = 3;

/// OTA-3 (2026-10-10): start of the window the kernel's OTA write fence
/// (`block_dev::OTA_WINDOW_START_LBA`) protects — the mirrored BCB copy is
/// the first sector of it. Intentionally equal to `BCB_MIRROR_LBA`.
pub const OTA_WINDOW_START_LBA: u64 = BCB_MIRROR_LBA;
/// OTA-3 (2026-10-10): end of the OTA window, one slot-stride past slot B's
/// header. Equals the SEPARATE `ota_doorbell_plan::OTA_WINDOW_HI_LBA`
/// (`src/kernel/ota_doorbell_plan.rs`) and `build.rs`'s
/// `BUILD_RS_OTA_WINDOW_HI_LBA` — derived independently; the host test
/// `window_matches_bootctl` pins this one against the plan constant (final
/// whole-branch review, 2026-10-10). No task currently owns folding them
/// into one definition.
pub const OTA_WINDOW_END_LBA: u64 = SLOT_B_HDR_LBA + (SLOT_B_HDR_LBA - SLOT_A_HDR_LBA);
/// Bytes available per OTA slot (32 MiB at the current slot stride).
pub const SLOT_CAPACITY_BYTES: u64 = (SLOT_B_HDR_LBA - SLOT_A_HDR_LBA) * 512;

const CRC_OFFSET_V1: usize = 20;
const CRC_COVERED_V1: usize = 20;
const CRC_OFFSET_V2: usize = 28;
const CRC_COVERED_V2: usize = 28;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BootControlBlock {
    pub active_slot: u8,
    pub pending_slot: u8,
    pub tries_remaining: u8,
    pub slot_version: [u32; 2],
    pub boot_counter: u32,
    /// OTA-3: monotonic write sequence, wrapping u32. 0 for a block decoded
    /// from a v1 sector (migration) or produced by `initial()`.
    pub seq: u32,
    /// OTA-3: reserved flag bits, currently unused by any reader/writer.
    pub flags: u8,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum BcbError {
    BadMagic,
    BadVersion,
    BadCrc,
    BadSlotFields,
    /// OTA-3: both copies of a mirrored pair failed to decode (see
    /// `read_pair`). Distinguished from `BadCrc`/`BadMagic`/`BadVersion`
    /// because callers need to know the WHOLE pair is unusable, not which
    /// of the underlying per-copy errors it was — the caller already has
    /// those from the two `decode()` calls it passed in.
    BothCopiesInvalid,
}

/// OTA-3: identifies one of the two mirrored BCB sectors.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum BcbCopy {
    Copy0,
    Copy1,
}

impl BcbCopy {
    pub fn lba(self) -> u64 {
        match self {
            BcbCopy::Copy0 => BCB_LBA,
            BcbCopy::Copy1 => BCB_MIRROR_LBA,
        }
    }

    pub fn other(self) -> Self {
        match self {
            BcbCopy::Copy0 => BcbCopy::Copy1,
            BcbCopy::Copy1 => BcbCopy::Copy0,
        }
    }
}

/// OTA-3: wrapping sequence comparison — `true` when `a` is strictly newer
/// than `b`, treating the u32 space as a ring (so `seq` rolling over from
/// `u32::MAX` back to `0` still orders correctly). Same idiom used
/// elsewhere in this codebase for wrapping counters (grep `wrapping_sub`):
/// the signed interpretation of `a.wrapping_sub(b)` is positive exactly
/// when `a` is "ahead of" `b` by less than half the ring.
fn seq_is_newer(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

/// OTA-3: given both copies' decode results, pick the newest valid block
/// and report which copy is now stale (the next write's target).
///
/// - Both valid: the one with the newer `seq` wins (wrapping compare); on
///   an exact `seq` tie (should not happen in normal operation — it would
///   mean a write landed on both copies at once — but the function must
///   stay total) copy 0 is picked deterministically and copy 1 is named
///   stale.
/// - Only one valid: that one is chosen, the OTHER copy is the write
///   target (this is the v1-migration path: copy 1 starts out all zeros /
///   `BadMagic`, so the very first OTA-3 write claims it).
/// - Neither valid: `Err(BcbError::BothCopiesInvalid)`.
pub fn read_pair(
    copy0: Result<BootControlBlock, BcbError>,
    copy1: Result<BootControlBlock, BcbError>,
) -> Result<(BootControlBlock, BcbCopy), BcbError> {
    match (copy0, copy1) {
        (Ok(a), Ok(b)) => {
            if a.seq == b.seq {
                // Tie: pick copy 0 deterministically, documented above.
                Ok((a, BcbCopy::Copy1))
            } else if seq_is_newer(a.seq, b.seq) {
                Ok((a, BcbCopy::Copy1))
            } else {
                Ok((b, BcbCopy::Copy0))
            }
        }
        (Ok(a), Err(_)) => Ok((a, BcbCopy::Copy1)),
        (Err(_), Ok(b)) => Ok((b, BcbCopy::Copy0)),
        (Err(_), Err(_)) => Err(BcbError::BothCopiesInvalid),
    }
}

/// OTA-3: encode `block` for writing to the stale copy, bumping `seq`
/// (wrapping) so the new sector is unambiguously the newer one on the next
/// `read_pair`. Returns the 512-byte sector and the LBA to write it to.
/// `block` should be the chosen block from `read_pair` after any mutation
/// (`stage`/`confirm`/`choose`'s `writeback`) has been applied to it —
/// those mutators leave `seq`/`flags` untouched, so this is the single
/// place `seq` advances.
pub fn write_target(block: BootControlBlock, stale: BcbCopy) -> ([u8; 512], u64) {
    let mut next = block;
    next.seq = block.seq.wrapping_add(1);
    (next.encode(), stale.lba())
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct BootDecision {
    /// Slot whose header LBA the skeleton should load.
    pub slot: u8,
    /// Header LBA of that slot.
    pub header_lba: u64,
    /// `true` when this boot is a probationary boot of a pending slot.
    pub probationary: bool,
    /// `true` when this decision rolled back an exhausted pending slot.
    pub rolled_back: bool,
    /// Block to write back to the BCB sector (`tries/boot_counter` moved).
    pub writeback: BootControlBlock,
}

/// IEEE CRC-32 (zlib polynomial 0xEDB88320, reflected) — table-driven but
/// const-computed so the module stays dependency-free in both crates.
const fn crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static CRC32_TABLE: [u32; 256] = crc32_table();

pub fn crc32(bytes: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in bytes {
        c = CRC32_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

fn read_u32_le(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

impl BootControlBlock {
    /// The factory block written by the packer for a fresh A/B image:
    /// slot A active at version 1, nothing pending.
    pub fn initial() -> Self {
        BootControlBlock {
            active_slot: SLOT_A,
            pending_slot: SLOT_NONE,
            tries_remaining: 0,
            slot_version: [1, 0],
            boot_counter: 0,
            seq: 0,
            flags: 0,
        }
    }

    /// Always writes format v2 (see the module-level OTA-3 comment). There
    /// is no remaining path in this file that emits a v1 sector — v1 is a
    /// read-only migration format, never written again once OTA-3 software
    /// is running.
    pub fn encode(&self) -> [u8; 512] {
        let mut out = [0u8; 512];
        out[0..4].copy_from_slice(&BCB_MAGIC.to_le_bytes());
        out[4] = BCB_FORMAT_VERSION;
        out[5] = self.active_slot;
        out[6] = self.pending_slot;
        out[7] = self.tries_remaining;
        out[8..12].copy_from_slice(&self.slot_version[0].to_le_bytes());
        out[12..16].copy_from_slice(&self.slot_version[1].to_le_bytes());
        out[16..20].copy_from_slice(&self.boot_counter.to_le_bytes());
        out[20..24].copy_from_slice(&self.seq.to_le_bytes());
        out[24] = self.flags;
        let crc = crc32(&out[..CRC_COVERED_V2]);
        out[CRC_OFFSET_V2..CRC_OFFSET_V2 + 4].copy_from_slice(&crc.to_le_bytes());
        out
    }

    fn validate_slot_fields(active_slot: u8, pending_slot: u8) -> Result<(), BcbError> {
        if active_slot > SLOT_B {
            return Err(BcbError::BadSlotFields);
        }
        if pending_slot != SLOT_NONE && pending_slot > SLOT_B {
            return Err(BcbError::BadSlotFields);
        }
        // A pending slot equal to the active slot is incoherent; so is a
        // pending slot with zero tries that was never rolled back.
        if pending_slot != SLOT_NONE && pending_slot == active_slot {
            return Err(BcbError::BadSlotFields);
        }
        Ok(())
    }

    /// Accepts both a v1 sector (`format_version==1`, migration: decodes with
    /// `seq=0, flags=0`) and a v2 sector (`format_version==2`). Any other
    /// `format_version`, or a CRC mismatch under whichever layout that
    /// version implies, is still an error.
    pub fn decode(sector: &[u8; 512]) -> Result<Self, BcbError> {
        if read_u32_le(sector, 0) != BCB_MAGIC {
            return Err(BcbError::BadMagic);
        }
        match sector[4] {
            BCB_FORMAT_VERSION_V1 => {
                if crc32(&sector[..CRC_COVERED_V1]) != read_u32_le(sector, CRC_OFFSET_V1) {
                    return Err(BcbError::BadCrc);
                }
                let active_slot = sector[5];
                let pending_slot = sector[6];
                Self::validate_slot_fields(active_slot, pending_slot)?;
                Ok(BootControlBlock {
                    active_slot,
                    pending_slot,
                    tries_remaining: sector[7],
                    slot_version: [read_u32_le(sector, 8), read_u32_le(sector, 12)],
                    boot_counter: read_u32_le(sector, 16),
                    seq: 0,
                    flags: 0,
                })
            }
            BCB_FORMAT_VERSION => {
                if crc32(&sector[..CRC_COVERED_V2]) != read_u32_le(sector, CRC_OFFSET_V2) {
                    return Err(BcbError::BadCrc);
                }
                let active_slot = sector[5];
                let pending_slot = sector[6];
                Self::validate_slot_fields(active_slot, pending_slot)?;
                Ok(BootControlBlock {
                    active_slot,
                    pending_slot,
                    tries_remaining: sector[7],
                    slot_version: [read_u32_le(sector, 8), read_u32_le(sector, 12)],
                    boot_counter: read_u32_le(sector, 16),
                    seq: read_u32_le(sector, 20),
                    flags: sector[24],
                })
            }
            _ => Err(BcbError::BadVersion),
        }
    }

    pub fn header_lba(slot: u8) -> u64 {
        if slot == SLOT_B {
            SLOT_B_HDR_LBA
        } else {
            SLOT_A_HDR_LBA
        }
    }

    /// Kernel doorbell: a candidate was staged into `slot` with manifest
    /// `version` — arm probation.
    pub fn stage(&self, slot: u8, version: u32) -> Self {
        let mut next = *self;
        next.pending_slot = slot;
        next.tries_remaining = TRIES_DEFAULT;
        next.slot_version[slot as usize] = version;
        next
    }

    /// OTA-3: like `stage()`, but refuses to stage onto the currently
    /// active slot — that was previously silently allowed, and is
    /// nonsensical (APPX v02): there is nothing to roll back TO.
    pub fn try_stage(&self, slot: u8, version: u32) -> Result<Self, BcbError> {
        if slot == self.active_slot {
            return Err(BcbError::BadSlotFields);
        }
        Ok(self.stage(slot, version))
    }

    /// OTA-3: force the next `choose()` to roll back immediately, without
    /// touching which slot is pending. The kernel's health gate
    /// (`src/kernel/ota_probation.rs`, OTA-5b) calls it to reject a
    /// candidate that failed its probation window — via
    /// `ota_doorbell::abandon_pending_bcb` / `ota_bcb_io::update`, which
    /// writes it durably to the stale copy (write + flush) before the
    /// kernel persists and resets — so the very next boot sees
    /// `tries_remaining == 0` and rolls back to `active_slot`.
    pub fn abandon(&self) -> Self {
        let mut next = *self;
        next.tries_remaining = 0;
        next
    }

    // TODO(OTA-11): `fallback_decision(&self, failed_slot: u8) ->
    // Option<BootDecision>` — "the chosen slot failed to even load, try the
    // other one." Deliberately not implemented here: its exact semantics
    // (does the skeleton call this instead of `choose()`, or after a
    // `choose()` whose target then failed to parse/verify? does a fallback
    // from a probationary pending slot count as a rollback for `writeback`
    // purposes, or does it need its own BootDecision variant distinct from
    // `rolled_back`? what happens if the fallback target *also* fails —
    // is a second call expected, or must this return None to signal "no
    // more fallbacks"?) depend on how OTA-11 structures the skeleton's
    // image-load-failure detection, which does not exist yet. Guessing the
    // shape now risks baking in a BootDecision contract OTA-11 would then
    // have to work around rather than design cleanly. See task-3 report
    // for the judgment call.

    /// Kernel doorbell: the pending slot booted healthy — make it active.
    /// If nothing is pending this is a no-op confirm of the active slot.
    pub fn confirm(&self) -> Self {
        let mut next = *self;
        if next.pending_slot != SLOT_NONE {
            next.active_slot = next.pending_slot;
        }
        next.pending_slot = SLOT_NONE;
        next.tries_remaining = 0;
        next
    }

    /// Skeleton per-boot decision, including the tries write-back.
    pub fn choose(&self) -> BootDecision {
        let mut next = *self;
        next.boot_counter = next.boot_counter.wrapping_add(1);
        if self.pending_slot != SLOT_NONE {
            if self.tries_remaining > 0 {
                next.tries_remaining = self.tries_remaining - 1;
                return BootDecision {
                    slot: self.pending_slot,
                    header_lba: Self::header_lba(self.pending_slot),
                    probationary: true,
                    rolled_back: false,
                    writeback: next,
                };
            }
            // Probation expired without confirm: roll back.
            next.pending_slot = SLOT_NONE;
            next.tries_remaining = 0;
            return BootDecision {
                slot: self.active_slot,
                header_lba: Self::header_lba(self.active_slot),
                probationary: false,
                rolled_back: true,
                writeback: next,
            };
        }
        BootDecision {
            slot: self.active_slot,
            header_lba: Self::header_lba(self.active_slot),
            probationary: false,
            rolled_back: false,
            writeback: next,
        }
    }
}
