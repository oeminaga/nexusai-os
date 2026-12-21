# Flashing NexusAI OS to a board

This is the operator runbook for getting an image onto an Orange Pi or
Raspberry Pi.  Two paths exist; pick based on what you have:

| Path | When to use | Tool |
|---|---|---|
| **Direct-to-block-device** (Etcher-style `dd`) | You have a fresh SD card / eMMC and want a single-command flash with optional per-device identity injection. | [`tools/flash_device.py`](../../tools/flash_device.py) — covered here. |
| **Desktop Imager UI** (Armbian-Imager-style) | You want a guided flow: choose image, choose device, flash with live output and verification options in a native desktop window. | `make imager` (Electron wrapper around [`tools/nexusai_imager.py`](../../tools/nexusai_imager.py), which calls `tools/flash_device.py`). |
| **Mount-and-copy** | The boot partition is already mounted (e.g. from a hot-swap dock) and you only want to refresh the kernel + boot files. | `make flash-orangepi-ai-station` / `flash-raspberry-pi` (existing path; uses [`scripts/sync_boot_media.sh`](../../scripts/sync_boot_media.sh)). |

The desktop UI now includes a manufacturer board library with Orange Pi 5B, Orange Pi 5 Plus, Orange Pi AI Station, Orange Pi 5 Ultra, and Raspberry Pi profiles. Selecting a board auto-fills the matching `disk.img` when present under `.state/board-images/<slug>/disk.img`.
`make imager` launches the Electron desktop shell on macOS, Windows, and Ubuntu; `make imager-web` keeps the browser-only fallback if you want the old workflow.

This document covers the direct-to-block-device path.  See
[Makefile](../../Makefile) for the mount-and-copy targets.

The Orange Pi 5B (the only board in the lab) is flashed with
`make flash BOARD=orangepi-5b`, which runs
[`scripts/flash.sh`](../../scripts/flash.sh); see *One-shot operator script*
below and [`../ORANGEPI_5B_BOARD.md`](../ORANGEPI_5B_BOARD.md).  Its image is
a raw SD image under `.state/rk3588-boot/` with no FAT boot partition, so the
identity-injection steps below do not apply to it (`--dev` only).

The Orange Pi 5 Plus is flashed with `make flash BOARD=orangepi-5-plus DEV=1`
(2026-12-17).  It is a dual boot: Orange Pi's SPL and U-Boot stay in the SPI
flash, so with no card the board still starts Ubuntu from the eMMC; with the
card in, that SPL loads our FIT from the SD (TF-A BL31 + the NexusAI kernel +
the 5 Plus DTB).  Behind the FIT the card carries the same models at the same
places as the 5B's full image (`make image-orangepi-5-plus-full` ->
`.state/rk3588-boot/nexusai-5plus-full.img`, about 14 GiB; the EFS2 volume
starts at 13.5 GiB, so the card must be larger than that, as for the 5B);
`MODELS=0` writes the kernel-only card (`make image-orangepi-5-plus-fit` ->
`.state/rk3588-boot/nexusai-5plus-fit.img`).  Loading the models has not yet
run on a 5 Plus.  No verified boot and no A/B on this path, `--dev` only.
`HDMI_MODE=auto|max|preferred|<W>x<H>[@<Hz>]` picks the HDMI output mode at boot;
`ORANGEPI5_PLUS_RAM_GB` is the fallback DRAM size when the boot-time read of
the fitted size fails (default 32).  The older U-Boot/FAT disk image is still
built by `make image-orangepi-5-plus`, but has not been run on the board.

## Safety

The flasher refuses to write to:

- Any disk the OS marks as "internal" (macOS) or that has children mounted
  at `/`, `/boot`, `/home`, `/usr`, `/var`, `/etc`, `/sbin`, `/bin`,
  `/private`, `/System`, `/Applications`, or `/Users`.
- Any device larger than 1 TiB (almost certainly an HDD, almost certainly
  not what you wanted).  Override with `--allow-large` if you really mean it.
- Any device smaller than 64 MiB (too small to hold any NexusAI OS image).

Even with the safety gate, `dd` is destructive.  Always run
`make flash-list` first, confirm the device path, then re-run with
`FLASH_CONFIRM=1`.

## Workflow

### Step 1 — Build the image

Once per board model:

```sh
make image-raspberry-pi              # → .state/board-images/raspberry-pi/
make image-orangepi-ai-station       # → .state/board-images/orangepi-ai-station/
make image-orangepi-5-ultra          # → .state/board-images/orangepi-5-ultra/
```

The image is a `disk.img` file that contains the partition table +
boot files + kernel.

For Orange Pi / RK3588 boards, the default image is a U-Boot payload image
unless Rockchip bootloader artifacts are supplied.  To create a blank-SD boot
image, provide board-matched `u-boot-rockchip.bin`, or `idbloader.img` plus
`u-boot.itb`:

```sh
make image-orangepi-ai-station \
  ROCKCHIP_BOOTLOADER_DIR=/path/to/orangepi5-bootloader

# fetch/extract the Armbian Orange Pi 5 U-Boot package and build the image:
make image-orangepi-ai-station-armbian-uboot

# or with a combined loader image:
make image-orangepi-ai-station \
  ROCKCHIP_LOADER_IMAGE=/path/to/u-boot-rockchip.bin

# or explicitly:
make image-orangepi-ai-station \
  ROCKCHIP_IDBLOADER=/path/to/idbloader.img \
  ROCKCHIP_UBOOT_ITB=/path/to/u-boot.itb
```

When those artifacts are present,
`.state/board-images/orangepi-ai-station/disk.img` is composed as a raw SD
image with either the combined loader at sector 64, or `idbloader.img` at sector
64 plus `u-boot.itb` at sector 16384, and the NexusAI FAT boot partition at
sector 32768.  Without those inputs, the image only contains the payload FAT
partition and requires an existing Rockchip/U-Boot boot chain.

### Step 2 — Provision per-device identity (production only)

Once per device.  Required for production-readiness gate items #2–#5
(see [PRODUCTION_GATE_CHECKLIST.md](../security/PRODUCTION_GATE_CHECKLIST.md)).

```sh
make provision \
    SERIAL=DEV-0001 \
    HOSTNAME=device.example.com \
    CA_CERT=manufacturing/ca.crt \
    CA_KEY=manufacturing/ca.key
```

This produces `provisioning/DEV-0001/` containing TLS cert+key, SSH
host key, FDE seed, manifest.

For dev / bench runs, skip this step and omit `SERIAL=` from the
flash command.

### Step 3 — Insert the SD card

Plug the card in.  On macOS it'll appear as `/dev/diskN` and the boot
partition will auto-mount under `/Volumes/`.  On Linux it'll appear as
`/dev/sdX` or `/dev/mmcblkY`.

### Step 4 — Find the right block device

```sh
make flash-list
```

```
DEVICE               SIZE FLAGS      MODEL                          MOUNTS
-------------- ---------- ---------- ------------------------------ ------------------------------
/dev/disk0      931.8 GiB SYSTEM     APPLE SSD AP1024Z              -
/dev/disk4       31.9 GiB removable  SDXC Card                      /Volumes/UNTITLED
```

The flag column is what matters.  `SYSTEM` means hands off — the
flasher will refuse.  `removable` means it's safe to flash.

### Step 5 — Flash

For dev / bench (no per-device identity):

```sh
make flash-image \
  IMAGE=.state/board-images/orangepi-ai-station/disk.img \
    DEVICE=/dev/disk4 \
    FLASH_CONFIRM=1
```

For production (with per-device identity injected on top):

```sh
make flash-image \
    IMAGE=.state/board-images/raspberry-pi/disk.img \
    DEVICE=/dev/disk4 \
    SERIAL=DEV-0001 \
    FLASH_CONFIRM=1

# Optional checksum controls:
# make flash-image ... FLASH_CHECKSUM_FILE=/path/to/Armbian.img.xz.sha256
# make flash-image ... FLASH_CHECKSUM_SHA256=<64-hex>
# make flash-image ... FLASH_SKIP_CHECKSUM=1

# Optional verify controls:
# make flash-image ... FLASH_VERIFY_BYTES=16777216   # prefix-only verify
# make flash-image ... FLASH_VERIFY_BYTES=0          # disable verify
```

What happens, in order:

1. **Checksum validation** (if SHA sidecar exists or explicit checksum is supplied).
2. If `IMAGE` is compressed (`.img.xz`, `.img.gz`, `.img.zst`), it is decompressed to a temp `.img` first.
3. Image SHA-256 computed (`[flash] image SHA-256: …`).
4. Bundle for `SERIAL` is sanity-checked (refuses if missing required files).
5. Target device is unmounted (every partition).
6. Quick erase of the first 4 MiB (clears stale partition metadata).
7. `dd if=$IMAGE of=$DEVICE bs=4M status=progress` — actual write.
8. `sync` — ensures bytes are on the medium.  The card's EFS2 data volume
   past the image (recordings, users, audit chain) is KEPT (2026-11-27); the
   tool prints one line saying that a card last written under another build
   host's FS key boots DEGRADED and is resolved with `format fs CONFIRM` at the
   local console.  `--wipe-fs-volume` (`make flash-image|flash
   WIPE_FS_VOLUME=1`, `scripts/flash.sh --wipe-fs-volume`) zeroes the EFS2
   superblock instead, after a typed `WIPE` (`--yes` skips the prompt; no
   terminal and no `--yes` = refused before any write).  Only images carrying
   the KV-region marker (5B LLM) can be wiped this way.  The NexusAI Imager,
   its Electron wrapper, `scripts/prepare_sd_card.sh` and the raw-`dd`
   `flash-orangepi-5b-llm*` targets always keep the volume.
9. **Verify (default full-image)**: read back and compare the entire written image.
  Use `FLASH_VERIFY_BYTES=<n>` for prefix-only verification, or `FLASH_VERIFY_BYTES=0`
  to disable verify.
10. Wait for the boot partition to remount automatically.
11. Copy `provisioning/<serial>/` into `<boot-mount>/nexusai/identity/`
   (the kernel reads this folder at first boot, moves the contents to
   the encrypted FS, removes the boot-partition copy).
12. Audit row written to `state/flash/flash-manifest.json`.

### Step 6 — Eject + boot

```sh
# macOS
diskutil eject /dev/disk4

# Linux
sync && udisksctl power-off -b /dev/sdX
```

Plug into the target board, power on.  First boot moves the identity
into the encrypted filesystem.

## Convenience targets

```sh
# Build + flash in one command (image-build is cached if up-to-date):
make flash-raspberry-pi-img DEVICE=/dev/disk4 SERIAL=DEV-0001 FLASH_CONFIRM=1
make flash-orangepi-ai-station-img DEVICE=/dev/disk4 SERIAL=DEV-0002 FLASH_CONFIRM=1
make flash-orangepi-5-ultra-img DEVICE=/dev/disk4 SERIAL=DEV-0003 FLASH_CONFIRM=1
```

## Recovery: identity injection only

If the post-flash automount fails (typical on Linux without
udisks2), the `dd` finishes successfully but the identity injection
step skips.  Mount the boot partition manually, then:

```sh
make flash-inject SERIAL=DEV-0001 MOUNT_POINT=/Volumes/BOOT
```

Or on Linux:

```sh
sudo mkdir -p /mnt/boot
sudo mount /dev/sdX1 /mnt/boot
make flash-inject SERIAL=DEV-0001 MOUNT_POINT=/mnt/boot
sudo umount /mnt/boot
```

The injection is idempotent — re-running on an already-injected
volume just rewrites the same files.

## Fleet flashing

For batches, shell-loop the single-device tool:

```sh
while IFS=, read -r serial hostname; do
    echo "==> Provisioning $serial"
    make provision SERIAL="$serial" HOSTNAME="$hostname" \
        CA_CERT=manufacturing/ca.crt CA_KEY=manufacturing/ca.key

    echo "==> Insert SD card for $serial; press ENTER…"
    read

    DEVICE=$(python3 tools/flash_device.py list --json \
             | python3 -c 'import json,sys; \
                 print(next(d["path"] for d in json.load(sys.stdin) \
                            if d["removable"] and not d["is_system"]))')
    echo "==> Flashing $DEVICE for $serial"
    make flash-image \
        IMAGE=.state/board-images/raspberry-pi/disk.img \
        DEVICE="$DEVICE" SERIAL="$serial" FLASH_CONFIRM=1
done < fleet.csv
```

Every flash entry lands in `state/flash/flash-manifest.json` with
the operator's USER, the image SHA-256, the device path, the
identity-bundle SHA-256, and timestamps — the auditable fleet roster.

## Audit log format

`state/flash/flash-manifest.json` is a JSON array, one entry per
flash attempt:

```json
[
  {
    "serial": "DEV-0001",
    "image_path": "/Users/op/.state/board-images/raspberry-pi/disk.img",
    "image_sha256": "a1b2c3...",
    "device_path": "/dev/disk4",
    "device_size_bytes": 32000000000,
    "bytes_written": 256000000,
    "verify_sha256": "a1b2c3...",
    "verify_match": true,
    "identity_bundle_path": "/Users/op/provisioning/DEV-0001",
    "identity_bundle_sha256": "deadbeef...",
    "operator": "alice",
    "started_at_utc": "2026-05-10T20:00:00.000000+00:00",
    "completed_at_utc": "2026-05-10T20:01:35.000000+00:00",
    "success": true,
    "detail": "ok"
  }
]
```

Failed attempts are also recorded (`success: false`, `detail` describes
the failure mode) — the audit trail captures every attempt, not just
the successful ones.

## Troubleshooting

| Symptom | Diagnosis | Fix |
|---|---|---|
| `REFUSED — /dev/diskX is a system disk` | Tried to flash the laptop's boot disk. | Use the right `--device`. Re-run `make flash-list`. |
| `REFUSED — too large to be an SD card` | Target is > 1 TiB. | Confirm the device is correct.  Override with `--allow-large` if intentional. |
| `dd: …: Permission denied` | macOS / Linux raw block writes need root. | `sudo make flash-image …` (the env vars propagate) or run the tool with `sudo python3 tools/flash_device.py …`. |
| `VERIFY FAILED — img+dev hashes differ` | Cable issue, USB reseat, or media wearing out. | Re-flash; if it fails twice, replace the SD card. |
| `boot partition did not remount — identity bundle NOT injected` | Post-flash automount didn't fire (Linux without udisks2). | Mount manually + `make flash-inject SERIAL=… MOUNT_POINT=…`. |
| `dd` is super slow (~5 MB/s) | Writing to `/dev/diskN` instead of `/dev/rdiskN` (macOS). | The tool already does this — if you're invoking `dd` by hand, use `/dev/rdiskN`. |

## One-shot operator script

For when you don't want to remember six Make targets, the
[`scripts/flash.sh`](../../scripts/flash.sh) wrapper drives the
whole flow with one command:

```sh
# Production (with per-device identity):
scripts/flash.sh \
    --board raspberry-pi \
    --device /dev/disk4 \
    --serial DEV-0001 \
    --hostname dev0001.example.com \
    --ca-cert manufacturing/ca.crt \
    --ca-key  manufacturing/ca.key

# Dev / bench:
scripts/flash.sh --board raspberry-pi --device /dev/disk4 --dev

# Interactive (prompts for missing values):
scripts/flash.sh
```

What it does end-to-end:

1. Checks prerequisites (`python3`, `make`, `dd`, `cargo`).
2. Validates `--serial` format before any file-existence probe
   (path-traversal protection fires first).
3. Verifies `--ca-cert` / `--ca-key` files exist.
4. Refuses if `provisioning/<serial>/` already exists (use
   `--skip-provision` to reuse).
5. Runs `make provision SERIAL=… HOSTNAME=… CA_CERT=… CA_KEY=…`.
6. Runs `make image-<board>`.
7. Locates the produced `.img`.
8. If `--device` was omitted, runs `make flash-list` and prompts.
9. Confirms before destructive ops (skip with `--skip-confirm` for CI).
10. On Linux, re-invokes itself under `sudo` for raw-block writes.
11. Calls `tools/flash_device.py flash` with `--confirm`.
12. Ejects the card after success (skip with `--keep-mounted`).
13. Deletes the built image after a successful flash (keep it with
    `--keep-image` or `KEEP_IMAGE=1`; not deleted with `--skip-image`).
14. Prints the post-flash checklist + the audit-row location.

`make flash` is the same script with Make variables (`BOARD=`, `DEVICE=`,
`MODELS=0`, `DEV=1`, `KEEP_IMAGE=1`, `FLASH_CONFIRM=1` = `--skip-confirm`);
`make flash-config` saves defaults in `.state/flash.conf`.

### File-system key: baked or per card (`DEVICE_SEED`)

By default the image bakes `.state/fs_key_seed.bin` into the kernel, so
every card written from one image shares its file-system key (anyone with
the image can read those cards).  `DEVICE_SEED=1` bakes no seed: the first
boot draws 32 bytes from the hardware-seeded generator and writes them to
two raw sectors of the card (LBA 16000/16001, `src/kernel/device_seed.rs`);
later boots read them.  Published images are always built this way.

```
make flash DEVICE_SEED=1            # this flash
make flash-config DEVICE_SEED=1     # every later make flash (device_seed=1)
```

On the device:

- `fs key` prints the strategy, where the root key came from and what boot
  did with the seed (read, created, one copy repaired, or refused).
- `fs key reset CONFIRM` (local console, never SSH or an agent; audited
  `fs/key-reset`) blanks the seed: the next boot makes a new key, so the old
  volume no longer opens and is formatted.

Writing the image again also blanks the seed.  The seed is stored in clear on
the card.  A record that is there but damaged is never replaced: the boot
falls back to an ephemeral key and changes nothing (HIPAA mode halts).
Board-unverified (2026-12-21).

Resume after a failure (image already built, just retry the write):

```sh
scripts/flash.sh \
    --board raspberry-pi --device /dev/disk4 --serial DEV-0001 \
    --skip-provision --skip-image
```

## See also

- [HANDBOOK.md §10 Per-device provisioning](../../HANDBOOK.md#10-per-device-provisioning)
- [PRODUCTION_GATE_CHECKLIST.md](../security/PRODUCTION_GATE_CHECKLIST.md) — gates that need to pass before flashing for production
- [scripts/package_boot_media.sh](../../scripts/package_boot_media.sh) — image-builder
- [scripts/sync_boot_media.sh](../../scripts/sync_boot_media.sh) — mount-and-copy alternative
