#!/bin/bash

set -euo pipefail

DEFAULT_URL="https://apt.armbian.com/pool/main/l/linux-u-boot-orangepi5-current/linux-u-boot-orangepi5-current_26.2.1_arm64__2025.10-Se50b-P0727-Hd43a-Va0a8-B2eb2-R448a.deb"
OUT_DIR=".state/rockchip-bootloader/orangepi5-current"
URL="$DEFAULT_URL"
DEB_PATH=""
DRY_RUN=0

usage() {
	cat <<'EOF'
Usage:
  fetch_orangepi5_uboot_armbian.sh [options]

Download and extract Armbian's Orange Pi 5 Rockchip U-Boot package.

Options:
  --url <url>       Armbian linux-u-boot-orangepi5-current .deb URL
  --deb <path>      Local linux-u-boot .deb path instead of downloading --url
  --out <dir>       Output directory (default: .state/rockchip-bootloader/orangepi5-current)
  --dry-run         Print commands without executing them

Output:
  <out>/u-boot-rockchip.bin       Combined Rockchip SD loader image when present
  <out>/idbloader.img             Split SD loader first stage when present
  <out>/u-boot.itb                Split U-Boot image when present
  <out>/u-boot-rockchip-spi.bin   SPI loader image when present
  <out>/SOURCE.txt                URL, hashes, metadata, and source recipe notes
EOF
}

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
    echo "fetch_orangepi5_uboot_armbian: required command not found: $cmd" >&2
    exit 1
  fi
}

sha256_file() {
  local path="$1"
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$path" | awk '{print $1}'
    return
  fi
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$path" | awk '{print $1}'
    return
  fi
  echo "unavailable"
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --url)
      URL="$2"
      shift 2
      ;;
    --deb)
      DEB_PATH="$2"
      shift 2
      ;;
    --out)
      OUT_DIR="$2"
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
      echo "fetch_orangepi5_uboot_armbian: unknown argument: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if [[ -z "$DEB_PATH" ]]; then
  require_command curl
fi
require_command bsdtar

WORK_DIR="${TMPDIR:-/tmp}/nexusai-orangepi5-uboot-fetch"
PKG_PATH="$WORK_DIR/u-boot.deb"
DEB_DIR="$WORK_DIR/deb"
EXTRACT_DIR="$WORK_DIR/extract"
UBOOT_COMMON_DIR="$EXTRACT_DIR/usr/lib/u-boot"

echo "fetch_orangepi5_uboot_armbian: url -> $URL"
if [[ -n "$DEB_PATH" ]]; then
  echo "fetch_orangepi5_uboot_armbian: deb -> $DEB_PATH"
fi
echo "fetch_orangepi5_uboot_armbian: out -> $OUT_DIR"

run_cmd rm -rf "$WORK_DIR"
run_cmd mkdir -p "$WORK_DIR" "$DEB_DIR" "$EXTRACT_DIR" "$OUT_DIR"
if [[ -n "$DEB_PATH" ]]; then
  if [[ "$DRY_RUN" -eq 0 && ! -f "$DEB_PATH" ]]; then
    echo "fetch_orangepi5_uboot_armbian: local .deb not found: $DEB_PATH" >&2
    exit 1
  fi
  run_cmd cp "$DEB_PATH" "$PKG_PATH"
else
  run_cmd curl -L --fail --output "$PKG_PATH" "$URL"
fi
run_cmd bsdtar -xf "$PKG_PATH" -C "$DEB_DIR" data.tar.xz
run_cmd bsdtar -xf "$DEB_DIR/data.tar.xz" -C "$EXTRACT_DIR"

if [[ "$DRY_RUN" -eq 1 ]]; then
  echo "fetch_orangepi5_uboot_armbian: dry-run complete"
  exit 0
fi

UBOOT_DIR=""
for candidate in "$EXTRACT_DIR"/usr/lib/linux-u-boot-*; do
  if [[ -d "$candidate" ]] && { [[ -f "$candidate/u-boot-rockchip.bin" ]] || [[ -f "$candidate/idbloader.img" && -f "$candidate/u-boot.itb" ]]; }; then
    UBOOT_DIR="$candidate"
    break
  fi
done

if [[ -z "$UBOOT_DIR" ]]; then
  echo "fetch_orangepi5_uboot_armbian: expected linux-u-boot directory with u-boot-rockchip.bin, or idbloader.img + u-boot.itb, not found" >&2
  exit 1
fi

LOADER_PATH="$UBOOT_DIR/u-boot-rockchip.bin"

if [[ -f "$LOADER_PATH" ]]; then
  cp "$LOADER_PATH" "$OUT_DIR/u-boot-rockchip.bin"
fi
for required in idbloader.img u-boot.itb; do
  if [[ -f "$UBOOT_DIR/$required" ]]; then
    cp "$UBOOT_DIR/$required" "$OUT_DIR/$required"
  fi
done
for optional in u-boot-rockchip-spi.bin u-boot-rockchip-spi-sata.bin; do
  if [[ -f "$UBOOT_DIR/$optional" ]]; then
    cp "$UBOOT_DIR/$optional" "$OUT_DIR/$optional"
  fi
done
for metadata_path in \
  "$UBOOT_DIR"/u-boot-metadata*.sh \
  "$UBOOT_DIR"/u-boot-defconfig-target-* \
  "$UBOOT_DIR"/u-boot-config-target-*; do
  if [[ -f "$metadata_path" ]]; then
    cp "$metadata_path" "$OUT_DIR/$(basename "$metadata_path")"
  fi
done
if [[ -f "$UBOOT_COMMON_DIR/platform_install.sh" ]]; then
  cp "$UBOOT_COMMON_DIR/platform_install.sh" "$OUT_DIR/platform_install.sh"
fi
if [[ -f "$UBOOT_COMMON_DIR/LICENSE" ]]; then
  cp "$UBOOT_COMMON_DIR/LICENSE" "$OUT_DIR/LICENSE"
fi

package_sha="$(sha256_file "$PKG_PATH")"
loader_sha="missing"
idbloader_sha="missing"
uboot_itb_sha="missing"
if [[ -f "$OUT_DIR/u-boot-rockchip.bin" ]]; then
  loader_sha="$(sha256_file "$OUT_DIR/u-boot-rockchip.bin")"
fi
if [[ -f "$OUT_DIR/idbloader.img" ]]; then
  idbloader_sha="$(sha256_file "$OUT_DIR/idbloader.img")"
fi
if [[ -f "$OUT_DIR/u-boot.itb" ]]; then
  uboot_itb_sha="$(sha256_file "$OUT_DIR/u-boot.itb")"
fi

{
  echo "Armbian Rockchip U-Boot loader"
  echo ""
  if [[ -n "$DEB_PATH" ]]; then
    echo "package_local_path=$DEB_PATH"
  else
    echo "package_url=$URL"
  fi
  echo "package_sha256=$package_sha"
  echo "package_extract_dir=$(basename "$UBOOT_DIR")"
  if [[ -f "$OUT_DIR/u-boot-rockchip.bin" ]]; then
    echo "loader_path=u-boot-rockchip.bin"
  fi
  echo "loader_sha256=$loader_sha"
  if [[ -f "$OUT_DIR/idbloader.img" ]]; then
    echo "idbloader_path=idbloader.img"
    echo "idbloader_sha256=$idbloader_sha"
  fi
  if [[ -f "$OUT_DIR/u-boot.itb" ]]; then
    echo "u_boot_itb_path=u-boot.itb"
    echo "u_boot_itb_sha256=$uboot_itb_sha"
  fi
  echo "fetched_at_utc=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo ""
  echo "Install layout used by Armbian platform_install.sh:"
  if [[ -f "$OUT_DIR/u-boot-rockchip.bin" ]]; then
    echo "  dd if=u-boot-rockchip.bin of=<device> bs=32k seek=1 conv=notrunc"
  else
    echo "  dd if=idbloader.img of=<device> seek=64 conv=notrunc"
    echo "  dd if=u-boot.itb of=<device> seek=16384 conv=notrunc"
  fi
  echo ""
  echo "NexusAI image composition:"
  if [[ -f "$OUT_DIR/u-boot-rockchip.bin" ]]; then
    echo "  combined loader at sector 64 (32 KiB)"
  else
    echo "  idbloader.img at sector 64 (32 KiB)"
    echo "  u-boot.itb at sector 16384 (8 MiB)"
  fi
  echo "  FAT payload partition at sector 32768 (16 MiB) by default"
  echo ""
  echo "Source recipe metadata from the package:"
  if [[ -f "$OUT_DIR/u-boot-metadata.sh" ]]; then
    grep -E '^declare UBOOT_(VERSION|ARTIFACT_VERSION|GIT_|KERNEL_DTB|KERNEL_SERIALCON)=' "$OUT_DIR/u-boot-metadata.sh" || true
  fi
  for target_metadata in "$OUT_DIR"/u-boot-metadata-target-*.sh; do
    if [[ -f "$target_metadata" ]]; then
      grep -E '^declare (UBOOT_TARGET_BINS|UBOOT_TARGET_MAKE|UBOOT_TARGET_CONFIG|UBOOT_TARGET_DEFCONFIG)=' "$target_metadata" || true
    fi
  done
  echo ""
  echo "Note: U-Boot itself is open source. The RK3588 build recipe references"
  echo "Rockchip rkbin firmware inputs for BL31 and DDR/TPL initialization; keep"
  echo "those inputs board-matched when rebuilding from source."
} > "$OUT_DIR/SOURCE.txt"

if [[ -f "$OUT_DIR/u-boot-rockchip.bin" ]]; then
  echo "fetch_orangepi5_uboot_armbian: loader -> $OUT_DIR/u-boot-rockchip.bin"
  echo "fetch_orangepi5_uboot_armbian: loader sha256 -> $loader_sha"
fi
if [[ -f "$OUT_DIR/idbloader.img" && -f "$OUT_DIR/u-boot.itb" ]]; then
  echo "fetch_orangepi5_uboot_armbian: idbloader -> $OUT_DIR/idbloader.img"
  echo "fetch_orangepi5_uboot_armbian: idbloader sha256 -> $idbloader_sha"
  echo "fetch_orangepi5_uboot_armbian: u-boot.itb -> $OUT_DIR/u-boot.itb"
  echo "fetch_orangepi5_uboot_armbian: u-boot.itb sha256 -> $uboot_itb_sha"
fi
echo "fetch_orangepi5_uboot_armbian: metadata -> $OUT_DIR/SOURCE.txt"
if [[ -f "$OUT_DIR/u-boot-rockchip.bin" ]]; then
  echo "ROCKCHIP_LOADER_IMAGE=$OUT_DIR/u-boot-rockchip.bin"
else
  echo "ROCKCHIP_IDBLOADER=$OUT_DIR/idbloader.img"
  echo "ROCKCHIP_UBOOT_ITB=$OUT_DIR/u-boot.itb"
fi
