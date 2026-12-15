#!/bin/bash

set -euo pipefail

if [[ -d "$HOME/.cargo/bin" ]]; then
	export PATH="$HOME/.cargo/bin:$PATH"
fi

usage() {
	cat <<'EOF'
Usage:
  prepare_board_media.sh [options]

One entrypoint for selecting a NexusAI OS board, preparing its boot bundle,
copying it to an SD card or mounted FAT volume, and optionally ejecting it.

Boards:
  all                    Build/package every supported board
	orange-pi              Orange Pi AI Station, Orange Pi 5B, Orange Pi 5 Plus, and Orange Pi 5 Ultra
  edge                   Arduino Ventuno Q and TI AM62x
  orangepi-ai-station    Orange Pi AI Station
	orangepi-5b            Orange Pi 5B
	orangepi-5-plus        Orange Pi 5 Plus
  orangepi-5-ultra       Orange Pi 5 Ultra
  arduino-ventuno-q      Arduino Ventuno Q
  ti-am62x               Texas Instruments AM62x
  raspberry-pi           Raspberry Pi

Destination modes:
	--mount-point <path>   Safe mode: copy to an already mounted FAT partition
	--device <disk>        Destructive mode with --format --yes: write the full
												 raw board image for Orange Pi, or erase/create FAT/copy
												 for boards that only ship payload bundles
  --package-only         Build/package the selected board bundle without copying to media

Quick starts:
  Interactive wizard:
    bash scripts/prepare_board_media.sh

  Safe mounted-volume mode:
    bash scripts/prepare_board_media.sh --board ti-am62x --mount-point /Volumes/NXAI_TI

  Destructive SD-card format mode:
    bash scripts/prepare_board_media.sh --board raspberry-pi --device /dev/diskN --format --yes \
      --rpi-firmware-dir /path/to/raspberrypi/bootfiles

  Package-only mode:
    bash scripts/prepare_board_media.sh --board edge --package-only

Options:
  --board <board>                 Board or board group to prepare
  --output-root <dir>             Board image output/staging root (default: .state/board-images)
  --staging-dir <dir>             Use one exact staging directory for media copy
  --image-size <size>             FAT image size for package generation (default: 64m)
  --rk3588-load-addr <hex>        U-Boot load/go address for RK3588 boards (default: 0x00480000)
  --generic-load-addr <hex>       U-Boot load/go address for generic edge boards (default: 0x40080000)
  --rpi-firmware-dir <dir>        Raspberry Pi firmware bootfiles to include and require
  --manifest-dir <dir>            Flash manifest directory (default: .state/flash-manifests)
  --volume-label <name>           FAT label to use when formatting a device
  --mount-dir <dir>               Linux mount directory for formatted device mode
  --format                        Erase and format --device as a FAT card
  --yes                           Required with --device; confirms destructive formatting
  --skip-build                    Reuse an existing staged bundle
  --verify-only                   Run media sync preflight without copying
  --dry-run                       Print commands without executing lower-level operations
  --eject                         Eject/unmount the prepared card after copying
  --gui                           Launch the desktop wizard
  --non-interactive               Fail instead of prompting for missing board/destination
  --explain                       Explain modes, safety rules, and board boot caveats
  --list-devices                  Show candidate removable devices
  --list-boards                   Print supported boards and exit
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
PACKAGE_ONLY=0
NON_INTERACTIVE=0
EXPLAIN_ONLY=0
LIST_DEVICES=0
LAUNCH_GUI=0

list_boards() {
	cat <<'EOF'
all
orange-pi
edge
orangepi-ai-station
orangepi-5b
orangepi-5-plus
orangepi-5-ultra
arduino-ventuno-q
ti-am62x
raspberry-pi
EOF
}

run_info_cmd() {
	printf '+'
	printf ' %q' "$@"
	printf '\n'
	if [[ "$DRY_RUN" -eq 0 ]]; then
		"$@"
	fi
}

explain_workflow() {
	cat <<'EOF'
NexusAI OS board media preparation

Mounted-volume mode:
- Safest path.
- You format and mount the SD/FAT boot partition yourself.
- The script builds the selected board payload and copies the staged files.
- Use this when you are unsure which whole disk path belongs to the SD card.

Device-format mode:
- Destructive path.
- Requires --device, --format, and --yes.
- For Orange Pi boards, writes the composed raw `disk.img` so Rockchip loader
	sectors match the Armbian-style SD layout.
- For Raspberry Pi, Ventuno Q, and TI AM62x, erases the selected device,
	creates a FAT card, then copies the staged bundle.
- Run --list-devices first and verify the device path carefully.

Package-only mode:
- Builds board bundles under --output-root and does not touch media.
- Supports board groups such as all, orange-pi, and edge.

Board boot caveats:
- Raspberry Pi needs firmware boot files for a complete boot card.
- Orange Pi mounted-volume sync refreshes only the FAT payload and assumes the
	board's bootloader already exists; destructive device mode writes the full raw
	disk image instead.
- Ventuno Q and TI AM62x outputs are U-Boot payload media only.
- Vendor first-stage boot firmware must already be provisioned for U-Boot boards.
EOF
}

list_devices() {
	local host_os
	host_os="$(uname -s)"
	echo "Device discovery for $host_os"
	case "$host_os" in
		Darwin)
			if [[ "$DRY_RUN" -eq 1 ]]; then
				run_info_cmd diskutil list external physical
			elif command -v diskutil >/dev/null 2>&1; then
				run_info_cmd diskutil list external physical
			else
				echo "prepare_board_media: diskutil not found" >&2
				exit 1
			fi
			;;
		Linux)
			if [[ "$DRY_RUN" -eq 1 ]]; then
				run_info_cmd lsblk -o NAME,SIZE,TYPE,TRAN,MODEL,MOUNTPOINTS
			elif command -v lsblk >/dev/null 2>&1; then
				run_info_cmd lsblk -o NAME,SIZE,TYPE,TRAN,MODEL,MOUNTPOINTS
			else
				echo "prepare_board_media: lsblk not found" >&2
				exit 1
			fi
			;;
		*)
			echo "prepare_board_media: device listing is supported on macOS and Linux only (got $host_os)" >&2
			exit 1
			;;
	esac
}

board_label() {
	case "$1" in
		all) printf '%s' "All supported boards" ;;
		orange-pi|orangepi) printf '%s' "Orange Pi group" ;;
		edge|edge-devices|other-edge) printf '%s' "Edge group" ;;
		orangepi-ai-station) printf '%s' "Orange Pi AI Station" ;;
		orangepi-5b) printf '%s' "Orange Pi 5B" ;;
		orangepi-5-plus) printf '%s' "Orange Pi 5 Plus" ;;
		orangepi-5-ultra) printf '%s' "Orange Pi 5 Ultra" ;;
		arduino-ventuno-q) printf '%s' "Arduino Ventuno Q" ;;
		ti-am62x) printf '%s' "TI AM62x" ;;
		raspberry-pi) printf '%s' "Raspberry Pi" ;;
		*) printf '%s' "$1" ;;
	esac
}

board_note() {
	case "$1" in
		raspberry-pi)
			printf '%s' "Needs Raspberry Pi firmware files for a complete boot card."
			;;
		orangepi-ai-station|orangepi-5b|orangepi-5-plus|orangepi-5-ultra)
			printf '%s' "Creates a U-Boot payload bundle; Rockchip boot firmware is not provisioned here."
			;;
		arduino-ventuno-q|ti-am62x)
			printf '%s' "Creates a U-Boot payload bundle; vendor boot firmware is not provisioned here."
			;;
		all|orange-pi|orangepi|edge|edge-devices|other-edge)
			printf '%s' "Board group can be packaged together; select one board when copying to media."
			;;
		*)
			printf '%s' "Review board-specific boot requirements before first boot."
			;;
	esac
}

normalize_board_token() {
	case "$1" in
		all|orange-pi|orangepi|edge|edge-devices|other-edge|orangepi-ai-station|orangepi-5b|orangepi-5-plus|orangepi-5-ultra|arduino-ventuno-q|ti-am62x|raspberry-pi)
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

expand_boards() {
	local token="$1"
	case "$token" in
		all)
			printf '%s\n' orangepi-ai-station orangepi-5b orangepi-5-plus orangepi-5-ultra arduino-ventuno-q ti-am62x raspberry-pi
			;;
		orange-pi|orangepi)
			printf '%s\n' orangepi-ai-station orangepi-5b orangepi-5-plus orangepi-5-ultra
			;;
		edge|edge-devices|other-edge)
			printf '%s\n' arduino-ventuno-q ti-am62x
			;;
		orangepi-ai-station|orangepi-5b|orangepi-5-plus|orangepi-5-ultra|arduino-ventuno-q|ti-am62x|raspberry-pi)
			printf '%s\n' "$token"
			;;
		*)
			return 1
			;;
	esac
}

join_words() {
	local first=1 item
	for item in "$@"; do
		if [[ "$first" -eq 1 ]]; then
			printf '%s' "$item"
			first=0
		else
			printf ' %s' "$item"
		fi
	done
}

prompt_value() {
	local prompt="$1" default="${2:-}" value
	if [[ -n "$default" ]]; then
		read -r -p "$prompt [$default]: " value
		printf '%s' "${value:-$default}"
	else
		read -r -p "$prompt: " value
		printf '%s' "$value"
	fi
}

prompt_yes_no() {
	local prompt="$1" default="${2:-n}" answer
	read -r -p "$prompt [$default]: " answer
	answer="${answer:-$default}"
	case "$answer" in
		y|Y|yes|YES) return 0 ;;
		*) return 1 ;;
	esac
}

prompt_board() {
	local choice
	cat <<'EOF'
NexusAI OS Board Media Wizard

Select board:
  1) Orange Pi AI Station  - RK3588S U-Boot payload
  2) Orange Pi 5B          - RK3588S U-Boot payload
  3) Orange Pi 5 Plus      - RK3588 U-Boot payload
  4) Orange Pi 5 Ultra     - RK3588 U-Boot payload
  5) Arduino Ventuno Q     - Edge U-Boot payload
  6) TI AM62x              - Edge U-Boot payload + TIDL profile
  7) Raspberry Pi          - Firmware boot partition payload
  8) Orange Pi group       - Package all Orange Pi bundles
  9) Edge group            - Package Ventuno Q and TI AM62x bundles
 10) All supported boards  - Package every board bundle
EOF
	choice="$(prompt_value "Board selection" "1")"
	case "$choice" in
		1) BOARD="orangepi-ai-station" ;;
		2) BOARD="orangepi-5b" ;;
		3) BOARD="orangepi-5-plus" ;;
		4) BOARD="orangepi-5-ultra" ;;
		5) BOARD="arduino-ventuno-q" ;;
		6) BOARD="ti-am62x" ;;
		7) BOARD="raspberry-pi" ;;
		8) BOARD="orange-pi" ;;
		9) BOARD="edge" ;;
		10) BOARD="all" ;;
		*) BOARD="$choice" ;;
	esac
}

prompt_destination() {
	local choice
	cat <<'EOF'
Select destination:
  1) Mounted FAT partition or boot volume  - safest
  2) Whole SD card device: erase, format, copy  - DESTROYS DATA
  3) Package only: build bundle, do not copy
EOF
	choice="$(prompt_value "Destination selection" "1")"
	case "$choice" in
		1)
			MOUNT_POINT="$(prompt_value "Mounted FAT path")"
			;;
		2)
			if prompt_yes_no "Show candidate devices first" "y"; then
				list_devices
			fi
			DEVICE="$(prompt_value "Whole SD card device path")"
			FORMAT_DEVICE=1
			echo "This will DESTROY ALL DATA on $DEVICE."
			if prompt_yes_no "Type yes to erase and format $DEVICE" "n"; then
				YES=1
			fi
			;;
		3)
			PACKAGE_ONLY=1
			;;
		*)
			echo "prepare_board_media: unsupported destination selection: $choice" >&2
			exit 1
			;;
	esac
}

destination_mode() {
	if [[ "$PACKAGE_ONLY" -eq 1 ]]; then
		printf '%s' "package-only"
	elif [[ -n "$MOUNT_POINT" ]]; then
		printf '%s' "mounted-volume"
	elif [[ -n "$DEVICE" ]]; then
		printf '%s' "device-format"
	else
		printf '%s' "not selected"
	fi
}

print_plan_summary() {
	local expanded=() board mode
	while IFS= read -r board; do
		expanded+=("$board")
	done < <(expand_boards "$BOARD")
	mode="$(destination_mode)"

	cat <<EOF
Plan summary
- Board selection: $(board_label "$BOARD")
- Expanded boards: $(join_words "${expanded[@]}")
- Mode: $mode
- Output root: $OUTPUT_ROOT
- Manifest dir: $MANIFEST_DIR
- Image size: $IMAGE_SIZE
EOF

	if [[ -n "$MOUNT_POINT" ]]; then
		echo "- Target mount: $MOUNT_POINT"
	fi
	if [[ -n "$DEVICE" ]]; then
		echo "- Target device: $DEVICE"
	fi
	if [[ -n "$STAGING_DIR" ]]; then
		echo "- Exact staging dir: $STAGING_DIR"
	fi
	if [[ -n "$RPI_FIRMWARE_DIR" ]]; then
		echo "- Raspberry Pi firmware: $RPI_FIRMWARE_DIR"
	fi
	if [[ -n "$VOLUME_LABEL" ]]; then
		echo "- Volume label: $VOLUME_LABEL"
	fi
	if [[ "$FORMAT_DEVICE" -eq 1 ]]; then
		echo "- Format: yes - DESTROYS DATA on $DEVICE"
	else
		echo "- Format: no"
	fi
	if [[ "$SKIP_BUILD" -eq 1 ]]; then
		echo "- Build: skipped, reusing existing staging"
	else
		echo "- Build: enabled"
	fi
	if [[ "$VERIFY_ONLY" -eq 1 ]]; then
		echo "- Copy: verify-only, no files copied"
	elif [[ "$PACKAGE_ONLY" -eq 1 ]]; then
		echo "- Copy: no media copy"
	else
		echo "- Copy: enabled"
	fi
	if [[ "$DRY_RUN" -eq 1 ]]; then
		echo "- Dry run: yes"
	fi
	if [[ "$EJECT_AFTER" -eq 1 ]]; then
		echo "- Finalization: eject/unmount after copy"
	else
		echo "- Finalization: leave mounted"
	fi
	echo "- Note: $(board_note "$BOARD")"
	echo
}

confirm_plan_if_interactive() {
	if [[ "$NON_INTERACTIVE" -eq 1 ]]; then
		return
	fi
	if [[ "$FORMAT_DEVICE" -eq 1 && "$YES" -ne 1 ]]; then
		echo "prepare_board_media: destructive formatting was not confirmed" >&2
		exit 1
	fi
	if ! prompt_yes_no "Proceed with this plan" "y"; then
		echo "prepare_board_media: cancelled"
		exit 0
	fi
}

prompt_optional_settings() {
	if [[ "$BOARD" == "raspberry-pi" ]]; then
		RPI_FIRMWARE_DIR="$(prompt_value "Raspberry Pi firmware directory (empty for incomplete staging)" "")"
	fi
	if [[ "$PACKAGE_ONLY" -eq 0 ]]; then
		if prompt_yes_no "Eject/unmount after copy" "n"; then
			EJECT_AFTER=1
		fi
	fi
}

prepare_package_only() {
	local args expanded=()
	while IFS= read -r board; do
		expanded+=("$board")
	done < <(expand_boards "$BOARD")

	echo "prepare_board_media: package-only boards -> $(join_words "${expanded[@]}")"

	if [[ "$SKIP_BUILD" -eq 1 ]]; then
		echo "prepare_board_media: skip build, no package command executed"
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

	"${args[@]}"
}

prepare_media() {
	local expanded=() args
	while IFS= read -r board; do
		expanded+=("$board")
	done < <(expand_boards "$BOARD")

	if [[ "${#expanded[@]}" -ne 1 ]]; then
		echo "prepare_board_media: board groups require --package-only; select one board for media copy" >&2
		exit 1
	fi

	BOARD="${expanded[0]}"
	args=(
		bash "$SCRIPT_DIR/prepare_sd_card.sh"
		--board "$BOARD"
		--output-root "$OUTPUT_ROOT"
		--image-size "$IMAGE_SIZE"
		--rk3588-load-addr "$RK3588_LOAD_ADDR"
		--generic-load-addr "$GENERIC_LOAD_ADDR"
		--manifest-dir "$MANIFEST_DIR"
	)
	if [[ -n "$MOUNT_POINT" ]]; then
		args+=(--mount-point "$MOUNT_POINT")
	fi
	if [[ -n "$DEVICE" ]]; then
		args+=(--device "$DEVICE")
	fi
	if [[ -n "$STAGING_DIR" ]]; then
		args+=(--staging-dir "$STAGING_DIR")
	fi
	if [[ -n "$RPI_FIRMWARE_DIR" ]]; then
		args+=(--rpi-firmware-dir "$RPI_FIRMWARE_DIR")
	fi
	if [[ -n "$OPS_BUNDLE_DIR" ]]; then
		args+=(--ops-bundle "$OPS_BUNDLE_DIR")
	fi
	if [[ "$AB_LAYOUT" -eq 1 ]]; then
		args+=(--ab-layout)
	fi
	if [[ -n "$VOLUME_LABEL" ]]; then
		args+=(--volume-label "$VOLUME_LABEL")
	fi
	if [[ -n "$MOUNT_DIR" ]]; then
		args+=(--mount-dir "$MOUNT_DIR")
	fi
	if [[ "$FORMAT_DEVICE" -eq 1 ]]; then
		args+=(--format)
	fi
	if [[ "$YES" -eq 1 ]]; then
		args+=(--yes)
	fi
	if [[ "$SKIP_BUILD" -eq 1 ]]; then
		args+=(--skip-build)
	fi
	if [[ "$VERIFY_ONLY" -eq 1 ]]; then
		args+=(--verify-only)
	fi
	if [[ "$DRY_RUN" -eq 1 ]]; then
		args+=(--dry-run)
	fi
	if [[ "$EJECT_AFTER" -eq 1 ]]; then
		args+=(--eject)
	fi

	"${args[@]}"
}

print_final_notes() {
	local primary_board="$1"
	cat <<EOF
prepare_board_media: finalized board=$primary_board

Next boot notes:
- Raspberry Pi requires firmware files on the FAT boot partition for a complete boot card.
- Orange Pi, Ventuno Q, and TI AM62x bundles are U-Boot payload media; vendor first-stage boot firmware must already be provisioned.
- RK3588 U-Boot command: fatload mmc 0:1 ${RK3588_LOAD_ADDR} kernel.bin && go ${RK3588_LOAD_ADDR}
- Generic edge U-Boot command: fatload mmc 0:1 ${GENERIC_LOAD_ADDR} kernel.bin && go ${GENERIC_LOAD_ADDR}
EOF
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
		--package-only)
			PACKAGE_ONLY=1
			shift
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
		--rpi-firmware-dir)
			RPI_FIRMWARE_DIR="$2"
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
		--gui)
			LAUNCH_GUI=1
			shift
			;;
		--non-interactive)
			NON_INTERACTIVE=1
			shift
			;;
		--explain)
			EXPLAIN_ONLY=1
			shift
			;;
		--list-devices)
			LIST_DEVICES=1
			shift
			;;
		--list-boards)
			list_boards
			exit 0
			;;
		-h|--help)
			usage
			exit 0
			;;
		*)
			echo "prepare_board_media: unknown argument: $1" >&2
			usage >&2
			exit 1
			;;
	esac
done

if [[ "$LAUNCH_GUI" -eq 1 ]]; then
	exec "${PYTHON:-python3}" "$SCRIPT_DIR/prepare_board_media_gui.py"
fi

if [[ "$EXPLAIN_ONLY" -eq 1 ]]; then
	explain_workflow
	exit 0
fi

if [[ "$LIST_DEVICES" -eq 1 ]]; then
	list_devices
	exit 0
fi

if [[ -z "$BOARD" ]]; then
	if [[ "$NON_INTERACTIVE" -eq 1 ]]; then
		echo "prepare_board_media: --board is required in --non-interactive mode" >&2
		exit 1
	fi
	prompt_board
fi

if ! BOARD="$(normalize_board_token "$BOARD")"; then
	echo "prepare_board_media: unsupported board: $BOARD" >&2
	usage >&2
	exit 1
fi

if [[ "$PACKAGE_ONLY" -eq 0 && -z "$MOUNT_POINT" && -z "$DEVICE" ]]; then
	if [[ "$NON_INTERACTIVE" -eq 1 ]]; then
		echo "prepare_board_media: provide --mount-point, --device, or --package-only in --non-interactive mode" >&2
		exit 1
	fi
	prompt_destination
fi

if [[ "$NON_INTERACTIVE" -eq 0 ]]; then
	prompt_optional_settings
fi

if [[ -n "$MOUNT_POINT" && -n "$DEVICE" ]]; then
	echo "prepare_board_media: use either --mount-point or --device, not both" >&2
	exit 1
fi

cd "$REPO_ROOT"

print_plan_summary
confirm_plan_if_interactive

if [[ "$PACKAGE_ONLY" -eq 1 ]]; then
	prepare_package_only
	print_final_notes "$BOARD"
else
	prepare_media
	print_final_notes "$BOARD"
fi
