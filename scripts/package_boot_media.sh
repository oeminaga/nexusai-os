#!/bin/bash

set -euo pipefail

usage() {
	cat <<'EOF'
Usage:
	package_boot_media.sh --board <orangepi-ai-station|orangepi-5b|orangepi-5-plus|orangepi-5-ultra|arduino-ventuno-q|ti-am62x|raspberry-pi> \
    --kernel-bin <path> --output-root <dir> [options]

Options:
  --firmware-dir <dir>      Raspberry Pi firmware directory to copy into staging
  --ops-bundle <dir>        NexusAI compliance ops-bundle directory to copy verbatim
                            into the FAT staging area as 'nexusai-ops/' (the kernel
                            reads trust anchors + first-boot manifests from there).
                            See tools/compliance/build_ops_bundle.sh for layout.
  --ab-layout               Emit a UPD-001 two-slot layout: writes the kernel into
                            both slot-a/ and slot-b/ as identical mirrors and creates
                            boot-active.txt=A.  Bootloader-side selection is
                            board-specific — see docs/deployment/AB_PARTITION_LAYOUT.md.
  --image-size <size>       FAT image size passed to hdiutil create (default: 64m)
  --kernel-load-addr <hex>  U-Boot load address for boot.cmd bundles (default: 0x40080000)
	--rockchip-bootloader-dir <dir>
								Directory containing u-boot-rockchip.bin, or
								idbloader.img and u-boot.itb, for Orange Pi / RK3588
								blank-SD images
	  --rockchip-loader-image <path>
								Explicit combined Rockchip loader image path, e.g.
								Armbian u-boot-rockchip.bin
	--rockchip-idbloader <path>
														Explicit Rockchip idbloader.img path
	--rockchip-u-boot-itb <path>
														Explicit Rockchip u-boot.itb path
	--rockchip-partition-start-sector <n>
														First FAT partition sector when embedding Rockchip
														boot stages (default: 32768 / 16 MiB)
EOF
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

BOARD=""
KERNEL_BIN=""
OUTPUT_ROOT=""
FIRMWARE_DIR=""
OPS_BUNDLE_DIR=""
AB_LAYOUT=0
IMAGE_SIZE="64m"
KERNEL_LOAD_ADDR="0x40080000"
ROCKCHIP_BOOTLOADER_DIR=""
ROCKCHIP_LOADER_IMAGE=""
ROCKCHIP_IDBLOADER=""
ROCKCHIP_UBOOT_ITB=""
ROCKCHIP_BOOTLOADER_WINDOW_IMAGE=""
ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ=""
ROCKCHIP_PARTITION_START_SECTOR="32768"
ARMBIAN_UBOOT_METADATA=""
ARMBIAN_PARTITION_TYPE=""
ARMBIAN_KERNEL_DTB=""
ARMBIAN_KERNEL_SERIALCON=""

while [[ $# -gt 0 ]]; do
	case "$1" in
		--board)
			BOARD="$2"
			shift 2
			;;
		--kernel-bin)
			KERNEL_BIN="$2"
			shift 2
			;;
		--output-root)
			OUTPUT_ROOT="$2"
			shift 2
			;;
		--firmware-dir)
			FIRMWARE_DIR="$2"
			shift 2
			;;
		--ops-bundle)
			OPS_BUNDLE_DIR="$2"
			shift 2
			;;
		--ab-layout)
			AB_LAYOUT=1
			shift
			;;
		--image-size)
			IMAGE_SIZE="$2"
			shift 2
			;;
		--kernel-load-addr)
			KERNEL_LOAD_ADDR="$2"
			shift 2
			;;
		--rockchip-bootloader-dir)
			ROCKCHIP_BOOTLOADER_DIR="$2"
			shift 2
			;;
		--rockchip-loader-image)
			ROCKCHIP_LOADER_IMAGE="$2"
			shift 2
			;;
		--rockchip-idbloader)
			ROCKCHIP_IDBLOADER="$2"
			shift 2
			;;
		--rockchip-u-boot-itb)
			ROCKCHIP_UBOOT_ITB="$2"
			shift 2
			;;
		--rockchip-bootloader-window-image)
			ROCKCHIP_BOOTLOADER_WINDOW_IMAGE="$2"
			shift 2
			;;
		--rockchip-bootloader-window-image-xz)
			ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ="$2"
			shift 2
			;;
		--rockchip-partition-start-sector)
			ROCKCHIP_PARTITION_START_SECTOR="$2"
			shift 2
			;;
		-h|--help)
			usage
			exit 0
			;;
		*)
			echo "package_boot_media: unknown argument: $1" >&2
			usage >&2
			exit 1
			;;
	esac
done

if [[ -z "$BOARD" || -z "$KERNEL_BIN" || -z "$OUTPUT_ROOT" ]]; then
	echo "package_boot_media: --board, --kernel-bin, and --output-root are required" >&2
	usage >&2
	exit 1
fi

if [[ ! -f "$KERNEL_BIN" ]]; then
	echo "package_boot_media: kernel payload not found: $KERNEL_BIN" >&2
	exit 1
fi

is_rockchip_board() {
	case "$BOARD" in
		orangepi-ai-station|orangepi-5b|orangepi-5-plus|orangepi-5-ultra) return 0 ;;
		*) return 1 ;;
	esac
}

rockchip_bootloader_enabled() {
	[[ -n "$ROCKCHIP_LOADER_IMAGE" || ( -n "$ROCKCHIP_IDBLOADER" && -n "$ROCKCHIP_UBOOT_ITB" ) || -n "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE" || -n "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ" ]]
}

resolve_rockchip_bootloader_args() {
	local candidate
	if [[ -z "$ROCKCHIP_BOOTLOADER_DIR" && -z "$ROCKCHIP_LOADER_IMAGE" && -z "$ROCKCHIP_IDBLOADER" && -z "$ROCKCHIP_UBOOT_ITB" && -z "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE" && -z "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ" ]]; then
		return
	fi

	if [[ -n "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE" && -n "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ" ]]; then
		echo "package_boot_media: pass only one of --rockchip-bootloader-window-image or --rockchip-bootloader-window-image-xz" >&2
		exit 1
	fi

	if [[ -n "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE" || -n "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ" ]]; then
		if [[ -n "$ROCKCHIP_BOOTLOADER_DIR" || -n "$ROCKCHIP_LOADER_IMAGE" || -n "$ROCKCHIP_IDBLOADER" || -n "$ROCKCHIP_UBOOT_ITB" ]]; then
			echo "package_boot_media: bootloader-window mode is exclusive; do not combine with --rockchip-bootloader-dir/--rockchip-loader-image/--rockchip-idbloader/--rockchip-u-boot-itb" >&2
			exit 1
		fi
		if [[ -n "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE" && ! -f "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE" ]]; then
			echo "package_boot_media: reference bootloader image not found: $ROCKCHIP_BOOTLOADER_WINDOW_IMAGE" >&2
			exit 1
		fi
		if [[ -n "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ" && ! -f "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ" ]]; then
			echo "package_boot_media: reference bootloader image not found: $ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ" >&2
			exit 1
		fi
		return
	fi

	if ! is_rockchip_board; then
		echo "package_boot_media: Rockchip bootloader artifacts are only supported for Orange Pi / RK3588 boards" >&2
		exit 1
	fi

	if [[ -n "$ROCKCHIP_BOOTLOADER_DIR" ]]; then
		if [[ ! -d "$ROCKCHIP_BOOTLOADER_DIR" ]]; then
			echo "package_boot_media: Rockchip bootloader directory not found: $ROCKCHIP_BOOTLOADER_DIR" >&2
			exit 1
		fi
		if [[ -z "$ROCKCHIP_LOADER_IMAGE" && -f "$ROCKCHIP_BOOTLOADER_DIR/u-boot-rockchip.bin" ]]; then
			ROCKCHIP_LOADER_IMAGE="$ROCKCHIP_BOOTLOADER_DIR/u-boot-rockchip.bin"
		fi
		if [[ -z "$ROCKCHIP_LOADER_IMAGE" && -z "$ROCKCHIP_IDBLOADER" ]]; then
			ROCKCHIP_IDBLOADER="$ROCKCHIP_BOOTLOADER_DIR/idbloader.img"
		fi
		if [[ -z "$ROCKCHIP_LOADER_IMAGE" && -z "$ROCKCHIP_UBOOT_ITB" ]]; then
			for candidate in "$ROCKCHIP_BOOTLOADER_DIR/u-boot.itb" "$ROCKCHIP_BOOTLOADER_DIR/uboot.itb"; do
				if [[ -f "$candidate" ]]; then
					ROCKCHIP_UBOOT_ITB="$candidate"
					break
				fi
			done
		fi
	fi

	if [[ -n "$ROCKCHIP_LOADER_IMAGE" ]]; then
		if [[ ! -f "$ROCKCHIP_LOADER_IMAGE" ]]; then
			echo "package_boot_media: Rockchip loader image not found: $ROCKCHIP_LOADER_IMAGE" >&2
			exit 1
		fi
		return
	fi

	if [[ -z "$ROCKCHIP_IDBLOADER" || -z "$ROCKCHIP_UBOOT_ITB" ]]; then
		echo "package_boot_media: Rockchip blank-SD image requires u-boot-rockchip.bin, or both idbloader.img and u-boot.itb" >&2
		echo "package_boot_media: pass --rockchip-bootloader-dir, --rockchip-loader-image, or both --rockchip-idbloader and --rockchip-u-boot-itb" >&2
		exit 1
	fi
	if [[ ! -f "$ROCKCHIP_IDBLOADER" ]]; then
		echo "package_boot_media: Rockchip idbloader not found: $ROCKCHIP_IDBLOADER" >&2
		exit 1
	fi
	if [[ ! -f "$ROCKCHIP_UBOOT_ITB" ]]; then
		echo "package_boot_media: Rockchip u-boot.itb not found: $ROCKCHIP_UBOOT_ITB" >&2
		exit 1
	fi
}

load_armbian_uboot_metadata() {
	local metadata_path=""
	local candidate_dirs=()
	local candidate

	if ! is_rockchip_board; then
		return
	fi

	if [[ -n "$ROCKCHIP_BOOTLOADER_DIR" ]]; then
		candidate_dirs+=("$ROCKCHIP_BOOTLOADER_DIR")
	fi
	if [[ -n "$ROCKCHIP_LOADER_IMAGE" ]]; then
		candidate_dirs+=("$(dirname "$ROCKCHIP_LOADER_IMAGE")")
	fi
	if [[ -n "$ROCKCHIP_IDBLOADER" ]]; then
		candidate_dirs+=("$(dirname "$ROCKCHIP_IDBLOADER")")
	fi
	if [[ -n "$ROCKCHIP_UBOOT_ITB" ]]; then
		candidate_dirs+=("$(dirname "$ROCKCHIP_UBOOT_ITB")")
	fi

	for candidate in "${candidate_dirs[@]}"; do
		if [[ -f "$candidate/u-boot-metadata.sh" ]]; then
			metadata_path="$candidate/u-boot-metadata.sh"
			break
		fi
	done

	if [[ -z "$metadata_path" ]]; then
		return
	fi

	ARMBIAN_UBOOT_METADATA="$metadata_path"
	ARMBIAN_PARTITION_TYPE="$(sed -n 's/^declare UBOOT_PARTITION_TYPE="\([^"]*\)"/\1/p' "$metadata_path" | head -n1)"
	ARMBIAN_KERNEL_DTB="$(sed -n 's/^declare UBOOT_KERNEL_DTB="\([^"]*\)"/\1/p' "$metadata_path" | head -n1)"
	ARMBIAN_KERNEL_SERIALCON="$(sed -n 's/^declare UBOOT_KERNEL_SERIALCON="\([^"]*\)"/\1/p' "$metadata_path" | head -n1)"
}

resolve_rockchip_bootloader_args
load_armbian_uboot_metadata

RUN_ID="$(date +%Y%m%d-%H%M%S)"
BOARD_DIR="$OUTPUT_ROOT/$BOARD"
STAGING_DIR="$BOARD_DIR/staging-$RUN_ID"
ARCHIVE_PATH="$BOARD_DIR/${BOARD}-boot-$RUN_ID.tar.gz"
IMAGE_PATH="$BOARD_DIR/${BOARD}-boot-$RUN_ID.dmg"
DISK_IMAGE_PATH="$BOARD_DIR/disk.img"
MOUNT_DIR="$BOARD_DIR/mount-$RUN_ID"

mkdir -p "$BOARD_DIR" "$STAGING_DIR"

copy_rpi_firmware() {
	local src_dir="$1"
	local copied_any=0

	if [[ ! -d "$src_dir" ]]; then
		echo "package_boot_media: Raspberry Pi firmware directory not found: $src_dir" >&2
		exit 1
	fi

	for pattern in start*.elf fixup*.dat bootcode.bin *.dtb; do
		for src in "$src_dir"/$pattern; do
			if [[ -e "$src" ]]; then
				cp -R "$src" "$STAGING_DIR/"
				copied_any=1
			fi
		done
	done

	if [[ -d "$src_dir/overlays" ]]; then
		cp -R "$src_dir/overlays" "$STAGING_DIR/"
		copied_any=1
	fi

	if [[ "$copied_any" -eq 0 ]]; then
		echo "package_boot_media: no Raspberry Pi firmware assets matched in: $src_dir" >&2
		exit 1
	fi
}

board_display_name() {
	case "$BOARD" in
		orangepi-ai-station)
			printf '%s' "Orange Pi AI Station"
			;;
		orangepi-5b)
			printf '%s' "Orange Pi 5B"
			;;
		orangepi-5-ultra)
			printf '%s' "Orange Pi 5 Ultra"
			;;
		orangepi-5-plus)
			printf '%s' "Orange Pi 5 Plus"
			;;
		arduino-ventuno-q)
			printf '%s' "Arduino Ventuno Q"
			;;
		ti-am62x)
			printf '%s' "Texas Instruments AM62x"
			;;
		*)
			printf '%s' "$BOARD"
			;;
	esac
}

uboot_bootchain_note() {
	case "$BOARD" in
		orangepi-ai-station|orangepi-5b|orangepi-5-plus|orangepi-5-ultra)
			if rockchip_bootloader_enabled; then
				if [[ -n "$ROCKCHIP_LOADER_IMAGE" ]]; then
					printf '%s' "The full disk image embeds the combined Rockchip loader image at sector 64; keep that artifact matched to this board."
				else
					printf '%s' "The full disk image embeds Rockchip idbloader.img at sector 64 and u-boot.itb at sector 16384; keep those artifacts matched to this board."
				fi
			else
				printf '%s' "This repository creates a NexusAI payload bundle; it does not provision Rockchip SPL/TF-A/U-Boot unless Rockchip bootloader artifacts are supplied at packaging time."
			fi
			;;
		arduino-ventuno-q)
			printf '%s' "This repository creates a NexusAI payload bundle; it does not provision the Ventuno Q firmware, SPL, or U-Boot chain."
			;;
		ti-am62x)
			printf '%s' "This repository creates a NexusAI payload bundle; it does not provision TI AM62x ROM, tiboot3, tispl, or U-Boot artifacts."
			;;
		*)
			printf '%s' "This repository creates a NexusAI payload bundle; it does not provision board-specific first-stage firmware or U-Boot."
			;;
	esac
}

board_volume_label() {
	case "$BOARD" in
		orangepi-ai-station) printf '%s' "NXAI_OPI" ;;
		orangepi-5b) printf '%s' "NXAI_OPI5B" ;;
		orangepi-5-plus) printf '%s' "NXAI_OPI5P" ;;
		orangepi-5-ultra) printf '%s' "NXAI_OPI5" ;;
		arduino-ventuno-q) printf '%s' "NXAI_VQ" ;;
		ti-am62x) printf '%s' "NXAI_TI" ;;
		raspberry-pi) printf '%s' "NXAI_RPI" ;;
		*) printf '%s' "NEXUSAI" ;;
	esac
}

write_uboot_payload() {
	local display_name bootchain_note
	display_name="$(board_display_name)"
	bootchain_note="$(uboot_bootchain_note)"
	cp "$KERNEL_BIN" "$STAGING_DIR/kernel.bin"
	case "$BOARD" in
	orangepi-5b | orangepi-5-plus | orangepi-5-ultra | orangepi-ai-station)
		# RK3588: NexusAI kernel.bin carries an ARM64 Image header whose offset-0 is
		# `b _real_start`, so `go ${kernel_addr}` enters the kernel correctly. On real
		# hardware the Armbian/vendor U-Boot's `booti` ALWAYS takes a fatal synchronous
		# external abort here — verified with BOTH `- ${fdtcontroladdr}` (abort @ U-Boot
		# PC 0x2aecc0) AND a real loaded vendor FDT `- ${fdt_addr}` (abort @ 0x20a9d0).
		# This U-Boot also has no `video` command, so there is no simple-framebuffer to
		# inherit anyway (cf1db9d's booti rationale does not hold on this board). So we
		# use `go` ONLY: it enters with x0=0 → boot_set_fdt_ptr() ignores 0 → the kernel
		# does its own VOP2/HDMI cold bring-up, which is the only path that works here.
		cat > "$STAGING_DIR/boot.cmd" <<EOF
setenv kernel_addr ${KERNEL_LOAD_ADDR}
setenv fdt_addr 0x08300000
setenv fdt_addr_r 0x08300000
setenv stdout serial,vidconsole
setenv stderr serial,vidconsole
$(if [[ -n "$ARMBIAN_KERNEL_DTB" ]]; then printf 'setenv fdtfile %s\n' "$ARMBIAN_KERNEL_DTB"; fi)
$(if [[ -n "$ARMBIAN_KERNEL_SERIALCON" ]]; then printf 'setenv armbian_serialcon %s\n' "$ARMBIAN_KERNEL_SERIALCON"; fi)
if test -n "\${fdtcontroladdr}"; then
	fdt addr \${fdtcontroladdr}
	fdt resize 65536
fi
video clear
cls
echo "NexusAI: Orange Pi display/USB console initialized by U-Boot"
echo "NexusAI: if the screen goes black after booti, use UART2 for kernel logs"
echo "NexusAI: starting USB keyboard scan..."
usb start
setenv stdin serial,usbkbd
if test -n "\${armbian_serialcon}"; then
	echo "NexusAI: Armbian serial console metadata -> \${armbian_serialcon}"
fi
if test -n "\${fdtfile}"; then
	echo "NexusAI: Armbian DTB metadata -> \${fdtfile}"
fi
echo "NexusAI: boot script loaded; starting kernel in 3 seconds"
sleep 3
echo Loading NexusAI OS via go (U-Boot booti aborts on this RK3588 vendor U-Boot)...
if test -n "\${devtype}"; then
	load \${devtype} \${devnum}:\${distro_bootpart} \${kernel_addr} kernel.bin && go \${kernel_addr}
fi
for dev in 1 0; do
	fatload mmc \${dev}:1 \${kernel_addr} kernel.bin && go \${kernel_addr}
	ext4load mmc \${dev}:1 \${kernel_addr} kernel.bin && go \${kernel_addr}
done
echo "NexusAI: unable to start kernel via go or booti"
echo "NexusAI: kernel.bin not found (tried distro part, mmc 1:1, mmc 0:1; fat+ext4)"
EOF
		;;
	*)
		cat > "$STAGING_DIR/boot.cmd" <<EOF
setenv kernel_addr_r ${KERNEL_LOAD_ADDR}
echo Loading NexusAI OS...
# 1) Prefer the exact device/partition this script was found on — distro_bootcmd
#    sets devtype/devnum/distro_bootpart, so this works regardless of SD vs eMMC
#    and FAT vs ext4 ('load' auto-selects the filesystem).
if test -n "\${devtype}"; then
	load \${devtype} \${devnum}:\${distro_bootpart} \${kernel_addr_r} kernel.bin && go \${kernel_addr_r}
fi
# 2) Fallback scan: SD (mmc 1) then eMMC (mmc 0), FAT then ext4.  'go' only runs
#    when the preceding load succeeds, so a miss falls through to the next try.
for dev in 1 0; do
	fatload mmc \${dev}:1 \${kernel_addr_r} kernel.bin && go \${kernel_addr_r}
	ext4load mmc \${dev}:1 \${kernel_addr_r} kernel.bin && go \${kernel_addr_r}
done
echo "NexusAI: kernel.bin not found (tried distro part, mmc 1:1, mmc 0:1; fat+ext4)"
EOF
		;;
	esac
	cat > "$STAGING_DIR/README.txt" <<EOF
${display_name} U-Boot boot staging bundle

Contents:
- kernel.bin  Bare-metal NexusAI OS payload
- boot.cmd    U-Boot script source for manual boot or conversion to boot.scr

Important:
- ${bootchain_note}
- Boot the board with the required vendor boot components already provisioned.
- Place this bundle on a FAT-readable partition that U-Boot can access.

Manual U-Boot boot command:
  fatload mmc 0:1 ${KERNEL_LOAD_ADDR} kernel.bin && go ${KERNEL_LOAD_ADDR}

If mkimage is available on the host, you can convert boot.cmd into boot.scr:
  mkimage -A arm64 -T script -C none -n "NexusAI OS" -d boot.cmd boot.scr
EOF

	if command -v mkimage >/dev/null 2>&1; then
		mkimage -A arm64 -T script -C none -n "NexusAI OS" -d "$STAGING_DIR/boot.cmd" "$STAGING_DIR/boot.scr" >/dev/null
		cp "$STAGING_DIR/boot.scr" "$STAGING_DIR/boot.scr.uimg"
		mkdir -p "$STAGING_DIR/boot"
		cp "$STAGING_DIR/boot.scr" "$STAGING_DIR/boot/boot.scr"
		cp "$STAGING_DIR/boot.scr" "$STAGING_DIR/boot/boot.scr.uimg"
	fi
}

write_raspberry_payload() {
	cp "$KERNEL_BIN" "$STAGING_DIR/kernel8.img"
	cat > "$STAGING_DIR/config.txt" <<'EOF'
arm_64bit=1
enable_uart=1
kernel=kernel8.img
disable_overscan=1
EOF

	if [[ -n "$FIRMWARE_DIR" ]]; then
		copy_rpi_firmware "$FIRMWARE_DIR"
		cat > "$STAGING_DIR/README.txt" <<'EOF'
Raspberry Pi boot bundle

Contents:
- kernel8.img  Bare-metal NexusAI OS payload
- config.txt   Minimal firmware boot configuration
- Raspberry Pi firmware and DT assets copied from the supplied firmware directory

Notes:
- Review config.txt for board-specific display, UART, and compatibility settings.
- This bundle assumes the Raspberry Pi firmware will launch kernel8.img directly.
EOF
	else
		cat > "$STAGING_DIR/README.txt" <<'EOF'
Raspberry Pi boot bundle (incomplete firmware set)

Contents:
- kernel8.img  Bare-metal NexusAI OS payload
- config.txt   Minimal firmware boot configuration

Important:
- Raspberry Pi firmware files were not supplied, so this staging directory is not bootable yet.
- Re-run packaging with --firmware-dir pointing at a Raspberry Pi boot firmware directory.
EOF
	fi
}

create_fat_image_macos() {
	local volume_label="$1"
	local attach_output device partition_device root_device

	mkdir -p "$MOUNT_DIR"
	hdiutil create -ov -size "$IMAGE_SIZE" -fs MS-DOS -volname "$volume_label" -type UDIF "$IMAGE_PATH" >/dev/null
	attach_output="$(hdiutil attach -nobrowse -mountpoint "$MOUNT_DIR" "$IMAGE_PATH")"
	partition_device="$(printf '%s\n' "$attach_output" | awk '/^\/dev\// {dev=$1} END {print dev}')"

	if [[ -z "$partition_device" ]]; then
		echo "package_boot_media: failed to determine mounted image device" >&2
		exit 1
	fi

	root_device="$(printf '%s' "$partition_device" | sed 's/s[0-9][0-9]*$//')"
	cp -R "$STAGING_DIR/." "$MOUNT_DIR/"
	sync
	diskutil unmountDisk "$root_device" >/dev/null 2>&1 || true
	hdiutil detach "$root_device" >/dev/null 2>&1 || true
	echo "package_boot_media: FAT image -> $IMAGE_PATH"
	if [[ -n "$ARMBIAN_PARTITION_TYPE" ]]; then
		echo "package_boot_media: Armbian metadata partition type -> $ARMBIAN_PARTITION_TYPE"
	fi
	if rockchip_bootloader_enabled; then
		compose_args=(
			python3 "$REPO_ROOT/tools/compose_rockchip_sd_image.py"
			--payload-image "$IMAGE_PATH"
			--output-image "$DISK_IMAGE_PATH"
			--partition-start-sector "$ROCKCHIP_PARTITION_START_SECTOR"
		)
		if [[ -n "$ROCKCHIP_LOADER_IMAGE" ]]; then
			compose_args+=(--loader-image "$ROCKCHIP_LOADER_IMAGE")
		elif [[ -n "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE" ]]; then
			compose_args+=(--bootloader-window-image "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE")
		elif [[ -n "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ" ]]; then
			compose_args+=(--bootloader-window-image-xz "$ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ")
		else
			compose_args+=(--idbloader "$ROCKCHIP_IDBLOADER" --u-boot-itb "$ROCKCHIP_UBOOT_ITB")
		fi
		"${compose_args[@]}"
	else
		cp "$IMAGE_PATH" "$DISK_IMAGE_PATH"
	fi
	echo "package_boot_media: flash image -> $DISK_IMAGE_PATH"
}

case "$BOARD" in
	orangepi-ai-station|orangepi-5b|orangepi-5-plus|orangepi-5-ultra|arduino-ventuno-q|ti-am62x)
		write_uboot_payload
		VOLUME_LABEL="$(board_volume_label)"
		;;
		raspberry-pi)
		write_raspberry_payload
		VOLUME_LABEL="$(board_volume_label)"
		;;
		*)
			echo "package_boot_media: unsupported board: $BOARD" >&2
			exit 1
			;;
esac

# ── NexusAI ops-bundle (UCF NET-001 / SBX-001 / CR-006 / BOOT-001) ─────────────
# Copies the operator-supplied compliance ops directory into the FAT staging
# area as `nexusai-ops/`.  The kernel reads trust anchors and first-boot
# manifests from this location during early boot — see
# `src/kernel/ops_bundle.rs` for the on-device parser.  Layout is documented
# in `tools/compliance/build_ops_bundle.sh`.
if [[ -n "$OPS_BUNDLE_DIR" ]]; then
	if [[ ! -d "$OPS_BUNDLE_DIR" ]]; then
		echo "package_boot_media: --ops-bundle directory not found: $OPS_BUNDLE_DIR" >&2
		exit 1
	fi
	if [[ ! -f "$OPS_BUNDLE_DIR/manifest.toml" ]]; then
		echo "package_boot_media: ops-bundle missing manifest.toml — see tools/compliance/build_ops_bundle.sh" >&2
		exit 1
	fi
	mkdir -p "$STAGING_DIR/nexusai-ops"
	# Copy the entire bundle directory contents (trust-anchor pubkeys,
	# pre-signed manifests, manifest.toml).  Use 'cp -R' so symlinks the
	# operator may have used to alias keys are preserved.
	cp -R "$OPS_BUNDLE_DIR"/. "$STAGING_DIR/nexusai-ops/"
	echo "package_boot_media: ops-bundle copied -> $STAGING_DIR/nexusai-ops/"
fi

# ── UPD-001 A/B layout (filesystem-level) ──────────────────────────────────
# Mirrors the kernel image into slot-a/ and slot-b/ and writes the
# boot-active.txt=A pointer.  Per-board bootloader configuration that
# actually reads the pointer is documented in
# docs/deployment/AB_PARTITION_LAYOUT.md and is the operator's
# responsibility to wire up (RPi config.txt selection, U-Boot env script).
if [[ "$AB_LAYOUT" -eq 1 ]]; then
	mkdir -p "$STAGING_DIR/slot-a" "$STAGING_DIR/slot-b"
	# The kernel artefact name differs by board.  Detect what
	# write_uboot_payload / write_raspberry_payload produced and mirror it.
	for art in kernel.bin kernel8.img boot.cmd boot.scr; do
		if [[ -f "$STAGING_DIR/$art" ]]; then
			cp "$STAGING_DIR/$art" "$STAGING_DIR/slot-a/$art"
			cp "$STAGING_DIR/$art" "$STAGING_DIR/slot-b/$art"
		fi
	done
	printf 'A' > "$STAGING_DIR/boot-active.txt"
	cat > "$STAGING_DIR/AB_LAYOUT_README.txt" <<'EOF'
NexusAI OS A/B layout (UPD-001)

This bundle ships TWO mirror copies of the kernel image (slot-a/ and
slot-b/) plus a boot-active.txt pointer file the bootloader reads to
decide which slot to load.

On first boot, slot A is active.  The kernel-side OTA module
(src/kernel/ota.rs) writes a new image into the inactive slot,
flips boot-active.txt during stage_candidate / mark_pending_boot,
and rolls back by reverting boot-active.txt on confirm_boot_failure.

Per-board bootloader configuration for slot selection is documented
in docs/deployment/AB_PARTITION_LAYOUT.md.  Without that
configuration, the bootloader will keep loading slot-a regardless of
the pointer file — operator action required.
EOF
	echo "package_boot_media: A/B layout -> $STAGING_DIR/slot-a/ + slot-b/ (active=A)"
fi

tar -C "$STAGING_DIR" -czf "$ARCHIVE_PATH" .
	echo "package_boot_media: staging dir -> $STAGING_DIR"
	echo "package_boot_media: archive     -> $ARCHIVE_PATH"

if [[ "$(uname -s)" == "Darwin" ]] && command -v hdiutil >/dev/null 2>&1 && command -v diskutil >/dev/null 2>&1; then
	create_fat_image_macos "$VOLUME_LABEL"
else
	echo "package_boot_media: FAT image generation skipped (supported automatically on macOS only in this repository)"
fi
