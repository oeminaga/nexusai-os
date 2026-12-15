#!/bin/bash

set -euo pipefail

HOST=""
USER_NAME="orangepi"
IMAGE=".state/rockchip-bootloader/orangepi5-plus-current/u-boot-rockchip-spi.bin"
BACKUP_DIR=".state/rockchip-bootloader/orangepi5-plus-current/spi-backups"
REMOTE_DIR="/tmp/nexusai-opi5p-spi"
YES=0

usage() {
	cat <<'EOF'
Usage:
  flash_orangepi5_plus_spi.sh --host <ip-or-host> [options]

Flash Orange Pi 5 Plus SPI NOR from a Linux/Armbian session running on the board.

Options:
  --host <host>      Board SSH host or IP address (required)
  --user <user>      SSH user (default: orangepi)
  --image <path>     SPI image (default: .state/.../u-boot-rockchip-spi.bin)
  --backup-dir <dir> Local directory for SPI backup copy
  --yes              Confirm destructive SPI write

The script copies the image to the board, checks /dev/mtd0, backs up SPI,
flashes with flashcp, and copies the backup back to this Mac.
EOF
}

while [[ $# -gt 0 ]]; do
	case "$1" in
		--host)
			HOST="$2"
			shift 2
			;;
		--user)
			USER_NAME="$2"
			shift 2
			;;
		--image)
			IMAGE="$2"
			shift 2
			;;
		--backup-dir)
			BACKUP_DIR="$2"
			shift 2
			;;
		--yes)
			YES=1
			shift
			;;
		-h|--help)
			usage
			exit 0
			;;
		*)
			echo "flash_orangepi5_plus_spi: unknown argument: $1" >&2
			usage >&2
			exit 2
			;;
	esac
done

if [[ -z "$HOST" ]]; then
	echo "flash_orangepi5_plus_spi: --host is required" >&2
	usage >&2
	exit 2
fi
if [[ ! -f "$IMAGE" ]]; then
	echo "flash_orangepi5_plus_spi: image not found: $IMAGE" >&2
	exit 1
fi
if [[ "$YES" -ne 1 ]]; then
	cat >&2 <<EOF
Refusing to flash SPI without --yes.

Target: ${USER_NAME}@${HOST}
Image:  ${IMAGE}

This writes /dev/mtd0 on the Orange Pi 5 Plus. Re-run with --yes when ready.
EOF
	exit 2
fi

command -v ssh >/dev/null 2>&1 || { echo "flash_orangepi5_plus_spi: ssh not found" >&2; exit 1; }
command -v scp >/dev/null 2>&1 || { echo "flash_orangepi5_plus_spi: scp not found" >&2; exit 1; }

mkdir -p "$BACKUP_DIR"

image_base="$(basename "$IMAGE")"
stamp="$(date -u +%Y%m%dT%H%M%SZ)"
remote_image="$REMOTE_DIR/$image_base"
remote_backup="$REMOTE_DIR/orangepi5-plus-spi-backup-$stamp.bin"
local_backup="$BACKUP_DIR/orangepi5-plus-spi-backup-$stamp.bin"

echo "[spi] target: ${USER_NAME}@${HOST}"
echo "[spi] image:  $IMAGE"
echo "[spi] image sha256: $(shasum -a 256 "$IMAGE" | awk '{print $1}')"

ssh -tt "${USER_NAME}@${HOST}" "mkdir -p '$REMOTE_DIR'"
scp "$IMAGE" "${USER_NAME}@${HOST}:$remote_image"

ssh -tt "${USER_NAME}@${HOST}" bash -s -- "$remote_image" "$remote_backup" <<'REMOTE'
set -euo pipefail
image="$1"
backup="$2"

echo "[spi:remote] kernel: $(uname -a)"
echo "[spi:remote] checking /proc/mtd"
cat /proc/mtd

if [[ ! -c /dev/mtd0 ]]; then
	echo "[spi:remote] /dev/mtd0 not found; SPI NOR is not exposed" >&2
	exit 1
fi
if ! grep -q '^mtd0:' /proc/mtd; then
	echo "[spi:remote] /proc/mtd does not list mtd0" >&2
	exit 1
fi
if ! command -v flashcp >/dev/null 2>&1; then
	echo "[spi:remote] installing mtd-utils for flashcp"
	sudo apt-get update
	sudo apt-get install -y mtd-utils
fi

echo "[spi:remote] image sha256: $(sha256sum "$image" | awk '{print $1}')"
echo "[spi:remote] backing up /dev/mtd0 -> $backup"
sudo dd if=/dev/mtd0 of="$backup" bs=1M status=progress
sudo chmod 0644 "$backup"
echo "[spi:remote] backup sha256: $(sha256sum "$backup" | awk '{print $1}')"

echo "[spi:remote] flashing SPI with flashcp"
sudo flashcp -v -p "$image" /dev/mtd0
sync
echo "[spi:remote] SPI flash complete"
REMOTE

scp "${USER_NAME}@${HOST}:$remote_backup" "$local_backup"
echo "[spi] local backup: $local_backup"
echo "[spi] local backup sha256: $(shasum -a 256 "$local_backup" | awk '{print $1}')"
echo "[spi] done; power-cycle the board and boot with the NexusAI SD card inserted"
