#!/bin/bash

set -euo pipefail

if [[ -d "$HOME/.cargo/bin" ]]; then
	export PATH="$HOME/.cargo/bin:$PATH"
fi

usage() {
	cat <<'EOF'
Usage:
  prepare_sd_card.sh --board <board> --mount-point <path> [options]
  prepare_sd_card.sh --board <board> --device <disk> --format --yes [options]

Prepare an SD card or mounted FAT boot volume with a NexusAI OS board bundle.

Supported boards:
  orangepi-ai-station
	orangepi-5b
	orangepi-5-plus
  orangepi-5-ultra
  arduino-ventuno-q
  ti-am62x
  raspberry-pi

Safe path:
  Format or mount the SD card yourself, then pass --mount-point. The script
  builds the selected board bundle and copies the staged boot files.

Destructive path:
  Pass --device <disk> --format --yes to erase the whole removable device,
	then either write the board's raw disk image (Orange Pi) or create a single
	FAT partition and copy the selected board bundle.

Options:
  --output-root <dir>             Board image output/staging root (default: .state/board-images)
  --staging-dir <dir>             Use one exact staging directory instead of the latest under output root
  --image-size <size>             FAT image size for package_boot_media when building (default: 64m)
  --rk3588-load-addr <hex>        U-Boot load/go address for RK3588 boards (default: 0x00480000)
  --generic-load-addr <hex>       U-Boot load/go address for generic edge boards (default: 0x40080000)
  --rpi-firmware-dir <dir>        Raspberry Pi firmware bootfiles to include and require
  --ops-bundle <dir>              NexusAI compliance ops-bundle (forwarded to
                                  package_boot_media so the kernel can read trust
                                  anchors + first-boot manifests at boot)
  --manifest-dir <dir>            Flash manifest directory (default: .state/flash-manifests)
  --volume-label <name>           FAT label to use when formatting a device
  --mount-dir <dir>               Linux mount directory for formatted device mode
  --skip-build                    Reuse an existing staged bundle
  --verify-only                   Run sync preflights without copying files
  --dry-run                       Print commands without executing them
  --eject                         Eject/unmount the prepared card after copying
EOF
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

BOARD=""
MOUNT_POINT=""
DEVICE=""
OUTPUT_ROOT=".state/board-images"
STAGING_DIR=""
IMAGE_SIZE="64m"
RK3588_LOAD_ADDR="0x00480000"
GENERIC_LOAD_ADDR="0x40080000"
RPI_FIRMWARE_DIR=""
OPS_BUNDLE_DIR=""
AB_LAYOUT=0
MANIFEST_DIR=".state/flash-manifests"
VOLUME_LABEL=""
MOUNT_DIR=""
FORMAT_DEVICE=0
YES=0
SKIP_BUILD=0
VERIFY_ONLY=0
DRY_RUN=0
EJECT_AFTER=0

run_cmd() {
	printf '+'
	printf ' %q' "$@"
	printf '\n'
	if [[ "$DRY_RUN" -eq 0 ]]; then
		"$@"
	fi
}

require_command() {
	local cmd="$1"
	if [[ "$DRY_RUN" -eq 1 ]]; then
		return
	fi
	if ! command -v "$cmd" >/dev/null 2>&1; then
		echo "prepare_sd_card: required command not found: $cmd" >&2
		exit 1
	fi
}

normalize_board() {
	case "$1" in
		orangepi-ai-station|orangepi-5b|orangepi-5-plus|orangepi-5-ultra|arduino-ventuno-q|ti-am62x|raspberry-pi)
			printf '%s' "$1"
			;;
		ventuno-q)
			printf '%s' "arduino-ventuno-q"
			;;
		am62x)
			printf '%s' "ti-am62x"
			;;
		*)
			return 1
			;;
	esac
}

board_uses_raw_disk_image() {
	case "$1" in
		orangepi-ai-station|orangepi-5b|orangepi-5-plus|orangepi-5-ultra)
			return 0
			;;
		*)
			return 1
			;;
	esac
}

default_volume_label() {
	case "$1" in
		orangepi-ai-station) printf '%s' "NXAI_OPI" ;;
		orangepi-5b) printf '%s' "NXAI_OPI5B" ;;
		orangepi-5-plus) printf '%s' "NXAI_OPI5P" ;;
		orangepi-5-ultra) printf '%s' "NXAI_OPI5" ;;
		arduino-ventuno-q) printf '%s' "NXAI_VQ" ;;
		ti-am62x) printf '%s' "NXAI_TI" ;;
		raspberry-pi) printf '%s' "bootfs" ;;
		*) printf '%s' "NEXUSAI" ;;
	esac
}

linux_partition_name() {
	local dev="$1" base
	base="$(basename "$dev")"
	case "$base" in
		mmcblk*|nvme*n*|loop*)
			printf '%sp1' "$dev"
			;;
		*)
			printf '%s1' "$dev"
			;;
	esac
}

build_board_bundle() {
	local args
	if [[ "$SKIP_BUILD" -eq 1 ]]; then
		echo "prepare_sd_card: skip build, using existing staging under $OUTPUT_ROOT"
		return
	fi

	args=(
		bash "$SCRIPT_DIR/prepare_board_images.sh"
		--boards "$BOARD"
		--output-root "$OUTPUT_ROOT"
		--image-size "$IMAGE_SIZE"
		--rk3588-load-addr "$RK3588_LOAD_ADDR"
		--generic-load-addr "$GENERIC_LOAD_ADDR"
		--manifest-dir "$MANIFEST_DIR"
	)
	if [[ -n "$RPI_FIRMWARE_DIR" ]]; then
		args+=(--rpi-firmware-dir "$RPI_FIRMWARE_DIR")
	fi
	if [[ -n "$OPS_BUNDLE_DIR" ]]; then
		args+=(--ops-bundle "$OPS_BUNDLE_DIR")
	fi
	if [[ "$AB_LAYOUT" -eq 1 ]]; then
		args+=(--ab-layout)
	fi
	if [[ "$DRY_RUN" -eq 1 ]]; then
		args+=(--dry-run)
	fi

	run_cmd "${args[@]}"
}

flash_raw_image_to_device() {
	local image_path
	image_path="$OUTPUT_ROOT/$BOARD/disk.img"

	if [[ "$DRY_RUN" -eq 0 && ! -f "$image_path" ]]; then
		echo "prepare_sd_card: expected raw disk image not found: $image_path" >&2
		exit 1
	fi

	echo "prepare_sd_card: flash raw image -> $image_path to $DEVICE"
	if [[ "$VERIFY_ONLY" -eq 1 ]]; then
		echo "prepare_sd_card: verify-only mode, raw image flash skipped"
		return
	fi

	run_cmd python3 "$REPO_ROOT/tools/flash_device.py" \
		--log "$MANIFEST_DIR/flash-manifest.json" \
		flash \
		--image "$image_path" \
		--device "$DEVICE" \
		--confirm
}

format_device_macos() {
	require_command diskutil
	run_cmd diskutil eraseDisk MS-DOS "$VOLUME_LABEL" MBRFormat "$DEVICE"
	MOUNT_POINT="/Volumes/$VOLUME_LABEL"

	if [[ "$DRY_RUN" -eq 0 && ! -d "$MOUNT_POINT" ]]; then
		sleep 2
	fi
	if [[ "$DRY_RUN" -eq 0 && ! -d "$MOUNT_POINT" ]]; then
		echo "prepare_sd_card: formatted volume was not mounted at expected path: $MOUNT_POINT" >&2
		exit 1
	fi
}

format_device_linux() {
	local part
	require_command parted
	require_command mkfs.vfat
	require_command mount
	part="$(linux_partition_name "$DEVICE")"
	MOUNT_POINT="${MOUNT_DIR:-/tmp/nexusai-sd-$BOARD}"

	run_cmd sudo parted -s "$DEVICE" mklabel msdos
	run_cmd sudo parted -s "$DEVICE" mkpart primary fat32 1MiB 100%
	if command -v partprobe >/dev/null 2>&1; then
		run_cmd sudo partprobe "$DEVICE"
	fi
	if [[ "$DRY_RUN" -eq 0 ]]; then
		sleep 1
	fi
	run_cmd sudo mkfs.vfat -F 32 -n "$VOLUME_LABEL" "$part"
	run_cmd mkdir -p "$MOUNT_POINT"
	run_cmd sudo mount "$part" "$MOUNT_POINT"
	run_cmd sudo chown "$(id -u):$(id -g)" "$MOUNT_POINT"
}

format_device() {
	local host_os
	VOLUME_LABEL="${VOLUME_LABEL:-$(default_volume_label "$BOARD")}"
	echo "prepare_sd_card: format device -> $DEVICE label=$VOLUME_LABEL"
	host_os="$(uname -s)"
	case "$host_os" in
		Darwin)
			format_device_macos
			;;
		Linux)
			format_device_linux
			;;
		*)
			echo "prepare_sd_card: device formatting is supported on macOS and Linux only (got $host_os)" >&2
			exit 1
			;;
	esac
}

sync_to_mount() {
	local args
	args=(
		bash "$SCRIPT_DIR/sync_boot_media.sh"
		--board "$BOARD"
		--mount-point "$MOUNT_POINT"
		--manifest-dir "$MANIFEST_DIR"
	)
	if [[ -n "$STAGING_DIR" ]]; then
		args+=(--staging-dir "$STAGING_DIR")
	else
		args+=(--staging-root "$OUTPUT_ROOT")
	fi
	if [[ "$VERIFY_ONLY" -eq 1 ]]; then
		args+=(--verify-only)
	fi
	if [[ "$BOARD" == "raspberry-pi" && -n "$RPI_FIRMWARE_DIR" ]]; then
		args+=(--require-rpi-firmware)
	fi

	run_cmd "${args[@]}"
}

eject_if_requested() {
	local host_os
	if [[ "$EJECT_AFTER" -eq 0 ]]; then
		return
	fi

	host_os="$(uname -s)"
	case "$host_os" in
		Darwin)
			if [[ -n "$DEVICE" ]]; then
				run_cmd diskutil eject "$DEVICE"
			else
				run_cmd diskutil unmount "$MOUNT_POINT"
			fi
			;;
		Linux)
			run_cmd sync
			run_cmd sudo umount "$MOUNT_POINT"
			;;
		*)
			echo "prepare_sd_card: eject is supported on macOS and Linux only (got $host_os)" >&2
			exit 1
			;;
	esac
}

while [[ $# -gt 0 ]]; do
	case "$1" in
		--board)
			BOARD="$2"
			shift 2
			;;
		--mount-point)
			MOUNT_POINT="$2"
			shift 2
			;;
		--device)
			DEVICE="$2"
			shift 2
			;;
		--output-root|--staging-root)
			OUTPUT_ROOT="$2"
			shift 2
			;;
		--staging-dir)
			STAGING_DIR="$2"
			shift 2
			;;
		--image-size)
			IMAGE_SIZE="$2"
			shift 2
			;;
		--rk3588-load-addr)
			RK3588_LOAD_ADDR="$2"
			shift 2
			;;
		--generic-load-addr)
			GENERIC_LOAD_ADDR="$2"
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
		--rpi-firmware-dir)
			RPI_FIRMWARE_DIR="$2"
			shift 2
			;;
		--manifest-dir)
			MANIFEST_DIR="$2"
			shift 2
			;;
		--volume-label)
			VOLUME_LABEL="$2"
			shift 2
			;;
		--mount-dir)
			MOUNT_DIR="$2"
			shift 2
			;;
		--format)
			FORMAT_DEVICE=1
			shift
			;;
		--yes)
			YES=1
			shift
			;;
		--skip-build)
			SKIP_BUILD=1
			shift
			;;
		--verify-only)
			VERIFY_ONLY=1
			shift
			;;
		--dry-run)
			DRY_RUN=1
			shift
			;;
		--eject)
			EJECT_AFTER=1
			shift
			;;
		-h|--help)
			usage
			exit 0
			;;
		*)
			echo "prepare_sd_card: unknown argument: $1" >&2
			usage >&2
			exit 1
			;;
	esac
done

if [[ -z "$BOARD" ]]; then
	echo "prepare_sd_card: --board is required" >&2
	usage >&2
	exit 1
fi
if ! BOARD="$(normalize_board "$BOARD")"; then
	echo "prepare_sd_card: unsupported board: $BOARD" >&2
	usage >&2
	exit 1
fi

if [[ -n "$MOUNT_POINT" && -n "$DEVICE" ]]; then
	echo "prepare_sd_card: use either --mount-point or --device, not both" >&2
	exit 1
fi
if [[ -z "$MOUNT_POINT" && -z "$DEVICE" ]]; then
	echo "prepare_sd_card: provide --mount-point for safe copy mode, or --device --format --yes for destructive device mode" >&2
	exit 1
fi
if [[ "$FORMAT_DEVICE" -eq 1 && -z "$DEVICE" ]]; then
	echo "prepare_sd_card: --format requires --device" >&2
	exit 1
fi
if [[ -n "$DEVICE" && "$FORMAT_DEVICE" -ne 1 ]]; then
	echo "prepare_sd_card: --device mode requires --format so the target layout is explicit" >&2
	exit 1
fi
if [[ -n "$DEVICE" && "$YES" -ne 1 ]]; then
	echo "prepare_sd_card: refusing to erase $DEVICE without --yes" >&2
	exit 1
fi
if [[ "$DRY_RUN" -eq 0 && -n "$DEVICE" && ! -e "$DEVICE" ]]; then
	echo "prepare_sd_card: device not found: $DEVICE" >&2
	exit 1
fi
if [[ "$DRY_RUN" -eq 0 && -n "$MOUNT_POINT" && ! -d "$MOUNT_POINT" ]]; then
	echo "prepare_sd_card: mount point not found: $MOUNT_POINT" >&2
	exit 1
fi

cd "$REPO_ROOT"

build_board_bundle
if [[ -n "$DEVICE" ]]; then
	if board_uses_raw_disk_image "$BOARD"; then
		flash_raw_image_to_device
	else
		format_device
		sync_to_mount
	fi
else
	sync_to_mount
fi
eject_if_requested

echo "prepare_sd_card: complete"
