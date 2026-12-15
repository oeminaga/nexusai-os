# Demo video stream — board gate G2, acceptance (Orange Pi 5B)

Status: **board-pending**. Run only after G0 and G1
(`2026-11-21-demo-video-g0-g1.md`).

Spec goal 7: on a 3840x2160 @ 60 Hz panel, 4K60 reads 60.0 fps with no
dropped frames over five minutes, with the vitals drawing unaffected.

Panel and cable: `________` (mode reported by `vga status`: `________`).
Build id: `________`.

## Procedure, per row

A monitor window opened from the console blocks that console, so choose
first, then open, then read the figures after ESC:

```
monitor video overlay on          # only if G1 passed; otherwise leave off
monitor video <res> <fps>
monitor endoscopy_gi demo         # leave it running five minutes, watch the vitals
<ESC>
monitor video status              # copy the "last run:" line and the timing line
```

| format | path | measured fps | produced | dropped | rga us | render us | waveform sweep smooth | numerics / alarm bar ok |
|---|---|---|---|---|---|---|---|---|
| 1080p30 | | | | | | | | |
| 1080p60 | | | | | | | | |
| 2K30 | | | | | | | | |
| 2K60 | | | | | | | | |
| 4K30 | | | | | | | | |
| 4K60 | | | | | | | | |

Run the 4K60 row twice: overlay off (path `rga`) and overlay on (path
`overlay`).

## Checks beside the table

- Pointer moved across the video pane with the overlay on: the pointer stays
  visible over the picture (the pane switches to the blit path while the
  pointer is on it) and the overlay returns when it leaves: yes / no.
- Window closed with ESC while streaming: no video rectangle is left on the
  next screen: yes / no.
- From an SSH session while the window is open: `monitor video 1080p 30`,
  then `4k 60`, then `1080p 30` — the picture and tag follow without
  garbage at the sides: yes / no.
- A tunnel scene (`endoscopy_gi`, `gastroscopy`) looks smoother at 60 than
  at 30: yes / no. (Wall-survey scenes barely differ; expected.)

## Verdict

Goal 7 passes only if the 4K60 row with path `overlay` reads 60.0 fps and
0 dropped, with both vitals columns ok. Anything else is recorded as
measured, with the stage timings, and the follow-ups in the spec's "Later"
section are the next step.

Result: `________`
