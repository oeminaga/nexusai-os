// src/kernel/ota_doorbell_plan.rs — pure write-planning for the OTA doorbell
//
// RFC 0002 Phase 3 (kernel doorbell, 2026-08-13): every piece of doorbell
// logic that does NOT touch hardware lives here so the host test suite can
// include this file via `#[path]` and pin the arithmetic — the same
// dependency-light contract `ota_artifact.rs` and the skeleton's
// `bootctl.rs` follow.  No `crate::` imports, no allocation, no I/O; the
// I/O half is `ota_doorbell.rs`.

/// Hard cap on a fetched OTA image.  The A/B slot stride is 32 MiB
/// (`bootctl.rs`: slot A header LBA 16384, slot B header LBA 81920 → 65536
/// sectors apart); capping at one sector under the full stride keeps a
/// full-sector margin so a staged image can never bleed into the
/// neighbouring slot's header even with the final-sector zero-padding
/// applied.  On RK3588 the image blob is the signed header + kernel
/// produced by `tools/sign_boot_image.py` (a few MiB in practice), so this
/// cap is generous; it exists to bound the HTTP fetch buffer (allocated
/// with `try_reserve`, fail-clean on OOM).
// OTA-7 (2026-10-10): derived from the real slot stride (`OTA_SLOT_STRIDE_SECTORS`,
// defined further below in this file) minus one sector's margin, instead of a
// hand-picked 31 MiB literal that could silently drift out of sync with the
// actual 32 MiB slot geometry.  The one-sector margin exists so the final
// sector's zero-padding (`plan_slot_write`'s `padded_len` rounds the image up
// to a whole number of sectors) can never bleed into the next slot's header —
// same rationale the original comment documented, now expressed as arithmetic
// instead of a literal.  `OTA_SLOT_STRIDE_SECTORS` (65536) * `SECTOR_BYTES`
// (512) = 32 MiB; minus one `SECTOR_BYTES` = 32 MiB - 512 B.
pub const MAX_OTA_IMAGE_BYTES: usize =
    (OTA_SLOT_STRIDE_SECTORS as usize) * SECTOR_BYTES - SECTOR_BYTES;

/// Sectors per bulk virtio-blk write round-trip (32 KiB).  Matches the
/// chunking `ota_doorbell::write_slot_image` feeds to
/// `blk_virtio::write_blocks`; large enough to amortise VMEXITs, small
/// enough that the bounce-buffer copy stays cheap.
pub const IMAGE_WRITE_CHUNK_SECTORS: usize = 64;

pub const SECTOR_BYTES: usize = 512;

/// Why a candidate image was refused before any signature verification ran.
/// These are structural rejects (size/shape), distinct from the
/// cryptographic rejects `ota::OtaError` reports.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ImageRejection {
    /// Zero-length image — a slot with no header is never bootable.
    Empty,
    /// Exceeds [`MAX_OTA_IMAGE_BYTES`].
    TooLarge,
    /// Fetched byte count disagrees with the manifest's `image_len` field.
    LengthMismatch,
}

impl ImageRejection {
    pub fn as_str(self) -> &'static str {
        match self {
            ImageRejection::Empty => "image empty",
            ImageRejection::TooLarge => "image exceeds the 32 MiB (less one sector) OTA slot cap",
            ImageRejection::LengthMismatch => "image length disagrees with manifest",
        }
    }
}

/// The write geometry for one candidate-slot image: how many sectors the
/// zero-padded image occupies and how many bulk round-trips that takes.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct SlotWritePlan {
    /// Total 512-byte sectors written (image bytes zero-padded up).
    pub total_sectors: usize,
    /// `total_sectors * SECTOR_BYTES` — the padded byte count.
    pub padded_len: usize,
    /// Number of [`IMAGE_WRITE_CHUNK_SECTORS`]-sized bulk writes.
    pub chunks: usize,
}

/// Sectors needed to hold `len` bytes, rounding up.  Callers guarantee
/// `len > 0` (empty images are rejected by [`plan_slot_write`] first).
pub fn sectors_for_bytes(len: usize) -> usize {
    len.div_ceil(SECTOR_BYTES)
}

/// Validate the fetched image against the manifest and the size cap, then
/// compute the write geometry.  Checked BEFORE `ota::verify_artifact` runs
/// so an oversized fetch dies before any crypto work — the signature check
/// would reject it anyway via `image_sha256`, but burning SHA-256 over 31+
/// MiB of garbage first is wasted work on a 1.8 GHz Cortex-A72.
pub fn plan_slot_write(
    image_len: usize,
    manifest_image_len: u64,
) -> Result<SlotWritePlan, ImageRejection> {
    if image_len == 0 {
        return Err(ImageRejection::Empty);
    }
    if image_len > MAX_OTA_IMAGE_BYTES {
        return Err(ImageRejection::TooLarge);
    }
    if manifest_image_len != image_len as u64 {
        return Err(ImageRejection::LengthMismatch);
    }
    let total_sectors = sectors_for_bytes(image_len);
    Ok(SlotWritePlan {
        total_sectors,
        padded_len: total_sectors * SECTOR_BYTES,
        chunks: total_sectors.div_ceil(IMAGE_WRITE_CHUNK_SECTORS),
    })
}

/// Map an `ota::Slot` discriminant (A = 0, B = 1 — `repr(u8)` in ota.rs)
/// onto the bootctl slot numbering (`SLOT_A`/`SLOT_B`).  Returns `None` for
/// any out-of-range value so the doorbell fails closed instead of writing
/// slot A on corrupted state.
pub fn bcb_slot_for(candidate: u8) -> Option<u8> {
    // Kept as literals (not bootctl::SLOT_A) so this module stays free of
    // imports; both constants are 0/1 by the bootctl.rs layout contract.
    match candidate {
        0 => Some(0),
        1 => Some(1),
        _ => None,
    }
}

/// Byte span of bulk-write chunk `chunk_index` within the ZERO-PADDED image:
/// `(sector_offset_from_slot_base, padded_byte_len)`.  All chunks except the
/// last are exactly `IMAGE_WRITE_CHUNK_SECTORS` sectors; the last carries
/// the remainder including the final-sector zero padding.  Callers must
/// pass `chunk_index < plan.chunks` — the arithmetic is unchecked beyond
/// that (totality here would hide a doorbell bug).
pub fn chunk_span(plan: &SlotWritePlan, chunk_index: usize) -> (usize, usize) {
    let sector_offset = chunk_index * IMAGE_WRITE_CHUNK_SECTORS;
    let remaining_sectors = plan.total_sectors - sector_offset;
    let chunk_sectors = remaining_sectors.min(IMAGE_WRITE_CHUNK_SECTORS);
    (sector_offset, chunk_sectors * SECTOR_BYTES)
}

/// Validate an HTTP request path for the doorbell fetch: must be absolute
/// (`/…`), printable ASCII, and free of CR/LF/NUL so it cannot inject
/// headers into the request line (same injection class weather.rs's
/// `validate_host` guards against for the Host header).
pub fn valid_http_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 256
        && path.starts_with('/')
        && path.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

// ── OTA window vs EFS2 region (gap review 2026-10-10, N1) ─────────────────
//
// On QEMU the kernel FS (EFS2) and the A/B OTA window share ONE virtio-blk
// device.  Until 2026-10-10 the FS claimed the whole device from LBA 0
// while the doorbell wrote the BCB at LBA 16383 (and, since OTA-3, its
// mirror at 16382) and slot images at 16384 / 81920 — straight through the
// EFS2 metadata log and data area (the Makefile comment claiming the QEMU
// FS was RAM-backed was false).  The constants below mirror the skeleton's
// `bootctl.rs` (single source for the LBAs; `window_matches_bootctl` in the
// host suite pins the agreement) so
// the FS can place its region AFTER the window and the doorbell can refuse
// to write into a mounted region.  On RK3588 the FS lives at 4 GiB on the
// microSD (`fs::FS_SD_BASE_LBA`), far above the window, so nothing changes
// there.

/// First sector of the OTA window: the boot-control block's MIRROR copy
/// (`bootctl::BCB_MIRROR_LBA` = `bootctl::OTA_WINDOW_START_LBA`), the
/// lowest sector the doorbell ever writes. Since OTA-3/4b the very first
/// BCB write on a fresh disk lands there, one sector below copy 0
/// (`BCB_LBA`, 16383). This constant still said 16383 until the final
/// whole-branch review (2026-10-10, minor finding), which left the overlap
/// guard one sector short. Three constants name this boundary
/// independently: this one, `bootctl::OTA_WINDOW_START_LBA` and
/// `block_dev::OTA_WINDOW_START_LBA` (the C-BLK write fence). No task owns
/// folding them into one definition, so `window_matches_bootctl` in the
/// host suite pins all three equal, along with `OTA_WINDOW_HI_LBA ==
/// bootctl::OTA_WINDOW_END_LBA`.
pub const OTA_WINDOW_LO_LBA: u64 = 16382;
/// Slot A header LBA (8 MiB).
pub const OTA_SLOT_A_HDR_LBA: u64 = 16384;
/// Slot B header LBA (40 MiB).
pub const OTA_SLOT_B_HDR_LBA: u64 = 81920;
/// Slot stride in sectors (32 MiB).
pub const OTA_SLOT_STRIDE_SECTORS: u64 = OTA_SLOT_B_HDR_LBA - OTA_SLOT_A_HDR_LBA;
/// One past the last sector of slot B (72 MiB): the first LBA an EFS2
/// region may start at on a shared device.
pub const OTA_WINDOW_HI_LBA: u64 = OTA_SLOT_B_HDR_LBA + OTA_SLOT_STRIDE_SECTORS;

/// True when `[base, base + sectors)` intersects the OTA window.  An empty
/// region never overlaps.
pub fn region_overlaps_ota_window(base: u64, sectors: u64) -> bool {
    if sectors == 0 {
        return false;
    }
    let end = base.saturating_add(sectors);
    base < OTA_WINDOW_HI_LBA && end > OTA_WINDOW_LO_LBA
}

/// Where a fresh EFS2 region should start on a device that also carries
/// the OTA window: after the window when at least `min_region_sectors`
/// remain, else LBA 0 (small dev disks — the doorbell then refuses OTA
/// writes, see [`region_overlaps_ota_window`]).
pub fn efs2_base_for_shared_disk(capacity_sectors: u64, min_region_sectors: u64) -> u64 {
    if capacity_sectors >= OTA_WINDOW_HI_LBA.saturating_add(min_region_sectors) {
        OTA_WINDOW_HI_LBA
    } else {
        0
    }
}

/// True when a compile-time/boot-time blob LBA (the staged LLM/planner/TTS
/// disk-blob offsets resolved by `build.rs` from `NEXUSAI_*_BLOB_LBA`) falls
/// inside the OTA window and would collide with the BCB or a slot image.
///
/// `build.rs` cannot call into this module directly -- it is a separate
/// pre-build process, not linked against the kernel crate -- so it carries
/// its own copy of the `OTA_WINDOW_HI_LBA` constant with a comment
/// cross-referencing this one; the two must be kept in sync by hand (gap
/// review 2026-10-10, OTA-6). This function is for callers that CAN link
/// against `ota_doorbell_plan` directly: any future kernel-side runtime
/// validation of a resolved blob LBA, and the host test suite that pins
/// the arithmetic both copies share.
pub fn blob_lba_conflicts_with_window(blob_lba: u64) -> bool {
    blob_lba != 0 && blob_lba < OTA_WINDOW_HI_LBA
}
