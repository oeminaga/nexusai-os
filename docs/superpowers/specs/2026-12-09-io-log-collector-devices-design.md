# Interaction-log collector on any storage device — design

Date: 2026-12-09.  Status: approved by the owner ("please help" after the
marker-discovery recommendation, 2026-12-09).

## Why

Products will ship with an SSD (NVMe on M.2) or eMMC next to the boot SD
card, and the vendor's interaction-log collector belongs on that storage.
Until now the collector could only be an area of the boot medium.  The owner
asked for the kernel to be ready for every storage the products may carry.

## Goals

- The collector ring can live on the boot medium, an eMMC or an NVMe SSD.
- One image fits every hardware variant: the kernel finds the collector by
  the marker the vendor writes with `tools/iolog_tool.py mark`.
- A marker made for another sealing key (a foreign disk) is refused.
- Two or more marked devices: one is active, the others are standby; when
  the active one stops taking writes the log moves to the next standby and
  says so in a `collector-switch` row.
- No device works: the existing flag + temporary log (owner decision 4)
  applies unchanged.

## Non-goals

- RK3588 PCIe host bring-up (DesignWare controller, PHY, link training).
  The NVMe path works wherever PCI enumeration finds the drive (QEMU today);
  on the 5 Plus / Ultra / AI Station it waits for that driver.  The 5B has
  no M.2 M-key slot; its eMMC is the realistic second device there.
- USB disks plugged into the board (no USB mass-storage host driver).
- eMMC HS200/HS400 tuning: the collector uses the existing PIO path.

## Approaches considered

1. **Fixed per product** — build names device + LBA.  Predictable, but one
   image per hardware variant and no failover.
2. **Marker discovery (chosen)** — the kernel probes every storage device it
   has a driver for and uses the ones carrying a valid collector marker.
   One image for all variants, survives swapped drives, enables failover.
3. **Partition-type GUID** — needs a GPT parser on every device and gives
   nothing a marker does not.

## Design

- Marker version 3 for the collector: magic `NXIOBKR1`, version 3, region
  sectors, 16-byte key id = first 16 bytes of sha256(sealing public key), or
  zeros for a build with no sealing key.  The backup region keeps version 2.
  The key id stops an accidental foreign disk, not a deliberate one: the id
  is public, and someone able to plant a marker already has physical access
  (out of scope in SECURITY.md).  The kernel only ever writes inside the
  region the disk's own marker claims, bounded by the device's capacity.
- Where the marker is: the boot medium at `NEXUSAI_IO_COLLECTOR_LBA` (as
  before); eMMC and NVMe at `NEXUSAI_IO_COLLECTOR_DEV_LBA`, default 2048
  (leaves room for a partition table).
- Preference: `NEXUSAI_IO_COLLECTOR_ORDER`, default `nvme,emmc,boot`.
- Pure leaf `io_collector_pick.rs`: marker v3 encode/parse, key-id check,
  ordering, failover decision (host-tested).
- Glue `io_store_dev.rs`: one 512-byte-sector read/write over the boot
  driver, `blk_emmc` (RK3588 base, or a PCI SDHCI on QEMU) and `blk_nvme`
  (PCI class 01:08:02; 4 KiB-sector drives by read-modify-write).
- `interaction_svc::regions` takes a device per region; `log io stats` names
  it; `log io collector` lists every candidate with its verdict.
- Test verb `fault inject io-log-dev-fail <dev>|ok` (fault-injection builds).
- `make test-interaction-collector`: QEMU with an NVMe drive and an eMMC on
  `sdhci-pci`: NVMe chosen, a foreign-key marker refused, failover to eMMC
  on an injected NVMe failure with a `collector-switch` row, boot without
  the NVMe picks the eMMC, sealed text read back from both images by the
  host tool.

## Left to the builder

Names of internal functions, the exact stats wording, poll timeouts.
