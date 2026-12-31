# HTML browser widget Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task.

**Goal:** `gui.Browser` draws an HTML page from an address, a file or a string.

**Architecture:** A pure Rust leaf (`html_page.rs` + children) turns HTML, CSS and picture sizes into a flat list of positioned items and paints a band of it. `html_ffi.rs` keeps up to 4 pages behind handles and does downloads. The widget in `gui.py` owns the bar, history, focus and loading order.

**Tech Stack:** Rust `no_std` + alloc, MicroPython C glue, no new dependency.

**Spec:** `docs/superpowers/specs/2026-12-29-html-browser-widget-design.md`

## Global Constraints

- Limits: HTML 4 MiB, CSS 1 MiB, 64 pictures, 64 MiB decoded pixels per page, 16 megapixels a picture, 50,000 elements, 64 levels, 10,000 rules, height 200,000 px. Past one: `cut`.
- Large buffers `try_reserve`; no recursion on page content; `tick` throughout.
- No page text, address or title goes to a log.
- No Python object or exception under Rust frames.
- `html_ffi.rs` checks `NetworkOut` and `records_held()` before every request.

## Review Focus

1. Unclosed and wrongly nested tags: text stays visible (Task 2).
2. A word or picture wider than its column: broken / scaled, never lost (Task 3).
3. A table with `colspan=1000` or `rowspan=0`: bounded (Task 3).
4. A handle used after its page was dropped: ValueError, no crash (Task 4).
5. A link with spaces, umlauts, `../..` past the root (Task 1).

### Task 1: addresses and PNG

**Files:** Create `src/kernel/html_url.rs`, `src/kernel/png_dec.rs`, `tests/html_page_tests.rs`; modify `Cargo.toml` (`[[test]] html_page_tests`).

**Produces:** `html_url::join(base: &str, rel: &str) -> Option<String>`, `split_fragment(&str) -> (&str, Option<&str>)`; `png_dec::decode(data, max_pixels, tick) -> Result<Picture, PngError>`, `Picture { w, h, px: Vec<u32> }` (straight alpha ARGB).

- [ ] Tests: `join("https://a.b/c/d?x#y", ...)` for `e`, `/e`, `../../../e`, `//h/p`, `?q`, `#s`, `a b/ü`; `javascript:`, `mailto:`, `http:` -> `None`; local base never leaves its folder.
- [ ] Tests: PNGs of every colour type and depth written in the test, all five filters, `tRNS`, wrong CRC, truncated, interlaced, size over the limit.
- [ ] Implement, run `cargo test --target host-tuple --features host-unit-tests --test html_page_tests`.

### Task 2: tree and CSS

**Files:** Create `src/kernel/html_page.rs`, `html_tree.rs`, `html_css.rs`, `assets/html/default.css`; modify `src/kernel/doc_text.rs` (markup module visible in the crate, `is_page`), `doc_markup.rs` (`plain`).

**Produces:** `Tree` (arena, document order), `css::Sheet::parse`, `css::cascade(...) -> Vec<Style>`.

- [ ] Tests: implied end tags (`p`, `li`, `td`, `tr`), stray end tags, 100,000 nested `div`; specificity, `!important`, child / descendant, unknown rules ignored, `@media print` skipped.
- [ ] Implement and run.

### Task 3: layout and paint

**Files:** Create `src/kernel/html_layout.rs`, `html_glyph.rs`, `html_paint.rs`.

**Produces:** `Page::open(html: &[u8], base: &str, tick)`, `wanted()`, `set_sheet(i, &[u8])`, `set_picture(i, Option<Picture>)`, `layout(width, fonts, tick)`, `paint(y, w, h, focus, fonts) -> Vec<u32>`, `hit(x, y)`, `links()`, `anchor(name)`, `height()`, `title()`, `cut()`; `trait Glyphs { fn glyph(&mut self, ch, bold, mono, box_h) -> Raw }`.

- [ ] Tests: wrapping, margins, centred text, list marks, table columns and spans, inline-block, long word, picture scaled to the column, link rectangles, anchors, every limit; one page pinned by sha256.
- [ ] Implement and run; dump a PNG and look at it.

### Task 4: kernel glue

**Files:** Create `src/kernel/html_ffi.rs`; modify `src/kernel/mod.rs`, `micropython_port/nexusai_mp.c` (`_html`), interpreter reset.

**Produces (Python):** `_html.open(data, base, width) -> id`, `info(id) -> str`, `sheet(id, i, data|None)`, `picture(id, i, data|None)`, `layout(id, width)`, `draw(id, x, y, w, h, scroll, focus)`, `hit(id, x, y)`, `link(id, i)`, `anchor(id, name)`, `join(base, rel)`, `fetch(url, kind) -> bytes`, `close(id)`.

- [ ] Implement; kernel builds with and without `micropython`; clippy ratchet clean.

### Task 5: `gui.Browser`

**Files:** Modify `micropython_port/gui.py`; test `tests/gui_python/`.

- [ ] Tests on the host with a stand-in `_html`: history, `on_navigate` returning `False`, stop, 60 s picture limit, one failed server not asked again, Tab leaves the widget.
- [ ] Implement `Widget.takes_tab(reverse) -> bool` (default `False`) and `Browser`.

### Task 6: device test, example, documents

**Files:** Create `tools/qemu_harness/scenarios/gui_browser.py`, `tests/fixtures/html/`, `examples/nxtools/help-browser/`, `fuzz/fuzz_targets/html_page.rs`, `png_dec.rs`; modify `Makefile`, `docs/python_api/gui.md`, `docs/development/feature-usage.md`, `docs/REFERENCE.md`, `AGENTS.md`.

- [ ] `make test-gui-browser`: local page, pictures, CSS, link, back, scroll, refused server, HTTPS page, stale handle.
- [ ] Full host suite, `make test-pdf`, lint ratchet, review of the branch.
