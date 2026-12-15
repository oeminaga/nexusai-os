#!/usr/bin/env bash
# Build ARM Trusted Firmware BL31 for RK3588 (BSD-3-Clause) -> bl31.elf.
# Pins a TF-A tag for reproducibility / SBOM. Needs an aarch64 bare-metal
# cross toolchain on PATH.
#
# Toolchain auto-detection (override by exporting CROSS_COMPILE before calling):
#   1. aarch64-none-elf-  (Arm GNU Toolchain, preferred)
#   2. aarch64-elf-       (Homebrew binutils, fallback)
#   If neither found, exits with an install hint.
set -euo pipefail

TFA_TAG="${TFA_TAG:-v2.12.0}"          # pinned; record in SBOM

# Anchor WORK/OUT to the repo root so the script works from any CWD.
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="${WORK:-${REPO_ROOT}/.state/tfa}"
OUT="${REPO_ROOT}/boot/rk3588-skeleton/bl31.elf"

# ---------------------------------------------------------------------------
# Toolchain auto-detect
# ---------------------------------------------------------------------------
if [ -n "${CROSS_COMPILE:-}" ]; then
    CROSS="$CROSS_COMPILE"
else
    if command -v aarch64-none-elf-gcc >/dev/null 2>&1; then
        CROSS="aarch64-none-elf-"
    elif command -v aarch64-elf-gcc >/dev/null 2>&1; then
        CROSS="aarch64-elf-"
    else
        echo "ERROR: no aarch64 bare-metal cross toolchain found on PATH." >&2
        echo "  macOS:  Install the Arm GNU Toolchain (aarch64-none-elf) from developer.arm.com  [preferred]" >&2
        echo "          or: brew install aarch64-elf-gcc  (community cask, installs aarch64-elf-*)  [fallback]" >&2
        echo "  Linux:  apt-get install gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu" >&2
        echo "          or install the Arm GNU bare-metal toolchain (aarch64-none-elf) from developer.arm.com" >&2
        exit 1
    fi
fi
echo "build-rk3588-bl31: using CROSS_COMPILE=${CROSS}"

# ---------------------------------------------------------------------------
# Clone TF-A (shallow, pinned tag)
# ---------------------------------------------------------------------------
mkdir -p "$WORK"
if [ ! -d "$WORK/arm-trusted-firmware" ]; then
    echo "build-rk3588-bl31: cloning TF-A ${TFA_TAG} …"
    git clone --depth 1 --branch "$TFA_TAG" \
        https://github.com/ARM-software/arm-trusted-firmware \
        "$WORK/arm-trusted-firmware"
else
    echo "build-rk3588-bl31: TF-A source already present in ${WORK}/arm-trusted-firmware — verifying tag …"
    # Check that HEAD carries the pinned tag.  A mismatch means TFA_TAG changed
    # but the old clone was left in place; that would silently build the wrong
    # firmware, which is unacceptable for a pinned medical-device SBOM.  Only
    # fetch tags (with a low-speed timeout so a dead network can't hang the
    # build) if the local check fails — the shallow clone may be missing them.
    if ! git -C "$WORK/arm-trusted-firmware" tag --points-at HEAD \
            | grep -qxF "$TFA_TAG"; then
        echo "build-rk3588-bl31: tag ${TFA_TAG} not found locally — fetching tags …"
        git -C "$WORK/arm-trusted-firmware" \
            -c http.lowSpeedLimit=1000 -c http.lowSpeedTime=15 \
            fetch --tags --quiet 2>/dev/null || true
    fi
    if ! git -C "$WORK/arm-trusted-firmware" tag --points-at HEAD \
            | grep -qxF "$TFA_TAG"; then
        echo "ERROR: existing clone in ${WORK}/arm-trusted-firmware is NOT at tag ${TFA_TAG}." >&2
        echo "  Delete the directory and retry:" >&2
        echo "    rm -rf ${WORK}/arm-trusted-firmware" >&2
        exit 1
    fi
    echo "build-rk3588-bl31: existing clone confirmed at ${TFA_TAG}"
fi

# ---------------------------------------------------------------------------
# Make binary: TF-A v2.12.0 requires GNU Make >= 3.82 (macOS ships 3.81).
# Prefer gmake (Homebrew: brew install make) over the system make.
# ---------------------------------------------------------------------------
MAKE_BIN="make"
if command -v gmake >/dev/null 2>&1; then
    MAKE_BIN="gmake"
fi
MAKE_VER="$("$MAKE_BIN" --version | head -1 | grep -oE '[0-9]+\.[0-9]+')"
MAKE_MAJOR="${MAKE_VER%%.*}"
MAKE_MINOR="${MAKE_VER##*.}"
if [ "$MAKE_MAJOR" -lt 3 ] || { [ "$MAKE_MAJOR" -eq 3 ] && [ "$MAKE_MINOR" -lt 82 ]; }; then
    echo "ERROR: GNU Make >= 3.82 required; found ${MAKE_BIN} ${MAKE_VER}." >&2
    echo "  macOS:  brew install make   (installs as gmake)" >&2
    echo "  Ubuntu: apt-get install make" >&2
    exit 1
fi
echo "build-rk3588-bl31: using ${MAKE_BIN} ${MAKE_VER}"

# ---------------------------------------------------------------------------
# Archiver: macOS ships /usr/bin/ar + ranlib that only understand Mach-O.
# When the host ar creates an archive of ELF objects, macOS ranlib silently
# produces an empty symbol table, causing the linker to report "undefined
# reference to memcpy / memset / strlcpy / …".
# Fix: tell TF-A to use the cross-ar that ships with the cross toolchain.
# ---------------------------------------------------------------------------
AR_BIN=""
for candidate in "${CROSS}gcc-ar" "${CROSS}ar" aarch64-elf-gcc-ar aarch64-elf-ar; do
    if command -v "$candidate" >/dev/null 2>&1; then
        AR_BIN="$candidate"
        break
    fi
done
if [ -z "$AR_BIN" ]; then
    echo "WARNING: no cross ar found; falling back to host ar (may break on macOS)" >&2
    AR_BIN="ar"
fi
echo "build-rk3588-bl31: using AR=${AR_BIN}"

# ---------------------------------------------------------------------------
# Build BL31 for RK3588
# ---------------------------------------------------------------------------
NCPU="$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 4)"
echo "build-rk3588-bl31: building PLAT=rk3588 bl31 (CROSS_COMPILE=${CROSS}, AR=${AR_BIN}, -j${NCPU}) …"
"$MAKE_BIN" -C "$WORK/arm-trusted-firmware" \
    CROSS_COMPILE="$CROSS" \
    AR="$AR_BIN" \
    PLAT=rk3588 \
    bl31 \
    -j"$NCPU"

# ---------------------------------------------------------------------------
# Install output
# ---------------------------------------------------------------------------
BL31_SRC="$WORK/arm-trusted-firmware/build/rk3588/release/bl31/bl31.elf"
mkdir -p "$(dirname "$OUT")"
cp "$BL31_SRC" "$OUT"
echo "build-rk3588-bl31: wrote $OUT (TF-A $TFA_TAG)"

# ---------------------------------------------------------------------------
# Dump LOAD segments + entry for Task 1 / Task 4 alignment
# ---------------------------------------------------------------------------
READELF_BIN=""
for candidate in "${CROSS}readelf" aarch64-elf-readelf aarch64-none-elf-readelf \
                  greadelf llvm-readelf readelf; do
    if command -v "$candidate" >/dev/null 2>&1; then
        READELF_BIN="$candidate"
        break
    fi
done

if [ -n "$READELF_BIN" ]; then
    echo ""
    echo "=== readelf -l ${OUT} ==="
    "$READELF_BIN" -l "$OUT"
else
    echo "WARNING: no readelf found; skipping segment dump" >&2
fi
