# Screen and Console Capture Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** PNG screenshots and timestamped recordings of the graphical screen and the UART console, saved under `/rec`, audited, exported only via the existing `rec export` path.

**Architecture:** Two pure host-tested leaves (`png_enc.rs`, `screen_rec_fmt.rs`) plus one glue module (`screen_capture.rs`) that reads `drivers::vga::read_row_rgb888` row by row, writes with `kernel::fs::{upsert,append}_file_path`, and is driven by console verbs in `cli.rs` and a main-loop pump tick for recordings.

**Tech Stack:** Rust `no_std` + `alloc`; host tests under `host-unit-tests`; Python 3 (zlib, struct) for host decode checks; ffmpeg on the host for MP4 conversion only.

**Spec:** `docs/superpowers/specs/2026-11-30-screen-console-capture-design.md`

## Global Constraints

- No new crate dependencies; PNG uses stored-deflate (BTYPE=00) blocks, ≤ 65535 bytes each, zlib header `78 01`, adler32 trailer; chunk CRC via `kernel::crypto::crc32`-compatible CRC-32 (implement locally in the leaf so it stays pure).
- Never buffer a whole frame twice: encode row by row (`read_row_rgb888` → filter byte 0 + row → deflate stream).
- Every write path: `console_write_permitted(uart, verb, path)` then `audit_fs_mutation(verb, path, false)`; refuse when `persistence_policy::refused(PersistOp::Recording, fs::persist_state())`.
- Defaults: `/rec/shots/screen-<n>.png`, `/rec/shots/console-<n>.txt`, console lines 200, recording fps 2 (max 10), frame cap 3600 per recording, `/rec/screen-<n>.nxsr`, `/rec/console-<n>.txt`.
- Recording runs on the main loop / GUI thread only — no SMP secondary work (`smp-secondary-tasks` rule).
- Comments follow the repo's dated "why" style (2026-11-30).

## Review Focus

- Odd widths (e.g. 1366, 1) and widths whose row length crosses the 65535 stored-block limit (4K: 3840*3+1 = 11521 bytes/row, blocks span rows) — test `png_block_boundary_across_rows`.
- No display / mode 0x0 → `shot screen: no display` (no empty file written) — test in Task 3 scenario.
- Storage OFF → refused with the existing persistence message, no partial file — Task 3 unit check via the same gate as `rec`.
- Recording while the previous frame write is still running / write fails mid-recording → frame counted as skipped, recording stopped cleanly with a valid file (header + whole records only) — test `nxsr_reader_ignores_truncated_tail`.
- `rec screen start` twice / `stop` with nothing running → clear message, no second file — Task 4 scenario lines.

---

### Task 1: PNG encoder leaf

**Files:**
- Create: `src/kernel/png_enc.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod png_enc;`)
- Test: `tests/capture_tests.rs` (new `[[test]]` in `Cargo.toml`, `required-features = ["host-unit-tests"]`, mounts `#[path = "../src/kernel/png_enc.rs"]`)

**Interfaces:**
- Produces: `pub struct PngWriter { .. }`; `PngWriter::new(width: u32, height: u32) -> PngWriter`; `fn header(&mut self, out: &mut Vec<u8>)` (signature + IHDR, 8-bit RGB, colour type 2) + IDAT start; `fn push_row(&mut self, rgb: &[u8], out: &mut Vec<u8>) -> Result<(), PngError>` (rgb.len() == width*3, else `PngError::RowLength`); `fn finish(self, out: &mut Vec<u8>) -> Result<(), PngError>` (`PngError::RowCount` if rows != height). Output is appended in pieces so the caller can flush `out` to the file after each row. Since IDAT length must precede data, emit **one IDAT chunk per row batch** the caller flushes: `push_row` returns complete IDAT chunks only (internally buffer ≤ 64 KiB of deflate output, then close a chunk).
- Produces: `pub fn encode_rgb(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, PngError>` convenience for tests and the console-PNG render.

- [ ] **Step 1: Failing tests** — `png_signature_and_ihdr` (bytes 0..8 = `89 50 4E 47 0D 0A 1A 0A`, IHDR width/height big-endian, colour type 2); `png_roundtrip_small` (3×2 image encoded, decoded by a minimal in-test inflater for stored blocks → rows with filter byte 0 equal input); `png_block_boundary_across_rows` (3840×8 image, every chunk CRC valid, adler32 valid); `png_rejects_wrong_row_len`; `png_rejects_missing_rows`; plus `#[ignore]` `png_python_decodes` writing to `$CAPTURE_DUMP_DIR` and the Python check in Step 4.
- [ ] **Step 2:** `cargo test --locked --target $(rustc -vV | sed -n 's/host: //p') --features host-unit-tests --test capture_tests` → FAIL (module missing).
- [ ] **Step 3:** Implement `png_enc.rs` (local table CRC-32, adler32, stored blocks).
- [ ] **Step 4:** Tests pass; then `CAPTURE_DUMP_DIR=/tmp/cap cargo test ... -- --ignored png_python_decodes` and `python3 -c "import zlib,sys;..."` — add `tools/png_check.py <file>` (pure stdlib: parse chunks, check CRCs, `zlib.decompress` IDAT, verify size) → prints `ok WxH`.
- [ ] **Step 5:** Commit `capture: stored-deflate PNG encoder leaf`.

### Task 2: Recording container leaf + host converter

**Files:**
- Create: `src/kernel/screen_rec_fmt.rs`, `tools/nxsr_to_mp4.py`
- Modify: `src/kernel/mod.rs`, `tests/capture_tests.rs`

**Interfaces:**
- Produces: `pub const MAGIC: [u8; 8] = *b"NXSR0001";`; `pub fn header(width: u32, height: u32, fps: u16) -> [u8; 20]` (magic, u32 LE w, u32 LE h, u16 fps, u16 reserved 0); `pub fn record_prefix(t_ms: u32, png_len: u32) -> [u8; 8]`; `pub struct Reader<'a>`; `Reader::new(bytes: &'a [u8]) -> Result<(Header, Reader<'a>), RecError>`; `impl Iterator for Reader<'a> { type Item = (u32, &'a [u8]); }` — stops (no error) at a truncated tail.
- [ ] **Step 1: Failing tests** — `nxsr_header_layout`, `nxsr_roundtrip_three_frames`, `nxsr_reader_ignores_truncated_tail`, `nxsr_rejects_bad_magic`.
- [ ] **Step 2:** Run → FAIL. **Step 3:** Implement. **Step 4:** Run → PASS.
- [ ] **Step 5:** `tools/nxsr_to_mp4.py in.nxsr out.mp4` — splits frames to a temp dir, uses ffmpeg concat demuxer with per-frame durations from `t_ms`; `--frames-dir` mode skips ffmpeg. Test: `tests/python/test_nxsr_to_mp4.py` builds a 2-frame file in Python and checks `--frames-dir` output count.
- [ ] **Step 6:** Commit `capture: NXSR recording container + host mp4 converter`.

### Task 3: `shot screen` / `shot console` verbs

**Files:**
- Create: `src/kernel/screen_capture.rs`
- Modify: `src/kernel/cli.rs` (dispatch `b"shot"` next to `b"rec"` at ~6114/64143, help text, add to command list ~2721), `src/kernel/console_log.rs` (add `pub fn read_tail_lines(n: usize) -> Vec<u8>` reading `CONSOLE_LOG_PATH` then `.1` if short)

**Interfaces:**
- Consumes: `png_enc::PngWriter`, `drivers::vga::{status, read_row_rgb888}`.
- Produces: `pub fn save_screen_png(path: &str) -> Result<(u32, u32, u64), CaptureError>` (w, h, bytes); `pub fn save_console_text(path: &str, lines: usize) -> Result<u64, CaptureError>`; `pub fn save_console_png(path: &str, lines: usize) -> Result<(u32, u32, u64), CaptureError>` (render with `font::draw_text` builtin face into an off-screen RGB buffer, 8×16 cells, max 160 columns); `pub fn next_path(dir: &str, stem: &str, ext: &str) -> String` (first free `<stem>-<n>.<ext>`); `CaptureError::{NoDisplay, Fs(fs::FsError), Png(PngError)}`.
- Console: `shot screen [path]`, `shot console [lines] [png] [path]`; output `shot: saved <path> <w>x<h> <bytes> bytes`.
- [ ] **Step 1:** QEMU scenario `tools/qemu_harness/scenarios/screen_capture` (pattern: `barcode`) — `shot screen` → expects `shot: saved /rec/shots/screen-0.png`; `shot console 50` → `console-0.txt`; `shot console png` → `.png`; host side pulls files via the scenario's existing fs read helper and runs `tools/png_check.py`.
- [ ] **Step 2:** Run → FAIL (unknown command). **Step 3:** Implement glue + verbs (gates from Global Constraints; `NoDisplay` when `status().mode_width == 0`, before creating the file). **Step 4:** Scenario PASS; `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness` clean.
- [ ] **Step 5:** Commit `capture: shot screen|console console verbs`.

### Task 4: `rec screen` and `rec console` recordings

**Files:**
- Modify: `src/kernel/screen_capture.rs`, `src/kernel/cli.rs` (`handle_rec_command`: `screen start [fps]|stop|status`, `console start|stop`), main-loop pump (where `sensor_svc` / `console_log::flush_pending_limited` are ticked) → `screen_capture::tick(now_ms)`, `console_log.rs` (`pub fn set_session_sink(on: bool)` + tee copies lines with `[+t ms]` prefix into a session buffer flushed by `tick`)

**Interfaces:**
- Produces: `pub fn screen_start(fps: u16) -> Result<String, CaptureError>` (returns path; `CaptureError::Busy` if running); `pub fn screen_stop() -> Option<RecSummary>`; `pub fn console_start() -> Result<String, CaptureError>`; `pub fn console_stop() -> Option<RecSummary>`; `pub fn tick(now_ms: u64)`; `pub struct RecSummary { path: String, frames: u32, skipped: u32, bytes: u64 }`; `pub fn status() -> Option<RecSummary>`.
- Behaviour: frame = encode PNG into a Vec then append `record_prefix` + bytes; if tick is late by > one interval, count `skipped`; stop at 3600 frames or on FS error (file stays valid: records written whole).
- [ ] **Step 1:** Extend scenario: `rec screen start 2`, wait 3 s, `rec screen stop` → `frames>=4`; `rec screen stop` again → `rec screen: not recording`; `rec console start`, `echo hello`, `rec console stop`; host runs `nxsr_to_mp4.py --frames-dir` and `png_check.py` on frame 0.
- [ ] **Step 2:** FAIL. **Step 3:** Implement. **Step 4:** PASS. **Step 5:** Commit `capture: rec screen|console recordings`.

### Task 5: Python `gui.screenshot`

**Files:**
- Modify: `micropython_port/gui.py`, the `_gui` FFI module (same file that hosts `draw_barcode`, `barcode_ffi.rs` pattern → new `capture_ffi.rs`), `docs/python_api/gui.md`

**Interfaces:**
- Consumes: `screen_capture::save_screen_png`, `next_path`.
- Produces: `_gui.screenshot(path_or_None) -> str` (raises `OSError(EACCES)` on ACL refusal, `OSError(ENODEV)` on no display); `gui.screenshot(path=None) -> str`.
- [ ] **Step 1:** Add to scenario: `python -c "import gui; print(gui.screenshot())"` → path ending `.png`. **Step 2:** FAIL. **Step 3:** Implement (ACL via `fs_acl::write_allowed`, audit). **Step 4:** PASS. **Step 5:** Commit.

### Task 6: Make target, docs, CI hook

**Files:**
- Modify: `Makefile` (`test-screen-capture`, modelled on `test-barcode`), `HANDBOOK.md` (capture section: verbs, `/rec` location, export via `rec export`, PHI note), `README.md` CLI reference, `AGENTS.md` (one bullet under Misc services + test list)
- [ ] **Step 1:** `make test-screen-capture` → PASS; full host suite `cargo test --locked --target <host> --tests` → no new failures vs main.
- [ ] **Step 2:** Commit `capture: make test-screen-capture + docs`.
