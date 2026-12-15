# Demo video stream — gate G3: finding boxes in the display copy (Orange Pi 5B)

Status: **not run.**

Spec: `docs/superpowers/specs/2026-12-10-source-image-integrity-design.md`
(slice 3).  Change: the scripted finding boxes are no longer burned into the
480x360 source picture (`small`); `demo_stream_hd::draw_boxes_display` draws
them into the scaled stream buffer after RGA2 finished, flushing only the
written spans.  QEMU cannot run this path (no RGA2): `make test-monitor-video`
covers only the simulated path, host tests `drawn_box_sits_on_the_finding`
and `boxes_stay_inside_the_picture_rectangle` cover the drawing.

Image: `make flash BOARD=orangepi-5b` from a tree with this change.  Build id
from the boot banner: `________`

## Steps

1. Open a GI endoscopy screen with the stream on (`monitor <gi preset> ...`,
   then `monitor video 1080p 30`).  Expect amber box outlines on the lesions,
   in the same places as before the change, 2 px thick at 320 wide scaled with
   the picture.  Record: boxes visible yes/no, position right yes/no.
2. Repeat at `monitor video 4k 60`.  Record the measured rate in the tag
   (`... fps DEMO`) and compare with the last G2 figure; the box drawing is a
   few thousand pixels per frame and should not move it.
3. `monitor video overlay on` (the VOP2 overlay window, G1), steps 1-2 again.
   The boxes must show on the overlay too (they are in the scanned buffer).
4. Watch 60 s at 4K60 with lesions entering and leaving: no box may stay
   behind after its lesion has gone (RGA2 rewrites the picture area each
   frame; a stuck box means a stale buffer or a missing flush).
5. `monitor video bench`: the `colour` line no longer includes boxes; record
   it.

## Result

| Step | Result | Notes |
|---|---|---|
| 1 | | |
| 2 | | |
| 3 | | |
| 4 | | |
| 5 | | |
