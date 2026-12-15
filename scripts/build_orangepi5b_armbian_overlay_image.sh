#!/bin/bash

set -euo pipefail

usage() {
	cat <<'EOF'
Usage:
  build_orangepi5b_armbian_overlay_image.sh [options]

Options:
  --source-image <path>      Working raw Armbian 5B .img to copy
  --source-image-xz <path>   Working Armbian 5B .img.xz to decompress if raw image is absent
  --kernel-bin <path>        Nexus kernel.bin to stage into /boot
  --output-image <path>      Output disk image path
  --kernel-load-addr <hex>   U-Boot load address for generated boot.cmd
	--serial-baud <baud>       Override generated U-Boot/kernel serial baud metadata
	--idbloader <path>         Replace Rockchip idbloader sector window with this artifact
	--u-boot-itb <path>        Replace Rockchip u-boot.itb sector window with this artifact
  --hold                     Generate a U-Boot hold diagnostic instead of jumping to kernel
	--passthrough              Inject a short diagnostic delay, then run original Armbian boot.cmd
	--replace-armbian-image    Keep original Armbian boot.scr and replace only /boot/Image
EOF
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SOURCE_IMAGE="$REPO_ROOT/Armbian_community_26.2.0-trunk.904_Orangepi5b_resolute_edge_7.0.7_gnome_desktop.img"
SOURCE_IMAGE_XZ="$REPO_ROOT/Armbian_community_26.2.0-trunk.904_Orangepi5b_resolute_edge_7.0.7_gnome_desktop.img.xz"
KERNEL_BIN="$REPO_ROOT/.state/kernel.bin"
OUTPUT_IMAGE="$REPO_ROOT/.state/board-images/orangepi-5b/disk.img"
KERNEL_LOAD_ADDR="0x00480000"
SERIAL_BAUD=""
IDBLOADER=""
U_BOOT_ITB=""
HOLD=0
PASSTHROUGH=0
REPLACE_ARMBIAN_IMAGE=0

while [[ $# -gt 0 ]]; do
	case "$1" in
		--source-image)
			SOURCE_IMAGE="$2"
			shift 2
			;;
		--source-image-xz)
			SOURCE_IMAGE_XZ="$2"
			shift 2
			;;
		--kernel-bin)
			KERNEL_BIN="$2"
			shift 2
			;;
		--output-image)
			OUTPUT_IMAGE="$2"
			shift 2
			;;
		--kernel-load-addr)
			KERNEL_LOAD_ADDR="$2"
			shift 2
			;;
		--serial-baud)
			SERIAL_BAUD="$2"
			shift 2
			;;
		--idbloader)
			IDBLOADER="$2"
			shift 2
			;;
		--u-boot-itb)
			U_BOOT_ITB="$2"
			shift 2
			;;
		--hold)
			HOLD=1
			shift
			;;
		--passthrough)
			PASSTHROUGH=1
			shift
			;;
		--replace-armbian-image)
			REPLACE_ARMBIAN_IMAGE=1
			shift
			;;
		-h|--help)
			usage
			exit 0
			;;
		*)
			echo "build_orangepi5b_armbian_overlay_image: unknown argument: $1" >&2
			usage >&2
			exit 1
			;;
	esac
done

if (( HOLD + PASSTHROUGH + REPLACE_ARMBIAN_IMAGE > 1 )); then
	echo "build_orangepi5b_armbian_overlay_image: choose only one of --hold, --passthrough, or --replace-armbian-image" >&2
	exit 1
fi
if [[ "$PASSTHROUGH" -eq 0 && ! -f "$KERNEL_BIN" ]]; then
	echo "build_orangepi5b_armbian_overlay_image: kernel not found: $KERNEL_BIN" >&2
	exit 1
fi
if [[ ! -f "$SOURCE_IMAGE" && ! -f "$SOURCE_IMAGE_XZ" ]]; then
	echo "build_orangepi5b_armbian_overlay_image: source image not found: $SOURCE_IMAGE or $SOURCE_IMAGE_XZ" >&2
	exit 1
fi
if ! command -v docker >/dev/null 2>&1; then
	echo "build_orangepi5b_armbian_overlay_image: Docker is required to mount ext4" >&2
	exit 1
fi
if [[ ( -n "$IDBLOADER" && -z "$U_BOOT_ITB" ) || ( -z "$IDBLOADER" && -n "$U_BOOT_ITB" ) ]]; then
	echo "build_orangepi5b_armbian_overlay_image: pass both --idbloader and --u-boot-itb, or neither" >&2
	exit 1
fi

abs_existing_file() {
	local path="$1"
	if [[ "$path" = /* ]]; then
		printf '%s' "$path"
	else
		printf '%s/%s' "$(pwd)" "$path"
	fi
}

abs_output_file() {
	local path="$1"
	local dir base
	if [[ "$path" = /* ]]; then
		printf '%s' "$path"
	else
		dir="$(dirname "$path")"
		base="$(basename "$path")"
		mkdir -p "$dir"
		printf '%s/%s' "$(cd "$dir" && pwd)" "$base"
	fi
}

if [[ -f "$SOURCE_IMAGE" ]]; then
	SOURCE_IMAGE="$(abs_existing_file "$SOURCE_IMAGE")"
fi
if [[ -f "$SOURCE_IMAGE_XZ" ]]; then
	SOURCE_IMAGE_XZ="$(abs_existing_file "$SOURCE_IMAGE_XZ")"
fi
if [[ "$PASSTHROUGH" -eq 0 ]]; then
	KERNEL_BIN="$(abs_existing_file "$KERNEL_BIN")"
fi
if [[ -n "$IDBLOADER" ]]; then
	IDBLOADER="$(abs_existing_file "$IDBLOADER")"
	U_BOOT_ITB="$(abs_existing_file "$U_BOOT_ITB")"
fi
OUTPUT_IMAGE="$(abs_output_file "$OUTPUT_IMAGE")"

rel_to_repo() {
	local path="$1"
	case "$path" in
		"$REPO_ROOT"/*) printf '%s' "${path#$REPO_ROOT/}" ;;
		*)
			echo "build_orangepi5b_armbian_overlay_image: path must be under repo: $path" >&2
			exit 1
			;;
	esac
}

package_supports_arg() {
	local arg="$1"
	bash "$REPO_ROOT/scripts/package_boot_media.sh" --help 2>&1 | grep -q -- "$arg"
}

apply_serial_baud_override() {
	local cmd tmp dir script metadata_path metadata_dtb=""
	if [[ -n "$IDBLOADER" && -f "$(dirname "$IDBLOADER")/u-boot-metadata.sh" ]]; then
		metadata_path="$(dirname "$IDBLOADER")/u-boot-metadata.sh"
		metadata_dtb="$(sed -n 's/^declare UBOOT_KERNEL_DTB="\([^"]*\)"/\1/p' "$metadata_path" | head -n1)"
	fi
	[[ -n "$SERIAL_BAUD" || -n "$metadata_dtb" ]] || return 0
	for cmd in "$STAGED_DIR/boot.cmd" "$STAGED_DIR/boot/boot.cmd"; do
		[[ -f "$cmd" ]] || continue
		tmp="$cmd.tmp"
		{
			if [[ -n "$SERIAL_BAUD" ]]; then
				printf 'setenv baudrate %s\n' "$SERIAL_BAUD"
				printf 'setenv armbian_serialcon ttyS2,%s\n' "$SERIAL_BAUD"
			fi
			if [[ -n "$metadata_dtb" ]]; then
				printf 'setenv fdtfile dtb/%s\n' "$metadata_dtb"
			fi
			grep -v -E '^(setenv baudrate |setenv armbian_serialcon |setenv fdtfile )' "$cmd"
		} > "$tmp"
		mv "$tmp" "$cmd"
	done
	if [[ -f "$STAGED_DIR/boot.cmd" ]]; then
		mkdir -p "$STAGED_DIR/boot"
		cp "$STAGED_DIR/boot.cmd" "$STAGED_DIR/boot/boot.cmd"
		if command -v mkimage >/dev/null 2>&1; then
			for dir in "$STAGED_DIR" "$STAGED_DIR/boot"; do
				script="$dir/boot.cmd"
				[[ -f "$script" ]] || continue
				mkimage -A arm -T script -C none -n "NexusAI OS" -d "$script" "$dir/boot.scr" >/dev/null
				cp "$dir/boot.scr" "$dir/boot.scr.uimg"
			done
		fi
	fi
}

mirror_staged_payload_to_boot_dir() {
	local item
	mkdir -p "$STAGED_DIR/boot"
	for item in kernel.bin boot.cmd boot.scr boot.scr.uimg armbianEnv.txt boot.bmp; do
		if [[ -f "$STAGED_DIR/$item" ]]; then
			cp -a "$STAGED_DIR/$item" "$STAGED_DIR/boot/$item"
		fi
	done
	if [[ -d "$STAGED_DIR/dtb" ]]; then
		rm -rf "$STAGED_DIR/boot/dtb"
		cp -a "$STAGED_DIR/dtb" "$STAGED_DIR/boot/dtb"
	fi
}

WORK_DIR="$REPO_ROOT/.state/tmp/orangepi5b-armbian-overlay-$$"
PACK_ROOT="$WORK_DIR/pack"
STAGED_DIR="$WORK_DIR/staged"
mkdir -p "$PACK_ROOT" "$STAGED_DIR" "$(dirname "$OUTPUT_IMAGE")"
trap 'rm -rf "$WORK_DIR"' EXIT

if [[ "$PASSTHROUGH" -eq 0 && "$REPLACE_ARMBIAN_IMAGE" -eq 0 ]]; then
	package_args=(
		"$REPO_ROOT/scripts/package_boot_media.sh"
		--board orangepi-5b
		--kernel-bin "$KERNEL_BIN"
		--output-root "$PACK_ROOT"
		--kernel-load-addr "$KERNEL_LOAD_ADDR"
	)
	if [[ -n "$SERIAL_BAUD" ]] && package_supports_arg --serial-baud; then
		package_args+=(--serial-baud "$SERIAL_BAUD")
	fi
	if [[ -f "$SOURCE_IMAGE" ]]; then
		package_args+=(--rockchip-bootloader-window-image "$SOURCE_IMAGE")
	else
		package_args+=(--rockchip-bootloader-window-image-xz "$SOURCE_IMAGE_XZ")
	fi
	if [[ "$HOLD" -eq 1 ]] && package_supports_arg --uboot-hold; then
		package_args+=(--uboot-hold)
	elif [[ "$HOLD" -eq 1 ]]; then
		echo "build_orangepi5b_armbian_overlay_image: current package_boot_media.sh does not support --uboot-hold" >&2
		exit 1
	fi

	bash "${package_args[@]}" >/dev/null
	archive="$(find "$PACK_ROOT/orangepi-5b" -maxdepth 1 -name 'orangepi-5b-boot-*.tar.gz' -print | sort | tail -n 1)"
	if [[ -z "$archive" || ! -f "$archive" ]]; then
		echo "build_orangepi5b_armbian_overlay_image: staging archive was not produced" >&2
		exit 1
	fi
	tar -xzf "$archive" -C "$STAGED_DIR"
	apply_serial_baud_override
	mirror_staged_payload_to_boot_dir
fi

if [[ -f "$SOURCE_IMAGE" ]]; then
	cp "$SOURCE_IMAGE" "$OUTPUT_IMAGE"
else
	xz -dc "$SOURCE_IMAGE_XZ" > "$OUTPUT_IMAGE"
fi

if [[ -n "$IDBLOADER" ]]; then
	dd if="$IDBLOADER" of="$OUTPUT_IMAGE" bs=512 seek=64 conv=notrunc status=none
	dd if="$U_BOOT_ITB" of="$OUTPUT_IMAGE" bs=512 seek=16384 conv=notrunc status=none
fi

output_rel="$(rel_to_repo "$OUTPUT_IMAGE")"

if [[ "$PASSTHROUGH" -eq 1 ]]; then
	docker run --rm --privileged \
		-v "$REPO_ROOT:/work" \
		ghcr.io/armbian/docker-armbian-build:armbian-ubuntu-noble-latest \
		sh -lc 'set -e; image="$1"; mkdir -p /tmp/nexusai-root; mount -o loop,offset=16777216 "/work/$image" /tmp/nexusai-root; cd /tmp/nexusai-root/boot; test -f boot.cmd; cp boot.cmd boot.cmd.nexusai-original; { printf "%s\n" "echo \"NexusAI DIAGNOSTIC: Armbian boot.scr reached\"" "echo \"NexusAI DIAGNOSTIC: preserving original Armbian boot after 10 seconds\"" "sleep 10"; cat boot.cmd.nexusai-original; } > boot.cmd; mkimage -A arm -T script -C none -n "NexusAI Armbian passthrough" -d boot.cmd boot.scr >/dev/null; sync; umount /tmp/nexusai-root' \
		sh "$output_rel"
elif [[ "$REPLACE_ARMBIAN_IMAGE" -eq 1 ]]; then
	kernel_rel="$(rel_to_repo "$KERNEL_BIN")"
	docker run --rm --privileged \
		-v "$REPO_ROOT:/work" \
		ghcr.io/armbian/docker-armbian-build:armbian-ubuntu-noble-latest \
		sh -lc 'set -e; image="$1"; kernel="$2"; mkdir -p /tmp/nexusai-root; mount -o loop,offset=16777216 "/work/$image" /tmp/nexusai-root; cd /tmp/nexusai-root/boot; test -f boot.scr; test -f boot.cmd; test -f Image; image_target=Image; if test -L Image; then image_link="$(readlink Image)"; case "$image_link" in /*) image_target="$image_link" ;; *) image_target="$(dirname Image)/$image_link" ;; esac; fi; test -f "$image_target"; if ! test -f "$image_target.armbian-original"; then cp -a "$image_target" "$image_target.armbian-original"; fi; cp "/work/$kernel" "$image_target"; chmod 0644 "$image_target"; sync; umount /tmp/nexusai-root' \
		sh "$output_rel" "$kernel_rel"
else
	staged_rel="$(rel_to_repo "$STAGED_DIR")"
	docker run --rm --privileged \
		-v "$REPO_ROOT:/work" \
		ghcr.io/armbian/docker-armbian-build:armbian-ubuntu-noble-latest \
		sh -lc 'set -e; image="$1"; staged="$2"; mkdir -p /tmp/nexusai-root; mount -o loop,offset=16777216 "/work/$image" /tmp/nexusai-root; rm -rf /tmp/nexusai-root/boot.cmd /tmp/nexusai-root/boot.scr /tmp/nexusai-root/boot.scr.uimg /tmp/nexusai-root/kernel.bin /tmp/nexusai-root/boot/boot.cmd /tmp/nexusai-root/boot/boot.scr /tmp/nexusai-root/boot/boot.scr.uimg /tmp/nexusai-root/boot/kernel.bin; cp -a "/work/$staged"/. /tmp/nexusai-root/; sync; umount /tmp/nexusai-root' \
		sh "$output_rel" "$staged_rel"
fi

echo "build_orangepi5b_armbian_overlay_image: output -> $OUTPUT_IMAGE"
echo "build_orangepi5b_armbian_overlay_image: mode -> $([[ "$REPLACE_ARMBIAN_IMAGE" -eq 1 ]] && printf replace-armbian-image || ([[ "$PASSTHROUGH" -eq 1 ]] && printf passthrough || ([[ "$HOLD" -eq 1 ]] && printf hold || printf boot)))"
if [[ -n "$IDBLOADER" ]]; then
	echo "build_orangepi5b_armbian_overlay_image: bootloader -> $IDBLOADER + $U_BOOT_ITB"
fi
