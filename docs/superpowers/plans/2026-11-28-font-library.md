# Font Library Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Addable font packs (`.nxf`) that give NXUI windows, window-manager text and explicit Python text calls anti-aliased proportional typefaces, with Edge Neo as the unchanged default and fallback.

**Architecture:** A host tool renders TTF/OTF with FreeType into a bounded `NXFP0001` pack (4-bit coverage bitmaps at five fixed line-box heights). A pure kernel leaf parses packs; a registry holds embedded and `/system/fonts` packs; `font.rs` gains face-aware draw/measure entry points that route `Builtin` to the existing code byte-identically.

**Tech Stack:** Rust `no_std` kernel (pure leaf + host test crate + cargo-fuzz), Python 3 host tool (`freetype-py`), Makefile, `tools/qemu_harness`.

**Spec:** `docs/superpowers/specs/2026-11-28-font-library-design.md` — read it first, including "Clarifications after the builder check", which overrides earlier sections.

## Global Constraints

- Existing `font::draw_str_scaled`, `str_width`, `draw_char*` stay byte-identical; `FaceId::Builtin` must route to them.
- Default `display.font` is `builtin`; with it every existing screen renders exactly as today (`make test-nxui`, `make test-gui-templates` unchanged).
- Console, `agent_ui`, pager, editors, the `gui.py` toolkit widgets: Edge Neo only.
- A window containing `vital`, `vital_group`, `alarm_bar` or a wave widget is drawn wholly in Edge Neo, whatever setting or attribute says.
- Strike box heights: exactly 16, 32, 48, 64, 96. No scaling of a strike. Selection: exact, else largest not taller than the request, else builtin.
- Parser limits: file <= 4 MiB; strikes 1..=12; glyphs per strike <= 4096; glyph <= 128x128; family name 1..=23 bytes `[a-z0-9-]`; every offset/length range-checked before use; tables verified sorted; CRC-32C verified.
- Registry: at most 8 pack files and 8 MiB resident, ordinary heap (never MODEL_HEAP, never the low DMA heap).
- No new kernel crate dependencies. `font=` is NOT added to anything under `.agents/nexusai/` (KV seed must not go stale).
- File stems <= 24 chars. Comments in the dense, dated, why-first style of the codebase. No `str::from_utf8_unchecked`.
- `fonts-embedded` must compile with no pack files present (embeds nothing) and must be off under `--no-default-features`.
- Commit only this plan's own hunks (other sessions share the checkout); do not push.
- Lean loop: one focused test per task; full host suite + QEMU gates once, in Task 7.

## Review Focus

1. A string mixing pack glyphs with codepoints the pack lacks (e.g. `Größe 日本`) — measured width must equal the drawn extent, missing glyphs drawn from Edge Neo/Unifont at the same scale. (Task 3)
2. `display.font` names a family that no longer exists after reboot (board random FS key) — text falls back to builtin silently, one status note, no error per draw. (Task 4)
3. Text drawn partly off the right/bottom edge or at a clipped position — no out-of-bounds write, visible part still drawn. (Task 3)
4. Removing or replacing the family that is currently the default, or installing a file pack with the same family as the embedded one — file overrides embedded; removing it reverts to embedded; removing the last one reverts to builtin. (Task 4)
5. Glyphs with zero-size bitmaps (space) and negative kerning larger than the running x — advance only, x saturates at the start position, never underflows. (Tasks 1, 3)

---

### Task 1: Pack format leaf `font_pack.rs`

**Files:**
- Create: `src/kernel/font_pack.rs`, `tests/font_pack_tests.rs`, `tests/support/font_pack_builder.rs`, `fuzz/fuzz_targets/font_pack.rs`
- Modify: `src/kernel/mod.rs` (declare module), `Cargo.toml` (`[[test]] name = "font_pack_tests"`, `required-features = ["host-unit-tests"]`, like `barcode_tests`), `fuzz/Cargo.toml` (new bin), `.github/workflows/fuzz-nightly.yml` (add target to the list)

**Interfaces:**
- Produces (all in `kernel::font_pack`, pure, no alloc needed for reads):
  - `pub const BOX_HEIGHTS: [u8; 5] = [16, 32, 48, 64, 96];`
  - `pub enum PackError { TooShort, BadMagic, BadLength, TooLarge, BadCrc, BadName, BadWeight, BadStrikeCount, BadStrike, BadGlyphTable, GlyphTooLarge, BadBitmapRange, BadKernTable }` with `pub fn code(self) -> &'static str` returning `FP01`..`FP13` in that order.
  - `pub struct Pack<'a>`; `pub fn parse(bytes: &'a [u8]) -> Result<Pack<'a>, PackError>` (validates everything once; later lookups cannot fail on bounds).
  - `Pack::family(&self) -> &str`, `bold(&self) -> bool`, `monospace(&self) -> bool`, `strike_heights(&self) -> impl Iterator<Item = u8>`.
  - `Pack::strike_for(&self, box_h: usize) -> Option<Strike<'a>>` (selection rule above).
  - `pub struct Glyph<'a> { pub advance: u8, pub bx: i8, pub by: i8, pub w: u8, pub h: u8, pub coverage: &'a [u8] }`; `Glyph::alpha(&self, col: usize, row: usize) -> u8` returns 0..=255 (4-bit value x 17).
  - `Strike::box_h(&self) -> u8`, `ascent(&self) -> u8`, `glyph(&self, cp: u32) -> Option<Glyph<'a>>`, `kern(&self, left: u32, right: u32) -> i8`.
  - `pub fn crc32c(bytes: &[u8]) -> u32`.
- Layout (little-endian; fix these in a module-level doc table):
  - Header, 64 bytes: magic `NXFP0001` (8), total_len u32, crc32c u32 (computed with this field zero), family [u8; 24] NUL-padded, weight u8 (0|1), flags u8 (bit0 mono, bit1 tabular digits), strike_count u8, pad u8, strike_dir_off u32, reserved zero to 64.
  - Strike directory entry, 24 bytes: box_h u8, ascent u8, descent u8, pad u8, glyph_count u16, pad u16, kern_count u32, glyph_off u32, kern_off u32, bitmap_off u32.
  - Glyph entry, 16 bytes: cp u32, advance u8, bx i8, by i8, w u8, h u8, pad [u8; 3], bitmap_off u32 (relative to the strike's bitmap_off). Bitmap = `h` rows of `ceil(w/2)` bytes, high nibble = left pixel. `by` = rows from the box top to the bitmap top.
  - Kern entry, 12 bytes: left u32, right u32, adj i8, pad [u8; 3]; sorted by (left, right).
- `tests/support/font_pack_builder.rs`: std-only `PackBuilder` producing valid bytes (`new(family, bold)`, `strike(box_h, ascent, descent)`, `glyph(cp, advance, bx, by, w, h, &[nibbles])`, `kern(l, r, adj)`, `build() -> Vec<u8>`); reused by Tasks 3-4 tests.

- [ ] **Step 1: Write failing tests** in `tests/font_pack_tests.rs` (module mounted with `#[path = "../src/kernel/font_pack.rs"]`):
  - `parses_built_pack`: builder pack `inter`, strikes 16 and 32, glyph `A` in each → `family()=="inter"`, `strike_for(32).unwrap().box_h()==32`, `glyph('A')` fields equal the inputs, `alpha(0,0)` of nibble 0xF == 255, nibble 0x0 == 0.
  - `strike_selection`: strikes {16,32,64}: `strike_for(48)` → 32; `strike_for(96)` → 64; `strike_for(8)` → `None`.
  - `space_glyph_has_no_bitmap`: `w=0,h=0,advance=5` parses; `coverage.is_empty()`.
  - `kern_lookup`: pair (`A`,`V`) = -2 found; unknown pair = 0.
  - `refusals`: one mutation per error, asserting the exact `code()`: truncated to 10 bytes `FP01`; magic byte flipped `FP02`; total_len != slice len `FP03`; 4 MiB + 1 `FP04`; payload byte flipped `FP05`; family `Inter!` `FP06`; weight 2 `FP07`; strike_count 0 and 13 `FP08`; box_h 0 or directory out of range `FP09`; glyph table unsorted or count 4097 `FP10`; w=129 `FP11`; bitmap_off past end `FP12`; kern unsorted `FP13`. (Mutations that precede the CRC check recompute the CRC via `crc32c`.)
- [ ] **Step 2:** `cargo test --locked --target host-tuple --test font_pack_tests` → fails to compile (module missing).
- [ ] **Step 3: Implement `font_pack.rs`** to the interface. Validation order = the enum order. Binary search for glyph and kern lookups. `#![forbid(unsafe_code)]`-style: no unsafe, no indexing that can panic after `parse`.
- [ ] **Step 4:** same command → all pass.
- [ ] **Step 5: Fuzz target** `font_pack.rs`: `parse(data)`; on `Ok`, for every strike height in `BOX_HEIGHTS`, look up cps 0x20..0x180 and read `alpha` at all four glyph corners, and `kern` for a few pairs. Run `cd fuzz && cargo fuzz run font_pack -- -max_total_time=60` → no crash.
- [ ] **Step 6: Commit** `font: NXFP pack parser leaf, host tests, fuzz target`.

### Task 2: Host converter `tools/font_to_pack.py`

**Files:**
- Create: `tools/font_to_pack.py`, `tests/python/test_font_to_pack.py`, `tests/fixtures/fontpack/fixture-regular.nxf`, `tests/fixtures/fontpack/fixture-regular.dump.json`, `tests/fixtures/fontpack/README.md` (source font, version, licence), `assets/fonts/LICENSES/OFL-Inter.txt`
- Modify: `tests/font_pack_tests.rs`

**Interfaces:**
- Consumes: Task 1 layout table (the tool's writer and `--check` reader mirror it exactly).
- Produces:
  - CLI: `font_to_pack.py <font.ttf> --family <name> --weight regular|bold -o <out.nxf> [--ranges 0x370-0x3FF,...] [--mono] [--no-kern]`; `font_to_pack.py --check <pack.nxf> [--dump out.json]` exits non-zero with the same `FPnn` code the kernel would return.
  - Default charset: U+0020-007E, U+00A0-017F, U+2010-2027, U+2030, U+2039-203A, U+20AC, U+2122, U+2190-2193, U+2212, U+2264-2265, U+00B0/B1/B5/B7/D7/F7 (already in Latin-1).
  - Per box height H: choose the largest integer pixel size whose FreeType ascender + descender <= H; baseline row = H - descent - (H // 16) so cap tops align with Edge Neo's (rows 2 of 16) within 1 px — assert this in the tool and fail loudly otherwise. Coverage = FreeType 8-bit grey (light hinting) >> 4. Digits: use the font's `tnum` feature if present, else pad every digit advance to the widest digit; set flag bit1.
  - Kerning: for pairs within U+0020-007E only, FreeType `get_kerning`; keep non-zero pairs, at most 4096 per strike (largest magnitude first). `--no-kern` or a font with no `kern` table → empty table (acceptable in v1 per spec).
  - Dump JSON: `{family, bold, strikes: [{box_h, ascent, glyphs: {"65": {advance,bx,by,w,h,sha256_of_coverage}}}]}` for the fixture parity test.
  - Fixture: Inter Regular, `--ranges` restricted so the fixture holds only U+0020-007E at box heights 16 and 32 (flag `--box 16,32`, also part of the CLI); must be < 64 KiB.

- [ ] **Step 1: Failing tests.** Python (`tests/python/test_font_to_pack.py`, skipped when `freetype` is not importable): convert a system/test TTF → `--check` passes; flipping one byte → `--check` exits non-zero printing `FP05`. Rust (`fixture_matches_packer_dump` in `font_pack_tests.rs`): parse the committed fixture, compare every glyph field and a SHA-256 of `coverage` against the dump JSON (use the `sha2` dev-dependency already in the tree; if none is a dev-dependency, compare a CRC-32C via `font_pack::crc32c` and have the tool emit `crc32c_of_coverage` instead).
- [ ] **Step 2:** run both → fail (tool and fixture missing).
- [ ] **Step 3: Implement the tool**; generate the fixture from Inter (pinned release URL + sha256 recorded in the README; the TTF itself is not committed); add the OFL text.
- [ ] **Step 4:** `make test-python` subset for this file and `cargo test --locked --target host-tuple --test font_pack_tests` → pass.
- [ ] **Step 5: Commit** `font: host pack converter, fixture pack, parity test`.

### Task 3: Registry and face-aware rendering

**Files:**
- Create: `src/kernel/font_lib.rs`, `src/kernel/font_text.rs` (pure layout walk)
- Modify: `src/kernel/font.rs`, `src/kernel/mod.rs`, `build.rs`, `Cargo.toml` (feature `fonts-embedded = []`, added to `default`), `tests/font_pack_tests.rs`

**Interfaces:**
- Consumes: Task 1 `Pack`, `Strike`, `Glyph`; `PackBuilder`.
- Produces:
  - `kernel::font_text` (pure, host-tested): `pub enum Run { Pack { cp: u32, x: i32 }, Builtin { ch: char, x: i32 } }`; `pub fn layout(strike: Option<&Strike>, s: &str, scale: usize, builtin_advance: impl Fn(char) -> usize, emit: impl FnMut(Run)) -> usize` returning total width. Rule: pack glyph if present (advance + kern with previous pack glyph, x never below 0), else builtin with `builtin_advance(ch)`; kerning resets across a builtin glyph. `strike == None` → every char builtin.
  - `kernel::font_lib`: `#[derive(Clone, Copy, PartialEq, Eq)] pub struct FaceId(u8)`; `FaceId::BUILTIN`; `pub fn face(family: &str) -> FaceId` (unknown → `BUILTIN`); `pub fn family_of(FaceId) -> &'static str` (`"builtin"` for builtin); `pub fn ui_face() -> FaceId`; `pub fn set_ui_family(name: &str) -> bool`; `pub fn families(out: &mut dyn FnMut(&str, bool /*has_bold*/, bool /*embedded*/))`; `pub fn with_strike<R>(face: FaceId, bold: bool, box_h: usize, f: impl FnOnce(Option<(&Strike, bool /*is_real_bold*/)>) -> R) -> R` (loads the file pack on first use; bold falls back to the regular pack with `is_real_bold=false`); `pub fn rescan()`; `pub fn init()` (boot: register embedded, scan `/system/fonts/*.nxf`).
  - Embedded packs: `build.rs` looks for `$NEXUSAI_FONT_PACK_DIR` (default `.state/fonts`) `inter-regular.nxf` / `inter-bold.nxf`; emits `OUT_DIR/embedded_fonts.rs` with `pub static EMBEDDED: &[(&str, &[u8])]` (empty when absent or when the feature is off); `cargo:rerun-if-changed` on both paths.
  - `kernel::font`: `pub fn draw_text(face: FaceId, bold: bool, x: usize, y: usize, s: &str, fg: u32, bg: Option<u32>, scale: usize) -> usize` and `pub fn text_width(face: FaceId, bold: bool, s: &str, scale: usize) -> usize`. `BUILTIN` → `draw_str_scaled` / `str_width` (bold smear stays the caller's job for builtin, as today). Pack face: Arabic-containing strings → builtin path wholly; else `font_text::layout` with `box_h = 16 * scale`, pack glyphs blended per pixel with `font_raster::blend_color(fg, dst_or_bg, alpha)` inside `vga::with_pixels_mut`, clipped to the mode, dirty rect marked once per string; when `bold && !is_real_bold` draw the glyph twice offset by `scale` px.
  - `text_width` must equal the x-extent `draw_text` returns minus `x`, for every input.

- [ ] **Step 1: Failing tests** (`font_pack_tests.rs`, mounting `font_text.rs`):
  - `layout_mixed_fallback`: strike has `G r ö ß e` (advance 9 each) but not `日`; `builtin_advance` = 16·scale for `日`, 8·scale otherwise; `layout(.., "Größe 日", 2, ..)` total == sum of emitted advances and the `日` run is `Builtin`. (Review Focus 1)
  - `layout_kerning_and_saturation`: `AV` with kern -2 → width = 2·advance - 2; a leading pair with kern -127 and advance 3 → second glyph x == 0 not negative. (Review Focus 5)
  - `layout_none_strike_is_builtin`: width == sum of `builtin_advance`.
  - `width_equals_draw_extent`: property loop over 200 pseudo-random ASCII strings: `layout` total == last run x + its advance.
- [ ] **Step 2:** run → fail.
- [ ] **Step 3: Implement** `font_text.rs`, `font_lib.rs`, the `font.rs` entry points, `build.rs` embedding, the feature. Clip test for Review Focus 3: a pure helper `font_text::clip_span(x: i32, w: usize, limit: usize) -> Option<(usize, usize, usize)>` (dst start, src start, len) with a host test `clip_span_edges` covering fully left, straddling left, straddling right, fully right; the blit uses it on both axes.
- [ ] **Step 4:** host test passes; `cargo build --target aarch64-unknown-none` and `cargo check --target aarch64-unknown-none --no-default-features` both succeed with no `.state/fonts` present.
- [ ] **Step 5: Commit** `font: registry, embedded packs, face-aware draw/measure`.

### Task 4: Console `font` verbs, `display.font`, audit

**Files:**
- Create: `src/kernel/font_cli.rs`
- Modify: `src/kernel/cli.rs` (dispatch + help family, next to `barcode`; `config` verb key `display.font`), `src/kernel/medical_settings.rs` only if that is where `display.*` keys are validated/persisted (follow how `display.text` is stored and re-read at boot), `src/main.rs` or the boot sequence site that calls `unifont::load_from_fs` (call `font_lib::init()` after it, then apply the persisted `display.font`), `src/kernel/font_lib.rs`

**Interfaces:**
- Consumes: Task 3 `font_lib`, Task 1 `parse`.
- Produces:
  - `font list` — one line per family: `name  regular[+bold]  embedded|file  sizes 16,32,48,64,96`, the default marked `*`; first line always `builtin (Edge Neo 8x16)`.
  - `font info <family>`; `font sample <family>` (specimen on the display at scales 1-4, any key closes; layout is the implementer's).
  - `font install <path>` — read (ACL `fs_acl::read_allowed`), size <= 4 MiB, `parse`, target name `<family>-<regular|bold>.nxf`, refuse when 8 files already present (`font: library full (8)`), write into `/system/fonts/` through the kernel-internal FS writer, `font_lib::rescan()`. Refusal prints `font: refused <FPnn>`.
  - `font remove <family>` — deletes that family's files (embedded packs cannot be removed: `font: inter is built in`), rescans; if it was the default the default becomes the embedded family of that name if any, else `builtin`.
  - `font default <family|builtin>` == `config display.font <...>`; unknown family refused.
  - Audit: `ConfigChange` rows with resource `font` for install, remove, default (old → new), using the same helper `fs_acl.rs:41` uses.
  - Boot: persisted `display.font` naming a missing family → `console_log::status_note("font: '<name>' not found, using builtin")` once; `ui_face()` returns `BUILTIN`. (Review Focus 2)
  - `font_lib::resolve_default(persisted: &str, has_family: impl Fn(&str) -> bool) -> &str` as a pure function carrying the fallback rules, host-tested.

- [ ] **Step 1: Failing host test** `default_resolution` in `font_pack_tests.rs`: persisted `inter` present → `inter`; persisted `inter` absent → `builtin`; persisted `` → `builtin`; and `after_remove(default, removed, embedded_has)`: removing the default with an embedded twin → same name; without → `builtin`; removing another family → unchanged. (Review Focus 2, 4)
- [ ] **Step 2:** run → fail. **Step 3:** implement. **Step 4:** host test passes; `make build` succeeds.
- [ ] **Step 5: Commit** `font: console verbs, display.font setting, audited install/remove`.

### Task 5: NXUI `font=` and window manager

**Files:**
- Modify: `src/kernel/ui_markup.rs` (attribute table near `("accent", ...)`, line ~621), `src/kernel/ui_engine.rs` (`text`, `align_x` at ~979-1017 and the plain-text draw sites that call `font::draw_str_scaled`/`str_width`), `src/kernel/wm.rs` (title bar + taskbar text), `tools/nxui_check.py`, `tests/fixtures/nxui/` (one new accepted document), `tests/nxui_tests.rs`, `docs/gui/nxui.md`

**Interfaces:**
- Consumes: `font_lib::{face, ui_face, FaceId}`, `font::{draw_text, text_width}`.
- Produces:
  - Markup: `font=<name>` allowed on `window`, `label`, `button`, `title`; rule = name token 1..=23 bytes `[a-z0-9-]` (pure syntax check only — the parser stays pure and does not consult the registry; an unknown family resolves to builtin at draw time). Mirror the rule in `tools/nxui_check.py`.
  - Pure helper in `ui_markup.rs`: `pub fn window_is_medical(doc: &Document) -> bool` — true when any node kind is `vital`, `vital_group`, `alarm_bar` or a wave kind (use the existing `Kind` variants).
  - `ui_engine`: per window, `window_face = if window_is_medical { BUILTIN } else { window font= → face(), else ui_face() }`; a node's own `font=` overrides unless the window is medical. Bold: pass `bold=true` where the smear is drawn today, and skip the smear when the face is a pack. Medical widget draw functions (`med_text` and the vital/alarm/wave paths) keep calling the builtin functions directly — do not thread a face into them.
  - `ui_layout.rs` unchanged.
  - `wm.rs`: title and taskbar strings use `ui_face()` for draw and measure; `unicode_width`-based truncation there switches to `text_width`.

- [ ] **Step 1: Failing tests** in `tests/nxui_tests.rs`: `font_attr_accepted` (`window "A" font=inter` + `label "x" font=jetbrains-mono` parses); `font_attr_rejected` (`font=Inter!` → the attribute-value error code used for bad enums); `font_on_vital_window_is_medical` (`window_is_medical` true for a document with a `vital`, false for a plain form); fixture parity with `nxui_check.py` for the new accepted document.
- [ ] **Step 2:** `cargo test --locked --target host-tuple --test nxui_tests` → fail. **Step 3:** implement. **Step 4:** passes; `make test-nxui` still green (default builtin path).
- [ ] **Step 5: Commit** `nxui/wm: font= attribute and UI font; medical windows stay Edge Neo`.

### Task 6: Python text calls

**Files:**
- Modify: `src/kernel/python.rs` (`nexusai_gui_draw_text` ~7107, `nexusai_gui_text_width` ~7143 and their MicroPython binding table), the C glue in `micropython_port/` that declares those two functions, `micropython_port/gui.py`, `docs/python_api/gui.md`, `tests/gui_python/` (one test)

**Interfaces:**
- Consumes: `font_lib::{face, families}`, `font::{draw_text, text_width}`.
- Produces:
  - `_gui.draw_text(..., font=None, bold=False)` and `_gui.text_width(s, scale, font=None, bold=False)`: optional trailing arguments; omitted/`None` → exactly today's code path. `_gui.fonts()` → list of family names starting with `'builtin'`.
  - `gui.py`: `fonts()` wrapper; `draw_text`/`text_width` module-level functions pass `font`/`bold` through when the native function accepts them (probe once with `getattr`, like `_NATIVE_TEXT_WIDTH`). No toolkit widget changes; no `set_font`.

- [ ] **Step 1: Failing test** `tests/gui_python/test_fonts.py`: `'builtin' in gui.fonts()`; `gui.text_width('Hello', 2) == 80`; `gui.text_width('Hello', 2, font='no-such') == 80`; when `'inter' in gui.fonts()`, `0 < gui.text_width('Hello', 2, font='inter') != 80`.
- [ ] **Step 2:** `make test-gui-python` subset → fail. **Step 3:** implement. **Step 4:** pass.
- [ ] **Step 5: Commit** `python: font= on draw_text/text_width, gui.fonts()`.

### Task 7: Image staging, QEMU gate, starter set, docs

**Files:**
- Create: `tools/qemu_harness/scenarios/fonts.*` (follow the `barcode`/`nxui` scenario layout), `assets/fonts/LICENSES/OFL-JetBrainsMono.txt`, serif licence text, `assets/fonts/SOURCES.md` (family, version, URL, sha256, reserved-font-name finding)
- Modify: `Makefile` (`FONT_PACK_DIR := $(STATE_DIR)/fonts`; `fetch-fonts`, `font-packs`, `define stage_fonts` beside `stage_unifont` and called at the same two sites; `test-fonts`; `make help` text; export `NEXUSAI_FONT_PACK_DIR` to cargo for the GUI/LLM image targets), `AGENTS.md` (Graphics section entry + `make test-fonts` line), `README.md`/`HANDBOOK.md` console reference (mind the HANDBOOK RAG size budget — one short paragraph), `docs/gui/readiness.md`

**Interfaces:**
- Consumes: everything above.
- Produces:
  - `make font-packs`: downloads the pinned TTFs (sha256-verified; a mismatch is a hard failure, a network failure is a skip with a notice) and builds `inter-{regular,bold}.nxf`, `jetbrains-mono-{regular,bold}.nxf` (`--mono`), `<serif>-{regular,bold}.nxf` into `.state/fonts`. Serif = Source Serif 4 unless its OFL header declares a Reserved Font Name; then Noto Serif, family `noto-serif`. Record the finding in `SOURCES.md`. If Source Serif is used, family name `source-serif`.
  - `stage_fonts <boot-root> <prefix>`: copies packs + licence texts to `<boot-root>/system/fonts/`; absent packs → notice, not an error.
  - `make test-fonts` (needs `make font-packs`; not in `test-qemu-ci`): boot with staged packs and a corrupted copy in `/var`; assert `font list` shows `builtin` and `inter`; `font install /var/bad.nxf` prints `font: refused FP05`; `font install /var/jetbrains-mono-regular.nxf` succeeds and appears in `font list`; `font default inter`; open an NXUI window (`font=` absent) and screenshot; `font default builtin` and screenshot the same window; the two screenshots differ and neither is blank; open a window containing a `vital` under `font default inter` → identical to its builtin screenshot; reboot → `font list` still marks `inter` default (set before the reboot); `audit` shows `CONFIG_CHANGE` rows with resource `font`.

- [ ] **Step 1:** write the scenario and Make targets. **Step 2:** `make font-packs && make test-fonts` → PASS.
- [ ] **Step 3: Full verification, once:** `cargo fmt --check`; `cargo test --locked --target host-tuple --tests`; the CI clippy line from `AGENTS.md`; `cargo check --target aarch64-unknown-none --no-default-features`; `make lint-agentic`; `make test-nxui test-gui-templates test-barcode test-gui-python-ci`. Report any failure with its output; the known pre-existing failures are the 4 planner-prompt tests and the rknpu pair.
- [ ] **Step 4:** view the two screenshots (Read tool) and confirm text is legible and not clipped; attach paths in the hand-back.
- [ ] **Step 5: Docs**, then **commit** `font: starter packs, image staging, test-fonts gate, docs`. State plainly in the docs: QEMU-verified only; board draw cost unmeasured; default stays `builtin`.
