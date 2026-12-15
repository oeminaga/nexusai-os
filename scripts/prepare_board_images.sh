#!/bin/bash

set -euo pipefail

if [[ -d "$HOME/.cargo/bin" ]]; then
	export PATH="$HOME/.cargo/bin:$PATH"
fi

usage() {
	cat <<'EOF'
Usage:
  prepare_board_images.sh [options]

Build and package NexusAI OS boot bundles for supported physical boards.

Boards:
	all                    Orange Pi AI Station, Orange Pi 5B, Orange Pi 5 Plus, Orange Pi 5 Ultra, Arduino Ventuno Q, TI AM62x, Raspberry Pi
	orange-pi              Orange Pi AI Station, Orange Pi 5B, Orange Pi 5 Plus, and Orange Pi 5 Ultra
  edge                   Arduino Ventuno Q and TI AM62x
  orangepi-ai-station    RK3588S full AI Station feature bundle
	orangepi-5b            RK3588S Orange Pi 5B feature bundle
	orangepi-5-plus        RK3588 Orange Pi 5 Plus feature bundle
  orangepi-5-ultra       RK3588 full Orange Pi 5 Ultra feature bundle
  arduino-ventuno-q      Ventuno Q display/camera edge feature bundle
  ti-am62x               TI AM62x display/camera/TIDL edge feature bundle
  raspberry-pi           Raspberry Pi feature bundle

Options:
  --boards <list>                 Comma-separated board list (default: all)
  --output-root <dir>             Output root (default: .state/board-images)
  --image-size <size>             FAT image size for package_boot_media (default: 64m)
  --rk3588-load-addr <hex>        U-Boot load/go address for RK3588 boards (default: 0x00480000)
  --generic-load-addr <hex>       U-Boot load/go address for generic edge boards (default: 0x40080000)
  --rpi-firmware-dir <dir>        Raspberry Pi firmware bootfiles to include
  --ops-bundle <dir>              NexusAI compliance ops-bundle dir to copy onto
                                  the FAT image as nexusai-ops/ (trust anchors,
                                  first-boot manifests).  See
                                  tools/compliance/build_ops_bundle.sh for layout.
	--rockchip-bootloader-dir <dir> Directory containing u-boot-rockchip.bin, or
																	idbloader.img and u-boot.itb, for Orange Pi /
																	RK3588 blank-SD images
	--rockchip-loader-image <path>  Explicit combined Rockchip loader image path,
																	e.g. Armbian u-boot-rockchip.bin
	--rockchip-idbloader <path>     Explicit Rockchip idbloader.img path
	--rockchip-u-boot-itb <path>    Explicit Rockchip u-boot.itb path
	--rockchip-partition-start-sector <n>
																	First FAT partition sector when embedding
																	Rockchip boot stages (default: 32768)
  --sync-orangepi-ai-station <dir> Copy AI Station bundle to an already mounted FAT volume
	--sync-orangepi-5b <dir>         Copy Orange Pi 5B bundle to an already mounted FAT volume
	--sync-orangepi-5-plus <dir>     Copy Orange Pi 5 Plus bundle to an already mounted FAT volume
  --sync-orangepi-5-ultra <dir>    Copy Orange Pi 5 Ultra bundle to an already mounted FAT volume
  --sync-arduino-ventuno-q <dir>   Copy Ventuno Q bundle to an already mounted FAT volume
  --sync-ti-am62x <dir>            Copy TI AM62x bundle to an already mounted FAT volume
  --sync-raspberry-pi <dir>        Copy Raspberry Pi bundle to an already mounted FAT boot volume
  --verify-only                   Run sync preflights without copying to mount points
  --manifest-dir <dir>            Flash manifest directory (default: .state/flash-manifests)
  --dry-run                       Print commands without executing them
EOF
}

OUTPUT_ROOT=".state/board-images"
IMAGE_SIZE="64m"
RK3588_LOAD_ADDR="0x00480000"
GENERIC_LOAD_ADDR="0x40080000"
RPI_FIRMWARE_DIR=""
OPS_BUNDLE_DIR=""
AB_LAYOUT=0
ROCKCHIP_BOOTLOADER_DIR=""
ROCKCHIP_LOADER_IMAGE=""
ROCKCHIP_IDBLOADER=""
ROCKCHIP_UBOOT_ITB=""
ROCKCHIP_PARTITION_START_SECTOR="32768"
MANIFEST_DIR=".state/flash-manifests"
VERIFY_ONLY=0
DRY_RUN=0
REQUESTED_BOARDS=()
SYNC_ORANGEPI_AI_STATION=""
SYNC_ORANGEPI_5B=""
SYNC_ORANGEPI_5_PLUS=""
SYNC_ORANGEPI_5_ULTRA=""
SYNC_ARDUINO_VENTUNO_Q=""
SYNC_TI_AM62X=""
SYNC_RASPBERRY_PI=""

split_boards() {
	local raw="$1" item
	IFS=',' read -ra parts <<< "$raw"
	for item in "${parts[@]}"; do
		item="${item//[[:space:]]/}"
		if [[ -n "$item" ]]; then
			REQUESTED_BOARDS+=("$item")
		fi
	done
}

run_cmd() {
	printf '+'
	printf ' %q' "$@"
	printf '\n'
	if [[ "$DRY_RUN" -eq 0 ]]; then
		"$@"
	fi
}

while [[ $# -gt 0 ]]; do
	case "$1" in
		--boards)
			split_boards "$2"
			shift 2
			;;
		--output-root)
			OUTPUT_ROOT="$2"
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
		--rockchip-partition-start-sector)
			ROCKCHIP_PARTITION_START_SECTOR="$2"
			shift 2
			;;
		--sync-orangepi-ai-station)
			SYNC_ORANGEPI_AI_STATION="$2"
			shift 2
			;;
		--sync-orangepi-5b)
			SYNC_ORANGEPI_5B="$2"
			shift 2
			;;
		--sync-orangepi-5-plus)
			SYNC_ORANGEPI_5_PLUS="$2"
			shift 2
			;;
		--sync-orangepi-5-ultra)
			SYNC_ORANGEPI_5_ULTRA="$2"
			shift 2
			;;
		--sync-arduino-ventuno-q)
			SYNC_ARDUINO_VENTUNO_Q="$2"
			shift 2
			;;
		--sync-ti-am62x)
			SYNC_TI_AM62X="$2"
			shift 2
			;;
		--sync-raspberry-pi)
			SYNC_RASPBERRY_PI="$2"
			shift 2
			;;
		--verify-only)
			VERIFY_ONLY=1
			shift
			;;
		--manifest-dir)
			MANIFEST_DIR="$2"
			shift 2
			;;
		--dry-run)
			DRY_RUN=1
			shift
			;;
		-h|--help)
			usage
			exit 0
			;;
		*)
			echo "prepare_board_images: unknown argument: $1" >&2
			usage >&2
			exit 1
			;;
	esac
done

if [[ "${#REQUESTED_BOARDS[@]}" -eq 0 ]]; then
	REQUESTED_BOARDS=(all)
fi

expand_boards() {
	local board
	local expanded=()
	for board in "${REQUESTED_BOARDS[@]}"; do
		case "$board" in
			all)
				expanded+=(orangepi-ai-station orangepi-5b orangepi-5-plus orangepi-5-ultra arduino-ventuno-q ti-am62x raspberry-pi)
				;;
			orange-pi|orangepi)
				expanded+=(orangepi-ai-station orangepi-5b orangepi-5-plus orangepi-5-ultra)
				;;
			edge|edge-devices|other-edge)
				expanded+=(arduino-ventuno-q ti-am62x)
				;;
			ventuno-q)
				expanded+=(arduino-ventuno-q)
				;;
			am62x)
				expanded+=(ti-am62x)
				;;
			orangepi-ai-station|orangepi-5b|orangepi-5-plus|orangepi-5-ultra|arduino-ventuno-q|ti-am62x|raspberry-pi)
				expanded+=("$board")
				;;
			*)
				echo "prepare_board_images: unsupported board: $board" >&2
				exit 1
				;;
		esac
	done

	local unique=()
	local seen=" "
	for board in "${expanded[@]}"; do
		case "$seen" in
			*" $board "*) ;;
			*)
				unique+=("$board")
				seen="${seen}${board} "
				;;
		esac
	done
	printf '%s\n' "${unique[@]}"
}

board_feature() {
	case "$1" in
		orangepi-ai-station) printf '%s' "board-orangepi-ai-station" ;;
		orangepi-5b) printf '%s' "board-orangepi-5b" ;;
		orangepi-5-plus) printf '%s' "board-orangepi-5-plus" ;;
		orangepi-5-ultra) printf '%s' "board-orangepi-5-ultra" ;;
		arduino-ventuno-q) printf '%s' "board-arduino-ventuno-q" ;;
		ti-am62x) printf '%s' "board-ti-am62x" ;;
		raspberry-pi) printf '%s' "board-raspberry-pi" ;;
		*) return 1 ;;
	esac
}

sync_mount_for_board() {
	case "$1" in
		orangepi-ai-station) printf '%s' "$SYNC_ORANGEPI_AI_STATION" ;;
		orangepi-5b) printf '%s' "$SYNC_ORANGEPI_5B" ;;
		orangepi-5-plus) printf '%s' "$SYNC_ORANGEPI_5_PLUS" ;;
		orangepi-5-ultra) printf '%s' "$SYNC_ORANGEPI_5_ULTRA" ;;
		arduino-ventuno-q) printf '%s' "$SYNC_ARDUINO_VENTUNO_Q" ;;
		ti-am62x) printf '%s' "$SYNC_TI_AM62X" ;;
		raspberry-pi) printf '%s' "$SYNC_RASPBERRY_PI" ;;
		*) return 1 ;;
	esac
}

package_board() {
	local board="$1"
	local feature kernel_bin
	local package_args
	local default_loader_image=""
	local default_idbloader=""
	local default_u_boot_itb=""
	feature="$(board_feature "$board")"
	kernel_bin="$OUTPUT_ROOT/$board/kernel.bin"

	run_cmd mkdir -p "$OUTPUT_ROOT/$board"
	run_cmd make kernel-bin "BOARD_FEATURE=$feature" "KERNEL_BIN=$kernel_bin"

	package_args=(
		bash ./scripts/package_boot_media.sh
		--board "$board"
		--kernel-bin "$kernel_bin"
		--output-root "$OUTPUT_ROOT"
		--image-size "$IMAGE_SIZE"
	)

	case "$board" in
		orangepi-ai-station|orangepi-5-ultra)
			if [[ -z "$ROCKCHIP_BOOTLOADER_DIR" && -z "$ROCKCHIP_LOADER_IMAGE" && -z "$ROCKCHIP_IDBLOADER" && -z "$ROCKCHIP_UBOOT_ITB" ]]; then
				run_cmd make fetch-orangepi5-uboot-armbian
				default_loader_image=".state/rockchip-bootloader/orangepi5-current/u-boot-rockchip.bin"
			fi
			package_args+=(--kernel-load-addr "$RK3588_LOAD_ADDR")
			if [[ -n "$ROCKCHIP_BOOTLOADER_DIR" ]]; then
				package_args+=(--rockchip-bootloader-dir "$ROCKCHIP_BOOTLOADER_DIR")
			fi
			if [[ -n "$ROCKCHIP_LOADER_IMAGE" ]]; then
				package_args+=(--rockchip-loader-image "$ROCKCHIP_LOADER_IMAGE")
			elif [[ -n "$default_loader_image" ]]; then
				package_args+=(--rockchip-loader-image "$default_loader_image")
			fi
			if [[ -n "$ROCKCHIP_IDBLOADER" ]]; then
				package_args+=(--rockchip-idbloader "$ROCKCHIP_IDBLOADER")
			fi
			if [[ -n "$ROCKCHIP_UBOOT_ITB" ]]; then
				package_args+=(--rockchip-u-boot-itb "$ROCKCHIP_UBOOT_ITB")
			fi
			package_args+=(--rockchip-partition-start-sector "$ROCKCHIP_PARTITION_START_SECTOR")
			;;
		orangepi-5b)
			if [[ -z "$ROCKCHIP_BOOTLOADER_DIR" && -z "$ROCKCHIP_LOADER_IMAGE" && -z "$ROCKCHIP_IDBLOADER" && -z "$ROCKCHIP_UBOOT_ITB" ]]; then
				_5b_idb=".state/rockchip-bootloader/orangepi5b-edge/idbloader.img"
				_5b_itb=".state/rockchip-bootloader/orangepi5b-edge/u-boot.itb"
				if [[ -f "$_5b_idb" && -f "$_5b_itb" ]]; then
					echo "prepare_board_images: using cached orangepi5b U-Boot (skipping fetch)"
				else
					run_cmd make fetch-orangepi5b-uboot-armbian
				fi
				default_idbloader="$_5b_idb"
				default_u_boot_itb="$_5b_itb"
			fi
			package_args+=(--kernel-load-addr "$RK3588_LOAD_ADDR")
			if [[ -n "$ROCKCHIP_BOOTLOADER_DIR" ]]; then
				package_args+=(--rockchip-bootloader-dir "$ROCKCHIP_BOOTLOADER_DIR")
			fi
			if [[ -n "$ROCKCHIP_LOADER_IMAGE" ]]; then
				package_args+=(--rockchip-loader-image "$ROCKCHIP_LOADER_IMAGE")
			fi
			if [[ -n "$ROCKCHIP_IDBLOADER" ]]; then
				package_args+=(--rockchip-idbloader "$ROCKCHIP_IDBLOADER")
			elif [[ -n "$default_idbloader" ]]; then
				package_args+=(--rockchip-idbloader "$default_idbloader")
			fi
			if [[ -n "$ROCKCHIP_UBOOT_ITB" ]]; then
				package_args+=(--rockchip-u-boot-itb "$ROCKCHIP_UBOOT_ITB")
			elif [[ -n "$default_u_boot_itb" ]]; then
				package_args+=(--rockchip-u-boot-itb "$default_u_boot_itb")
			fi
			package_args+=(--rockchip-partition-start-sector "$ROCKCHIP_PARTITION_START_SECTOR")
			;;
		orangepi-5-plus)
			if [[ -z "$ROCKCHIP_BOOTLOADER_DIR" && -z "$ROCKCHIP_LOADER_IMAGE" && -z "$ROCKCHIP_IDBLOADER" && -z "$ROCKCHIP_UBOOT_ITB" ]]; then
				run_cmd make fetch-orangepi5-plus-uboot-armbian
				default_loader_image=".state/rockchip-bootloader/orangepi5-plus-current/u-boot-rockchip.bin"
			fi
			package_args+=(--kernel-load-addr "$RK3588_LOAD_ADDR")
			if [[ -n "$ROCKCHIP_BOOTLOADER_DIR" ]]; then
				package_args+=(--rockchip-bootloader-dir "$ROCKCHIP_BOOTLOADER_DIR")
			fi
			if [[ -n "$ROCKCHIP_LOADER_IMAGE" ]]; then
				package_args+=(--rockchip-loader-image "$ROCKCHIP_LOADER_IMAGE")
			elif [[ -n "$default_loader_image" ]]; then
				package_args+=(--rockchip-loader-image "$default_loader_image")
			fi
			if [[ -n "$ROCKCHIP_IDBLOADER" ]]; then
				package_args+=(--rockchip-idbloader "$ROCKCHIP_IDBLOADER")
			fi
			if [[ -n "$ROCKCHIP_UBOOT_ITB" ]]; then
				package_args+=(--rockchip-u-boot-itb "$ROCKCHIP_UBOOT_ITB")
			fi
			package_args+=(--rockchip-partition-start-sector "$ROCKCHIP_PARTITION_START_SECTOR")
			;;
		arduino-ventuno-q|ti-am62x)
			package_args+=(--kernel-load-addr "$GENERIC_LOAD_ADDR")
			;;
		raspberry-pi)
			if [[ -n "$RPI_FIRMWARE_DIR" ]]; then
				package_args+=(--firmware-dir "$RPI_FIRMWARE_DIR")
			fi
			;;
	esac

	if [[ -n "$OPS_BUNDLE_DIR" ]]; then
		package_args+=(--ops-bundle "$OPS_BUNDLE_DIR")
	fi
	if [[ "$AB_LAYOUT" -eq 1 ]]; then
		package_args+=(--ab-layout)
	fi

	run_cmd "${package_args[@]}"
}

sync_board_if_requested() {
	local board="$1"
	local mount_point sync_args
	mount_point="$(sync_mount_for_board "$board")"
	if [[ -z "$mount_point" ]]; then
		return
	fi

	sync_args=(
		bash ./scripts/sync_boot_media.sh
		--board "$board"
		--mount-point "$mount_point"
		--staging-root "$OUTPUT_ROOT"
		--manifest-dir "$MANIFEST_DIR"
	)
	if [[ "$VERIFY_ONLY" -eq 1 ]]; then
		sync_args+=(--verify-only)
	fi
	if [[ "$board" == "raspberry-pi" && -n "$RPI_FIRMWARE_DIR" ]]; then
		sync_args+=(--require-rpi-firmware)
	fi

	run_cmd "${sync_args[@]}"
}

BOARDS=()
while IFS= read -r board; do
	BOARDS+=("$board")
done < <(expand_boards)

echo "prepare_board_images: boards -> ${BOARDS[*]}"
echo "prepare_board_images: output -> $OUTPUT_ROOT"
echo "prepare_board_images: rk3588_load_addr -> $RK3588_LOAD_ADDR"
echo "prepare_board_images: generic_load_addr -> $GENERIC_LOAD_ADDR"

for board in "${BOARDS[@]}"; do
	feature="$(board_feature "$board")"
	echo "prepare_board_images: build $board with $feature"
	package_board "$board"
	sync_board_if_requested "$board"
done

cat <<EOF
prepare_board_images: complete

Orange Pi U-Boot command:
  fatload mmc 0:1 ${RK3588_LOAD_ADDR} kernel.bin && go ${RK3588_LOAD_ADDR}

Generic edge U-Boot command:
  fatload mmc 0:1 ${GENERIC_LOAD_ADDR} kernel.bin && go ${GENERIC_LOAD_ADDR}

Raspberry Pi boot bundle:
  Copy the raspberry-pi staging directory to the FAT boot partition. Supply
  --rpi-firmware-dir for a complete firmware-backed Raspberry Pi boot bundle.
EOF
