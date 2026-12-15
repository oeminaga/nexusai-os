# Demo video stream — board gates G0 and G1 (Orange Pi 5B)

Status: **G0 run 2026-11-23: RGA2 passes, the script render failed and was
moved to the worker pool (re-run pending). G1 run 2026-11-23: all four steps
printed `shown` on Esmart1; what the panel showed is not recorded yet, and the
`flip` variant has not been run.**

Spec: `docs/superpowers/specs/2026-11-21-demo-video-stream-design.md`
("Gates on the board"). Plan: `docs/superpowers/plans/2026-11-21-demo-video-stream.md`
(Task 4, step 6).

Image: the SMP demo image (`make image-orangepi-5b-moe-smp`) built from
branch `feat/demo-video-stream`. Run the commands at the console with no GUI
window open. Record the build id from the boot banner here: `________`

## G0 — RGA2 fill time and script render cost

```
monitor video bench
```

Board run 2026-11-23 (Orange Pi 5B `DigiCyst`, SMP image, console, no GUI
window open):

```
monitor video bench: render 480x360    min 14059 avg 14069 max 14082 us
monitor video bench: colour+boxes      min 463 avg 482 max 485 us
monitor video bench: rga 480x360->2880x2160  min 9631 avg 9631 max 9638 us
monitor video bench: rga 480x360->1920x1440  min 4305 avg 4305 max 4306 us
monitor video bench: rga 480x360->1440x1080  min 2514 avg 2514 max 2515 us
monitor video bench: G0 FAIL (rga4k avg <= 12000 us, render+colour avg <= 4000 us)
```

Reading: RGA2 is inside its budget at every size (4K fill 9.6 ms of 12 ms),
so the 1080p-source variant is not needed. The failure is the script render
alone: 14.07 ms on the boot A55, which with the colour pass and the 4K fill
is 24.2 ms a frame, about 41 fps.

Re-run after the fix below (the bench now also prints how many frames the
worker pool took and names the failing half):

```
(paste)
```

Pass: the last line reads `G0 PASS` (RGA2 480x360 -> 2880x2160 average
<= 12000 us, and render + colour average <= 4000 us).

Decision if it fails:

- RGA2 4K average > 12000 us: 4K60 uses the 1080p-source variant (RGA2 fills
  a 1920x1080 buffer, the display window doubles it; tag
  `4K60 (1080p source)`). Operator informed: yes / no.
- render + colour average > 4000 us: internal render drops to 320x240, or
  moves to the core-1 demo-stream worker. Choice (2026-11-23): **neither as
  written.** Dropping to 320x240 buys nothing, because the render already
  computes only the 320x240 script pixels and repeats them. The render now
  runs in 12-row tiles on the `llm_workers` pool (`render_small`,
  bit-identical to the serial render by host test); a single-core image or
  `npu pool off` renders serially as before and cannot reach 60 fps.

## G1 — VOP2 video overlay window

```
monitor video overlay-test
```

The console prints one line per step; each step stays on screen 3 s. The
test card is a grid of 120-px coloured tiles with white seams.

| step | printed `shown` / `REFUSED` | window | seen on the panel (tiles sharp? right place and size? console text still visible around it?) |
|---|---|---|---|
| 1: 640x360 1:1 at (0,0) | shown (2026-11-23) | esmart1 | |
| 2: 1920x1080 -> 1280x720 at (200,150) | shown | esmart1 | |
| 3: 3840x2160 -> 960x540 at (200,150), gt4 | shown | esmart1 | |
| 4: 480x360 -> 1440x1080 at (200,0), up 3x | shown | esmart1 | |

`shown` only means the driver accepted the geometry and wrote the window;
the last column is the evidence and is still empty.

After the last step the overlay must disappear and the console must look as
before: yes / no.

```
monitor video overlay-test flip
```

Paste the `flips ... latched ... missed ...` line:

```
(paste)
```

During the 5 s the rectangle should flicker evenly between two colourings,
with no horizontal split (tear): `________`

Pass: steps 1-3 shown correctly, the console intact afterwards, and
`missed 0` with no tearing. Step 4 is informative (the fallback variant
needs upscaling).

Also run once WITH a GUI window open (`monitor endoscopy_gi demo` in one
session, the test from SSH or after closing it), because the hardware cursor
then holds Esmart0 and the video lands on Esmart1, whose register values are
unproven: window printed = `________`, result = `________`

## Before `monitor video overlay on` is used with a GUI (open items)

The overlay is off by default. The independent review of the branch found
these; they are NOT fixed and must be settled before the overlay is enabled
on a device anyone looks at:

- **Cursor re-setup over the video layer.** `hwcursor_setup` assumes the
  cursor is the top layer and writes its per-pixel-alpha mixer words into
  that layer's block. If it runs after the video window was added (the auto
  pointer hides when idle and sets itself up again on the next mouse move),
  it writes them into the VIDEO layer's block. Expect a wrong blend on the
  video after the pointer reappears. Check: overlay on, wait for the pointer
  to hide, move the mouse, look at the picture: `________`
- **Only the pointer counts as "over the pane".** A second NXUI window, a
  window-manager window or a toast above the monitor is hidden behind the
  video. Two `video` panes on the same signal fight over the one window.
- **A hidden idle pointer resting on the pane** keeps the overlay off.
- **One-frame black flash** when the pane leaves the overlay path (the
  window is hidden before the blit is presented): seen / not seen `________`
- **Esmart1 values.** The video always takes the Esmart the cursor does not
  (Esmart1 on the 5B). Its AXI ids and delay byte are unproven; an
  invisible layer on steps 1-3 points here first.
- **`REGION0_CTRL` write.** Written once with a hiword mask. If steps 2-3
  (vertical shrink of 2x or more) show a wrong picture while step 1 is
  right, this register is the first suspect.

Decision if G1 fails: the feature ships on the RGA2 blit path and the 4K60
goal is reported as not met.
