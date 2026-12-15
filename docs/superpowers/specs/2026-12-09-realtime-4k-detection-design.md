# Real-time 4K AI detection - design

Status: approved by owner to build, 2026-12-09 (4K and 1080p).  Nothing here is board-measured.

## Intent

Run an object detector on a live 4K video feed at the full 30-60 fps of the
video, in the kernel, with no change to device Python.  The video on screen
must never slow down because of the detector; detection boxes are drawn over
the live picture.  Python scripts keep working unchanged and may optionally
read the latest detections.

## Goals

- 4K (3840x2160) input shown at its own rate, 30 or 60 fps, zero CPU copies
  of the full frame.
- Detector runs on a downscaled copy on the NPU; target one result per frame
  (33 ms at 30 fps, 17 ms at 60 fps), one frame of latency.
- Boxes + labels drawn on a separate display plane (hardware composition).
- Measured rates shown, never claimed: display fps, detect fps, per-stage ms.
- Operator switch, audited; Python can read the latest detection list.

## Non-goals

- Recording / hardware video encode (separate work).
- Training or choosing the clinical model; we ship a pipeline + a generic
  sample detector.
- Multi-stream (two 4K inputs).

## Anti-goals (a failure even if it "works")

- Video rate drops when the detector is slow.  The detector skips frames;
  the picture never waits.
- A box drawn on the wrong frame without saying so: every result carries the
  frame sequence number it was computed on, and the overlay shows the age.
- Silent result caching or "looks unchanged, reuse the answer".
- Any claim of diagnostic performance.  Screen text: detection aid, the
  operator decides.  Detections are not alarms in the IEC 60601 sense.
- Breaking existing `camera`/`cv2` behaviour.

## Owner answers (2026-12-09)

- Sources: BOTH 4K (5 Plus on-chip HDMI-RX) and 1080p (USB HDMI dongle,
  MS2109 via UVC, MJPEG -> RK3588 hardware JPEG decoder).  One pipeline,
  two front-ends.
- Board on hand: Orange Pi 5 Plus + the USB HDMI dongle.
- 4K capture is IN scope: today's HDMI-RX driver caps at 1080p60
  (`build_edid` preferred timing); 4K30/60 (HDMI 2.0 rates, YUV420 at
  594 MHz, PHY/clock) is milestone M0 and the largest board risk.
- Fine structure must not be lost by downscaling (see Tile scan).
- The USB dongle may offer 4K30 (USB3 MJPEG chip): the UVC front-end takes
  whatever mode the dongle offers, 1080p or 4K; 4K over USB needs the USB3
  link (not training on the 5B as of 2026-12-07) - board-verify item.
- Defaults chosen by the designer (owner delegated): smallest structure
  ~16 px at native resolution, fine-structure lag <= 200 ms, no minimum
  detect rate in M1 (measure only).

## Constraints

- Hardware: RK3588 with on-chip HDMI-RX (Orange Pi 5 Plus / 5 Ultra / AI
  Station).  The 5B has no HDMI input; the pipeline must still build and be
  testable on QEMU with a synthetic 4K source (the demo-stream picture).
- RGA2 and the RKNPU DMA need buffers below 4 GiB (low heap); 4K NV12 is
  ~12.4 MB per buffer, so a ring of 3 = ~37 MB of low heap, taken once.
- SP1 rule: secondaries may run only the `llm_workers` mailbox or a
  lock-free, zero-heap worker (precedent: `demo_stream_worker_loop`).
- No FS I/O off the main loop; `try_lock` only in pump paths.
- PHI: frames and detections are never written to logs; the interaction
  log gets counts only.

## Approaches considered

- **A. Kernel pipeline beside the video + overlay plane (CHOSEN by owner).**
  Capture -> scanout directly; RGA2 downscale -> NPU detector -> boxes on a
  second VOP2 plane.  Full rate video, boxes as fast as the model allows.
- B. Same pipeline without the overlay (log/alert/Python only).  Half the
  work; becomes milestone 1 of A.
- C. Faster Python loop (hardware scale inside `cap.read()`).  Smallest, but
  4K at 60 fps through Python is not realistic.

## Design

Pipeline per frame `n`:

```
HDMI-RX DMA -> ring[n] (NV12/NV16 4K, < 4 GiB)
   |-- scanout: VOP2 video plane points at ring[n]          (no copy)
   |-- RGA2: ring[n] -> small[n] RGB 640x360 (letterboxed to model input)
         -> NPU detector (NXGraph INT8) -> raw tensors
         -> CPU decode + NMS (pure leaf) -> Detections{seq=n, boxes}
         -> overlay: draw boxes into an ARGB buffer, flip on the top plane
```

Parts:

1. `det_pipeline.rs` - pure leaf: the frame-slot state machine (which ring
   slot is being shown / scaled / detected, drop-newest-wins policy, never
   block capture), stage timing, `Detections` record with frame seq + age.
   Host-tested.
2. `det_decode.rs` - pure leaf: YOLO-style output decode (anchor-free head),
   score threshold, class-wise NMS, letterbox un-mapping to 4K coordinates.
   Host-tested against onnxruntime goldens.
3. `det_overlay.rs` - pure leaf: box/label rasteriser into an ARGB tile
   (reuses `font_text` for labels), dirty-rect only.
4. Glue `det_svc.rs` - owns buffers, drives HDMI-RX `start_continuous`, RGA2
   `blit_submit`/`busy`, NPU run, overlay flip; pump-driven from the main
   loop / GUI loop, `try_lock` only.  Scheduling: capture IRQ advances the
   slot; RGA2 + NPU are asynchronous hardware jobs polled from the pump, so
   no core blocks.
5. VOP2: video plane for the 4K picture plus a second plane (Esmart/Smart
   window with alpha) for the overlay.  Builds on the demo-stream overlay
   work (`video_overlay_*`, VP2); G1 of that work must pass first.
6. Model: NXGraph INT8 on the NPU via `nxgraph_npu`.  Needed ops (Conv2D,
   SiLU/Sigmoid, Concat, MaxPool, Resize, Add/Mul) exist in the executor;
   the NPU backend currently covers MatMul/Conv - other ops run on CPU and
   their cost must be measured.  Sample model: a small public detector at
   320-416 px input, converted with `tools/onnx_to_nxgraph.py`; weights
   never committed.
7. Surfaces: console `detect on model=<path> [input=416] [every=1] | off |
   status | bench`, audited (`DETECT` audit rows: on/off/model hash only).
   Python: `cv2.detections()` returns the latest list with `seq` and
   `age_ms` (new, optional; existing code untouched).
8. QEMU: a synthetic 4K source (demo-stream picture) replaces HDMI-RX and the
   CPU replaces RGA2/NPU, so the pipeline, decode, overlay and drop policy
   are tested end to end; `make test-detect`.

Tile scan (owner concern: 640x360 loses fine structure):
- Every frame: one coarse whole-frame pass (large/moving objects) plus K
  full-resolution tiles cut by RGA2 (640x640, overlapped; 4K = ~24 tiles,
  1080p = ~6).  Tiles rotate so the whole frame is checked at native
  resolution every N frames; tiles with a recent detection or with change
  (`absdiff` on the coarse copy) are checked every frame.  Tile results are
  mapped to frame coordinates and merged by NMS.  Each box carries the frame
  seq it was found on.  K, sweep length and tile scale are runtime settings
  (`detect tiles=...`), defaults set from board measurements.

Builder calls (made by the designer, owner may correct):
- 4K picture on a YUV-capable Cluster window; boxes on a separate Esmart
  plane above it; which VP drives HDMI-TX on the 5 Plus is confirmed in M2.
  Demo-stream gate G1 (5B, VP2) does not prove the 5 Plus path.
- Decode + NMS + overlay drawing run on a core-1 lock-free, zero-heap worker
  (SP1-legal pattern of `demo_stream_worker_loop`), reviewed separately.
- PHI: detections in RAM only; interaction log one row per session (counts);
  new `AuditAction` for detect on/off + model hash, classified in
  `audit_mirror`.  Sample-model labels may be shown.
- Converter gains nearest-neighbour resize (YOLO upsampling).

Milestones:
- M0: HDMI-RX 4K capture on the 5 Plus (EDID with 4K modes, HDMI 2.0 PHY,
  YUV420).  1080p dongle path proceeds in parallel and needs no M0.
- M1 (= approach B): pipeline + decode + `detect status` + Python read, no
  overlay.  QEMU-green, then board: measure scale/NPU/decode ms at 4K30.
- M2: overlay plane + boxes.  Board gate: 4K60 video rate unchanged with
  detector on, boxes at measured rate.
- M3: speed work driven by M1 numbers (NPU multi-core split, ops moved to
  NPU, `every=2` at 60 fps).

## Left to the builder

- Ring depth (3 proposed), exact downscale size per model input.
- NV12 vs NV16 from HDMI-RX (pick what RGA2 takes natively).
- Which public sample detector, subject to licence (no GPL-incompatible
  weights in the image; sample model is a download, never bundled).

## Risks / unknowns

- Board-unmeasured: HDMI-RX 4K60 capture, RGA2 4K->640 time, NPU detector
  time, second-plane composition at 4K60 on VP2.
- CPU-fallback ops may dominate the model time; M1 measures this before M2.
- AI Station bundle has no `hdmi-rx` feature; out of scope until it does.

## Addendum 2026-12-09: layers, GUI generation, medical-grade speed (owner-approved)

Layers (one pipeline, three tasks, each optional per screen):
- `det` object detection - boxes, class, score, age (M1 core).
- `seg` segmentation - per-class mask from a segmentation head, drawn as
  filled outline, opacity setting; masks decoded to a low-res class map
  (model output size) and scaled by the overlay, never at 4K on the CPU.
- `txt` descriptive text - a captioning model, run at its own slower rate
  (default every 100 ms or slower), always labelled "Generated text" with
  its frame number and age; never blocks det/seg.
Design mockup: https://claude.ai/artifact/H5tFQYiZD1Xr2UyadCDPgQ (live view +
settings screen).

One definition, three authoring paths:
- NXUI `video` widget gains `ai=det,seg,txt`, `mask=<0..0.8>`,
  `text=top-left|top-right|bottom-center`, `classes=<name>:<#rgb>[:<min>],...`,
  `label=class,score,age[,tile]`.  Parsed in `ui_markup.rs`, mirrored in
  `tools/nxui_check.py` with shared fixtures; stable error codes.  Not in
  the synthesis prompts (no KV seed re-bake).
- Device: template `vision_overlay` + settings screen in
  `assets/gui_templates/`, routed by the template matcher.
- VS Code: "New App" -> "Vision overlay" with layer switches, attribute
  completion, `check-app` validation.
- Claude Code / Codex / GitHub Copilot: host skill
  `.agents/skills/nexusai-vision-gui/` and generated `AGENTS.md`,
  `CLAUDE.md`, `.github/copilot-instructions.md` in new app projects; every
  generated file passes `nxui_check.py` before `nxdev` pushes it.

Medical-device-grade speed requirements (verification targets):
- Video display rate with all layers on = rate with layers off (+-1 %),
  measured on the board; the overlay never delays a scanout flip.
- Box/mask latency shown per result; anything older than 2 frame periods
  is drawn dashed, older than 500 ms is removed (never a stale box shown as
  current).  Detector stall -> overlay shows "AI PAUSED", video continues.
- No heap allocation in the per-frame path (all buffers taken at `detect
  on`); bounded work per pump tick; watchdog-safe.
- Every rate on screen is measured, never configured; `detect bench`
  produces the evidence table for the board gate.
- Software safety class: detection aid feeding a human decision; the
  classification and risk entries (ISO 14971 hazard: missed/false/stale
  detection) are added to the risk register before release.
