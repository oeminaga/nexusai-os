# Real-time Detection M1 (pipeline, no overlay) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A kernel detection pipeline that screens every frame of a 1080p or 4K source (coarse pass + rotating full-resolution tiles) without ever stalling the video, exposed as `detect ...` on the console and `cv2.detections()` in Python.

**Architecture:** Pure leaves decide everything (frame slots and drop policy, tile schedule, detector decode + NMS); one glue service `det_svc.rs` drives sources, the scaler (RGA2 on RK3588, `img_ops` on QEMU) and the NXGraph runner from the service pump with `try_lock` only. Results live in RAM and carry the frame sequence number they were computed on.

**Tech Stack:** Rust `no_std` kernel, NXGraph (`nxgraph.rs`, `nxgraph_npu.rs`), `img_ops.rs`, `rga_rk3588.rs`, UVC/HDMI-RX drivers, MicroPython `cv2.py`, `tools/qemu_harness`.

**Spec:** `docs/superpowers/specs/2026-12-09-realtime-4k-detection-design.md`

Follow-on plans (separate, written after M1 board numbers): **M0** HDMI-RX 4K capture on the 5 Plus (EDID 4K modes, HDMI 2.0 PHY, YUV420) and USB3 4K30 dongle; **M2** overlay plane + boxes (Cluster window for the picture, Esmart for boxes, core-1 draw worker).

## Global Constraints

- Video never waits for the detector: capture always advances; the detector drops frames (newest wins).
- Every result carries `seq` (frame number computed on) and `age_ms`; no result reuse across frames.
- Detections are RAM-only; never written to any log. Interaction log: one row per session (counts). Audit: new `AuditAction::Detect = 40`, rows for on/off with model sha256 only; classify in `audit_mirror`.
- Operator-only: agent origin refused for `detect on|off`.
- Buffers for RGA2/NPU below 4 GiB, taken once at `detect on`, freed at `off`.
- Pump paths: `try_lock` only, no FS I/O; model file read only in the console verb.
- Screen/console text says "detection aid"; never "diagnosis".
- Medical-grade timing: video rate unchanged (+-1 %) with all layers on; result older than 2 frame periods drawn dashed, older than 500 ms removed; detector stall shows "AI PAUSED"; no heap allocation per frame.
- Defaults: tile 640x640 with 64 px overlap, K = 5 tiles per frame (4K: 28 tiles -> sweep 6 frames = 200 ms at 30 fps), coarse input 640x360 (letterboxed to model input), score threshold 0.25, NMS IoU 0.45, max 100 boxes; smallest target ~16 px at native resolution; fine-structure lag <= 200 ms.

## Review Focus

- Source resolution changes mid-session (dongle replug 1080p -> 4K): tiles recomputed, no stale boxes, no out-of-bounds crop. Test in Task 2 and Task 5.
- Model input size not matching tile size (e.g. 416): letterbox mapping still lands boxes on the right native pixels. Test in Task 3.
- Detector slower than frame time: capture seq keeps rising, `dropped` counts, boxes report growing age. Test in Task 1.
- Model file missing / not NXGraph / wrong output shape: `detect on` refuses with a reason, nothing allocated. Test in Task 5.
- Boxes straddling tile seams: merged once, not duplicated. Test in Task 3.

---

### Task 1: Frame-slot state machine + stats (pure leaf)

**Files:**
- Create: `src/kernel/det_pipeline.rs`
- Test: `tests/det_tests.rs` (new `[[test]]` `det_tests` in `Cargo.toml`, `required-features = ["host-unit-tests"]`, mounts the leaf via `#[path]`)

**Interfaces:**
- Produces: `pub struct Slots<const N: usize>`; `fn on_capture(&mut self, seq: u64) -> Option<usize>` (slot to write, never None while N>=3); `fn take_for_detect(&mut self) -> Option<(usize, u64)>` (newest finished, skips older); `fn detect_done(&mut self, slot: usize)`; `pub struct Stats { captured: u64, detected: u64, dropped: u64, last_ms: [u32; 4] /* scale, infer, decode, total */ }`; `pub struct Detections { seq: u64, t_ms: u64, n: usize, boxes: [Box; 100] }`, `pub struct Box { x: u16, y: u16, w: u16, h: u16, class: u16, score_x1000: u16 }`.

- [ ] **Step 1: Write failing tests** `capture_never_blocks_when_detector_stalls` (300 `on_capture` with no `detect_done` -> always Some, `dropped` == 300 - 1), `detect_takes_newest` (captures 1..5, take -> seq 5), `slot_in_detect_not_overwritten`.
- [ ] **Step 2: Run** `cargo test --target $(rustc -vV | sed -n 's/host: //p') --test det_tests` — Expected: FAIL (module missing).
- [ ] **Step 3: Implement** `Slots`, `Stats`, `Detections` (triple buffer: write / ready / in-detect).
- [ ] **Step 4: Run tests** — Expected: PASS.
- [ ] **Step 5: Commit** `feat(det): frame-slot state machine for the detection pipeline`.

### Task 2: Tile scheduler (pure leaf)

**Files:**
- Create: `src/kernel/det_tiles.rs`
- Test: `tests/det_tests.rs`

**Interfaces:**
- Produces: `pub struct TileGrid` from `fn grid(frame_w: u32, frame_h: u32, tile: u32, overlap: u32) -> TileGrid`; `fn tiles(&self) -> &[Rect]`; `pub struct Scheduler` with `fn next(&mut self, k: usize, hot: &[bool]) -> heapless-style fixed [u16; 16] + len` (hot tiles first, then round-robin); `fn sweep_frames(&self, k: usize) -> u32`. `Rect { x, y, w, h: u32 }`.

- [ ] **Step 1: Failing tests:** `grid_1080p_640_64` -> 4x2 = 8 tiles covering every pixel; `grid_4k_640_64` -> 7x4 = 28 tiles, all within frame; `round_robin_covers_all_in_sweep` (4K, k=5 -> every tile within 6 frames); `hot_tile_every_frame`; `regrid_on_resolution_change` (1080p -> 4K, indices valid).
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement** grid (last row/column snapped to frame edge) and scheduler.
- [ ] **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** `feat(det): full-resolution tile scheduler`.

### Task 3: Detector decode + NMS + coordinate mapping (pure leaf)

**Files:**
- Create: `src/kernel/det_decode.rs`
- Test: `tests/det_tests.rs`; fixtures `tests/fixtures/det/` (+ `make_fixtures.py`: one small public anchor-free detector exported to ONNX, raw output + onnxruntime boxes for 2 images; weights NOT committed, only outputs)

**Interfaces:**
- Consumes: `Box`, `Detections` (Task 1), `Rect` (Task 2).
- Produces: `pub struct Letterbox { scale_x1000: u32, pad_x: u32, pad_y: u32 }` from `fn letterbox(src: Rect, in_w: u32, in_h: u32) -> Letterbox`; `fn decode_yolo(out: &[f32], classes: usize, anchors: usize, lb: &Letterbox, origin: Rect, score_min: f32, sink: &mut Detections)`; `fn nms(d: &mut Detections, iou: f32)` (class-wise).

- [ ] **Step 1: Failing tests:** `decode_matches_onnxruntime` (fixture boxes within 1 px after mapping), `letterbox_416_maps_back` (box at model (208,208) -> native centre of tile), `seam_box_merged_once` (same object from two overlapping tiles -> 1 box), `cap_at_100`.
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — PASS.
- [ ] **Step 5: Commit** `feat(det): detector decode, NMS and tile-to-frame mapping`.

### Task 4: Nearest-neighbour resize in NXGraph + converter

**Files:**
- Modify: `src/kernel/nxgraph.rs` (new `OP_RESIZE_NEAREST`, next free opcode after `OP_TRANSPOSE` family; shape + CPU exec)
- Modify: `tools/onnx_to_nxgraph.py` (ONNX `Resize` mode=nearest -> new op)
- Modify: `docs/npu/nxgraph.md`
- Test: `tests/python/test_onnx_to_nxgraph_resize.py`, kernel host test in `tests/kernel_unit_tests.rs` (`nxgraph_resize_nearest_2x`)

**Interfaces:**
- Produces: opcode constant `OP_RESIZE_NEAREST`; the sample detector from Task 3 converts end to end.

- [ ] **Step 1: Failing tests** (2x2 -> 4x4 exact; converter emits the op; executor output equals onnxruntime on the Task 3 detector within 1e-4).
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** host tests + `python3 -m pytest tests/python/test_onnx_to_nxgraph_resize.py` — PASS.
- [ ] **Step 5: Commit** `feat(nxgraph): nearest-neighbour resize for detector upsampling`.

### Task 5: `det_svc` glue + sources + console verb + audit

**Files:**
- Create: `src/kernel/det_svc.rs`, `src/kernel/det_cli.rs`
- Modify: `src/kernel/mod.rs`, `src/kernel/svc.rs` (pump hook), `src/kernel/cli.rs` (dispatch `detect`, help table, agent-origin refusal), `src/kernel/audit.rs` (`Detect = 40`), `src/kernel/interaction_log.rs` (`audit_mirror` classification), `src/kernel/interaction_svc.rs` (session row)
- Test: `tools/qemu_harness/scenarios/detect.py`, `Makefile` target `test-detect`

**Interfaces:**
- Consumes: Tasks 1-4; `img_ops::resize_rows`/`crop_rows` (QEMU scaler), `rga_rk3588::blit_submit`/`busy` (RK3588 scaler), `nxgraph::Graph::run`, `nxgraph_npu` backend, `camera` frame source (UVC MJPEG via hw JPEG, HDMI-RX), demo-stream picture as synthetic source.
- Produces: `pub fn latest() -> Option<Detections>` (copy, `try_lock`); `pub fn stats() -> Stats`; `pub enum Source { Camera, Hdmi, Synthetic { w: u32, h: u32 } }`. Console: `detect on model=<path> [source=camera|hdmi|synth4k|synth1080] [tiles=K] [score=0.25] | off | status | bench [frames]`.
- Pump: each tick — new frame? `on_capture`; scaler idle? start coarse or next tile crop+scale into model input; NPU result ready? decode into the frame's `Detections`; when all jobs of a frame are done, NMS + publish. Never waits on hardware.

- [ ] **Step 1: Write QEMU scenario** `detect.py`: refusal without model (missing file, non-NXGraph); `detect on model=/opt/nxmodels/det_tiny.nxg source=synth1080` -> `detect status` shows captured rising, detected > 0, boxes with seq/age; `source=synth4k` -> 28 tiles, sweep 6 frames; `fault as-agent detect on ...` refused; `detect off` frees (status idle); audit rows present, no box coordinates in `/var/log/*`.
- [ ] **Step 2: Run** `make test-detect` — FAIL.
- [ ] **Step 3: Implement** service, CLI, audit, Makefile target (bakes `assets/nxgraph/det_tiny.nxg`, a tiny synthetic detector generated by `tests/fixtures/det/make_fixtures.py`, never real weights).
- [ ] **Step 4: Run** `make test-detect` and `cargo test --target <host> --test det_tests` — PASS.
- [ ] **Step 5: Commit** `feat(det): detection service, detect console verb and audit rows`.

### Task 6: Python read + docs

**Files:**
- Modify: native `_img` or new `_det` FFI in `src/kernel/img_ffi.rs`; `micropython_port/cv2.py` (`detections()` -> list of `(x, y, w, h, cls, score)` plus `seq`, `age_ms`); `docs/python_api/cv2.md`; `AGENTS.md` (one entry); `HANDBOOK.md` only if within its budget.
- Test: extend `detect.py` scenario.

**Interfaces:**
- Consumes: `det_svc::latest()`.
- Produces: `cv2.detections() -> dict {'seq', 'age_ms', 'boxes': [...]}` or `None` when off.

- [ ] **Step 1: Extend scenario**: Python reads detections, seq increases between two reads, `None` after `detect off`; existing `test-img-ops` still passes.
- [ ] **Step 2: Run** — FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `make test-detect test-img-ops` — PASS.
- [ ] **Step 5: Commit** `feat(det): cv2.detections() and docs`.

### Task 7: Board bench gate (5 Plus + dongle)

**Files:**
- Create: `docs/evidence/board/2026-12-09-detect-m1-g1.md` (steps + blank result table)

- [ ] **Step 1:** Write the gate: `make flash BOARD=orangepi-5-plus`; dongle -> `camera modes`; `detect on ... source=camera` at 1080p and (if offered) 4K30; `detect bench 300` records scale/infer/decode/total ms, detect fps, display fps, dropped; confirm display fps unchanged with detect on vs off.
- [ ] **Step 2: Commit** `docs: detection M1 board gate`. Results feed the M0/M2 plans.

### Task 8: Segmentation layer (`seg`)

**Files:** Create `src/kernel/det_seg.rs` (pure: class-map decode from the model's mask output, per-class outline polygons at model resolution, mapped to frame coords); extend `det_svc.rs`, `det_tests.rs`, fixtures from a small public segmentation model (outputs only).
**Interfaces:** Produces `pub struct MaskSet { seq: u64, w: u16, h: u16, classes: [u8; 160*90] }` + `fn outlines(&MaskSet, class: u8, out: &mut [Point; 512]) -> usize`.
- [ ] Failing tests: `mask_matches_onnxruntime` (class map equal >= 99 %), `outline_closed_and_in_frame`, `no_alloc_decode` (fixed buffers only).
- [ ] Implement, run `det_tests` PASS, extend `make test-detect` (`detect on ... tasks=det,seg`), commit `feat(det): segmentation layer`.

### Task 9: Descriptive text layer (`txt`)

**Files:** Create `src/kernel/det_caption.rs` (glue to the NXGraph/LLM runner for a small captioning model, own rate `every_ms`, default 100, cannot preempt det/seg); extend `det_svc.rs`.
**Interfaces:** Produces `pub struct Caption { seq: u64, t_ms: u64, text: [u8; 240], len: u8 }`; `det_svc::latest_caption()`.
- [ ] QEMU scenario: caption present with seq/age, det rate unchanged with txt on vs off (within the scenario's measurement), text never in any log.
- [ ] Implement, run, commit `feat(det): descriptive text layer`.

### Task 10: NXUI `video` layer attributes + host mirror

**Files:** Modify `src/kernel/ui_markup.rs`, `src/kernel/ui_engine.rs` (draw boxes, masks, caption panel, dashed/removed by age, "AI PAUSED"), `tools/nxui_check.py`, `tests/fixtures/nxui/` (new valid/invalid cases), `tests/nxui_tests.rs`, `docs/gui/nxui.md`.
**Interfaces:** Attributes `ai`, `mask`, `text`, `classes`, `label` on `video`; error codes `ai-task`, `ai-mask`, `ai-text`, `ai-class`, `ai-label`.
- [ ] Failing fixture tests (kernel + Python mirror agree on every fixture), implement, PASS, `make test-nxui`, commit `feat(nxui): AI layer attributes on video`.

### Task 11: Device template + settings screen

**Files:** Create `assets/gui_templates/vision_overlay.py` (+ settings screen), entry in `defaults.json`, routing in `gui_templates.rs` `match_request` keywords (camera/video + detect/segment/describe).
- [ ] `GUI_TEMPLATES_ONLY=vision_overlay make test-gui-templates` renders; commit `feat(gui): vision overlay template`.

### Task 12: VS Code "Vision overlay" app + agent instructions

**Files:** Modify `tools/vscode-nexusai/src/app.js` (template choice, layer switches), `src/app_check.py` (runs `nxui_check.py`); create `.agents/skills/nexusai-vision-gui/SKILL.md`; the New App generator writes `AGENTS.md`, `CLAUDE.md`, `.github/copilot-instructions.md` (same text, pointing to the skill rules and `check-app`).
- [ ] `make test-app-new` extended: a Vision overlay app is generated, passes `check-app`, pushes and opens on QEMU; an invalid `ai=` value is rejected before push. Commit `feat(vscode): vision overlay apps and agent instructions`.

### Task 13: Risk + timing evidence

**Files:** risk register entry (missed / false / stale detection, mitigations = age display, 500 ms removal, AI PAUSED, operator decides) via the UCF source (`docs/compliance/`), `ucf_export.py --emit`; board gate doc gains the timing table (video fps off vs on, per-layer ms, max result age).
- [ ] `python3 tools/compliance/ucf_export.py --check` PASS; commit `docs(compliance): detection overlay risk entries and timing gate`.
