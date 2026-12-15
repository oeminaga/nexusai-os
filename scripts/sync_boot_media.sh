#!/bin/bash

set -euo pipefail

usage() {
	cat <<'EOF'
Usage:
	sync_boot_media.sh --board <orangepi-ai-station|orangepi-5b|orangepi-5-plus|orangepi-5-ultra|arduino-ventuno-q|ti-am62x|raspberry-pi> \
	--mount-point <path> [--staging-root <dir> | --staging-dir <dir>] [options]

Notes:
- This script syncs a previously packaged staging bundle onto an already mounted FAT boot volume.
- It does not partition disks, format media, or provision vendor boot ROM components.

Options:
  --verify-only                  Run all preflight checks and exit before copying
  --expected-volume-label <name> Require a specific mounted volume label
  --require-rpi-firmware         Fail Raspberry Pi preflight unless key firmware assets are present
  --manifest-dir <dir>           Directory for post-flash manifests (default: .state/flash-manifests)
EOF
}

BOARD=""
MOUNT_POINT=""
STAGING_ROOT=""
STAGING_DIR=""
VERIFY_ONLY=0
EXPECTED_VOLUME_LABEL=""
REQUIRE_RPI_FIRMWARE=0
MANIFEST_DIR=".state/flash-manifests"

trim_spaces() {
	local s="$1"
	s="${s#${s%%[![:space:]]*}}"
	s="${s%${s##*[![:space:]]}}"
	printf '%s' "$s"
}

get_volume_label() {
	local mount_point="$1"
	local label=""

	if command -v diskutil >/dev/null 2>&1; then
		label="$(diskutil info "$mount_point" 2>/dev/null | awk -F': *' '/Volume Name/ {print $2; exit}')"
	fi

	if [[ -z "$label" ]]; then
		label="$(basename "$mount_point")"
	fi

	trim_spaces "$label"
}

file_size_bytes() {
	local f="$1"
	if command -v stat >/dev/null 2>&1; then
		if stat -f "%z" "$f" >/dev/null 2>&1; then
			stat -f "%z" "$f"
			return
		fi
		if stat -c "%s" "$f" >/dev/null 2>&1; then
			stat -c "%s" "$f"
			return
		fi
	fi
	wc -c < "$f" | tr -d ' '
}

sha256_file() {
	local f="$1"
	if command -v shasum >/dev/null 2>&1; then
		shasum -a 256 "$f" | awk '{print $1}'
		return
	fi
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$f" | awk '{print $1}'
		return
	fi
	echo "unavailable"
}

require_staging_file() {
	local f="$1"
	if [[ ! -f "$STAGING_DIR/$f" ]]; then
		echo "sync_boot_media: required staging file missing: $STAGING_DIR/$f" >&2
		exit 1
	fi
}

check_rpi_firmware_completeness() {
	local start_count fixup_count dtb_count
	start_count="$(find "$STAGING_DIR" -maxdepth 1 -type f -name 'start*.elf' | wc -l | tr -d ' ')"
	fixup_count="$(find "$STAGING_DIR" -maxdepth 1 -type f -name 'fixup*.dat' | wc -l | tr -d ' ')"
	dtb_count="$(find "$STAGING_DIR" -maxdepth 1 -type f -name '*.dtb' | wc -l | tr -d ' ')"

	if [[ "$start_count" -eq 0 || "$fixup_count" -eq 0 || "$dtb_count" -eq 0 || ! -d "$STAGING_DIR/overlays" ]]; then
		echo "sync_boot_media: Raspberry Pi firmware set incomplete in staging dir: $STAGING_DIR" >&2
		echo "sync_boot_media: require start*.elf, fixup*.dat, *.dtb, and overlays/" >&2
		exit 1
	fi
}

write_manifest() {
	local ts manifest_path rel src dst size_bytes checksum
	local actual_volume_label="$1"

	ts="$(date +%Y%m%d-%H%M%S)"
	mkdir -p "$MANIFEST_DIR"
	manifest_path="$MANIFEST_DIR/${BOARD}-flash-${ts}.txt"

	{
		echo "flash_manifest_version=1"
		echo "timestamp_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
		echo "board=$BOARD"
		echo "source_staging=$STAGING_DIR"
		echo "target_mount=$MOUNT_POINT"
		echo "target_volume_label=$actual_volume_label"
		echo ""
		echo "[files]"
		while IFS= read -r rel; do
			src="$STAGING_DIR/$rel"
			dst="$MOUNT_POINT/$rel"
			if [[ ! -f "$dst" ]]; then
				echo "missing_target_file=$rel"
				continue
			fi
			size_bytes="$(file_size_bytes "$dst")"
			checksum="$(sha256_file "$dst")"
			echo "$rel size_bytes=$size_bytes sha256=$checksum"
		done < <(cd "$STAGING_DIR" && find . -type f | sed 's#^\./##' | sort)
	} > "$manifest_path"

	echo "sync_boot_media: manifest -> $manifest_path"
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
		--staging-root)
			STAGING_ROOT="$2"
			shift 2
			;;
		--staging-dir)
			STAGING_DIR="$2"
			shift 2
			;;
		--verify-only)
			VERIFY_ONLY=1
			shift
			;;
		--expected-volume-label)
			EXPECTED_VOLUME_LABEL="$2"
			shift 2
			;;
		--require-rpi-firmware)
			REQUIRE_RPI_FIRMWARE=1
			shift
			;;
		--manifest-dir)
			MANIFEST_DIR="$2"
			shift 2
			;;
		-h|--help)
			usage
			exit 0
			;;
		*)
			echo "sync_boot_media: unknown argument: $1" >&2
			usage >&2
			exit 1
			;;
	esac
done

if [[ -z "$BOARD" || -z "$MOUNT_POINT" ]]; then
	echo "sync_boot_media: --board and --mount-point are required" >&2
	usage >&2
	exit 1
fi

if [[ -z "$STAGING_DIR" && -z "$STAGING_ROOT" ]]; then
	echo "sync_boot_media: provide either --staging-dir or --staging-root" >&2
	exit 1
fi

if [[ -n "$STAGING_DIR" && -n "$STAGING_ROOT" ]]; then
	echo "sync_boot_media: use either --staging-dir or --staging-root, not both" >&2
	exit 1
fi

if [[ -z "$STAGING_DIR" ]]; then
	BOARD_ROOT="$STAGING_ROOT/$BOARD"
	if [[ ! -d "$BOARD_ROOT" ]]; then
		echo "sync_boot_media: board staging root not found: $BOARD_ROOT" >&2
		exit 1
	fi

	STAGING_DIR="$(find "$BOARD_ROOT" -maxdepth 1 -type d -name 'staging-*' | sort | tail -n 1)"
	if [[ -z "$STAGING_DIR" ]]; then
		echo "sync_boot_media: no staging directories found under: $BOARD_ROOT" >&2
		exit 1
	fi
fi

if [[ ! -d "$STAGING_DIR" ]]; then
	echo "sync_boot_media: staging directory not found: $STAGING_DIR" >&2
	exit 1
fi

if [[ ! -d "$MOUNT_POINT" ]]; then
	echo "sync_boot_media: mount point not found: $MOUNT_POINT" >&2
	exit 1
fi

if [[ "$MOUNT_POINT" == "/" ]]; then
	echo "sync_boot_media: refusing to sync to /" >&2
	exit 1
fi

if [[ ! -w "$MOUNT_POINT" ]]; then
	echo "sync_boot_media: mount point is not writable: $MOUNT_POINT" >&2
	exit 1
fi

ACTUAL_VOLUME_LABEL="$(get_volume_label "$MOUNT_POINT")"
if [[ -n "$EXPECTED_VOLUME_LABEL" && "$ACTUAL_VOLUME_LABEL" != "$EXPECTED_VOLUME_LABEL" ]]; then
	echo "sync_boot_media: unexpected volume label for $MOUNT_POINT" >&2
	echo "sync_boot_media: expected='$EXPECTED_VOLUME_LABEL' actual='$ACTUAL_VOLUME_LABEL'" >&2
	exit 1
fi

case "$BOARD" in
	orangepi-ai-station|orangepi-5b|orangepi-5-plus|orangepi-5-ultra|arduino-ventuno-q|ti-am62x)
		require_staging_file "kernel.bin"
		require_staging_file "boot.cmd"
		require_staging_file "README.txt"
		echo "sync_boot_media: U-Boot sync targets staging media only; it does not provision the board's vendor boot chain."
		;;
		raspberry-pi)
		require_staging_file "kernel8.img"
		require_staging_file "config.txt"
		require_staging_file "README.txt"
		if [[ "$REQUIRE_RPI_FIRMWARE" -eq 1 ]]; then
			check_rpi_firmware_completeness
		fi
		;;
		*)
			echo "sync_boot_media: unsupported board: $BOARD" >&2
			exit 1
			;;
esac

echo "sync_boot_media: preflight ok"
echo "sync_boot_media: source -> $STAGING_DIR"
echo "sync_boot_media: target -> $MOUNT_POINT"

if [[ -n "$EXPECTED_VOLUME_LABEL" ]]; then
	echo "sync_boot_media: volume label verified -> $ACTUAL_VOLUME_LABEL"
fi

if [[ "$VERIFY_ONLY" -eq 1 ]]; then
	echo "sync_boot_media: verify-only mode, no files copied"
	exit 0
fi

echo "sync_boot_media: press Ctrl-C within 5 seconds to abort..."
sleep 5

cp -R "$STAGING_DIR/." "$MOUNT_POINT/"
sync

echo "sync_boot_media: copied files"
while IFS= read -r rel; do
	bytes="$(file_size_bytes "$MOUNT_POINT/$rel")"
	checksum="$(sha256_file "$MOUNT_POINT/$rel")"
	echo "  $rel size_bytes=$bytes sha256=$checksum"
done < <(cd "$STAGING_DIR" && find . -type f | sed 's#^\./##' | sort)

write_manifest "$ACTUAL_VOLUME_LABEL"

echo "sync_boot_media: done"
