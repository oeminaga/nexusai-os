# Live Video Pane Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `video src=live` shows each ANALYSED HDMI-RX / UVC frame in colour with its own boxes, mask and text, plus a warning bar stating the picture delay while AI is on.

**Architecture:** The detector keeps, per published result, a colour pane-sized copy of the analysed frame; the pane takes copy + results under one `try_lock` (M1 `pair_into` rule). Pure leaf `live_pane.rs` decides path, geometry, freshness and the warning; glue `live_pane_svc.rs` (GUI event loop only) draws into the GUI pane (path B: RGA2, CPU fallback in QEMU) or into an Esmart overlay buffer with the AI layers painted in (path A, opt-in, board-pending).

**Tech Stack:** Rust `no_std` kernel, RK3588 RGA2 + VOP2 Esmart, NXUI, QEMU harness.

**Spec:** `docs/superpowers/specs/2026-12-10-live-video-pane-design.md`. Its top two sections (OWNER CORRECTION, Delay warning) override the body; "Builder-check resolutions" are binding except where they mention live/trailing mode or `sync=`.

## Global Constraints

- Owner rule "frame + boxes same": a picture is shown ONLY together with the results computed on that same frame (same `seq`). A frame the detector skipped is never shown. No trailing mode, no `sync=` attribute.
- While AI is on the pane shows a warning bar `AI ON - PICTURE DELAYED <lag> ms` (amber `0xFFFF_C400`; red `0xFFD0_2020` when lag > 100 ms). lag = now minus the frame's capture stamp (`Detections.t_ms` basis, conservative like M1 `age_ms`). Never hidden while a picture is shown.
- Pane tag: `AI <fps> fps` = MEASURED displayed rate.
- Over 500 ms (`STALE_MS`) without a new result: picture darkened + M1 banner (`AI PAUSED`, or `NO SIGNAL` when the source delivered no frame for 500 ms). Detect off: `AI OFF` over `NO PICTURE - no source open`.
- Glue uses `try_lock` only, never waits. HDMI DMA ownership/swap in `det_svc` is NOT changed.
- RGA2 priority: detector tile crop first; display/copy jobs only when `rga::busy()` is false, else that copy is skipped (counted) and the previous shown pair stays.
- Colour copy size = pane size, capped at 3840x2160; physical addresses must pass `memory::dma_pa_ok`.
- Path A only when `demo_stream_hd::overlay_enabled()` and `video_overlay_show` accepts the geometry and the pane is not covered (window, menu, dialog, screensaver, console); else path B for that frame. `shot screen` prints `note: live picture is on a hardware layer and not in this file` while path A is active.
- `detect status` adds `src_fps=<x.y>` (source-delivered frames/s) and `live=overlay|fb-rga|fb-cpu|none`.
- New NXUI error: `live-twice` (two `src=live` panes in one document). Synthesis prompts NOT changed (no KV seed re-bake); templates only.
- Codebase comment style (dated, explains why); every board number is "board-pending"; no clinical claims.

## Review Focus

1. Source unplugged mid-run: `NO SIGNAL` within 500 ms, picture darkened, never a bright frozen frame (Task 1 table, Task 4 QEMU).
2. Box/picture mismatch under RGA2 contention: a result whose colour copy was skipped must not be drawn over the previous picture (Task 3 test `skipped_copy_keeps_previous_pair`).
3. Source resolution change mid-run: no read past a buffer, copy re-sized or skipped (Task 3 test `geometry_change_skips`).
4. `fit=cover` with boxes: boxes clipped to the visible crop (Task 1 test `cover_maps_boxes`).
5. Pane resized/covered while path A shows: falls to path B, never a misplaced overlay (Task 5 test `cover_or_move_forces_fb`).

---

### Task 1: Pure leaf `live_pane.rs`

**Files:** Create `src/kernel/live_pane.rs` (register in `src/kernel/mod.rs`); Test `tests/medical_gui_tests.rs` (`live_pane_tests`, `#[path]` include like the other leaves).

**Interfaces — Produces:**
- `pub enum Path { Overlay, FbRga, FbCpu, None }`, `fn label(self) -> &'static str` = `"overlay"|"fb-rga"|"fb-cpu"|"none"`
- `pub struct PathInputs { pub overlay_enabled: bool, pub overlay_geometry_ok: bool, pub covered: bool, pub rga_present: bool, pub has_pair: bool }`; `pub fn choose(i: &PathInputs) -> Path`
- `pub struct Rect { pub x: i32, pub y: i32, pub w: u32, pub h: u32 }`; `pub fn fit(src_w: u32, src_h: u32, pane: Rect, cover: bool) -> (Rect, Rect)` (dst on screen, src crop; whole pixel)
- `pub fn map_box(b: Rect, crop: Rect, dst: Rect) -> Option<Rect>`
- `pub enum Banner { None, Paused, NoSignal, AiOff }`; `pub fn banner(now_ms: u64, last_result_ms: Option<u64>, last_src_frame_ms: Option<u64>, ai_on: bool) -> Banner`
- `pub fn warning(lag_ms: u64) -> (String /*text*/, u32 /*colour*/)`
- `pub struct RateMeter`: `fn tick(&mut self, now_ms: u64)`, `fn fps_x10(&self, now_ms: u64) -> u32` (1 s window)

- [ ] Step 1: failing tests `choose_table`, `contain_letterboxes` (3840x2160 into pane 800x600 -> dst w=800 h=450 y=75), `cover_maps_boxes`, `banner_table` (500 ms -> None, 501 -> Paused; src silent > 500 -> NoSignal; ai off -> AiOff), `warning_text` (45 -> `"AI ON - PICTURE DELAYED 45 ms"`, amber; 101 -> red), `rate_meter_60` (60 ticks in 1000 ms -> 600).
- [ ] Step 2: `cargo test --locked --target $(rustc -vV|sed -n 's/host: //p') --test medical_gui_tests live_pane` -> FAIL.
- [ ] Step 3: implement. Step 4: PASS. Step 5: commit `feat(live): pure live-pane leaf`.

### Task 2: NXUI `src=live`

**Files:** Modify `src/kernel/ui_markup.rs` (video `src` accepts `live`; document check `live-twice`), `src/kernel/ui_engine.rs` (`pub const LIVE_SRC: &str = "live";` next to `DETECT_SRC`), `tools/nxui_check.py`, `tests/fixtures/nxui/`, `tests/nxui_tests.rs`, `docs/gui/nxui.md` (section "Live picture": same-frame rule, warning bar, banners).

- [ ] Step 1: tests: `video src=live ai="det,seg"` parses; two `src=live` panes -> `live-twice`; fixtures pass both Rust and `python3 tools/nxui_check.py`.
- [ ] Step 2 FAIL; Step 3 implement; Step 4 PASS; Step 5 commit `feat(nxui): video src=live`.

### Task 3: Detector side - colour copy paired with results, source rate

**Files:** Modify `src/kernel/det_svc.rs`, `src/kernel/det_cli.rs`, `src/kernel/det_pipeline.rs` (pure pairing helper + tests in its existing host test module); `tools/qemu_harness/scenarios/detect.py`.

**Interfaces:**
- Consumes: `live_pane::RateMeter`.
- Produces: `pub fn live_pair_into(out: &mut Vec<u32>, pane_w: u32, pane_h: u32, held_seq: u64) -> Result<LivePair, &'static str>` (try_lock; Err `"busy"|"off"|"no result yet"|withdrawn`), `pub struct LivePair { pub det: Detections, pub frame: (u32, u32), pub pic: (u32, u32), pub t_ms: u64, pub new: bool }`. The colour copy is made when a result is PUBLISHED, from that result's own slot, sized to the last requested pane (`pane_w`/`pane_h` recorded by the call, capped 3840x2160), RGA2 if idle else CPU nearest. A result is published together with its copy or the copy is marked missing; `live_pair_into` never returns results with another frame's picture (returns the previous complete pair instead).
- `status_lines()` gains `src_fps=<x.y>` (counted at capture, before slot logic) and `live=<label>` (from `live_pane_svc::path_label()`, stub `none` until Task 4).

- [ ] Step 1: tests in det_pipeline: `skipped_copy_keeps_previous_pair`, `geometry_change_skips`, `pair_same_seq`.
- [ ] Step 2 FAIL; Step 3 implement (HdmiCap ownership untouched); Step 4 host PASS + `make test-detect` PASS with `src_fps=` checked; Step 5 commit `feat(detect): colour copy paired with results, source rate`.

### Task 4: Path B glue, drawing, warning bar, template

**Files:** Create `src/kernel/live_pane_svc.rs`; modify `src/kernel/ui_engine.rs` (draw `src=live` panes), the GUI-event-loop pump hook, `assets/gui_templates/vision_overlay.py` (`src=detect` -> `src=live`), `tools/qemu_harness/scenarios/detect.py`.

**Interfaces — Produces:** `pub fn pump()`, `pub fn path_label() -> &'static str`, `pub fn draw_pane(...) -> bool` called by ui_engine for `LIVE_SRC`.

- [ ] Step 1: QEMU checks first in `detect.py` (synthetic source): pane has >= 3 distinct non-grey colours that change between two dumps 200 ms apart; box colour pixels inside the picture rectangle; warning bar amber pixels present and console/status shows lag; `detect status` prints `live=fb-cpu`; `detect off` -> `NO PICTURE` pixels; source stall (fault verb `detect-src-stall`, fault-injection only, add if missing) -> `NO SIGNAL` within 500 ms.
- [ ] Step 2 `make test-detect` FAIL.
- [ ] Step 3 implement: copy pair into back buffer at `fit` rect, M1 AI drawing mapped with `map_box`, warning bar on top edge of the pane, tag `AI <fps> fps`, partial invalidate of the pane only; free buffers after 2 s without a live pane.
- [ ] Step 4 `make test-detect` and `GUI_TEMPLATES_ONLY=vision_overlay make test-gui-templates` PASS. Step 5 commit `feat(live): analysed frame + its results in the video pane`.

### Task 5: Path A overlay (opt-in, board-pending)

**Files:** modify `src/kernel/live_pane_svc.rs`, `src/kernel/ui_engine.rs` (report pane covered: `live_pane_svc::pane_covered(bool)`), `src/kernel/screen_capture.rs` (note).

**Interfaces — Consumes:** `demo_stream_hd`'s `hw` shim over `vop2_rk3588::video_overlay_{show,geometry_is,flip,flip_latched,hide}` (stubs off-RK3588), `demo_stream_hd::overlay_enabled()`.

- [ ] Step 1: host test `cover_or_move_forces_fb` in `live_pane_tests`.
- [ ] Step 2 FAIL; Step 3 implement: two XRGB overlay buffers < 4 GiB; per new pair: copy picture, CPU paints AI layers + warning bar into the buffer, flip only after `flip_latched()` reports the other buffer on screen, else skip; hide on cover/geometry change/off.
- [ ] Step 4 host PASS; `cargo build --target aarch64-unknown-none --features board-orangepi-5-plus` builds; `make test-detect` unchanged. Step 5 commit `feat(live): hardware overlay path (opt-in, board-pending)`.

### Task 6: Docs, risk, board gate

**Files:** `docs/compliance/risks.yaml` R-040 + `docs/compliance/RISK_FILE_14971.md` H-16 (new modes: frozen picture; delay unnoticed - control = warning bar; picture/box from different frames - control = same-seq pairing; scores left to owner) + regenerate `RISK_TREATMENT_PLAN.md`; `docs/evidence/board/2026-12-09-detect-m1-g1.md` new "Step 7 - Live pane" (paths A/B at hdmi 1080p60 and camera 4K30: src_fps on vs off +/- 1 %, displayed fps, warning bar lag vs Step 2.6 photo lag; all board-pending); `docs/python_api/` if touched; `AGENTS.md` one entry.

- [ ] Step 1: `python3 tools/compliance/ucf_export.py --check` and tree hygiene PASS. Step 2 commit `docs(live): risk, board gate, guide`.
