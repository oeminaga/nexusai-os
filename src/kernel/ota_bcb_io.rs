//! Shared BCB read / modify / durable-write over a C-BLK medium (I2, final
//! whole-branch review of gap-ota-real-media, 2026-10-10).
//!
//! Every kernel-side access to the mirrored boot-control block goes
//! through this module:
//! - `ota_doorbell::deliver` (stage),
//! - `ota_doorbell::confirm_pending_boot` (confirm),
//! - `ota_doorbell::read_bcb_for_reconcile` (boot-time read), and
//! - `ota_probation`'s reject path (abandon, via
//!   `ota_doorbell::abandon_pending_bcb`).
//!
//! Before this module existed, `ota_probation::abandon_bcb` carried a third
//! hand-copied read-pair / write-target path. In the copy it lost the
//! EFS2-overlap guard (`ota_doorbell::ota_window_overlaps_fs`, gap review
//! N1) that the confirm path applies, so a reject on a legacy base-0 QEMU
//! volume could write a BCB sector into a live filesystem log. No BCB
//! writer called `BlockDevice::flush()` before the reset that follows, even
//! though design D3 orders "abandon → flush → persist → reset" and
//! "confirm → BCB → flush". `flush()` had no production caller at all.
//!
//! Every write here is durable: write the stale copy (`bootctl::write_target`,
//! so a torn write never touches the newest valid copy), then
//! `BlockDevice::flush()`. On DWMMC that polls CMD13 until the card is
//! back in `tran` with `READY_FOR_DATA`. On virtio-blk it is a correct no-op,
//! because the device runs write-through (see `block_dev.rs`).
//!
//! Pure apart from the `&dyn BlockDevice` it is handed. It depends only on
//! the `block_dev` trait and the `boot_control` format and has no
//! `crate::` imports, so the host test crate mounts it against a mock
//! medium. `super::` paths resolve both in place (`crate::kernel`) and in
//! the test crate's wrapper module. The EFS2-overlap check is real I/O
//! (`fs::virtio_region()`), so the caller computes it and passes the
//! result in.

use super::block_dev::{BlkError, BlockDevice};
use super::boot_control::{self, BcbCopy, BcbError, BootControlBlock};

/// Decode one copy. An unreadable sector counts as an invalid copy, not a
/// hard error: `read_pair` already has a total both-invalid answer, and a
/// transient fault on one mirror must not mask a healthy sibling.
fn read_copy(medium: &dyn BlockDevice, lba: u64) -> Result<BootControlBlock, BcbError> {
    read_copy_probed(medium, lba).0
}

/// What one copy's read actually did. `read_copy` folds a failed read into
/// `BadMagic`, which is right for picking a copy but hides the cause.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum CopyOutcome {
    Decoded,
    ReadFailed(BlkError),
    Invalid(BcbError),
}

/// Diagnostic record of one copy's read (board 2026-11-01: boot printed
/// `verdict=bcb_invalid` with `data_errors=0` while `ota bcb` later decoded
/// both copies fine on the same boot). `head` is what the read delivered and
/// `buf_addr` is the destination, because the read DMAs into this stack
/// buffer and its cache-line offset differs between call sites.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct CopyProbe {
    pub lba: u64,
    pub outcome: CopyOutcome,
    pub head: [u8; 8],
    pub buf_addr: usize,
}

fn read_copy_probed(
    medium: &dyn BlockDevice,
    lba: u64,
) -> (Result<BootControlBlock, BcbError>, CopyProbe) {
    let mut sector = [0u8; 512];
    let read = medium.read_blocks(lba, &mut sector);
    let mut head = [0u8; 8];
    head.copy_from_slice(&sector[..8]);
    let (result, outcome) = match read {
        Ok(()) => {
            let decoded = BootControlBlock::decode(&sector);
            let outcome = match decoded {
                Ok(_) => CopyOutcome::Decoded,
                Err(e) => CopyOutcome::Invalid(e),
            };
            (decoded, outcome)
        }
        Err(e) => (Err(BcbError::BadMagic), CopyOutcome::ReadFailed(e)),
    };
    let probe = CopyProbe {
        lba,
        outcome,
        head,
        buf_addr: sector.as_ptr() as usize,
    };
    (result, probe)
}

/// [`read_pair`] that also reports what each copy's read did, for the
/// boot-time `bcb_invalid` diagnostic.
pub fn read_pair_probed(
    medium: &dyn BlockDevice,
) -> (
    Result<(BootControlBlock, BcbCopy), BcbError>,
    [CopyProbe; 2],
) {
    let (copy0, probe0) = read_copy_probed(medium, boot_control::BCB_LBA);
    let (copy1, probe1) = read_copy_probed(medium, boot_control::BCB_MIRROR_LBA);
    (boot_control::read_pair(copy0, copy1), [probe0, probe1])
}

/// Read both mirrored copies and pick the newest valid one, naming the
/// stale copy (the next write's target). `Err(BothCopiesInvalid)` when
/// neither decodes.
pub fn read_pair(medium: &dyn BlockDevice) -> Result<(BootControlBlock, BcbCopy), BcbError> {
    let copy0 = read_copy(medium, boot_control::BCB_LBA);
    let copy1 = read_copy(medium, boot_control::BCB_MIRROR_LBA);
    boot_control::read_pair(copy0, copy1)
}

/// [`read_pair`], falling back to `(BootControlBlock::initial(), Copy1)`
/// when both copies are invalid. A fresh scratch disk is all zeros, so it
/// reads `BadMagic` on both copies. `initial()`'s active = A matches
/// `ota::init_boot(Slot::A)` and the skeleton's own slot-A fallback.
/// `Copy1` matches `read_pair`'s v1-migration precedent: the mirror sector
/// is claimed by the first write. Used by the stage and confirm paths,
/// which rewrite pending/active coherently. Never used by abandon (see
/// [`OnBothInvalid`]).
pub fn read_pair_or_initial(medium: &dyn BlockDevice) -> (BootControlBlock, BcbCopy) {
    read_pair(medium).unwrap_or((BootControlBlock::initial(), BcbCopy::Copy1))
}

/// Which step of a durable BCB write failed.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum BcbWriteError {
    /// The sector write itself failed. Nothing is known to have landed.
    Write(BlkError),
    /// The write returned but the flush did not, so durability is unknown.
    Flush(BlkError),
}

/// Encode `block` for the stale copy (bumping `seq`), write only that LBA,
/// then flush. The sibling copy, still the newest valid one as of the
/// `read_pair` that produced `stale`, is never touched.
pub fn write_durable(
    medium: &dyn BlockDevice,
    block: BootControlBlock,
    stale: BcbCopy,
) -> Result<(), BcbWriteError> {
    let (sector, lba) = boot_control::write_target(block, stale);
    medium
        .write_blocks(lba, &sector)
        .map_err(BcbWriteError::Write)?;
    medium.flush().map_err(BcbWriteError::Flush)
}

/// What [`update`] does when neither BCB copy decodes.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum OnBothInvalid {
    /// Rebuild from `BootControlBlock::initial()` (see
    /// [`read_pair_or_initial`]). The historical confirm-path behaviour.
    UseInitial,
    /// Write nothing. Abandon must not invent a BCB: `initial().abandon()`
    /// would publish a block whose pending/active fields the kernel never
    /// observed. With both copies unreadable the skeleton already boots its
    /// slot-A fallback, so there is nothing left to abandon.
    Skip,
}

/// Outcome of one [`update`] (read, mutate, durable write).
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum BcbUpdateOutcome {
    /// Written to the stale copy and flushed.
    Written,
    /// No boot medium at all (legacy disk-less QEMU). Nothing to write.
    NoMedium,
    /// The OTA window overlaps the mounted EFS2 region on this medium.
    /// Refused before any read or write (gap review 2026-10-10, N1).
    OverlapsFilesystem,
    /// Both copies invalid under `OnBothInvalid::Skip`. Nothing written.
    Unreadable,
    /// The write or the flush failed.
    Failed(BcbWriteError),
}

impl BcbUpdateOutcome {
    /// 4-bit code for audit records (`ota_health::ProbationAuditEvent`),
    /// so the audit chain can tell a reject whose abandon landed from one
    /// whose abandon was skipped or failed. Codes are append-only: never
    /// renumber.
    #[must_use]
    pub const fn audit_nibble(self) -> u8 {
        match self {
            BcbUpdateOutcome::Written => 1,
            BcbUpdateOutcome::NoMedium => 2,
            BcbUpdateOutcome::OverlapsFilesystem => 3,
            BcbUpdateOutcome::Unreadable => 4,
            BcbUpdateOutcome::Failed(BcbWriteError::Write(_)) => 5,
            BcbUpdateOutcome::Failed(BcbWriteError::Flush(_)) => 6,
        }
    }

    /// efs2 gate review M-1 (2026-11-27): whether a `confirm()` update left
    /// the BCB showing the running slot as confirmed — written, or no medium
    /// at all (nothing on a disk-less boot gated the EFS2 migration on the
    /// BCB).  Every other outcome leaves the BCB on probation: the next
    /// boot's gate still defers, so the kernel must not lift the deferral
    /// for this boot either (a `format fs CONFIRM` would write v6 while a
    /// rollback to an older kernel is still possible) nor say the volume
    /// "migrates at the next boot".
    #[must_use]
    pub const fn confirm_landed(self) -> bool {
        matches!(self, BcbUpdateOutcome::Written | BcbUpdateOutcome::NoMedium)
    }
}

/// The one read-modify-durable-write path for a BCB transition
/// (`confirm()`, `abandon()`).
///
/// `overlaps_fs` is the caller's `ota_window_overlaps_fs()`, the guard
/// abandon used to skip. It is checked before the medium is read at all.
pub fn update(
    medium: Option<&dyn BlockDevice>,
    overlaps_fs: bool,
    on_both_invalid: OnBothInvalid,
    mutate: impl FnOnce(BootControlBlock) -> BootControlBlock,
) -> BcbUpdateOutcome {
    let Some(medium) = medium else {
        return BcbUpdateOutcome::NoMedium;
    };
    if overlaps_fs {
        return BcbUpdateOutcome::OverlapsFilesystem;
    }
    let (block, stale) = match (read_pair(medium), on_both_invalid) {
        (Ok(pair), _) => pair,
        (Err(_), OnBothInvalid::UseInitial) => (BootControlBlock::initial(), BcbCopy::Copy1),
        (Err(_), OnBothInvalid::Skip) => return BcbUpdateOutcome::Unreadable,
    };
    match write_durable(medium, mutate(block), stale) {
        Ok(()) => BcbUpdateOutcome::Written,
        Err(e) => BcbUpdateOutcome::Failed(e),
    }
}
