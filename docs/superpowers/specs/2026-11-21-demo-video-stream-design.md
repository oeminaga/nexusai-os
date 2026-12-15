# Demo video stream at 1080p / 2K / 4K, 30 and 60 fps — design

Date: 2026-11-21. Status: draft for approval (revision 2: overlay window, 4K60 gate). Size: a project (new pure
leaf, a new RGA2 consumer in the GUI draw path, a console verb, scenario
data, board measurement).

## Intent

The monitor screens (`monitor <preset> demo`) show a scripted endoscopy
picture today: 320x240 grayscale, 10 fps, upscaled on the CPU. For demos the
operator wants that picture offered as a video stream in the formats a real
endoscopy tower delivers: 1080p, 2K and 4K, each at 30 and 60 fps. The video
content stays fake (operator, 2026-11-21: "videos should be fake", "for
demo").

The operator chose the variant that proves throughput over the variant that
only prints a format name. So the stream is a real native-size frame buffer
refreshed at the target rate, and the screen shows the rate that was
actually measured. The fake source stands in for a future real 4K60 source
(HDMI input): the consumer side built here is the path such a source would
use.

## Goals

1. Six formats, selectable at run time: 1920x1080, 2560x1440, 3840x2160,
   each at 30 and 60 fps.
2. On RK3588 the stream is a real XRGB8888 buffer of the stream's size,
   rewritten once per frame.
3. The `video` widget shows that buffer scaled into its pane and tags it
   with the format, the measured rate and `DEMO`, for example
   `4K60  58.7 fps  DEMO`.
4. The scripted AI overlay boxes keep sitting on the lesions.
5. QEMU and any image without a working RGA2 still run the demo through a
   fallback that says `simulated` in the tag.
6. Existing presets and scenarios that do not opt in behave exactly as
   today.
7. 4K60 is an acceptance gate, not a hope (operator, 2026-11-21: "ensure
   4K60 is working, we need 60 fps hardware accelerator"). On the Orange
   Pi 5B with a 3840x2160 @ 60 Hz panel the tag must read 60.0 fps with no
   dropped frames over a five-minute run, with the vitals drawing
   unaffected. The pixel work is done by hardware, not by the CPU: RGA2
   fills the stream buffer and a VOP2 overlay window scans it out.

## Non-goals

- Real capture (UVC, HDMI input) at these formats.
- Pre-encoded clips or the hardware decoder.
- Changing the HDMI output mode or refresh rate. A 60 fps stream on a 30 Hz
  panel is shown at the panel rate.
- DCI 2K (2048x1080). "2K" here is 2560x1440.
- Audio, recording or exporting the stream.
- An on-screen format picker (console verb only in this round).

## Anti-goals

- The tag never states a rate that was not measured, and never loses `DEMO`.
- Vitals drawing must not suffer: waveform sweep, numerics and the alarm bar
  keep their cadence while the stream runs (the GUI is medical-grade;
  correctness outranks the video rate). If the two conflict, the video
  drops frames and the tag shows the lower rate.
- No per-format or per-frame allocation from the low heap. It is a bump heap
  that does not give memory back.
- No clinical claim: every screen with the overlay keeps the existing
  "scripted demonstration, not inference" wording.

## Constraints found in the code

- `endo_demo.rs` is a pure leaf fixed at 320x240 (`W`, `H`), pinned by host
  tests. `findings()` returns lesion positions in that 320x240 space and
  both the renderer and the overlay read it.
- `vitals_sim.rs` publishes a frame at most once per `advance`, every 100 ms
  for endoscopy styles. `vitals_bus::publish_frame` copies the bytes, and
  the widget copies them again (`refresh_frames`). Width and height are
  `u16`, grayscale only. A native 4K frame must not travel this way.
- `ui_engine.rs`: the `video` widget redraws when the bus frame's `seq`
  changes, so today it is bounded by the simulator's 100 ms. (The
  `fps_ms.max(33)` clamp and the `fps=1..30` attribute belong to `cine`
  replay, not to `video`.) The GUI poll loop idles at most 16 ms
  (`ui_runtime.rs`). `blit_frame` stretches the frame over the whole plot
  rectangle, nearest-neighbour on the CPU through `endo_demo::colorize`,
  one pixel at a time, and `draw_ai_overlay` maps the lesion boxes over
  that same whole rectangle. The widget's `fit=contain|cover` attribute is
  validated by `ui_markup.rs` but never read by the engine.
- `endo_demo.rs` scripts in 10 fps frames (`LOOP_FRAMES = 1200` is the
  120 s loop) and `vitals_sim` advances the frame number once per publish.
  Scenario events and `loop_s` are timed against that 120 s.
- `rga_rk3588.rs`: `blit` scales XRGB8888 to XRGB8888, at most 8x per pass
  in either direction (`scale_ratio_ok`), at most 4096 per side
  (`RGA2_MAX_DIM`), physical addressing with the RGA MMU off. Buffers must
  sit below 4 GiB. Each call polls to completion on the calling core.
- RGA2 is also used by the display present and flush paths in `vga.rs`
  (Mali CSF → RGA2 → CPU). It has no cross-core lock, and needs none
  today: every `rga_rk3588` call is made on the calling GUI thread; the
  worker pool is only handed CPU row fills and copies. That stays true
  here because the producer runs on the GUI thread.
- A pane blit writes the GUI's shadow pixel buffer, which the present path
  then moves to the scanout buffer, so every shown frame is moved twice.
- Secondary cores may only run the `llm_workers` mailbox or the core-1
  demo-stream worker (SP1). Many board images are single-core.
- Scenario and preset files live under `.agents/nexusai/medical/` and are
  packed into the agentic seed bundle. Editing them makes the baked KV seed
  stale; the image build refuses a stale seed until `make gen-kv-seed-mac`
  is re-run.
- RK3588 MMIO paths are gated on `soc-rk3588`.
- `vop2_rk3588.rs` already has `enable_cluster0_video(fb_phys, w, h, x, y)`
  / `disable_cluster0_video()`: Cluster0 as a video overlay on z-layer 1
  above the Esmart0 UI plane, linear XRGB8888. It has no caller, its own
  comment says it is unverified on hardware, and it programs no scaling
  (`SCL_FACTOR` is 0, display size = source size). The page-flip helpers
  exist (`repoint_plane_fb`, `wait_flip_latched`, `read_vcnt`). The Linux
  reference for the Cluster scaler registers is in `.state/hdmi-ref/`.
- An overlay above the UI plane hides whatever the GUI draws under it:
  overlay boxes, the tag, and any menu, sheet or toast that crosses the
  pane.
- `rga.blit` waits for the hardware in a polling loop on the calling core.
  The hardware itself runs without the CPU; `fill`/`blit` already wait for
  a busy RGA2 before starting a new job.

## Approaches

1. **Labelled simulation.** Keep the 320x240 frame, publish it at 30 or 60,
   upscale on the CPU, print the format name. Smallest change and runs in
   QEMU, but it proves nothing about pixel throughput and the picture stays
   soft.
2. **Real pixel path, cheap content — chosen.** Render the script small,
   let RGA2 scale it into a native-size stream buffer at the target rate,
   and let RGA2 scale that buffer into the pane. The board really moves the
   pixels and the readout is measured. More work, and the outcome has to be
   measured on the board.
3. **Pre-encoded clips through the hardware decoder.** Closest to a
   product, but depends on the decoder being ready for 4K60 and puts large
   files on the card. Ruled out for now.

The operator picked 2 ("your pick", after the recommendation). Approach 1
survives inside it as the fallback path.

Revision after the operator required a guaranteed 4K60 through hardware:
inside approach 2, the way the stream reaches the screen changed.

- **2a, blit into the pane (first draft).** RGA2 scales the stream buffer
  into the GUI's shadow buffer and the present path moves it again. Three
  full passes over the pixels per frame, all waited for on the GUI core.
  No way to promise 4K60. Kept only as the path for when the overlay
  cannot be used.
- **2b, overlay window — chosen.** The VOP2 Cluster0 window scans the
  stream buffer directly, flipped at vsync. The display side costs the CPU
  nothing and is locked to the panel's 60 Hz. The one remaining pixel pass
  (script picture → stream buffer) is an RGA2 job that is started and
  left to run while the CPU draws the vitals.
- **2c, let the VOP2 scaler upscale a small buffer.** Cheapest of all, but
  then no 4K buffer exists and "4K60 stream" is only a display mode. Kept
  as the documented last resort if gate G0 fails (see below), with the tag
  saying so.

## Implementation findings (2026-11-21, during tasks 1-4)

These correct the text below where they differ.

- **The overlay is an Esmart window on VP2, not Cluster0.** The 5B's live
  UI plane is Smart0 on VP2 (inherited from U-Boot).
  `enable_cluster0_video` routes VP0 and would leave VP2 without a port,
  dropping the live display, and Cluster windows scale only 4x. The video
  overlay is added with `add_vp2_overlay_top`, the mechanism the hardware
  bar and cursor already use on silicon, and scales 8x both ways. Read
  "Cluster0" below as "the VOP2 video overlay window"
  (`vop2_rk3588::video_overlay_*`).
- **Which Esmart window.** Esmart0 when free; otherwise Esmart1. While the
  GUI runs the hardware cursor holds Esmart0, so the video normally lands
  on Esmart1, whose AXI and delay values are unproven. Gate G1 must be run
  in that state too.
- **The overlay sits above the hardware cursor.** The pointer over the
  video pane therefore counts as "pane not clear": the pane falls back to
  the blit path while the pointer crosses it.
- **Picture detail stays 320x240.** `render_sized` maps output pixels back
  into the script space (nearest) and reuses runs, so the CPU cost is that
  of the 320x240 frame at any size. Sub-frame phases animate the tunnel
  advance, the camera sway and the irrigation drift; wall-survey scenes
  change little between sub-frames.

## Design

### Parts

**`kernel/demo_stream_fmt.rs` — new pure leaf, host-tested.**

- `Res { P1080, P1440, P2160 }` with `dims()`, and `parse("1080p" | "2k" |
  "1440p" | "4k" | "2160p")`. Rates: 30 or 60 only.
- `fit(src_w, src_h, dst_w, dst_h, cover) -> Rect`: aspect-preserving
  placement, whole pixels, even sizes, centred.
- `Pacer`: given `now_ms`, answers "produce a frame now?". At most one frame
  per call. Deadlines advance by the exact period (33.333 / 16.667 ms kept
  in microseconds) so the long-run rate does not drift. When more than one
  period late it skips to the present and counts the skipped frames as
  dropped.
- `FpsMeter`: frames counted in the last second, as tenths
  (`587` → `58.7`). Formatting matches the existing `fps_x10` style in
  `camera stream`.
- `tag(res, rate, measured_x10, simulated) -> String`.

**`endo_demo.rs` — sized render.**

- Add `render_sized(buf, w, h, style, frame_no, seed)`. The script keeps its
  320x240 coordinate space; the sized render maps each output pixel back
  into it. `render` stays and must produce byte-identical 320x240 output
  (existing host tests are the guard).
- Script time. The loop stays 120 s at every rate, in step with the
  scenario events. The stream passes `(frame_no, phase, phases)`: the
  existing 10 fps frame number plus a sub-frame phase (3 phases per frame
  at 30 fps, 6 at 60). `render_sized` moves the picture by the phase so
  every stream frame is new content; phase 0 equals the unphased frame.
  (My call: without it "60 fps" would rewrite the same picture six times.)
- `findings()` is unchanged and stays keyed on the 10 fps frame number, so
  a box can trail the smooth picture by under 100 ms. Acceptable for a
  demo overlay.
- Internal render size for the stream: 480x360. Reason: 4K needs at least
  270 source lines to stay within RGA2's 8x limit, and 480x360 gives 6x to
  2160 lines. (My call. See "Left to the builder".)

**Stream producer — `kernel/demo_stream_hd.rs`, glue.**

State: selected format or off, the pacer, the meter, a frame counter, a
drop counter, per-stage timings, and the path in use (`overlay`, `rga` or
`simulated`).

Buffers, allocated once on first start, at the largest size, below 4 GiB,
and kept for the life of the boot:

- small XRGB8888, 480x360 (about 0.7 MiB);
- two stream buffers, XRGB8888, 3840x2160 each (about 31.6 MiB each,
  63 MiB together): front (being scanned out) and back (being written).
  Smaller formats use the top-left part with the 3840-pixel stride.

If either allocation fails the producer latches to the simulated path and
says so once through `console_log::status_note`.

Per produced frame, on the GUI thread:

1. `endo_demo::render_sized` into a 480x360 luminance buffer.
2. Luminance to XRGB through a 256-entry table built from
   `endo_demo::colorize` for the widget's palette.
3. The lesion boxes of this frame are drawn into the small buffer as
   outlines (the overlay window would hide boxes drawn by the GUI).
4. RGA2 job started: small buffer → the centred `fit` rectangle of the
   back stream buffer. The stream is 16:9 and the picture is 4:3, so the
   picture is pillarboxed, as on a real endoscopy tower. The black side
   bars are written once per buffer per format change, not per frame.
   The job is started and not waited for: a new `rga_rk3588` entry point
   submits, and a second one reports completion. Any other RGA2 user
   already waits for a busy device, so the present path stays correct.
5. On the next tick, once the job has completed: the overlay window is
   repointed at the finished buffer, latched at vsync; front and back
   swap. No cache maintenance is needed on the stream buffers because the
   CPU never reads them (same reasoning as `blit_scanout`).
6. Counter, meter and timings updated. A frame counts for the meter when
   its flip latched.

The stream frames are not sent over the vitals bus. The bus keeps
receiving the existing 320x240 frame for the same signal at the existing
10 fps, so quality, staleness, `cine` and `thumbs` behave exactly as today
and the vitals core pays no extra render. The 10 fps frame number is
derived from the same script clock for both, and the widget takes the
overlay's frame number from the producer, so the boxes and the picture
agree.

The producer runs on the GUI thread, never on a second core. Driving it
needs designing, not a clamp change: while a stream runs, the GUI poll
loop's idle wait must be cut to the time left until the pacer's next
deadline, so a 60 fps stream is not quantised by the 16 ms idle budget
plus draw time.

One stream exists at a time. It belongs to the frame signal named by the
scenario's `stream.id` on the bed in the foreground. Any other `video`
widget (a second pane, other beds on `central_station`) draws as today.

**Consumer — the `video` widget in `ui_engine.rs`.**

- Path `overlay` (the 4K60 path): the Cluster0 window shows the front
  stream buffer in the pane's plot rectangle. The widget itself draws only
  the label row with the tag; the lesion labels move into that row because
  the boxes are burned into the picture. When the plot rectangle and the
  stream differ in size, the Cluster scaler does the resize; its factor
  registers are new work, taken from the Linux reference, and its limits
  bound the smallest pane (smaller → path `rga` for that widget).
- The overlay is on only while nothing else covers the pane. When a menu,
  sheet, toast or another window crosses it, or the window is not in the
  foreground, the overlay is switched off and the widget uses path `rga`
  until the pane is clear again.
- Path `rga` (overlay not usable): one RGA2 `blit` from the front stream
  buffer into the pane, then the AI overlay and the tag, as in the first
  draft. No 60 fps promise on this path.
- Geometry while a stream runs (both paths): the 16:9 stream frame is
  placed in the plot rectangle by `fit`, honouring the widget's
  `fit=contain|cover` (default contain). The overlay is remapped to the
  4:3 picture's sub-rectangle inside that placement, not the whole plot,
  or the boxes would miss the lesions.
- With no stream the widget draws exactly as today (stretch to fill, `fit`
  still unread). That keeps goal 6.
- The widget redraws once per produced stream frame. The redraw stays
  partial: only the plot rectangle is invalidated.
- Pane too small. RGA2 cannot shrink more than 8x, so a 4K stream needs a
  pane of at least 480x270 (2K: 320x180). Below that the widget blits from
  the small 480x360 buffer for that draw only. This is per draw and does
  not latch; the stream buffer is still produced.
- Path `simulated`: no stream buffer is written. The widget upscales the
  480x360 frame on the CPU into the same geometry. The tag reads, for
  example, `4K60 simulated  41.0 fps  DEMO`.
- The measured rate in the tag is, on both paths, the number of stream
  frames that reached the pane in the last second. `status` also prints
  frames produced, so producer and pane rates can be told apart.
- A new helper in `drivers/vga.rs` hides the draw target: "scale this
  physical XRGB buffer into this rectangle", returning false when RGA2
  declines so the caller falls back. It must write to whatever surface
  `restore_rect` writes to, so the flip chain and partial present keep
  working.

**Selection.**

- Scenario data: an optional key in a scenario file,
  `"stream": {"id": "<frame signal id>", "res": "1080p", "fps": 30}`.
  Absent means today's behaviour. The seven endoscopy scenarios get it with
  `1080p` / `30` as the starting format (my call: the safest default; the
  operator steps up from the console).
- Console: `monitor video status`, `monitor video <1080p|2k|4k> <30|60>`,
  `monitor video off`. The switch is live and not persisted; it writes no
  file, so the FS ACL is not involved. `status` prints the format, measured
  rate, dropped frames, path (`overlay`, `rga` or `simulated`), and
  milliseconds per stage (render, colour, RGA2 job, flip wait).
- `monitor video ...` must be recognised as a verb form in the
  chat-versus-command test next to `monitor last` / `monitor save`.

**Failure handling.**

- RGA2 not built, not probed, or a `blit` that fails on the device: latch
  `simulated` for the rest of the run, one status note, tag changes. A
  blit declined for geometry (the 8x limit above) is not a failure and
  does not latch.
- Producer cannot keep the rate: frames are dropped by the pacer, the
  meter shows the real rate, nothing else changes.
- Format switch while running: bars rewritten, pacer and meter reset.
- Stream off or window closed: producer stops; buffers stay allocated.

### What the operator sees

```
+-- Endoscopy --------------------------------------------+
| Gastroscopy                     4K60  58.7 fps  DEMO    |
|        .---------------.                                |
|       /   [ polyp ]     \      HR  74    SpO2 97        |
|      |      scope view   |     NIBP 122/76              |
|       \                 /                               |
|        '---------------'                                |
+---------------------------------------------------------+

> monitor video 4k 60
monitor video: 3840x2160 @ 60, path=rga
> monitor video status
monitor video: 3840x2160 @ 60  measured 58.7 fps  dropped 14  path=rga
  render 2.1 ms  colour 0.3 ms  to-stream 6.4 ms  to-pane 3.0 ms
```

(Numbers are placeholders; the board supplies the real ones.)

### Testing

Lean, per the standing preference: one focused check per part, one full run
at the end.

- Host: `demo_stream_fmt` (parse, `fit` geometry including 4:3 into 16:9,
  pacer long-run rate and drop accounting, meter, tag text); `render_sized`
  at 320x240 equals `render` byte for byte; the lesion box of a known frame
  lands on the lesion at 480x360.
- QEMU: one scenario — open an endoscopy preset in demo mode, switch to
  `4k 60`, read `monitor video status`, expect `path=simulated` and a
  non-zero measured rate.
- Board (Orange Pi 5B, evidence file under `docs/evidence/board/`): a table
  of the six formats with measured rate, drops and stage timings, plus a
  check that the waveform sweep and alarm bar are unaffected at each.
  Board-pending until run.
- After the scenario files change: `make lint-agentic`, then re-bake the KV
  seed (`make gen-kv-seed-mac`).

### Gates on the board, in this order

Nothing here has been measured, and the overlay window has never run on
hardware. The plan must therefore start with two short board checks before
the feature is built on them.

- **G0, RGA2 fill time.** Time one RGA2 job, 480x360 → 3840x2160, and the
  480x360 scripted render plus colour pass on one A76 core. Pass: RGA2 job
  ≤ 12 ms and render + colour ≤ 4 ms. The existing RGA2 console selftests
  in `vga.rs` are the starting point.
  - RGA2 too slow → approach 2c for 4K60 only: RGA2 fills a 1920x1080
    buffer and the Cluster scaler doubles it; the tag reads
    `4K60 (1080p source)`. The operator is told before going on.
  - Render too slow → render at 320x240, or move render + colour to the
    core-1 demo-stream worker (SP1 allows it: zero heap, seqlock-published;
    `endo_demo` is already a pure leaf). SMP images only.
- **G1, overlay window.** Show a static test buffer through Cluster0 above
  the UI, positioned in a rectangle, then scaled, then flipped between two
  buffers at vsync without tearing. Fail → the feature ships on path `rga`
  and goal 7 is reported as not met; no silent downgrade.
- **G2, acceptance (goal 7).** Five minutes of 4K60 on a 4K60 panel:
  60.0 fps, zero drops, waveform sweep and alarm bar unaffected. The same
  table for the other five formats.

### Expected outcome, stated honestly

With the overlay, the display side of 4K60 is free and vsync-locked. What
remains is about 500 million pixels a second through RGA2 into the stream
buffer, which runs in hardware beside the CPU. Whether RGA2 does one 4K
frame inside 16.6 ms is the one unknown that decides goal 7; G0 answers it
on day one, and 2c is the stated way out. Showing 4K60 also needs a panel
and cable that run 3840x2160 at 60 Hz; on a 1080p or 30 Hz panel the
stream is still produced but the tag shows the panel-limited rate.

### Later (not in this round)

- An RGA3 driver (the RK3588's faster 2D cores) if RGA2 fails G0 and a
  true 4K source buffer at 60 is still wanted.
- Blending the overlay under the UI plane (colour key or per-pixel alpha)
  so menus can cross the video without switching paths.
- An on-screen format picker.
- A real HDMI-input source publishing into the same stream buffer.

## Left to the builder

- Internal render size: 480x360 is the starting point. If the scripted
  render costs too much per frame at 60 fps, 320x240 with an 8x scale (the
  4K picture then fills 1920 of 2160 lines) is acceptable; say which in the
  evidence file.
- Which existing allocator call provides the two below-4-GiB buffers, and
  the exact existing `vga.rs` RGA call site the new helper is modelled on.
- Whether the 256-entry colour table is rebuilt per palette change or kept
  per palette.
- Module and function names, provided the pure leaf stays free of hardware,
  clock and allocation beyond the caller's buffers.
- Documentation updates that follow from the change: `docs/gui/nxui.md`
  (video widget and the scenario key), the console reference in
  `README.md` / `HANDBOOK.md`, and the `AGENTS.md` entry.
