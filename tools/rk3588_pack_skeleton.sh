#!/usr/bin/env bash
set -euo pipefail
# Package the skeleton + rkbin DDR blob into a BootROM-loadable RKNS-V2 image.
HERE="$(cd "$(dirname "$0")/.." && pwd)"
STATE="$HERE/.state/rk3588-boot"
SKEL_BIN="${PACK_OS_BIN:-$HERE/boot/rk3588-skeleton/rk3588-skeleton.bin}"
DDR_BLOB="$STATE/rk3588_ddr_lp4_2112MHz_lp5_2400MHz_v1.18.bin"
DDR_URL="https://github.com/rockchip-linux/rkbin/raw/master/bin/rk35/rk3588_ddr_lp4_2112MHz_lp5_2400MHz_v1.18.bin"
RK_DIR="$STATE/petabyt-rk"
OUT="${PACK_OUT:-$HERE/.state/rk3588-boot/skeleton.img}"

mkdir -p "$STATE"

# 1. rkbin DDR blob (the one accepted closed blob)
# Prefer any already-cached copy so builds work offline; the v1.18 URL has
# 404'd from rkbin master, so v1.21 is the live fallback.
DDR_BLOB_V21="$STATE/rk3588_ddr_lp4_2112MHz_lp5_2400MHz_v1.21.bin"
if [ -f "$DDR_BLOB_V21" ] && [ ! -f "$DDR_BLOB" ]; then
    DDR_BLOB="$DDR_BLOB_V21"
fi
if [ ! -f "$DDR_BLOB" ]; then
    echo "Fetching DDR blob: v1.18 ..."
    if ! curl -fL --max-time 60 "$DDR_URL" -o "$DDR_BLOB" 2>/dev/null; then
        echo "v1.18 not found at rkbin master; trying v1.21 (latest available) ..."
        curl -fL --max-time 60 "https://github.com/rockchip-linux/rkbin/raw/refs/heads/master/bin/rk35/rk3588_ddr_lp4_2112MHz_lp5_2400MHz_v1.21.bin" \
            -o "$DDR_BLOB_V21"
        DDR_BLOB="$DDR_BLOB_V21"
    fi
fi

# 2. petabyt makeboot host packer (build-time tool only)
[ -d "$RK_DIR" ] || git clone --depth 1 https://github.com/petabyt/rk "$RK_DIR"
if [ ! -x "$RK_DIR/makeboot.out" ]; then
    # makeboot.c compiles standalone (includes only main.h from the same tools/ dir)
    ( cd "$RK_DIR" && cc tools/makeboot.c -o makeboot.out )
fi

# 3. pack: header@0x8000 (sector 64), DDR@0x8800, OS after
"$RK_DIR/makeboot.out" --v2 --ddr "$DDR_BLOB" --os "$SKEL_BIN" -o "$OUT"
echo "packed: $OUT"
xxd -s 0x8000 -l 16 "$OUT"   # expect magic 52 4b 4e 53 ("RKNS") at 0x8000
