# Starter font set: sources and licences

The font library's starter typefaces. Nothing here but the licence texts is
committed: `scripts/fetch_fonts.sh` (`make font-packs`) downloads the pinned
files, verifies the SHA-256 and converts them with `tools/font_to_pack.py`
into `.state/fonts/*.nxf`. A changed upstream file fails the script; review
it and bump the pin here and in the script together.

| Pack family | Upstream | Version | File(s) | SHA-256 of the download |
|---|---|---|---|---|
| `inter` | Inter, The Inter Project Authors, https://github.com/rsms/inter | 4.1 | `Inter-4.1.zip` → `extras/ttf/Inter-{Regular,Bold}.ttf` | `9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e` |
| `jetbrains-mono` | JetBrains Mono, The JetBrains Mono Project Authors, https://github.com/JetBrains/JetBrainsMono | 2.304 | `JetBrainsMono-2.304.zip` → `fonts/ttf/JetBrainsMono-{Regular,Bold}.ttf` | `6f6376c6ed2960ea8a963cd7387ec9d76e3f629125bc33d1fdcd7eb7012f7bbf` |
| `noto-serif` | Noto Serif, The Noto Project Authors, https://github.com/notofonts/latin-greek-cyrillic | `notofonts.github.io` commit `d14cc173a70d` (licence text: `latin-greek-cyrillic` commit `ffaec0a75687`, sha256 `cee9892f9f0c…c061a`) | `NotoSerif-Regular.ttf` | `19e72cd8d595fae5bd74a5206f5d938512e1183d4fed7abb1ec1be1d7efa5f88` |
| | | | `NotoSerif-Bold.ttf` | `96656aa5cec8f1d6fd0e804c1fad397e1a1cfa082e6642124e0bda68cd8363ce` |

## What a build embeds

`build.rs` embeds `inter-{regular,bold}.nxf` and the Inter licence text when
the packs exist. Pack bytes depend on the host FreeType, so every build
prints what it embedded:

    warning: fonts: 2 font pack(s) embedded, UNPINNED (sha256=…); set NEXUSAI_FONT_PACKS_SHA256 to pin

A release build sets `NEXUSAI_FONT_PACKS_SHA256` to that value; a mismatch,
or the variable set with no packs present, fails the build. With no packs the
build says `NO font packs embedded`.

## Licence

All three are under the SIL Open Font License 1.1 (`LICENSES/OFL-*.txt`). A
font pack is a format conversion, which the OFL treats as a Modified Version:

- It may be distributed, bundled and embedded with other software, provided
  the copyright notice and the licence travel with it. The image build
  stages the licence texts next to the packs in `/system/fonts/`, and they
  are in this directory for the embedded `inter` packs.
- It must not be sold by itself.
- A Modified Version may keep the original name only when the font declares
  no Reserved Font Name. Checked 2026-11-28: none of the three licence
  headers declares one, so the packs are named `inter`, `jetbrains-mono` and
  `noto-serif`.

Source Serif was the first choice for the serif but its licence reserves the
name "Source", so a converted pack could not be called `source-serif`; Noto
Serif is used instead.

The OFL covers the fonts only. The kernel remains GPL-2.0; the packs are
data shipped alongside it.

## Adding another typeface

Check its licence first (OFL fonts with a Reserved Font Name need a
different pack family name), then:

    tools/font_to_pack.py MyFont-Regular.ttf --family my-font --weight regular -o my-font-regular.nxf

See `docs/gui/fonts.md`.
