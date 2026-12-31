---
name: nexusai-vision-gui
description: Use when writing or changing a NexusAI OS window that shows the real-time detector's picture with AI layers (boxes, segmentation mask, generated text) - an NXUI `video` pane with ai=, classes=, segclasses=, mask=, text= or label=, or an app made from the Vision overlay template.
---

# Vision overlay windows (NexusAI OS)

A vision overlay is an NXUI `video` pane that draws the kernel's detector
results over the detector's own picture. The detector, its timing and the
drawing are the kernel's. An app chooses which layers to show and how they
look. It never produces a result.

## Read first

1. `docs/gui/nxui.md`, section "AI layers on `video`": the attributes and
   their error codes.
2. `docs/python_api/cv2.md`, section "Real-time detections": the read-only
   calls `cv2.detections()`, `cv2.caption()` and `cv2.detect_status()`.
3. `assets/gui_templates/vision_overlay.py`: the template an app starts from.

## The attributes

```
video #pane src=detect h=320 ai="det,seg,txt" classes="polyp:#f80:0.5,tool:#0cf" segclasses="tissue:#0f0" mask=0.4 text=top-left label="class,score,age"
```

- `ai=` is `off` or distinct `det`, `seg`, `txt` (error `ai-task`).
- `mask=` is `0` to `0.8` and needs `seg` (`ai-mask`).
- `text=` is `top-left`, `top-right` or `bottom-center` and needs `txt` (`ai-text`).
- `classes=` is for `det` only: entry i names detector class i
  (`name:#rgb[:min]`, at most 8, `ai-class`).
- `segclasses=` is for `seg` only: class 0 is background and is never drawn,
  entry i names segmentation class i+1.
- `label=` with `det` is the box label fields (`class`, `score`, `age`,
  `tile`; `ai-label`).
- `src=detect` is the detector's own frame. Quote any value that holds `,` or `#`.

## Rules for a coding assistant

Medical timing and honesty rules. These are not style choices; do not weaken
them and do not draw around them.

- A result older than 2 frame periods of the video source is drawn dashed;
  older than 500 ms it is removed. Never show a stale box as current.
- A stalled detector shows the banner AI PAUSED; a pane with no current
  picture shows NO PICTURE. Never draw layers without a current picture.
  The kernel does this for `video` panes; do not build a second overlay in
  Python that bypasses it.
- Generated text (the `txt` layer) is machine written and can be wrong. It
  is always labelled "Generated text". Never log it, print it to a file,
  save it, send it anywhere or put it in a record. This applies to
  `cv2.caption()` too.
- An app cannot start, stop or configure detection. `detect on|off|status`
  is a local-console action. An app only reads `cv2.detections()`,
  `cv2.caption()` and `cv2.detect_status()` and shows the state. Never
  suggest or generate code that tries to start the detector.
- Do not write clinical claims: no accuracy, sensitivity, "diagnosis",
  "fault-free" or "safe". The layers are a detection aid for a person who
  decides.
- Do not invent attributes, error codes or widgets. Settings you save are
  only this window's own attributes (layers, colours, label fields).

## A whole-screen live picture with your own drawing

When the app should show the camera or HDMI input on the whole screen and draw
the results itself, start from `examples/nxtools/hdmi-detect-gui` instead of the
template: a `gui.LiveView()` (`docs/python_api/gui.md`, section `LiveView`) with
`view.overlay(...)` shapes made from `cv2.detections()` and
`cv2.segmentation()`.

- The rules above hold here too. This path has no kernel banners, so the app
  must show the state from `cv2.detect_status()` itself (AI OFF, AI PAUSED) and
  must draw nothing from a result that is no longer current. Copy that part of
  the example; do not drop it.
- Shapes are in thousandths of the picture, at most 64.
- The detector's settings for the app are one line in `detect.args` beside
  `main.py` (`model=... source=view run=core tasks=det,seg ...`).
  `source=view` analyses the frames the app shows; `run=core` runs the model on
  a worker core. A person starts it at the local console with
  `detect app <name>`, which opens a camera, starts detection with that line,
  runs the app and stops detection afterwards. The app still cannot start it.
- A result older than 500 ms is withdrawn, so a model slower than that shows
  nothing. Say so instead of raising the limit.
- `make test-hdmi-detect` runs the example in QEMU on a test pattern with tiny
  random-weight models. No rate was measured on a board.

## Check before every push

```bash
node tools/vscode-nexusai/src/cli.js check-app --name <name>
```

`check-app` runs `tools/nxui_check.py`, the host mirror of the device
parser, on every NXUI document it can see in the app (`ui.load` strings,
string literals that start with `window`, `*.nxui` files) and fails on any
error code. A document the app builds at run time, as the template does for
its settings, is not visible to it: after changing how the template builds
`video ... ai=...`, run the app on a device or QEMU and read the result.
Fix every reported code before `nxdev tool push`. A host check is not a
device result.
