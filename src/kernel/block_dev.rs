//! C-BLK: one block-device seam for everything that writes the boot medium
//! (OTA-1, 2026-10-10 — gap-ota-real-media, D1).
//!
//! Today `ota_doorbell`, `fs::disk_read`/`disk_write` and (eventually)
//! FAULT's reset-reason sector each hand-roll their own
//! `#[cfg(feature = "blk-tf-sdmmc")]` branch between `blk_virtio` and
//! `blk_dwmmc`. This module is the single switch: it depends only on
//! `crate::drivers::{blk_virtio, blk_dwmmc}` (no `crate::kernel::*`), which
//! is also what keeps it host-mountable against the mock drivers in
//! `tests/kernel_unit_tests.rs` without dragging in the rest of the kernel.
//!
//! Callers today: every OTA boot-medium access — `ota_doorbell.rs`
//! (candidate-slot write/read-back, `boot_medium()` selection) and
//! `ota_bcb_io.rs` (the shared BCB read / durable-write path, the only
//! production caller of `flush()`), OTA-4b and the final whole-branch
//! review's I2 (2026-10-10). EFS2 (`fs::disk_read`/`disk_write`) and
//! FAULT's reset-reason sector still hand-roll their own driver calls and
//! may migrate later (see the design doc's rejected-alternatives list for
//! why `ota_doorbell.rs` must not grow its own `#[cfg]` branch instead).

#[cfg(any(feature = "blk-tf-sdmmc", test))]
use crate::drivers::blk_dwmmc;
use crate::drivers::blk_virtio;

/// Every transfer on every backing medium is a whole number of these.
pub const SECTOR_BYTES: usize = 512;

/// The write-fence boundary used by [`boot_medium`]'s [`FencedDevice`].
///
/// 16382 is the BCB **mirror** sector (`boot_control::BCB_MIRROR_LBA`,
/// design doc D4, copy 1 of the mirrored BCB — live since OTA-3/4b: on a
/// fresh disk the doorbell's first BCB write lands there), one sector
/// below copy 0 (`BCB_LBA`, 16383) and so the lowest sector any OTA write
/// may touch. The RKNS skeleton image (sector 64) and BL31 (sector 8192)
/// sit below it, and a stray write anywhere in that low region bricks the
/// board with no watchdog recovery (D1). Kept as a local literal rather
/// than an import of `boot_control::OTA_WINDOW_START_LBA` because this
/// module must stay free of `crate::kernel` imports (host mount against
/// the mock drivers); the host test `window_matches_bootctl` pins it equal
/// to that constant and to `ota_doorbell_plan::OTA_WINDOW_LO_LBA` (final
/// whole-branch review, 2026-10-10 — no task owns consolidating the three).
pub const OTA_WINDOW_START_LBA: u64 = 16382;

/// Errors a [`BlockDevice`] implementation can report.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BlkError {
    /// The underlying driver reported a transfer fault. Both `blk_virtio`
    /// and `blk_dwmmc` return a bare `Result<(), ()>` today, so every
    /// driver-level `Err(())` maps here.
    Io,
    /// Reserved for a driver that can distinguish a timeout from a hard
    /// I/O fault. Neither driver does yet.
    Timeout,
    /// The request's `[lba, lba + sectors)` range runs past
    /// `capacity_sectors()`, or (via [`FencedDevice`]) the boot-medium
    /// write fence rejected a write below [`OTA_WINDOW_START_LBA`].
    OutOfRange,
    /// `init()` on the underlying driver failed — no card/device present.
    NotPresent,
}

/// Which physical medium a [`BlockDevice`] talks to. Exists so callers can
/// log and choose layout policy (e.g. EFS2's region-base choice) without
/// downcasting the trait object.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MediumKind {
    VirtioBlk,
    DwmmcSd,
}

/// The one seam every writer of the boot medium goes through.
pub trait BlockDevice: Sync {
    /// `buf.len()` must be a non-zero multiple of [`SECTOR_BYTES`].
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlkError>;
    /// `buf.len()` must be a non-zero multiple of [`SECTOR_BYTES`].
    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlkError>;
    /// Returns only when every completed write is durable on the medium.
    fn flush(&self) -> Result<(), BlkError>;
    /// Trustworthy for WRITERS (DWMMC: CSD-decoded via
    /// `blk_dwmmc::real_capacity_sectors`, never the 2 TiB read floor at
    /// `blk_dwmmc::capacity_sectors`).
    fn capacity_sectors(&self) -> Option<u64>;
    fn kind(&self) -> MediumKind;
}

/// Validates `buf_len` is a non-zero multiple of [`SECTOR_BYTES`] and, when
/// `capacity` is known, that `[lba, lba + sectors)` stays in range. Shared
/// by both device impls below so the two backends apply the same rules.
fn check_range(buf_len: usize, lba: u64, capacity: Option<u64>) -> Result<u64, BlkError> {
    if buf_len == 0 || !buf_len.is_multiple_of(SECTOR_BYTES) {
        return Err(BlkError::Io);
    }
    let sectors = (buf_len / SECTOR_BYTES) as u64;
    if let Some(cap) = capacity {
        if lba.checked_add(sectors).is_none_or(|end| end > cap) {
            return Err(BlkError::OutOfRange);
        }
    }
    Ok(sectors)
}

/// Zero-sized wrapper over the free functions in `crate::drivers::blk_virtio`.
pub struct VirtioBlkDevice;

pub static VIRTIO_BLK: VirtioBlkDevice = VirtioBlkDevice;

impl BlockDevice for VirtioBlkDevice {
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlkError> {
        if !blk_virtio::init() {
            return Err(BlkError::NotPresent);
        }
        check_range(buf.len(), lba, blk_virtio::capacity_sectors())?;
        let lba = usize::try_from(lba).map_err(|_| BlkError::OutOfRange)?;
        blk_virtio::read_blocks(lba, buf).map_err(|()| BlkError::Io)
    }

    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlkError> {
        if !blk_virtio::init() {
            return Err(BlkError::NotPresent);
        }
        check_range(buf.len(), lba, blk_virtio::capacity_sectors())?;
        let lba = usize::try_from(lba).map_err(|_| BlkError::OutOfRange)?;
        blk_virtio::write_blocks(lba, buf).map_err(|()| BlkError::Io)
    }

    /// virtio-blk never negotiates `VIRTIO_BLK_F_FLUSH` (bit 9) — see the
    /// dated comment at the feature-negotiation call site in
    /// `blk_virtio::init_driver` (OTA-1, 2026-10-10). QEMU only turns on
    /// its host-side write cache when the guest acks that bit (virtio 1.2
    /// §5.2.3/§5.2.5), so the device runs write-through and every
    /// completed `write_blocks` call is already durable by the time it
    /// returns. `Ok(())` here is therefore not a stub — it is the correct
    /// flush for a write-through device.
    fn flush(&self) -> Result<(), BlkError> {
        if !blk_virtio::init() {
            return Err(BlkError::NotPresent);
        }
        Ok(())
    }

    fn capacity_sectors(&self) -> Option<u64> {
        blk_virtio::capacity_sectors()
    }

    fn kind(&self) -> MediumKind {
        MediumKind::VirtioBlk
    }
}

/// Zero-sized wrapper over the free functions in `crate::drivers::blk_dwmmc`.
/// Compiled under `blk-tf-sdmmc` (the real RK3588 boot-SD path) and under
/// `test` so the host suite can exercise it directly against the mock in
/// `tests/kernel_unit_tests.rs`.
#[cfg(any(feature = "blk-tf-sdmmc", test))]
pub struct DwmmcSdDevice;

#[cfg(any(feature = "blk-tf-sdmmc", test))]
pub static DWMMC_SD: DwmmcSdDevice = DwmmcSdDevice;

#[cfg(any(feature = "blk-tf-sdmmc", test))]
impl BlockDevice for DwmmcSdDevice {
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlkError> {
        if !blk_dwmmc::init() {
            return Err(BlkError::NotPresent);
        }
        check_range(buf.len(), lba, blk_dwmmc::real_capacity_sectors())?;
        let lba = usize::try_from(lba).map_err(|_| BlkError::OutOfRange)?;
        blk_dwmmc::read_blocks(lba, buf).map_err(|()| BlkError::Io)
    }

    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlkError> {
        if !blk_dwmmc::init() {
            return Err(BlkError::NotPresent);
        }
        // Writers must trust the CSD-decoded capacity, never the 2 TiB read
        // floor (`blk_dwmmc::real_capacity_sectors` doc, `fs.rs` disk_write
        // follows the same rule) — `None` means "capacity unknown", and an
        // unknown-capacity writer must refuse rather than guess.
        let capacity = blk_dwmmc::real_capacity_sectors().ok_or(BlkError::NotPresent)?;
        let sectors = check_range(buf.len(), lba, Some(capacity))?;
        let lba = usize::try_from(lba).map_err(|_| BlkError::OutOfRange)?;
        // [u8; 512] has alignment 1, so re-slicing a byte slice as
        // sector-array elements is sound without copying — exactly the
        // pattern `fs::disk_write` already uses for this same driver
        // (`fs.rs` DwmmcSd arm).
        debug_assert_eq!(sectors, (buf.len() / SECTOR_BYTES) as u64);
        let blocks = unsafe {
            core::slice::from_raw_parts(
                buf.as_ptr().cast::<[u8; SECTOR_BYTES]>(),
                buf.len() / SECTOR_BYTES,
            )
        };
        blk_dwmmc::write_blocks(lba, blocks).map_err(|()| BlkError::Io)
    }

    fn flush(&self) -> Result<(), BlkError> {
        // `blk_dwmmc::flush()` collapses two distinct causes into one
        // `Err(())`: no card present (`init()` false) vs. a present,
        // initialised card whose CMD13 `wait_ready()` poll timed out
        // (review finding, 2026-10-10). Check presence ourselves first so
        // the two map to the right `BlkError` variant per the task's rule
        // (failed `init()` -> `NotPresent`; any other driver fault ->
        // `Io`) instead of reporting a live but wedged card as absent.
        if !blk_dwmmc::init() {
            return Err(BlkError::NotPresent);
        }
        blk_dwmmc::flush().map_err(|()| BlkError::Io)
    }

    fn capacity_sectors(&self) -> Option<u64> {
        blk_dwmmc::real_capacity_sectors()
    }

    fn kind(&self) -> MediumKind {
        MediumKind::DwmmcSd
    }
}

/// Wraps a [`BlockDevice`] with the boot-medium write fence: any write
/// starting below [`OTA_WINDOW_START_LBA`] is refused as `OutOfRange`
/// before it ever reaches the inner driver. Reads, `flush` and
/// `capacity_sectors` pass straight through — the fence protects writes
/// only, matching the hazard it exists for (a stray *write* into the RKNS
/// skeleton/BL31 region).
pub struct FencedDevice<'a> {
    inner: &'a dyn BlockDevice,
}

impl<'a> FencedDevice<'a> {
    pub const fn new(inner: &'a dyn BlockDevice) -> Self {
        Self { inner }
    }
}

impl BlockDevice for FencedDevice<'_> {
    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlkError> {
        self.inner.read_blocks(lba, buf)
    }

    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlkError> {
        // The two per-card seed sectors (`device_seed::SEED_LBA`,
        // 2026-12-21) are the one exception below the window: exactly those
        // LBAs, one sector at a time.
        let seed_sector =
            crate::kernel::device_seed::SEED_LBA.contains(&lba) && buf.len() == SECTOR_BYTES;
        if lba < OTA_WINDOW_START_LBA && !seed_sector {
            return Err(BlkError::OutOfRange);
        }
        self.inner.write_blocks(lba, buf)
    }

    fn flush(&self) -> Result<(), BlkError> {
        self.inner.flush()
    }

    fn capacity_sectors(&self) -> Option<u64> {
        self.inner.capacity_sectors()
    }

    fn kind(&self) -> MediumKind {
        self.inner.kind()
    }
}

static FENCED_VIRTIO: FencedDevice<'static> = FencedDevice::new(&VIRTIO_BLK);

#[cfg(all(feature = "soc-rk3588", feature = "blk-tf-sdmmc"))]
static FENCED_DWMMC: FencedDevice<'static> = FencedDevice::new(&DWMMC_SD);

/// The medium the first stage actually boots from, wrapped in the
/// [`OTA_WINDOW_START_LBA`] write fence. `DwmmcSdDevice` under
/// `all(feature = "soc-rk3588", feature = "blk-tf-sdmmc")` (the real RK3588
/// boot-SD path); otherwise `VirtioBlkDevice` when `blk_virtio::init()`
/// succeeds; otherwise `None` (legacy disk-less QEMU).
pub fn boot_medium() -> Option<&'static dyn BlockDevice> {
    #[cfg(all(feature = "soc-rk3588", feature = "blk-tf-sdmmc"))]
    {
        if blk_dwmmc::init() {
            return Some(&FENCED_DWMMC);
        }
        return None;
    }
    #[cfg(not(all(feature = "soc-rk3588", feature = "blk-tf-sdmmc")))]
    {
        if blk_virtio::init() {
            Some(&FENCED_VIRTIO)
        } else {
            None
        }
    }
}
