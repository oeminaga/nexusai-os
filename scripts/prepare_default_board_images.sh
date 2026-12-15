#!/bin/bash

set -euo pipefail

usage() {
	cat <<'EOF'
Usage:
  prepare_default_board_images.sh [--config <path>] [--dry-run] [--verify-only]

Run prepare_board_images.sh using a default configuration file.

Default config:
  scripts/board_image_defaults.env

Common examples:
  scripts/prepare_default_board_images.sh
  scripts/prepare_default_board_images.sh --dry-run
  scripts/prepare_default_board_images.sh --verify-only
  scripts/prepare_default_board_images.sh --config scripts/my-board-config.env

The config file may set:
  NEXUSAI_BOARD_IMAGE_BOARDS
  NEXUSAI_BOARD_IMAGE_OUTPUT_ROOT
  NEXUSAI_BOARD_IMAGE_SIZE
  NEXUSAI_RK3588_LOAD_ADDR
  NEXUSAI_GENERIC_UBOOT_LOAD_ADDR
  NEXUSAI_RPI_FIRMWARE_DIR
	NEXUSAI_ROCKCHIP_BOOTLOADER_DIR
	NEXUSAI_ROCKCHIP_LOADER_IMAGE
	NEXUSAI_ROCKCHIP_IDBLOADER
	NEXUSAI_ROCKCHIP_UBOOT_ITB
	NEXUSAI_ROCKCHIP_PARTITION_START_SECTOR
  NEXUSAI_SYNC_ORANGEPI_AI_STATION
  NEXUSAI_SYNC_ORANGEPI_5_ULTRA
  NEXUSAI_SYNC_ARDUINO_VENTUNO_Q
  NEXUSAI_SYNC_TI_AM62X
  NEXUSAI_SYNC_RASPBERRY_PI
  NEXUSAI_FLASH_MANIFEST_DIR
  NEXUSAI_VERIFY_ONLY
  NEXUSAI_DRY_RUN
EOF
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
CONFIG_PATH="$SCRIPT_DIR/board_image_defaults.env"
CLI_DRY_RUN=0
CLI_VERIFY_ONLY=0

bool_enabled() {
	case "${1:-0}" in
		1|true|TRUE|yes|YES|on|ON) return 0 ;;
		*) return 1 ;;
	esac
}

while [[ $# -gt 0 ]]; do
	case "$1" in
		--config)
			CONFIG_PATH="$2"
			shift 2
			;;
		--dry-run)
			CLI_DRY_RUN=1
			shift
			;;
		--verify-only)
			CLI_VERIFY_ONLY=1
			shift
			;;
		-h|--help)
			usage
			exit 0
			;;
		*)
			echo "prepare_default_board_images: unknown argument: $1" >&2
			usage >&2
			exit 1
			;;
	esac
done

if [[ ! -f "$CONFIG_PATH" ]]; then
	echo "prepare_default_board_images: config not found: $CONFIG_PATH" >&2
	exit 1
fi

# shellcheck disable=SC1090
source "$CONFIG_PATH"

: "${NEXUSAI_GENERIC_UBOOT_LOAD_ADDR:=0x40080000}"
: "${NEXUSAI_ROCKCHIP_BOOTLOADER_DIR:=}"
: "${NEXUSAI_ROCKCHIP_LOADER_IMAGE:=}"
: "${NEXUSAI_ROCKCHIP_IDBLOADER:=}"
: "${NEXUSAI_ROCKCHIP_UBOOT_ITB:=}"
: "${NEXUSAI_ROCKCHIP_PARTITION_START_SECTOR:=32768}"
: "${NEXUSAI_SYNC_ARDUINO_VENTUNO_Q:=}"
: "${NEXUSAI_SYNC_TI_AM62X:=}"

args=(
	--boards "$NEXUSAI_BOARD_IMAGE_BOARDS"
	--output-root "$NEXUSAI_BOARD_IMAGE_OUTPUT_ROOT"
	--image-size "$NEXUSAI_BOARD_IMAGE_SIZE"
	--rk3588-load-addr "$NEXUSAI_RK3588_LOAD_ADDR"
	--generic-load-addr "$NEXUSAI_GENERIC_UBOOT_LOAD_ADDR"
	--manifest-dir "$NEXUSAI_FLASH_MANIFEST_DIR"
)

if [[ -n "$NEXUSAI_RPI_FIRMWARE_DIR" ]]; then
	args+=(--rpi-firmware-dir "$NEXUSAI_RPI_FIRMWARE_DIR")
fi
if [[ -n "$NEXUSAI_ROCKCHIP_BOOTLOADER_DIR" ]]; then
	args+=(--rockchip-bootloader-dir "$NEXUSAI_ROCKCHIP_BOOTLOADER_DIR")
fi
if [[ -n "$NEXUSAI_ROCKCHIP_LOADER_IMAGE" ]]; then
	args+=(--rockchip-loader-image "$NEXUSAI_ROCKCHIP_LOADER_IMAGE")
fi
if [[ -n "$NEXUSAI_ROCKCHIP_IDBLOADER" ]]; then
	args+=(--rockchip-idbloader "$NEXUSAI_ROCKCHIP_IDBLOADER")
fi
if [[ -n "$NEXUSAI_ROCKCHIP_UBOOT_ITB" ]]; then
	args+=(--rockchip-u-boot-itb "$NEXUSAI_ROCKCHIP_UBOOT_ITB")
fi
args+=(--rockchip-partition-start-sector "$NEXUSAI_ROCKCHIP_PARTITION_START_SECTOR")
if [[ -n "$NEXUSAI_SYNC_ORANGEPI_AI_STATION" ]]; then
	args+=(--sync-orangepi-ai-station "$NEXUSAI_SYNC_ORANGEPI_AI_STATION")
fi
if [[ -n "$NEXUSAI_SYNC_ORANGEPI_5_ULTRA" ]]; then
	args+=(--sync-orangepi-5-ultra "$NEXUSAI_SYNC_ORANGEPI_5_ULTRA")
fi
if [[ -n "$NEXUSAI_SYNC_ARDUINO_VENTUNO_Q" ]]; then
	args+=(--sync-arduino-ventuno-q "$NEXUSAI_SYNC_ARDUINO_VENTUNO_Q")
fi
if [[ -n "$NEXUSAI_SYNC_TI_AM62X" ]]; then
	args+=(--sync-ti-am62x "$NEXUSAI_SYNC_TI_AM62X")
fi
if [[ -n "$NEXUSAI_SYNC_RASPBERRY_PI" ]]; then
	args+=(--sync-raspberry-pi "$NEXUSAI_SYNC_RASPBERRY_PI")
fi
if [[ "$CLI_VERIFY_ONLY" -eq 1 ]] || bool_enabled "$NEXUSAI_VERIFY_ONLY"; then
	args+=(--verify-only)
fi
if [[ "$CLI_DRY_RUN" -eq 1 ]] || bool_enabled "$NEXUSAI_DRY_RUN"; then
	args+=(--dry-run)
fi

echo "prepare_default_board_images: config -> $CONFIG_PATH"
cd "$REPO_ROOT"
exec bash "$SCRIPT_DIR/prepare_board_images.sh" "${args[@]}"
