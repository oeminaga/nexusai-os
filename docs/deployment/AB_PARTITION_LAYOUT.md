# A/B boot layout (UPD-001) — as implemented

**UCF control:** UPD-001 (partial). **Status date:** 2026-09-29; the
verified-boot and kernel-side paragraphs were re-checked against the code
2026-12-13.

This describes the A/B mechanism that exists in the tree. It replaces the
v0.5 design (FAT slot directories with an active-slot text file), which was
never implemented.

## Orange Pi 5B / RK3588 SD image (`tools/rk3588_make_sdimage.py --ab`)

| LBA | Size | Content |
|---|---|---|
| 16383 (mirror at 16382) | 1 sector each | Boot-control block (BCB): magic `NXBC`, format 2 (mirrored pair since OTA-3, 2026-10-10), active slot, pending slot, tries remaining, per-slot manifest version, boot counter, CRC-32 — `boot/rk3588-skeleton/src/bootctl.rs` (shared with the kernel as `boot_control`) |
| 16384 | 32 MiB | Slot A: signed kernel header (1 sector v2 Ed25519, or 8 sectors v3 hybrid Ed25519 + ML-DSA-65 since PQC-4b) + image (`tools/sign_boot_image.py`) |
| 81920 | 32 MiB | Slot B |
| 8388608 → card end − 4 MiB | rest | EFS2 volume (`blk_dwmmc`, feature `blk-tf-sdmmc`). The base is a build setting (`NEXUSAI_FS_SD_BASE_LBA`); the full 5B image carries model packs below it and starts the volume at LBA 17825792 or higher (`MOE_FS_BASE_LBA` in the Makefile) |

Per boot the first-stage skeleton (`bootctl.rs` `choose`): pending slot with
tries > 0 → boot it and write back tries − 1; pending slot with tries = 0 →
roll back to the other slot; no pending slot → boot the active slot.
Signature verification of the slot happens when the skeleton is built with
`--features verified-boot`. The `image-orangepi-5b*` recipes do this by
default since 2026-12-03 (`SKELETON_VERIFIED_BOOT=pq`, hybrid v3 headers
only; `=0` disables it). Lab-only, see VERIFIED_BOOT_PER_BOARD.md.

Kernel side: `ota fetch` verifies an `NXOTAMF1` artifact, writes the
candidate slot and stages the BCB (`src/kernel/ota_doorbell.rs`). All block
I/O goes through `block_dev::boot_medium()`: virtio-blk on QEMU, the boot
microSD on RK3588 builds with `blk-tf-sdmmc`. Boot confirmation is
health-gated (`ota_health.rs` + `ota_probation.rs`): the slot is confirmed
after the required checks hold for the stable window, otherwise it is
abandoned and the device resets. `make test-ota-delivery` and `make
test-ota-ab` cover this under QEMU. There is no OTA evidence from a board
yet (stage, boot, confirm and rollback on a 5B); the open items are listed
in `docs/PRODUCTION_READINESS.md`, "Real-boot-medium OTA".

## EFS2 format v6 and rollback (2026-11-26, R1)

The EFS2 volume is shared by both slots, so its on-disk format must stay
readable by whichever kernel the first stage falls back to.

- A v6 kernel migrates a v5 volume only when the running image is
  confirmed.  It decides BEFORE the mount from the boot-control block and
  the measured-boot handoff (`ota_boot_reconcile::fs_migration_gate`, the
  14-row table in `docs/architecture/efs2-format-v6.md`):
  - a pending slot the first stage granted a trial boot (tries 2, 1 or 0),
    or a handoff naming the pending slot as booted: deferred (probation),
    never overridden;
  - nothing pending with the active slot booted, or no BCB and no handoff
    at all (QEMU, a card flashed without the skeleton, first boot):
    migrates;
  - anything inconsistent (the kernel cannot read a BCB the skeleton ran
    on, the booted slot is not the active slot, tries above 3): deferred as
    "boot state unknown", bounded to 3 consecutive boots, then migrates.
    A skeleton board whose BCB the kernel cannot read (a card from before
    OTA-3 or without `--ab`, a build without `blk-tf-sdmmc`) is in this
    class: it defers for 3 boots, it does not migrate at the first mount.
    A boot the kernel knows after the mount to be a trial is not counted.
  While deferred the kernel writes v5.  When probation confirms and the BCB
  confirm write lands, `ota_probation::on_confirmed` records that the
  volume migrates at the next boot (audit row); the migration is not run
  online.
- **Rollout rule.** A kernel older than c5acdf3f formats any volume it
  cannot read, v6 included.  After migration nothing stops a later manual
  or automatic fallback to such a kernel in the other slot (the BCB stores
  only manifest versions, which do not identify the kernel build, so the
  kernel cannot check this itself).  No failed OTA is needed: the skeleton
  boots slot A on ANY failure to read the BCB, so on a device whose active
  slot is B a single storage glitch can run slot A's kernel.  Therefore: the
  first v6 release must be preceded by a never-format release (at or after
  c5acdf3f) in BOTH slots, or be confirmed in both slots, before v6
  migration is safe against rollback.  This is a release gate
  (`docs/development/releases.md`).

## Other boards

No A/B layout is implemented for Raspberry Pi, Orange Pi AI Station /
5 Ultra / 5 Plus, Arduino Ventuno Q or TI AM62x; none of them boots on
silicon yet (board-support-01). Layouts will be specified when a board is in
the lab (BOARD workstream).
