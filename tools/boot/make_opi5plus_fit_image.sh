#!/usr/bin/env bash
# Orange Pi 5 Plus dual boot (2026-12-16): keep Orange Pi's SPL + U-Boot in
# the SPI flash (Ubuntu on the eMMC stays the default) and put a FIT on the SD
# card that the vendor SPL tries BEFORE its own SPI copy ("Trying to boot from
# MMC1" in its log).  FIT = our TF-A BL31 (atf-1/atf-2) + the NexusAI kernel as
# the "U-Boot" image at 0x480000 + the 5 Plus DTB from Armbian's u-boot FIT.
# The skeleton, verified boot and A/B are NOT on this path (vendor SPL,
# Verified-boot: 0) - development only.  Board-unverified.
# -B 0x200: the vendor SPL reads external data in whole sectors; unaligned
# data put atf-2 (SRAM 0xff100000) on a Bad hash (board 2026-12-16).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
KERNEL="${1:-$ROOT/.state/kernel.bin}"
OUT="${2:-$ROOT/.state/rk3588-boot/nexusai-5plus-fit.img}"
UBOOT="$ROOT/.state/rockchip-bootloader/orangepi5-plus-current/u-boot-rockchip.bin"
W="$(mktemp -d)"; trap 'rm -rf "$W"' EXIT
command -v dtc >/dev/null || export PATH="$(brew --prefix dtc 2>/dev/null)/bin:$PATH"
[ -f "$UBOOT" ] || make -C "$ROOT" fetch-orangepi5-plus-uboot-armbian >/dev/null
# Armbian's image starts at sector 64 and holds its FIT at sector 16384.
dd if="$UBOOT" of="$W/armbian.itb" bs=512 skip=$((16384-64)) 2>/dev/null
dumpimage -T flat_dt -p 4 -o "$W/fdt.dtb" "$W/armbian.itb" >/dev/null
python3 - "$ROOT/boot/rk3588-skeleton/bl31.elf" "$W" <<'P'
import struct, sys
d = open(sys.argv[1], 'rb').read()
phoff = struct.unpack_from('<Q', d, 0x20)[0]; n = struct.unpack_from('<H', d, 0x38)[0]; k = 1
for i in range(n):
    t, _f, off, _va, pa, fs, _ms, _al = struct.unpack_from('<IIQQQQQQ', d, phoff + i * 56)
    if t == 1 and fs:
        open(f'{sys.argv[2]}/atf-{k}.bin', 'wb').write(d[off:off + fs]); k += 1
assert k == 3, "expected two BL31 load segments (0x40000, 0xff100000)"
P
cp "$KERNEL" "$W/nexusai.bin"; cp "$ROOT/tools/boot/opi5plus-vendor-spl.its" "$W/nexusai.its"
(cd "$W" && mkimage -E -B 0x200 -p 0xe00 -f nexusai.its nexusai.itb >/dev/null)
mkdir -p "$(dirname "$OUT")"
dd if=/dev/zero of="$OUT" bs=1m count=8 2>/dev/null
dd if="$W/nexusai.itb" of="$OUT" bs=512 seek=16384 2>/dev/null
# Pad to a whole 1 MiB: a raw-disk dd drops a final partial block (the first
# write of this image to a card lost the last 1.7 MB of the kernel that way).
sz=$(wc -c < "$OUT"); pad=$(( (sz + 1048575) / 1048576 * 1048576 ))
python3 -c "import sys; f=open(sys.argv[1],'r+b'); f.truncate(int(sys.argv[2]))" "$OUT" "$pad"
echo "opi5plus fit image: $OUT"
