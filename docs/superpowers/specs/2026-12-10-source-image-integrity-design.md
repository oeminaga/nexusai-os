# Source-image integrity: overlays only, never changed pixels

Date: 2026-12-10. Status: slices 1, 2 and 5 implemented, slice 4 partly
(C-STORE never overwrites); slice 3 and the GSPS/SR writer not built.
Board: untested.  UCF control `DP-003`.

## Rule

The pixels of a **source image** - live camera / endoscope video (USB UVC,
HDMI-RX) and DICOM images - are never changed on the device.  Everything the
device adds (AI boxes and labels, segmentation, the DEMO / SIMULATED / rate
tags, annotations, palettes) lives in a **separate layer** over the source.
A copy that carries overlays says so inside the file.  A processed image is a
new, derived image; the original stays as it was.

Motivation: regulatory (FDA data integrity, IEC 62304 traceability of what
the clinician saw vs. what the device recorded).  The compliance control is
added to the UCF in slice 5.

## Audit (2026-12-10)

| Path | Finding |
|---|---|
| Real detector boxes (`ui_engine::draw_det`) | GUI layer only. Compliant. |
| DEMO / rate tags (`ui_engine` footer, pane title) | GUI layer only. Compliant. |
| Camera capture buffers (UVC, HDMI-RX, `det_svc`) | No overlay code writes them (grep-level; full trace in slice 2). |
| `cv2` ops (`img_ffi.rs`) | Write a separate output buffer. Compliant. |
| DICOM C-STORE (`dicom_scp::store_dataset`) | Received bytes stored verbatim. Compliant. |
| Screen captures (`shot screen`, `rec screen`, `gui.screenshot`) | Save the composited screen with overlays burned in, unlabelled. **Fixed in slice 1 (labelled).** |
| `medimg` filters (`grayscale`, `blur`, `sobel_edges`) | Overwrote the source handle in place (`registry_replace`). **Fixed in slice 1.** |
| Demo stream (`endo_demo::burn_boxes`, palette LUT) | Boxes and palette burned into the frame, because the VOP2 video window sits above the GUI plane. Synthetic picture, not patient data. **Slice 3.** |
| Source recording of camera frames | Does not exist. **Slice 2.** |
| DICOM annotation objects (GSPS / SR) | No writer exists. **Slice 4.** |

## Slices

1. **Labels and derived images (done).**
   * `png_enc::PngWriter::text` writes a `tEXt` chunk before the image data;
     every screen PNG carries `Description` = `screen_rec_fmt::COMPOSITE_TEXT`.
   * NXSR header: the reserved u16 is now `flags`; `rec screen` sets
     `FLAG_COMPOSITE`.  Files written before read as flags 0.
     `tools/nxsr_to_mp4.py` prints the flag.
   * `medimg`: filters insert a NEW registry entry with `derived = true` and
     return its handle; `registry_replace` is removed; `_medimg.free` /
     `MedicalImage.close()` release slots (same permission gate as the
     filters).  The `medimage.py` wrapper returns derived `MedicalImage`s.
   * Tests: `tests/capture_tests.rs` (tEXt order + CRC, flag round trip, old
     files), `make test-source-integrity` (QEMU: screenshot label, unchanged
     `_medimg` gate).  The derived-image path needs a signed-in sandbox
     session, which no QEMU fixture provides yet.
2. **Source recording (done).** `rec source start [fps] [<time>]|stop|status`:
   NXSR with `FLAG_SOURCE`, frames = lossless PNG of the camera frame the
   camera's user captured (never `read_frame` itself), tEXt
   `SourceSHA256` / `SourceSeq` / `SourceBackend`; detector boxes in
   `<path>.overlay` (`t_ms det_seq n x,y,w,h,class,score ...`).  A frame is
   taken only while `camera::main_frame_intact()` (a numbered-camera read
   decodes over the shared buffer).  `nxsr_to_mp4.py --verify` re-hashes.
   Each frame also carries `SourceChain` (sha256 of previous link, seq,
   t_ms, frame sha256) and `<path>.chain` holds the frame count and last
   link at stop, so dropped, reordered or cut-off frames show.  Signed
   (2026-12-10, owner chose a key role of its own): `<path>.sig` is a
   hybrid Ed25519 + ML-DSA-65 signature over `NXSR-SOURCE-SIG-1\n` +
   the `.chain` bytes by the recording key (seeds derived from the device
   root key under `recording-sign-*-v1` labels; no other key signs this
   domain).  The key id (sha256 of both public keys, first 16 bytes) is
   printed by `rec source key`, announced on the console and audited once
   per boot (`capture/recording-key`, data_hash = CRC32 of the id).  Under
   an ephemeral root the key changes every boot, so a reader must pin the
   id from the device's log (`nxsr_to_mp4.py --verify --key-id <id>`);
   the key inside the file proves nothing alone.  The audit row binds only
   32 bits of the id - the console log line carries the whole id.  Not
   hardware-rooted (same software key hierarchy as attestation).
   Capture buffers: the public camera API only hands out `&[u8]`; the
   mutable accessor is private to `camera.rs`.  Overlay track untested on
   QEMU (no detector in the run).
   Original design note: `rec source` saves the untouched camera frames
   (per-frame sha256, capture seq) next to an overlay track keyed by the same
   seq (`det_pipeline::Detections::seq` already ties results to frames).
   Capture buffers become read-only outside the capture driver.
3. **Demo boxes off the source picture (done, board gate G3 pending).**
   `endo_demo::burn_boxes` is replaced by `draw_boxes`, which draws into the
   picture rectangle of the scaled DISPLAY buffer after RGA2 finished
   (`demo_stream_hd::draw_boxes_display`, written spans flushed); the source
   picture `small` is never drawn on.  The demo palette stays: it is part of
   rendering the synthetic picture, not an overlay on a camera.  Gate
   `docs/evidence/board/2026-12-10-demo-video-boxes-g3.md`.  A true
   separate hardware plane (below) is still the target for real video.
   Original design: Video on the bottom VOP2 plane, GUI on an
   ARGB plane above it with per-pixel alpha (transparent over the video);
   `burn_boxes` and the demo palette move into the GUI layer.  Fallback with
   no alpha plane: the video is drawn into the GUI buffer as a copy.  Board
   gate needed (plane order and alpha are board-only).
4. **DICOM (partly done).** C-STORE never overwrites a stored SOP
   instance: same bytes = success, different bytes = failure 0111H
   (`dicom::store_decision`, host test `dicom_store_decision_tests`).
   Not built:  Grayscale Softcopy Presentation State
   for marks, Structured Report for measurements, referencing the untouched
   image by SOP Instance UID.  A processed image becomes a new instance:
   new SOP Instance UID, Image Type `DERIVED\SECONDARY`, Source Image
   Sequence pointing at the original.  Originals are never overwritten.
5. **Docs (done).** UCF `DP-003`; HANDBOOK has no spare chunk budget, so
   no handbook note.
