# Live HDMI / camera picture in an NXUI video pane - design

Date: 2026-12-10. Status: draft for owner approval. Follows
`2026-12-09-realtime-4k-detection-design.md` (M1, merged `d03a4cd8`).

## OWNER CORRECTION (2026-12-10, supersedes the live/trailing default below)

"frame + boxes same": the pane shows ONLY analysed frames, each with its
own boxes, mask and text - never a picture with results from another frame.
So the old `sync=exact` behaviour is the ONLY behaviour of `src=live`; there
is no trailing-boxes mode and no `sync=` attribute. Consequences:
- Displayed rate = detection rate; lag = capture-to-result time. Both are
  shown on the pane tag (`AI <fps> fps  <lag> ms`). Real-time therefore
  depends on detection keeping up with the source (the next project: detection
  off core 0 / NPU), not on this one.
- Path A (overlay) still applies: picture + its results are painted into one
  overlay buffer per result, so they flip together.
- A frame the detector skipped is never shown. Over 500 ms without a new
  result: `AI PAUSED` / `NO SIGNAL` as in M1, picture darkened.
Delay warning (owner, 2026-12-10: "when AI activated it is fine to warn"):
while AI is on, the pane always shows a warning bar `AI ON - PICTURE
DELAYED <lag> ms` (amber; red when lag > 100 ms). The delay is accepted
because it is announced, never hidden. With AI off the pane shows no AI
picture at all (M1 `AI OFF`).
Where the text below says "live mode", "trailing" or `sync=`, this section wins.
Implementation note (Task 4 fix round 1, 2026-12-10): under `NO SIGNAL` /
`AI PAUSED` the picture is REMOVED at 500 ms rather than darkened (stricter,
owner-safe: no old picture stays on screen); the warning bar shows while a
picture is shown. `fit=cover` is ignored on live panes (always letterbox, so
AI layers stay on their pixels).

## Intent

M1 draws detection boxes, segmentation masks and caption text over a
`video` pane, but the only picture a pane can show is `src=detect`: a
320x180 grey copy of the analysed frame. A clinician cannot work from that.
This change puts the **live** HDMI-RX or UVC camera picture, in colour and
at the source rate, into the pane under the AI layers.

Owner decisions (2026-12-10):

- The default is **live, real-time**: the picture is as current as the
  hardware allows; boxes come from an older analysed frame and follow the M1
  ageing rules (dashed after 2 video frame periods, removed after 500 ms,
  seg mask drawn aged). Use: live work at the patient.
- **Both** views exist, chosen per screen: `sync=exact` shows the analysed
  frame itself in colour, so boxes always sit on their frame, at the cost of
  lagging by the detection time. Use: review.

## Goals

1. `video src=live` shows the source the detector is reading (camera or
   hdmi) at its delivered rate, 1080p and 4K, 30 and 60 fps, in colour.
2. AI layers (det/seg/txt) draw on top exactly as in M1.
3. `video src=live sync=exact` shows the analysed frame in colour with its
   own results (M1 one-lock pairing extended from the grey copy to colour).
4. Displaying the picture never lowers the detection rate or the source's
   delivered rate (Step 2.5 rule: within +/- 1 %).
5. A delivered-frame counter (camera and HDMI) printed by `detect status`
   (`src_fps=`), which the board test (G1 steps 2.5 / 6) needs anyway.

## Non-goals

- Detection off core 0, NPU async, HDMI frame-done IRQ: separate projects.
- Recording/exporting the live picture.
- Several live panes at once (one live pane per screen; a second is an
  NXUI validation error `live-twice`).
- A live picture with detection off (see resolution 9); no new capture verbs.

## Anti-goals (failure even if it "works")

- A frozen picture that looks live. A pane whose newest source frame is
  older than 500 ms shows `NO SIGNAL` over the last frame, darkened; never a
  still frame without the banner.
- A test pattern shown as the live picture (the HDMI `read_frame` failure
  path renders one; never route it to the pane).
- Boxes drawn over a different picture than the operator thinks: in live
  mode every result older than 2 frame periods is dashed (M1 rule); in
  `sync=exact` the picture and results always share one `seq`.
- The display path stealing frames from the detector or blocking the pump.

## Constraints

- Bare-metal, cooperative; the pump uses `try_lock` only, never waits.
- RGA2 and the VOP2 overlay need physical addresses below 4 GiB
  (`dma_pa_ok`).
- HDMI-RX already ping-pongs two DMA buffers (RGB888, `set_pixel_format(Rgb888)` in `HdmiCap::open`) owned by `det_svc`;
  UVC frames are CPU-decoded to RGB24 by the camera driver.
- QEMU has no VOP2 / RGA2 / HDMI-RX: tests there use the synthetic source
  and the fallback path.
- The Esmart overlay window (`vop2_rk3588::video_overlay_*`, from the demo
  stream) is still board-pending (gate `2026-11-21-demo-video-g1`).

## Approaches considered

- **A. Hardware overlay plane (chosen for live).** Source buffer -> RGA2
  scale + colour convert -> overlay buffer -> VOP2 Esmart window under the
  GUI; the GUI keeps a transparent hole over the pane and draws the AI
  layers on top. Near-zero CPU; 4K60-capable. Screenshots of the GUI do not
  contain the picture.
- **B. Scale into the GUI framebuffer (chosen as fallback).** RGA2 (or CPU
  in QEMU) writes the scaled picture into the pane inside the GUI image,
  then the AI layers draw over it. One layer, screenshots complete, works in
  QEMU; but the pane is redrawn every frame and a large 4K60 pane will not
  keep up.
- **C. Analysed frames only, in colour.** Boxes always match, but lags; it
  is the `sync=exact` view, not a live view.

Owner approved A with B as automatic fallback, C as `sync=exact`
(2026-12-10).

## Design

### Markup

- `video src=live` - new source value (alongside `detect` and catalog
  signals). Picture from whichever source the detector has open (or the one
  `camera use` selected when detect is off).
- `sync=live|exact` - default `live`. `exact` valid only with `src=live`
  (error `sync-src`).
- `nxui_check.py` and fixtures mirror both; the synthesis prompts do NOT
  learn them (no KV seed re-bake), templates only: `vision_overlay`
  switches from `src=detect` to `src=live`.

### Live path (new pure leaf `live_pane.rs` + glue `live_pane_svc.rs`)

- Pure leaf: the decision table (which path: overlay / fb-blit / none),
  geometry fit (letterbox into the pane, whole-pixel), freshness state
  (`Fresh`, `Stale{ms}` -> `NO SIGNAL` at 500 ms), the per-path counters.
  Host-tested.
- Glue, pumped from the GUI event loop only:
  1. On a new source frame (HDMI: the buffer `det_svc` just completed;
     UVC: the decoded RGB24 frame), submit one RGA2 job into the next of two
     XRGB8888 overlay buffers (below 4 GiB, taken once at first use),
     scaled to the pane size. If RGA2 is busy, skip this frame
     (newest-wins, counted `skipped`).
  2. On RGA2 done: path A flips the overlay window to that buffer
     (`video_overlay_flip`); path B blits it into the pane rectangle of the
     GUI back buffer and invalidates only that rectangle.
  3. The detector reads frames exactly as today. Shared HDMI buffers: the
     display job is submitted BEFORE `det_svc` swaps the buffer back to the
     DMA, in the same tick, and `det_svc` waits on nothing: if the RGA job
     is still running at swap time the swap is delayed one tick (counted
     `display_held`), never the RGA job aborted. (Builder: confirm this
     ordering against `det_svc`'s HDMI ownership rule; if it cannot hold,
     give the display path its own copy via a third buffer.)
- Path choice: A when `monitor video overlay on` (opt-in until the demo
  stream's G1 passes) and `video_overlay_show` accepts the geometry; else B
  with RGA2; else B with CPU nearest-neighbour (QEMU / no RGA2), honestly
  labelled in `detect status` (`live=overlay|fb-rga|fb-cpu`).
- Pane chrome: the pane's tag shows the MEASURED displayed rate
  (`LIVE 59.8 fps`), as the demo stream does; `NO SIGNAL` and the M1
  banners (`AI OFF` / `AI PAUSED` / ...) keep working over the live picture.

### `sync=exact` path

- `det_svc` keeps, per slot, a colour pane-sized copy (RGA2 downscale of
  the analysed frame, taken when the slot is published) next to the 320x180
  grey copy. `pair_into` hands the pane the colour copy and its results under
  one lock (M1 rule). The pane draws via path B only (no overlay: the
  picture changes at detection rate).
- Tag: `ANALYSED  <age> ms` so the lag is visible.

### Counters

- `det_svc`: `src_frames` (delivered by the source), printed as
  `src_fps=` over the last second in `detect status`.
- `live_pane`: `shown`, `skipped`, `display_held`, `path`.

### Safety / compliance

- Extends risk R-040 / H-16: new failure modes "frozen live picture" and
  "picture/box mismatch in live mode" with their controls (NO SIGNAL at
  500 ms, M1 dashed ageing). Owner sets the scores.
- No PHI written anywhere; no new audit rows (display only).

## Testing

- Host: `live_pane.rs` decision/geometry/freshness tables; NXUI parser
  errors `sync-src`, `live-twice`; mirror fixtures.
- QEMU (synthetic source, fallback B CPU): screendump shows a coloured
  moving picture in the pane with boxes on top; stopping the source shows
  `NO SIGNAL` within 500 ms; `sync=exact` screendump shows the analysed
  frame with matching boxes; `detect status` prints `src_fps=` and
  `live=fb-cpu`.
- Board gate (new section in the G1 evidence file, board-pending): path A
  and B at 1080p60 HDMI and 4K30 camera; source rate on vs off within
  +/- 1 %; displayed rate; glass-to-glass lag by the Step 2.6 photo method.

## Builder-check resolutions (2026-12-10, author's calls unless noted)

1. HDMI buffers are RGB888, not NV12: the RGA2 job is RGB888 -> XRGB8888
   with scaling.
2. HDMI ownership is NOT changed. The display path never touches the DMA
   buffers: it takes the frame from the detector's own copy (the copy that
   is made before the swap, in the same tick, today). The swap is never
   delayed. RGA2 priority: the detector's tile crop first; the display job
   is submitted only when RGA2 is idle after it, else that frame is skipped
   (`skipped`). Goal 4 therefore cannot be hurt by display; it is measured
   with display on.
3. UVC: the decoded RGB24 frame is copied once by the CPU into a DMA buffer
   below 4 GiB, ONLY when a live pane is showing, and this copy is the cost
   the board gate measures (Step 2.5 rule applies). The source is the camera
   the detector opened (camera 0 unless `camera use 1`). A paused or
   silent camera = `NO SIGNAL` after 500 ms, same as HDMI.
4. Layer order: the Esmart overlay sits ABOVE the GUI plane (zpos 1,
   per-pixel alpha, `vop2_rk3588.rs`). So there is no "hole": in path A the
   AI layers are drawn by the CPU INTO the overlay buffer after the RGA2
   job completes (boxes/mask/text are small), and the overlay is HIDDEN
   (falls back to path B for that pane) whenever any window, menu, dialog,
   the screensaver or the console covers any part of the pane. Screenshots
   in path A capture the GUI only; `shot screen` prints a note saying the
   live picture is on a hardware layer and not in the file.
5. RGA2 limits come from `geometry_ok` / `scale_ratio_ok`. If they refuse
   the geometry, path A falls back to path B with RGA2 at the same rate
   cap; never to the CPU path at 4K.
6. Path B rate cap: the pane is updated at most once per GUI frame; the tag
   always shows the MEASURED displayed rate. Displayed rate below source
   rate is allowed and visible; it never reduces detection or the source
   rate (rule 2).
7. `sync=exact`: one colour copy per published result (not per slot), pane
   size capped at 1920x1080, downscaled by RGA2 under rule 2's priority; if
   RGA2 is busy the previous exact frame stays shown with its results.
8. Flip: two overlay buffers; a buffer is reused only after
   `video_overlay_flip_latched()` reports the other one is on screen;
   otherwise the new frame is skipped. No tearing by construction.
9. With detection off the live pane shows `AI OFF` over `NO PICTURE - no
   source open` (no new capture verbs; the M1 banners). Live picture needs
   `detect on source=...`.
10. Letterbox: the picture is fitted whole-pixel into the pane; det boxes,
    mask and text map to the fitted picture rectangle, not the pane.

## Path A hazard: the overlay can hide GUI elements (fix round 1, 2026-12-10)

The Esmart overlay is a plane ABOVE the whole GUI plane. Anything another
writer draws into the pane's rectangle (a Python `gui` dialog, a toast, an
alarm or notice, console text, a software pointer, a window-manager window)
would be hidden under it - in a medical GUI that can hide an alarm. Path A is
therefore FAIL-CLOSED (`live_pane::overlay_allowed`):

- allowed only when the overlay is switched on (`monitor video overlay on`),
  exactly one NXUI window is open and it is native-drawn, the screensaver and
  the demo stream are off, no flip has stuck, the rectangle lies wholly on the
  mode and inside its pane (`live_pane::dst_ok`), and NO GUI-plane write came
  from outside the engine since its last full redraw;
- GUI-plane writes are counted at one central point
  (`vga::gui_plane_writes`: every `pixels_mut` and `framebuffer_direct_ptr`);
  the gate is re-checked on every NXUI poll, bar-only redraws included, and a
  failed gate hides the window before anything draws again;
- a flip that does not latch within 3 pairs or 100 ms hides the window for
  the pane's life and says so (`detect status` `overlay=stuck`, a console
  note);
- the framebuffer always holds the same (or a newer) pane under the window,
  so hiding it never uncovers a stale picture.

Known consequence: a software-drawn pointer or any background writer keeps
path A off (fail closed). Board gate: before path A is enabled on a board,
verify the overlay lands exactly on the pane (NXUI coordinates = scanout
pixels, no HiDPI scale/offset) and that a dialog/toast/alarm over the pane
hides it. Same family as risk R-040 / hazard H-16; not accepted.

## Left to the builder

- Buffer placement and count beyond the two overlay buffers.
- Whether path B uses RGA2 straight into the GUI back buffer or via the
  overlay buffer (whichever the existing flip chain allows).
- Exact tag layout.
