# Flashing Strategy for Physical Edge Boards

## Scope
- Target hardware: Orange Pi AI Station, Orange Pi 5 Ultra, Arduino Ventuno Q, TI AM62x, and Raspberry Pi boards running the NexusAI bare-metal ARM64 kernel.
- Goal: define a build-to-media workflow that matches the boot constraints already captured in this repository.
- Not covered here: the Orange Pi 5B, the only board in the lab. It boots without U-Boot (NexusAI skeleton -> TF-A BL31 -> kernel at `0x00480000`) from a raw SD image built under `.state/rk3588-boot/` and is flashed with `make flash BOARD=orangepi-5b`. See `docs/ORANGEPI_5B_BOARD.md`. None of the boards below has booted this OS on hardware.
- Constraint: the repository produces board payload bundles by default; Orange Pi / RK3588 full blank-SD images are generated when board-matched Rockchip `u-boot-rockchip.bin`, or `idbloader.img` plus `u-boot.itb`, artifacts are supplied. The plain Orange Pi image targets now auto-fetch the matching Armbian loader package when those artifacts are not already present.

## Current Repository Signals
- `make build-orangepi-ai-station` enables the `board-orangepi-ai-station` feature bundle.
- `make build-orangepi-5-ultra` enables the `board-orangepi-5-ultra` feature bundle.
- `make build-arduino-ventuno-q` enables the `board-arduino-ventuno-q` feature bundle.
- `make build-ti-am62x` enables the `board-ti-am62x` feature bundle.
- `make build-raspberry-pi` enables the `board-raspberry-pi` feature bundle.
- `make kernel-bin` converts the current ELF into a flat `kernel.bin` payload.
- `src/kernel/bootinfo.rs` already parses DT `simple-framebuffer` handoff, so both board flows should preserve firmware or bootloader display initialization when possible.
- `src/drivers/blk_sdmmc.rs` marks the Orange Pi AI Station TF slot as `BOOT_SUPPORTED = false`, so TF media cannot be treated as the OS boot source on that board.

## Artifact Strategy

### Common Build Artifact
- Primary payload: `kernel.bin`
- Build command for Orange Pi AI Station: `make kernel-bin BOARD_FEATURE=board-orangepi-ai-station`
- Build command for Orange Pi 5 Ultra: `make kernel-bin BOARD_FEATURE=board-orangepi-5-ultra`
- Build command for Arduino Ventuno Q: `make kernel-bin BOARD_FEATURE=board-arduino-ventuno-q`
- Build command for TI AM62x: `make kernel-bin BOARD_FEATURE=board-ti-am62x`
- Build command for Raspberry Pi: `make kernel-bin BOARD_FEATURE=board-raspberry-pi`

### What `kernel.bin` Is
- A flat ARM64 binary derived from the bare-metal ELF.
- Suitable for loading from U-Boot or repackaging into a board-specific boot medium.
- Not, by itself, a complete flash image for either Orange Pi AI Station or Raspberry Pi.

## Orange Pi AI Station Strategy

### Recommended Boot Medium
- Primary OS boot: eMMC or SPI flash
- Removable TF / microSD: staging media only

### Recommended Flash Flow
1. Build the board payload with `make kernel-bin BOARD_FEATURE=board-orangepi-ai-station` or `make kernel-bin BOARD_FEATURE=board-orangepi-5-ultra`.
2. For payload-only media, prepare the board's real boot chain in eMMC or SPI flash with the required Rockchip boot components outside this repository.
3. For a blank-SD image, either run `make image-orangepi-ai-station-armbian-uboot` to fetch/extract Armbian's Orange Pi 5 U-Boot package, or run `make image-orangepi-ai-station ROCKCHIP_BOOTLOADER_DIR=/path/to/bootloader` where the directory contains board-matched `u-boot-rockchip.bin`, or `idbloader.img` and `u-boot.itb`.
4. Flash `.state/board-images/orangepi-ai-station/disk.img` with `make flash-orangepi-ai-station-img DEVICE=/dev/diskN FLASH_CONFIRM=1`.
5. Boot through U-Boot and load the payload with the generated `boot.scr`, or manually with a command of the form `fatload mmc <dev>:1 0x00480000 kernel.bin && go 0x00480000`.
6. Use TF media as payload-only transport only when the Rockchip boot chain is already present elsewhere.

### Do Not Do This
- Do not assume `flash-tf` makes an Orange Pi AI Station bootable.
- Do not treat the TF slot as a Boot ROM path for NexusAI OS on RK3588S.

### Validation Checklist
- Confirm the bootloader medium is eMMC or SPI flash, not TF.
- Confirm U-Boot can see the partition that holds `kernel.bin`.
- Confirm UART output appears before enabling board-native display assumptions.
- Confirm framebuffer handoff remains available if U-Boot initialized video.

## Raspberry Pi Strategy

### Recommended Boot Medium
- Primary OS boot: microSD card boot partition

### Recommended Flash Flow
1. Build the board payload with `make kernel-bin BOARD_FEATURE=board-raspberry-pi`.
2. Create a FAT boot partition on the microSD card.
3. Add the Raspberry Pi firmware and boot configuration required by the specific board generation.
4. Package the NexusAI payload as the kernel image that the firmware or U-Boot chain expects.
5. Enable UART in the boot configuration so early bare-metal diagnostics remain available.
6. Prefer a boot path that preserves firmware-provided display state so NexusAI can keep using framebuffer handoff.

### Do Not Do This
- Do not rely on raw-writing `kernel.bin` to the card as the entire Raspberry Pi flashing flow.
- Do not skip firmware boot files or `config.txt`-style boot configuration.

### Validation Checklist
- Confirm the board firmware sees the boot partition.
- Confirm UART is enabled and the first-stage boot path reaches the NexusAI payload.
- Confirm HDMI output still works via firmware-initialized framebuffer handoff.
- Confirm the payload naming and load address match the selected Pi boot path.

## Generic U-Boot Edge Board Strategy

### Recommended Boot Medium
- A FAT-readable partition reachable from the board's vendor U-Boot environment.
- Board firmware, SPL, and first-stage bootloader artifacts remain vendor-specific and must be provisioned outside this repository.

### Recommended Flash Flow
1. Build the board payload with `make kernel-bin BOARD_FEATURE=board-arduino-ventuno-q` or `make kernel-bin BOARD_FEATURE=board-ti-am62x`.
2. Prepare the board's vendor boot chain using the board vendor's supported flashing flow.
3. Place `kernel.bin`, `boot.cmd`, and optionally `boot.scr` on a FAT-readable partition that U-Boot can access.
4. Boot through U-Boot and load the payload with a command of the form `fatload mmc <dev>:1 0x40080000 kernel.bin && go 0x40080000`.
5. Adjust `GENERIC_UBOOT_KERNEL_LOAD_ADDR` only if the board's DRAM layout or linker script changes.

### Do Not Do This
- Do not treat the generated Ventuno Q or TI AM62x bundles as complete vendor flash images.
- Do not skip UART-first validation before assuming display or camera bring-up is working.

### Validation Checklist
- Confirm U-Boot can read the selected FAT partition.
- Confirm the load address matches the kernel link address.
- Confirm UART output appears before enabling board-native display assumptions.
- Confirm the board-native display and camera feature flags are appropriate for the hardware revision.

## Tooling Gaps in This Repository
- Orange Pi complete blank-SD images are produced by the Armbian-inspired image targets or by supplying Rockchip bootloader artifacts directly; this repo composes them but does not build or redistribute those board-specific binaries.
- There is no target yet that produces a complete Ventuno Q or TI AM62x vendor boot image with first-stage firmware.
- There is no target yet that produces a complete Raspberry Pi boot partition with firmware files and boot config.
- `flash-tf` is useful for raw media staging and recovery workflows, but it is not a universal board flashing command.

## Proposed Next Automation Step
This repository now includes:
- `make image-all-boards` or `bash scripts/prepare_board_images.sh --boards all` to build all currently supported board bundles.
- `bash scripts/prepare_default_board_images.sh` to run the same all-board flow through `scripts/board_image_defaults.env`.
- `make image-orangepi-ai-station` to assemble a U-Boot-oriented staging bundle around `kernel.bin`.
- `make image-orangepi-5-ultra` to assemble an Orange Pi 5 Ultra U-Boot-oriented staging bundle around `kernel.bin`.
- `make image-arduino-ventuno-q` to assemble an Arduino Ventuno Q U-Boot-oriented staging bundle around `kernel.bin`.
- `make image-ti-am62x` to assemble a TI AM62x U-Boot-oriented staging bundle around `kernel.bin`.
- `make image-raspberry-pi` to assemble a Pi boot bundle around `kernel.bin` and `config.txt`.
- Optional `RPI_FIRMWARE_DIR=/path/to/bootfiles` support to copy Raspberry Pi firmware assets into the staged bundle.

Current limitations of those targets:
- Orange Pi packaging creates a full blank-SD image when `ROCKCHIP_BOOTLOADER_DIR`, `ROCKCHIP_LOADER_IMAGE`, or both `ROCKCHIP_IDBLOADER` and `ROCKCHIP_UBOOT_ITB` are supplied; when those are omitted, the plain `image-orangepi-*` targets fetch the matching Armbian loader package before composing the image.
- Ventuno Q and TI AM62x packaging still assumes the board's vendor boot chain already exists.
- Raspberry Pi packaging is only fully bootable when firmware assets are supplied via `RPI_FIRMWARE_DIR`.
- The generated macOS disk image is intended as a writable staging artifact; flashing and first-stage bootloader provisioning remain board-specific operational steps.

Additional sync automation now included:
- `make flash-orangepi-ai-station BOOT_MOUNT=/path/to/mounted/fat-volume` copies the latest staged Orange Pi AI Station bundle onto an already mounted FAT volume.
- `make flash-orangepi-5-ultra BOOT_MOUNT=/path/to/mounted/fat-volume` copies the latest staged Orange Pi 5 Ultra bundle onto an already mounted FAT volume.
- `make flash-arduino-ventuno-q BOOT_MOUNT=/path/to/mounted/fat-volume` copies the latest staged Ventuno Q bundle onto an already mounted FAT volume.
- `make flash-ti-am62x BOOT_MOUNT=/path/to/mounted/fat-volume` copies the latest staged TI AM62x bundle onto an already mounted FAT volume.
- `make flash-raspberry-pi BOOT_MOUNT=/path/to/mounted/fat-volume` copies the latest staged Raspberry Pi bundle onto an already mounted boot partition.
- `make preflight-orangepi-ai-station BOOT_MOUNT=/path/to/mounted/fat-volume` runs preflight checks without writing files.
- `make preflight-orangepi-5-ultra BOOT_MOUNT=/path/to/mounted/fat-volume` runs preflight checks without writing files.
- `make preflight-arduino-ventuno-q BOOT_MOUNT=/path/to/mounted/fat-volume` runs preflight checks without writing files.
- `make preflight-ti-am62x BOOT_MOUNT=/path/to/mounted/fat-volume` runs preflight checks without writing files.
- `make preflight-raspberry-pi BOOT_MOUNT=/path/to/mounted/fat-volume` runs preflight checks without writing files.

SD card preparation automation:
- `make board-media-gui` launches the desktop wizard.
- `bash scripts/prepare_board_media.sh --gui` launches the same desktop wizard through the unified entrypoint.
- `make board-media-gui-exe GUI_EXE_ARGS="--install-deps --python /usr/bin/python3"` builds a packaged GUI executable that does not require Python on the target operator machine.
- `bash scripts/build_board_media_gui_executable.sh --install-deps --python /usr/bin/python3` is the direct executable build command.
- Packaged executables still need access to this checkout because they delegate to `scripts/prepare_board_media.sh`; launch from the checkout or set `NEXUSAI_MEDIA_REPO=/path/to/OS`.
- `python3 scripts/prepare_board_media_gui.py --print-command --board ti-am62x --destination mounted --mount-point /Volumes/NXAI_TI` prints the exact CLI command the GUI would run.
- `bash scripts/prepare_board_media.sh` starts an interactive board/destination/options flow.
- `bash scripts/prepare_board_media.sh --explain` explains the safe mounted-volume path, destructive format path, package-only path, and board boot caveats.
- `bash scripts/prepare_board_media.sh --list-devices` lists candidate removable devices on macOS or Linux.
- `bash scripts/prepare_board_media.sh --board edge --package-only` packages all non-Raspberry edge board bundles without copying to media.
- `bash scripts/prepare_board_media.sh --board ti-am62x --mount-point /Volumes/NXAI_TI` builds the board bundle and copies it to an already mounted FAT partition.
- `bash scripts/prepare_board_media.sh --board raspberry-pi --device /dev/diskN --format --yes --rpi-firmware-dir /path/to/bootfiles` erases a whole removable disk, creates a FAT card, builds the Raspberry Pi bundle, and copies it.
- `make board-media BOARD_MEDIA_ARGS="--board orangepi-5-ultra --mount-point /Volumes/NXAI_OPI5"` runs the unified script through Make.
- `make sd-card-raspberry-pi BOOT_MOUNT=/Volumes/bootfs RPI_FIRMWARE_DIR=/path/to/bootfiles` builds the Raspberry Pi bundle and copies it to an already mounted boot partition.
- `make sd-card-ti-am62x BOOT_MOUNT=/Volumes/NXAI_TI` builds the TI AM62x bundle and copies it to an already mounted FAT partition.
- `make sd-card-arduino-ventuno-q BOOT_MOUNT=/Volumes/NXAI_VQ` builds the Arduino Ventuno Q bundle and copies it to an already mounted FAT partition.
- `make sd-card-raspberry-pi SD_DEVICE=/dev/diskN SD_FORMAT=1 SD_YES=1 RPI_FIRMWARE_DIR=/path/to/bootfiles` erases a whole removable disk on macOS, creates a FAT card, builds the bundle, and copies it.
- `make sd-card-ti-am62x SD_DEVICE=/dev/sdX SD_FORMAT=1 SD_YES=1` performs the same destructive format-and-copy flow on Linux.
- `bash scripts/prepare_sd_card.sh --board <board> --mount-point <mounted-fat-volume>` is the direct script form for the safe path.
- `bash scripts/prepare_sd_card.sh --board <board> --device <disk> --format --yes` is the direct script form for the destructive path.

SD card guardrails:
- The unified script prints a plan summary before running lower-level commands.
- Device formatting requires both `--format` and `--yes`.
- Device-format plans include a visible `DESTROYS DATA` warning.
- Mounted-volume mode never repartitions or formats a device.
- Device mode creates a single FAT partition and then reuses the same board-specific sync preflights as mounted-volume mode.
- Raspberry Pi cards are only complete boot media when firmware assets are supplied through `RPI_FIRMWARE_DIR` or `--rpi-firmware-dir`.
- U-Boot-oriented cards for Orange Pi without Rockchip bootloader artifacts, Ventuno Q, and TI AM62x still require the board's vendor boot chain to already exist.

Guardrails on those sync targets:
- They refuse to operate without an explicit mount point.
- They sync files onto an already mounted filesystem rather than attempting blind block-device writes.
- They do not partition media or provision missing vendor boot firmware.
- They verify expected board-specific files in staging before sync.
- They can enforce expected volume labels (`ORANGEPI_VOLUME_LABEL`, `ORANGEPI5_ULTRA_VOLUME_LABEL`, `VENTUNO_Q_VOLUME_LABEL`, `TI_AM62X_VOLUME_LABEL`, `RPI_VOLUME_LABEL`).
- For Raspberry Pi, when `RPI_FIRMWARE_DIR` is provided, they enforce firmware completeness in staging (`start*.elf`, `fixup*.dat`, `*.dtb`, `overlays/`).

Post-sync audit artifacts:
- The sync operation prints copied file list entries with byte sizes and SHA-256 checksums.
- Each sync writes a timestamped manifest to `.state/flash-manifests` by default.
- Use `FLASH_MANIFEST_DIR=<path>` to redirect manifest output.

## Hardware Validation Checklist (Post-Flash)
Use this checklist on first boot after a sync to real media.

1. UART boot confirmation
- Confirm early boot logs are visible over UART and include kernel banner output.

2. Boot-medium confirmation
- Orange Pi AI Station: confirm boot chain remains on eMMC or SPI flash; TF is staging/data only.
- Raspberry Pi: confirm firmware loads from microSD boot partition and reaches the NexusAI payload.

3. Framebuffer/display handoff confirmation
- Confirm display output is present after firmware or bootloader initialization.
- Confirm NexusAI continues rendering via framebuffer handoff path.

4. Recovery-path confirmation
- Verify you can re-mount boot media and re-run `make preflight-*` and `make flash-*` without manual repartitioning.
- Keep at least one known-good staged bundle and matching manifest for rollback.
