#!/usr/bin/env bash
# fetch_fonts.sh — download the pinned starter typefaces and convert them to
# NXFP0001 font packs (font library, 2026-11-28).
#
#   scripts/fetch_fonts.sh            # -> .state/fonts/*.nxf + licences
#
# Output (FONT_PACK_DIR, default .state/fonts):
#   inter-{regular,bold}.nxf            embedded in the kernel image by build.rs
#   jetbrains-mono-{regular,bold}.nxf   staged into /system/fonts (QEMU images)
#   noto-serif-{regular,bold}.nxf       staged into /system/fonts (QEMU images)
#   LICENSES/OFL-*.txt
#
# Every download is sha256-pinned (assets/fonts/SOURCES.md).  A MISMATCH is a
# hard failure — the upstream file changed; review it and bump the pin on
# purpose (SOC 2 CC8.1 change control for third-party inputs).  No network is
# NOT a failure: the script says so and exits 0 with whatever packs already
# exist, and the kernel builds without embedded fonts (builtin Edge Neo).
#
# The TTFs and the packs are build outputs, never committed.  All three
# families are SIL OFL 1.1 with no Reserved Font Name, so a converted pack
# may keep the family name.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC="${FONT_SRC_DIR:-$ROOT/.state/fonts-src}"
OUT="${FONT_PACK_DIR:-$ROOT/.state/fonts}"
if [[ -n "${PYTHON:-}" ]]; then PY="$PYTHON"
elif [[ -x "$ROOT/.venv/bin/python3" ]]; then PY="$ROOT/.venv/bin/python3"
else PY=python3; fi

INTER_URL="https://github.com/rsms/inter/releases/download/v4.1/Inter-4.1.zip"
INTER_SHA="9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e"
JBM_URL="https://github.com/JetBrains/JetBrainsMono/releases/download/v2.304/JetBrainsMono-2.304.zip"
JBM_SHA="6f6376c6ed2960ea8a963cd7387ec9d76e3f629125bc33d1fdcd7eb7012f7bbf"
# Commit-pinned (final review 2026-11-28): `raw/main` moves, and the sha
# pins below would then fail the script for everyone.
NOTO_BASE="https://github.com/notofonts/notofonts.github.io/raw/d14cc173a70dc57962ed2d4ad278fc9df83bf9f3/fonts/NotoSerif/hinted/ttf"
NOTO_REGULAR_SHA="19e72cd8d595fae5bd74a5206f5d938512e1183d4fed7abb1ec1be1d7efa5f88"
NOTO_BOLD_SHA="96656aa5cec8f1d6fd0e804c1fad397e1a1cfa082e6642124e0bda68cd8363ce"
NOTO_OFL_URL="https://github.com/notofonts/latin-greek-cyrillic/raw/ffaec0a756877220dbf718ce08b8479a0be82479/OFL.txt"
NOTO_OFL_SHA="cee9892f9f0cc8fe882c9e9537ee6a89621d86ee7ceaf70b02e2b2b1c25c061a"

sha_of() { shasum -a 256 "$1" 2>/dev/null | awk '{print $1}' || sha256sum "$1" | awk '{print $1}'; }

# fetch <dest> <url> <sha256|-> : 0 = present and verified, 1 = unavailable.
fetch() {
    local dest="$1" url="$2" want="$3"
    if [[ ! -s "$dest" ]] || { [[ "$want" != "-" ]] && [[ "$(sha_of "$dest")" != "$want" ]]; }; then
        mkdir -p "$(dirname "$dest")"
        if ! curl -sfL --max-time 180 -o "$dest.part" "$url"; then
            rm -f "$dest.part"
            echo "fetch-fonts: could not download $url (offline?)" >&2
            return 1
        fi
        mv "$dest.part" "$dest"
    fi
    if [[ "$want" != "-" ]] && [[ "$(sha_of "$dest")" != "$want" ]]; then
        echo "fetch-fonts: SHA-256 MISMATCH for $dest" >&2
        echo "  want $want" >&2
        echo "  got  $(sha_of "$dest")" >&2
        echo "  the upstream file changed: review it, then bump the pin in scripts/fetch_fonts.sh and assets/fonts/SOURCES.md" >&2
        exit 1
    fi
    return 0
}

# pack <ttf> <family> <weight> [extra args...]
pack() {
    local ttf="$1" family="$2" weight="$3"; shift 3
    local out="$OUT/$family-$weight.nxf"
    if [[ -s "$out" && "$out" -nt "$ttf" && "$out" -nt "$ROOT/tools/font_to_pack.py" ]]; then
        return 0
    fi
    "$PY" "$ROOT/tools/font_to_pack.py" "$ttf" --family "$family" --weight "$weight" "$@" -o "$out"
}

mkdir -p "$SRC" "$OUT/LICENSES"
missing=0

if fetch "$SRC/inter.zip" "$INTER_URL" "$INTER_SHA"; then
    unzip -o -q "$SRC/inter.zip" LICENSE.txt extras/ttf/Inter-Regular.ttf extras/ttf/Inter-Bold.ttf -d "$SRC/inter"
    pack "$SRC/inter/extras/ttf/Inter-Regular.ttf" inter regular
    pack "$SRC/inter/extras/ttf/Inter-Bold.ttf" inter bold
    cp "$SRC/inter/LICENSE.txt" "$OUT/LICENSES/OFL-Inter.txt"
else missing=1; fi

if fetch "$SRC/jbm.zip" "$JBM_URL" "$JBM_SHA"; then
    unzip -o -q "$SRC/jbm.zip" OFL.txt fonts/ttf/JetBrainsMono-Regular.ttf fonts/ttf/JetBrainsMono-Bold.ttf -d "$SRC/jbm"
    pack "$SRC/jbm/fonts/ttf/JetBrainsMono-Regular.ttf" jetbrains-mono regular --mono
    pack "$SRC/jbm/fonts/ttf/JetBrainsMono-Bold.ttf" jetbrains-mono bold --mono
    cp "$SRC/jbm/OFL.txt" "$OUT/LICENSES/OFL-JetBrainsMono.txt"
else missing=1; fi

if fetch "$SRC/noto/NotoSerif-Regular.ttf" "$NOTO_BASE/NotoSerif-Regular.ttf" "$NOTO_REGULAR_SHA" \
    && fetch "$SRC/noto/NotoSerif-Bold.ttf" "$NOTO_BASE/NotoSerif-Bold.ttf" "$NOTO_BOLD_SHA" \
    && fetch "$SRC/noto/OFL.txt" "$NOTO_OFL_URL" "$NOTO_OFL_SHA"; then
    pack "$SRC/noto/NotoSerif-Regular.ttf" noto-serif regular
    pack "$SRC/noto/NotoSerif-Bold.ttf" noto-serif bold
    cp "$SRC/noto/OFL.txt" "$OUT/LICENSES/OFL-NotoSerif.txt"
else missing=1; fi

count=$(find "$OUT" -maxdepth 1 -name '*.nxf' | wc -l | tr -d ' ')
if [[ "$missing" == 1 ]]; then
    echo "fetch-fonts: some sources were unavailable; $count pack(s) in $OUT (missing families draw in the builtin font)"
else
    echo "fetch-fonts: $count packs in $OUT"
fi
