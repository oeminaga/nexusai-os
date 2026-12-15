# Font library: addable font packs for the GUI

Date: 2026-11-28. Status: design, awaiting owner approval. Nothing is built.

## Intent

The display has one typeface: Edge Neo, an 8x16 bitmap in
`src/kernel/font.rs`, with GNU Unifont (`unifont.rs`) for non-ASCII. Larger
text is the same bitmap multiplied by an integer scale with edge smoothing.
There are no drawn large sizes, no proportional spacing, no real bold.

The owner wants a **font library**: more elegant typefaces, and the ability to
**add** new ones without changing kernel code.

## Goals

- A font is a data file (a *font pack*) the device loads from
  `/system/fonts/`. Adding a typeface = convert on the host, copy one file.
- Packs hold anti-aliased glyphs pre-drawn at fixed sizes, with real
  proportional advances, so text looks as the type designer drew it.
- GUI text (NXUI windows, the Python `gui` toolkit, window-manager titles)
  can use a pack. Missing pack or missing glyph falls back to today's
  rendering, never to a blank or a crash.
- A starter set of open-licensed families ships with the LLM/board images.
- The pack parser is a bounded pure leaf, host-tested and fuzzed.

## Non-goals

- No TTF/OTF parsing or outline rasterization on the device.
- The text console, `agent_ui`, the pager and editors stay on Edge Neo
  (fixed 8-px cells are their layout model).
- No complex shaping in packs (Arabic, Indic, CJK). A string that needs it,
  or a codepoint the pack lacks, uses the existing Edge Neo/Unifont path.
- No italic, no variable weights beyond regular and bold, no subpixel (LCD)
  rendering.
- The medical widgets `vital`, `vital_group`, `alarm_bar` and wave labels
  keep Edge Neo in this work. Their never-cut value logic and the 2026-11-06
  clinical sign-off are tied to the current glyphs; moving them is a separate,
  reviewed change.

## Anti-goals

- A font file must never be able to corrupt memory, hang the draw path, or
  make a number unreadable or silently cut.
- Changing the default look of existing screens without the owner seeing it
  first. The first landing is opt-in (see Defaults).
- Anything that makes the planner/synthesis prompts change (that would stale
  the KV seed). The new NXUI attribute is NOT added to the prompt data.

## Approaches considered

1. **Host-converted font packs (chosen by the owner, 2026-11-28).** A host
   tool renders a TTF/OTF with FreeType into a compact pack: glyph coverage
   bitmaps at a fixed list of sizes. The kernel reads a simple bounded format.
   Trade-off: only baked sizes exist; roughly 0.3-1 MiB per weight.
2. **TTF rasterizer on the device.** Any size from a dropped-in `.ttf`.
   Rejected: a large parser for operator-supplied files inside the kernel, a
   new SOUP item under IEC 62304, float outline math, a RAM glyph cache, and
   soft small text without hinting.
3. **Redraw Edge Neo / add hand-drawn large sizes.** Small, but not a library
   and not addable. Rejected as not what was asked.

## Design

### Pack format `NXFP` (version 1, little-endian)

One file per family + weight, e.g. `/system/fonts/inter-regular.nxf`
(file stem <= 24 chars, the EFS2 component rule).

- **Header**: magic `NXFP0001`, total length, family name (<= 23 bytes ASCII
  lower-case `[a-z0-9-]`), weight (0 regular, 1 bold), flags (bit 0
  monospace, bit 1 tabular digits), strike count (1..=12), strike directory
  offset, CRC-32C over the whole file with the CRC field zeroed.
- **Strike** (one per baked size): `box_h` (line box height in px), ascent,
  descent, glyph count, kerning-pair count, offsets of the glyph table,
  kerning table and bitmap area.
- **Glyph table**: entries sorted by codepoint for binary search:
  codepoint u32, advance u8, bearing x i8, bearing y i8, width u8, height u8,
  bitmap offset u32.
- **Bitmaps**: 4-bit coverage (16 levels), two pixels per byte, rows padded
  to a byte. Blended with the existing gamma-aware `font_raster::blend_color`.
- **Kerning table**: sorted `(left u32, right u32) -> i8` px adjustment; may
  be empty.

Strikes are named by **line box height**, matched to today's text rows so
vertical layout does not move: 16, 24, 32, 48, 64, 96 px (Edge Neo scale
1, 1.5, 2, 3, 4, 6). The converter picks the em size so ascent + descent fits
the box, and places the baseline so cap height sits where Edge Neo's does
(within 1 px).

Size selection: exact `box_h`, else the largest strike not taller than the
request. A strike is never scaled.

Limits enforced by the parser (stable error codes, like `ui_markup`): file
<= 4 MiB, glyphs per strike <= 4096, glyph <= 128x128, every offset and
length range-checked before use, tables verified sorted, CRC verified at
install and at load.

### Kernel modules

- `src/kernel/font_pack.rs` — **pure leaf**: parse/validate, `Face` view over
  a byte slice, `glyph(cp, box_h)`, `kern(a, b)`, `measure(str, box_h)`,
  size selection. No vga, no fs. Host tests + fuzz target `font_pack`.
- `src/kernel/font_lib.rs` — the registry: scans `/system/fonts/*.nxf`,
  loads a pack into RAM on first use, at most 8 packs and 8 MiB resident
  (ordinary heap, not MODEL_HEAP, not the low DMA heap), holds the current
  UI font name. Audited install/remove/default.
- `src/kernel/font.rs` — new entry points next to the existing ones, which
  stay byte-identical:
  - `draw_text(face: FaceId, x, y, s, fg, bg, scale) -> usize`
  - `text_width(face: FaceId, s, scale) -> usize`
  `scale` keeps today's meaning (1 = 16-px row); `FaceId::Builtin` routes to
  `draw_str_scaled`/`str_width` unchanged. For a pack face: scale -> `box_h`
  = 16 x scale; per codepoint use the pack glyph, else the builtin glyph at
  the same scale (its own advance); a string containing Arabic goes wholly
  through the builtin path.

### Who uses it

- **NXUI** (`ui_markup`/`ui_engine`): new optional attribute `font=<name>` on
  `window` (applies to the whole window) and on `label`/`button`/`title`
  kinds that draw plain text. Unknown name = validation warning + builtin,
  not an error. `ui_engine::text`/`align_x` pass the resolved face to the new
  entry points, so the existing `fit_text` cut uses real widths. The medical
  widgets listed above ignore it.
- **NXUI layout** (`ui_layout.rs`, pure, mirrored by `tools/nxui_check.py`
  and `tests/fixtures/nxui/`): unchanged in this work. It keeps reserving
  width by 8-px cells. Proportional text is usually narrower; where it is
  wider, the existing cut-with-ellipsis applies. Exact proportional layout is
  a follow-up, because it must change the kernel, the Python mirror and the
  fixtures together.
- **Python**: `_gui.text_width`/draw-text FFI follow the current UI font;
  `gui.set_font(name)` / `gui.fonts()` in `micropython_port/gui.py`, with
  `_char_w()`-based estimates kept as the fallback. `docs/python_api/` and
  `docs/gui/nxui.md` updated.
- **Window manager** (`wm.rs`): title bars and taskbar text follow the
  current UI font.
- **Setting**: `config display.font <name|builtin>` (persisted like the
  other display settings) selects the UI font.

### Adding a font

- **Host**: `tools/font_to_pack.py <font.ttf> --family inter --weight regular
  -o inter-regular.nxf` (FreeType rendering with hinting; default character
  set = Basic Latin, Latin-1, Latin Extended-A, general punctuation, common
  symbols and arrows; `--ranges` adds more, e.g. Greek/Cyrillic; digits baked
  tabular so changing numbers do not jitter). Python deps live in the
  optional tooling venv, not in the kernel build. `--check` re-reads a pack
  with a Python mirror of the parser.
- **Image build**: `stage_fonts` in the Makefile, modelled on
  `stage_unifont`: fetch the pinned starter TTFs (sha256-pinned URLs),
  convert, stage under `<boot-root>/system/fonts/`. Best-effort: no packs
  means builtin text.
- **On a running device**: console `font install <path>` validates the file
  (full parse + CRC) and copies it into `/system/fonts/` as a kernel writer;
  `font remove <name>`, `font list`, `font info <name>`, `font default
  <name|builtin>`, `font sample <name>` (draws a specimen). Install, remove
  and default write audited CONFIG_CHANGE rows. `/system` stays `ro` in the
  operator ACL; the upload lands in `/var` (SFTP or USB) first. Packs are not
  signed: they are data read by a bounded parser, and the install is audited.

### Starter set

Inter (sans), JetBrains Mono (mono), and a serif, each regular + bold, all
SIL OFL 1.1. Licence texts ship in `assets/fonts/LICENSES/` and in the image
next to the packs. The serif is Source Serif **unless** its OFL
reserved-font-name clause forbids naming a converted pack after it; then
Noto Serif. The builder checks each font's licence header for reserved names
and names the family accordingly. TTFs and built packs are not committed
(like Unifont); one tiny fixture pack is, for tests.

### Defaults

First landing is opt-in: `display.font` defaults to `builtin`; every existing
screen renders exactly as today. Flipping the default to Inter is a later
owner decision after seeing screenshots of the templates under it.

## Testing (lean)

- Host: `tests/font_pack_tests.rs` — parse of the committed fixture pack
  bit-exact against the packer's `--check` dump, refusal codes for each
  malformed case, size selection, measure with kerning, fallback rule.
- Fuzz: `fuzz/fuzz_targets/font_pack.rs`, added to the nightly list.
- QEMU: `make test-fonts` — `font list`, `font install` of a good pack and
  refusal of a corrupted one, `font default`, an NXUI window with `font=`,
  screenshot differs from the builtin render and is non-blank; reboot keeps
  the setting. Existing `test-nxui` / `test-gui-templates` stay green with
  the default (byte-identical path).
- Board: unverified until run on the Orange Pi 5B (draw cost of 4-bit blends
  at 1080p/4K is the thing to measure).

## Left to the builder

- Exact struct layouts and field widths inside the limits above.
- How kerning pairs are extracted on the host (shaping pairs vs. font
  tables) and the cap on pairs per strike; an empty table is acceptable for
  version 1 if extraction proves fragile.
- Whether pack glyph blits reuse the existing glyph cache or blend directly.
- The `font sample` specimen layout.
- Whether `agent_ui` chat text can follow later (not in this work).

## Clarifications after the builder check (2026-11-28)

These override the sections above where they differ.

- **Names and bold.** A font *name* is a family (`inter`). The registry pairs
  `<family>-regular.nxf` and `<family>-bold.nxf`; the 8-pack cap counts
  files. The entry points take a `bold: bool`. Wherever `ui_engine`/`wm`
  draw the one-pixel bold smear today, a pack face uses the bold pack; with
  no bold pack, the regular pack plus the same smear.
- **Strikes.** The 24 px strike is dropped: every caller passes an integer
  scale, so box heights are 16, 32, 48, 64, 96 (scale 1, 2, 3, 4, 6). Scale 5
  uses the 64 strike.
- **What `display.font` covers.** Window-manager text and every NXUI window
  without its own `font=`. Exception: a window that contains any medical
  widget (`vital`, `vital_group`, `alarm_bar`, waves) is drawn wholly in
  Edge Neo, whatever the setting or attribute says, so signed-off clinical
  screens never mix typefaces or change.
- **Board delivery and persistence.** The RK3588 images stage no file tree
  (Makefile note above `stage_unifont` users) and run a per-boot random FS
  key by default, so files in `/system/fonts` do not reliably survive there.
  Therefore the default family is **embedded in the kernel image**: Cargo
  feature `fonts-embedded` (on in the GUI/LLM image bundles, off in
  `--no-default-features`), `build.rs` embeds the Inter regular + bold packs
  when the built files exist (about 1 MiB) and embeds nothing otherwise. The
  registry lists embedded packs first; file packs with the same family name
  override them. `stage_fonts` covers the QEMU images; on boards, further
  packs arrive by `font install` and persist only on provisioned-key builds.
  `display.font` persists the same way as the other display settings.

- **Python toolkit scope (owner delegated the pick to Claude, 2026-11-28).**
  The `gui.py` toolkit widgets stay on Edge Neo in this work: their layout
  is 8-px cell arithmetic throughout. Python gains only explicit calls:
  `gui.fonts()`, and an optional `font=`/`bold=` on the app-level draw-text
  and text-width functions (FFI gets the extra arguments; omitted = builtin,
  byte-identical). There is no `gui.set_font` global and the toolkit ignores
  `display.font`. NXUI windows driven from Python (`ui.py`) do follow it.
  Converting the toolkit widget by widget, with screenshots, is the
  follow-up.

## Calls made by Claude (not owner decisions)

- 4-bit coverage, the six box heights, the 8-pack / 8 MiB cap, 4 MiB file cap.
- Console and medical value widgets stay on Edge Neo.
- NXUI layout stays cell-based in this work.
- Opt-in default.
- Unsigned packs with audited install.
- Everything under "Clarifications after the builder check" except the
  Python toolkit scope, which the owner decides.
- `font=` is kept out of the LLM prompt data to avoid a KV seed re-bake.
