# NXUI — the NexusAI GUI language

NXUI describes one GUI window as an indented widget tree. The kernel parses
and validates it (`src/kernel/ui_markup.rs`), lays it out
(`src/kernel/ui_layout.rs`) and, from phase 2, renders it natively or through
`ui.py`, with events routed to Python handlers. Design and rollout:
`docs/superpowers/specs/2026-11-03-nxui-gui-engine-design.md`.

```
// Bedside vitals entry
window "Vitals" accent=green
  input "Pulse" kind=number max=3
  input #temp "Temperature" kind=number
  select #unit "Unit" options="C,F" value=C
  row
    button "Save" on=append:/var/vitals.txt
    button "Cancel" on=quit
  label #status
```

## Why this syntax

It was chosen by measured token cost on the deployed Qwen2.5 tokenizer
(2026-11-03), using the same two UIs in each format:

| syntax | tokens | vs JSON |
|---|---:|---:|
| JSON | 141 | — |
| YAML | 155 | +10 % |
| XAML | 116 | −18 % |
| **NXUI** | **67** | **−52 %** |

Fewer tokens mean a shorter prompt and a faster model-written GUI.

## Grammar

```
doc     := line*
line    := INDENT node | INDENT '//' comment | blank
INDENT  := 2 spaces per level; a child is exactly one level deeper
node    := TYPE ('#' ID)? STRING? (KEY '=' VALUE)*
STRING  := '"' … '"'      escapes: \" and \\ only
VALUE   := STRING | WORD   WORD := [A-Za-z0-9_.:/+{}=-]+   (quote anything else, e.g. unit="%")
ID      := [a-z][a-z0-9_]{0,23}
```

- Exactly one root, `window`. Order on a line is fixed: type, then `#id`,
  then the text, then attributes. No spaces around `=`.
- **Ids.** Widgets that hold state or fire events get their id from the text
  when `#id` is omitted: `"Blood Pressure"` → `blood_pressure`, `"2nd dose"` →
  `n2nd_dose`. Text without ASCII letters or digits (e.g. `"体温"`) needs an
  explicit `#id`. Ids are unique per document.
- **Handlers.** `on=` names what an event runs:

  | value | effect |
  |---|---|
  | `quit` | close the window |
  | `clear` | reset every input |
  | `save:/var/x.txt` | write the inputs to the file |
  | `append:/var/x.txt` | append the inputs as one line |
  | `export` | export the anesthesia record of the local bed (monitoring windows) |
  | `medconfig` | apply the changed medical settings in the form (the settings window); the result goes to the label `#status` |
  | `medreset` | reset the medical limit named by the form's `limit_signal` / `limit_bound` |
  | `set:<id>:<text>` | send `<text>` to widget `<id>`, as `app.set(id, text)` would (not for `fluid_balance`, which only Python can set); `{value}` in the text is this widget's own value |
  | `name` | call the Python handler `name` |

  Buttons, toggles, checks and selects use their id as the handler when
  `on=` is absent, so `button "Quit"` quits and `button "Clear"` clears. Paths must live under `/var/`, `/rec/` or
  `/sandbox/`, end in `.txt` and contain no `..`.

  **Wiring without Python** (`set:`, 2026-11-28). When a control only has to
  change another widget, say so in the document:

  ```
  window "Level"
    label #out "-" size=l
    row
      button "Low" on=set:out:Low
      button "High" on=set:out:High
    select #color "Color" options="red,green,blue" on=set:out:{value}
    view3d #view h=300
    toggle #wire "Wireframe" on=set:view:wire={value}
  ```

  The text runs to the end of the value and may hold `:` and `=`; quote the
  whole value when it needs a space (`on="set:out:Very high"`). `{value}` is
  the select's option, a toggle's or check's `on`/`off`, or an input's text
  (on ENTER); a plain button has no value (`set-value`). The target must be
  another widget of the document that holds something, not a container
  (`set-target`); a password input cannot send `{value}` (`set-value`); an
  `events` bar takes no `set:`; a malformed value is
  `bad-set`. One action per widget, and setting a target never runs the
  target's own `on=`, so actions cannot chain or loop. A text the target
  refuses at run time changes nothing. A widget with `on=set:` calls no
  Python handler.
- `on=say:<text>` (2026-12-02) speaks the text with the on-device voice;
  `{value}` works as in `set:` (not from a plain button or a password,
  `say-value`). Quote values with spaces: `on="say:Colour {value}"`. An
  empty text is `bad-say`.
- `on=listen:<id>` (2026-12-02) records one spoken turn from the microphone
  (RAM only; ends when the speaker stops) and puts the transcript into the
  `input` or `textarea` `<id>` for the person to read and correct before any
  save. The target must be a non-password input/textarea (`listen-target`);
  a malformed id is `bad-listen`. The target's own `on=` does not fire.
- Neither speech action is allowed in a medical window (`speech-medical`):
  alarms own the sound path there. Both block the window while they run;
  failures (no voice pack, no speech model, no microphone) go to the console
  notice line. Needs the `stt` build feature for `listen:`. Not in the
  synthesis prompts (no KV-seed re-bake); board untested.

```
window "Voice form"
  input #name "Name"
  button "Speak name" on=listen:name
  button "Read back" on="say:Please check the name on screen"
  button "Save" on=append:/var/voice_form.txt
```

## Widgets

`size=s|m|l`, `accent=blue|green|red|amber|gray` and
`align=left|center|right` are accepted on every widget. `align` places the
text of a `label`, `heading`, `clock` or `timer` in its box (a calculator
display: `label #disp "0" size=l align=right`); the other kinds ignore it. `gap=0..64` works on containers. These are theme tokens only; there
are no raw colours.

`font=<family>` (2026-11-28, font library) is accepted on every widget too.
On `window` it sets the typeface of the whole window; on a widget it
overrides the window for that widget's text. A family is a font pack name
such as `inter` or `jetbrains-mono` (`font list` on the console shows what
is installed; `builtin` is the Edge Neo bitmap font). Rules:

- A family that is not installed draws in the builtin font; it is not an
  error, so a document stays portable between devices.
- Without `font=`, a window uses the UI font: `inter` when the image
  carries it, or whatever `font default <family|builtin>` chose.
- A window that contains any medical widget (`vital`, `alarm_bar`, a wave,
  a trend, an imaging view, ...) is drawn wholly in the builtin font and
  ignores `font=` and the UI font.
- Headings and the window title use the family's bold weight.
- Layout still reserves width in 8-pixel cells. Pack text is usually
  narrower than that; where it is wider it is cut with the usual ellipsis.
- Custom `canvas` drawing and the trailing symbol of a `select` are not
  affected.

What `accent=` does (2026-11-27):

| widget | effect |
|---|---|
| `window` | colour of the title |
| `heading`, `clock`, `timer`, `metric`, `gauge`, `progress`, table header | colour of the text or bar |
| `label` | colour of the text, only when the label sets `accent=` itself (an error line: `label #err accent=red`) |
| `button` | a filled button with a readable label colour. Use `accent=blue` for the one primary action of a window and `accent=red` for a destructive one; leave the others plain |
| `input`, `select`, `textarea`, `list` | colour of the focus ring |
| `toggle`, `check` | none (theme colours) |

On a light theme each token is drawn in a darker variant, so accent text
keeps a 4.5:1 contrast.

`size=` on a `clock` or `timer` sets its text size; without it they are drawn
large (scale 3). `size=l` on the `window` asks for the whole screen width
(see Layout).

| widget | attributes (bounds inclusive) | required |
|---|---|---|
| `window`, `col`, `row`, `panel`, `scroll` | `gap` | — |
| `grid` | `cols=1..8`, `gap` | `cols` |
| `label`, `heading`, `spacer` | — | — |
| `input` | `kind=text\|number\|password`, `max=1..512`, `value`, `on` | — |
| `textarea` | `max=1..512`, `rows=1..20`, `value` (≤512 B) | — |
| `button` | `on` | — |
| `toggle`, `check` | `value=on\|off`, `on` | — |
| `select` | `options="A,B"` (1–8 items, ≤24 B each), `value` (one of them), `on` | `options` |
| `table` | `cols="Time,Value"`, `rows=1..20` | `cols` |
| `list` | `src=/var/x.txt`, `rows=1..20` (shows the newest rows that fit) | — |
| `progress` | `value=0..100`, `seconds=1..86400` (the bar fills itself over that long, then stays full) | — |
| `gauge`, `metric` | `unit` (≤8 B), `min`, `max`, `warn`, `value` (−99999..99999; `min<max`) | — |
| `clock` | `interval=100..60000` (ms) | — |
| `timer` | `seconds=1..86400`, `mode=down\|up` (`up` = stopwatch, driven by `app.set(id, start\|stop\|reset)`), `on` | — |
| `canvas` | `h=16..1080`, `on` (a Python draw function) | `h` |
| `barcode` | `format` (`qr` default, `code128`, `ean13`, `upca`, `datamatrix`), `value` (≤256 B), `h=32..1080` (default 160) — always dark on light; a value the format cannot encode shows the encoder error in the box; `app.set` replaces the value | — |
| `view3d` | `model=cube\|pyramid\|sphere\|cylinder\|cone\|torus\|bladder\|colon` (default `cube`), `h=64..1080` (default 240), `yaw=-360..360` (default 30), `pitch=-90..90` (default 20), `zoom=25..400` (percent, default 100), `spin=on\|off`, `style=solid\|wire`; `accent` colours the model; id from `#id`, text, else `view3d` | — |
| `camera` | `h=64..2160` (default 240), `fit=contain\|cover` (contain keeps the whole picture; cover fills the box and crops), `mirror=on\|off` (flip left-right, for a self-view), `src=live\|hdmi` (the kernel shows the open camera itself, see "Live picture and overlay" below); `full=on\|off` (the picture takes the whole screen, same section); text is a caption; id from `#id`, text, else `camera`. Without `src` a script feeds it with `app.frame(id, data, w, h, channels=3)` (RGB888 or gray, ≤1280x800); `app.set(id, 'clear')` drops that picture; `app.overlay(id, shapes)` draws over either | — |
| `wave` | `src` (signal name, optional bed prefix `bed2.hr`), `speed=50\|25\|12.5\|6.25` (mm/s), `scale=auto\|5\|10\|20`, `color` (clinical token: `ecg spo2 art pap cvp co2 resp temp eeg gray`), `label` (≤16 B), `h=32..600` (default 96); id from `#id`, else text, else `src` | `src` |
| `vital` | `src`, `lo`, `hi` (−99999..99999; `lo<hi`), `digits=0..1` (values are x10 fixed point: one decimal), `color`, `label` (≤16 B); height 120 (`size=l` 180) | `src` |
| `vital_group` | `src`, `layout=bp\|pair\|triple`, `color`, `label`; height 120 | `src` |
| `alarm_bar` | — (no attributes, no children); height 40 | — |
| `trend` | `src`, `window=15m\|1h\|4h\|8h\|24h` (default 1h), `lo`, `hi` (`lo<hi`), `color`, `label` (≤16 B), `h=48..600` (default 120); id from `#id`, text, else `src` | `src` |
| `trend_table` | `src` (1..6 comma-separated signals, quoted: `src="hr,spo2"`), `interval=1m\|5m\|15m` (default 5m), `rows=1..20` (default 8); height 40 x (rows+1) | `src` |
| `events` | `options` (1..8 buttons), `on`; height 56; id from `#id`, text, else `events` | `options` |
| `case_timer` | `kind=case\|tourniquet\|redose` (default case), `seconds=60..86400`, `label` (≤16 B), `bed=0..8`; height 80; id from `#id`, text, else the `kind` value | — |
| `nibp_cycle` | `src` (group, default `nibp`), `bed=0..8`; height 80; id falls back to `nibp_cycle` | — |
| `infusion` | `src` (group), `label` (≤24 B); height 56 | `src` |
| `fluid_balance` | `src` (1..6 output signals, quoted: `src="uo,ebl"`), `label` (≤16 B); height 120; id falls back to `fluid_balance` | `src` |
| `bed_grid` | `beds=1..8`, `cols=1..4` (default 4), `mode=vitals\|case` (default vitals); height 140 x ceil(beds/cols); id falls back to `bed_grid` | `beds` |

Phase 3 (2026-11-05) — montage, spectral, loop, distribution and categorical widgets (signal kinds come from the catalog; a widget refuses a signal of the wrong kind at load):

| widget | attributes | required |
|---|---|---|
| `wave_stack` | `src` (1..12 waves, quoted), `channels` (labels), `speed`, `sensitivity` (1..20 µV/mm), `color`, `label`, `h=64..600` (default 48/channel); id from `src` + `_stack` | `src` |
| `twelve_lead` | `src` (1..12 ECG leads), `speed`, `scale`, `label`, `h=64..600` (default 260); 3x4 grid + rhythm strip; id suffix `_12l` | `src` |
| `strip` | `src` (wave), `seconds=1..30` (default 10), `color`, `label`, `h` (default 96); frozen tail of the ring | `src` |
| `spectrogram` | `src` (wave), `fmax=4..100` (Hz, default 30), `palette=gray\|heat` (default heat), `label`, `h=48..600` (default 160); one DSA column per second | `src` |
| `loop` | `src` (exactly 2 waves, `x,y`), `xlabel`, `ylabel`, `label`, `h=64..600` (default 200); id suffix `_loop` | `src` |
| `scatter` | `x`, `y` (two numerics), `window`, `label`, `h=48..600` (default 160); id from `x` + `_scat` | `x`, `y` |
| `histogram` | `src` (numeric), `bins=4..20` (default 8), `window`, `label`, `h=48..600` (default 120); id suffix `_hist` | `src` |
| `bar_range` | `src` (numeric), `lo`, `hi` (display span, NOT limits), `target_lo`, `target_hi`, `color`, `label`; height 56; id suffix `_bar` | `src` |
| `delta` | `src` (numeric), `baseline=start\|<n>`, `window`, `color`, `label`; height 64; id suffix `_delta` | `src` |
| `state` | `src` (state signal), `label`; the catalog `map` supplies code -> label; height 48 | `src` |
| `results` | `src` (table signal), `rows=1..20`, `label`; H/L/C flags as colour + letter; id suffix `_res` | `src` |
| `state_timeline` | `src` (state signal), `window`, `label`, `h=32..200` (default 64); id suffix `_stl` | `src` |
| `timeline` | `window`, `h=32..200` (default 64); the bed's event log on a time axis; id falls back to `timeline` | — |
| `event_counter` | `options` (event labels to count), `window`; height 48; id falls back to `event_counter` | `options` |

Phase 4 (2026-11-05) — frame-backed imaging/video views (the catalog `frame` kind; the simulator synthesizes a sector-scan `us_frame` and a test-card `photo` until a UVC/HDMI or probe source publishes the same names):

| widget | attributes | required |
|---|---|---|
| `image` | `src` (frame), `label`, `h=64..600` (default 240); id suffix `_img` | `src` |
| `cine` | `src`, `fps=1..30` (default 10), `label`, `h`; replays the last 8 frames; id suffix `_cine` | `src` |
| `mmode` | `src`, `line=0..100` (% across the frame), `speed`, `label`, `h` (default 160); id suffix `_mm` | `src` |
| `caliper` | `src`, `kind=distance\|area\|ellipse`, `x1 y1 x2 y2` (% of the frame), `unit` (default cm), `label`, `h` (default 240); id suffix `_cal` | `src` |
| `annotate` | `target` (a widget id), `note` (≤48 B); draws over the target's box; id falls back to `annotate` | `target`, `note` |
| `thumbs` | `src`, `cols=2..6` (default 3), `label`, `h` (default 180); last 6 frames; id suffix `_thumb` | `src` |
| `video` | `src`, `fit=contain\|cover`, `label`, `h` (default 240), `ai`, `mask`, `text`, `classes`, `segclasses` (AI layers below); id suffix `_vid` | `src` |

**AI layers on `video` (2026-12-09, real-time detection M1).** The
detection service (`detect on`) publishes boxes, a segmentation class map and
a descriptive caption; a `video` pane draws them over its picture:

```
video #scope src=us_frame ai="det,seg,txt" mask=0.4 text=bottom-center classes="polyp:#f80:0.5,tool:#0cf" segclasses="tissue:#0f0" label="class,score,age"
```

| attribute | values | error |
|---|---|---|
| `ai` | `off`, `on` (the scripted demo overlay), or distinct `det`, `seg`, `txt` | `ai-task` |
| `mask` | segmentation fill opacity `0`..`0.8` (`0` or `0.` + 1-2 digits); needs `seg` | `ai-mask` |
| `text` | caption panel `top-left` (default), `top-right`, `bottom-center`; needs `txt` | `ai-text` |
| `classes` | 1..8 distinct `<name>:<#rgb\|#rrggbb>[:<min>]` for `det`: entry *i* names class *i*, `min` 0..1 hides weaker boxes; needs `det` | `ai-class` |
| `segclasses` | same entry grammar for `seg`: class 0 is background (never filled or outlined), entry *i* names class *i*+1; a `:min` is ignored for `segclasses`; unlisted seg classes (all of them without `segclasses`) draw in the default colour with dashed outlines; needs `seg` | `ai-class` |
| `label` | with `det`: distinct `class`, `score`, `age`, `tile` (box label fields); otherwise the pane title | `ai-label` |

`src=detect` shows the frame the detection service's newest result was
computed on (a 320x180 grey picture, refreshed with each result, no catalog
signal). A pane with no current picture (nothing published on its `src`, or
`src=detect` with detection off or the result withdrawn) never draws AI
layers: it shows **NO PICTURE - AI layers hidden** instead. With `det` on,
`label=` is only the box label fields; the pane title is the signal's own
(`Detector input` for `src=detect`). A live HDMI-RX/UVC picture is a pane
source only through `src=live` (next paragraph).

**Live picture (2026-12-10).** `video src=live` is the live pane: the
camera or HDMI-RX picture, drawn with the same AI attributes as any `video`
(`video #pane src=live ai="det,seg"`). One live pane per window; a
second is refused with `live-twice` (a `src=detect` pane may sit beside it).
Rules the pane follows:

- Same-frame rule: boxes, mask and caption are drawn only over the frame the
  result was computed on, never over a newer one, so a box never sits on the
  wrong picture.
- Warning bar: while AI is on the picture is delayed by the analysis, and the
  pane says so: `AI ON - PICTURE DELAYED <n> ms`, amber up to 100 ms, red above.
- Banners: **AI PAUSED** (results stopped for more than 500 ms), **NO SIGNAL**
  (the source delivers no frames), **AI OFF** (the operator switched AI off).

- Only analysed frames are shown (owner correction 2026-12-10): the picture
  is the colour copy of the frame the newest result was computed on, so the
  pane runs at the detection rate; the tag reads `AI <fps> fps  <lag> ms`.
  The picture is letterboxed (`fit=cover` is not applied to a live pane, so
  masks and boxes stay on their own pixels). With no analysed frame the pane
  shows a banner and no picture.
- Stale picture: under NO SIGNAL or AI PAUSED the last analysed picture is
  REMOVED once it is older than 500 ms (not shown darkened): a stricter,
  owner-safe choice than the spec's first wording, so an old picture is never
  on screen. The warning bar is drawn while a picture is shown (with no
  picture there is nothing to call delayed; the banner says why).
- `fit=cover` is ignored on a live pane (always letterboxed), so masks and
  boxes stay on the pixels they were computed on.

Pure policy lives in `src/kernel/live_pane.rs`; the glue is
`src/kernel/live_pane_svc.rs`. The default path is the framebuffer with a
CPU blit (`detect status` prints `live=fb-cpu`). A VOP2 overlay path exists
on RK3588 builds since 2026-12-10: it is opt-in (`monitor video overlay on`),
stays off while anything else writes the GUI plane, and is board-pending.
QEMU-tested, board-untested.

Values with `,` or `#` must be quoted. Timing (medical): a result older than
two frame periods of the VIDEO source (synthetic 33 ms, HDMI-RX from its
timing, the last known period while the service is busy, 33 ms when none
was ever known; never the detector's result spacing) is drawn DASHED (aged mask fill at half opacity), older than 500 ms it is removed;
a segmentation region approximated by its bounding quad is always dashed, and
regions beyond the outline capacity are counted on screen ("N regions not
drawn"). While the service is stalled the pane shows **AI PAUSED** (video
continues); a contended read draws nothing new (the held copy keeps ageing on
its own capture stamp). The caption panel is headed "Generated text", is
drawn on screen only (never logged) and shows "unknown" once the caption
passes its freshness limit. `tile` prints `tile -` in M1 (merged boxes carry
no tile index). Not in the synthesis prompts.

**Demo video stream (2026-11-21).** A scenario can offer the scripted scope
picture of one of its `endo_*` frames as a video stream:

```json
"stream": {"id": "scope", "res": "1080p", "fps": 30}
```

`res` is `1080p`, `2k` (2560x1440) or `4k`; `fps` is 30 or 60. A `video`
widget whose `src` is that frame then shows the stream instead of the 10 fps
bus frame, and its title carries the format, the **measured** rate and
`DEMO`, for example `4K60  58.7 fps  DEMO`. The content is a scripted
demonstration; the lesion boxes are part of the picture and their labels
appear in the title.

- On RK3588 the stream is a real frame buffer of that size, filled by RGA2
  at the stream's rate. The pane shows it through an RGA2 blit (path `rga`)
  or, when enabled with `monitor video overlay on`, through a VOP2 overlay
  window (path `overlay`; board-verify pending).
- Without RGA2 (QEMU) the script picture is upscaled on the CPU and the tag
  says `simulated`.
- `fit=contain|cover` is honoured while a stream runs (cover crops the
  frame). Without a stream the widget stretches the bus frame as before.
- Console: `monitor video <1080p|2k|4k> <30|60>` chooses the format (it
  applies when a video preset next opens, or at once from a second session),
  `monitor video status` prints the rate, drops and path of the running
  stream or of the run that just ended, `monitor video off` turns the
  stream off.
- One stream runs at a time: the first bed whose scenario has a `stream`
  key. The seven endoscopy scenarios start at 1080p30.

Phase 5 (2026-11-05) — the medication administration record:

| widget | attributes | required |
|---|---|---|
| `mar_grid` | `options` (drug labels, rows), `hours=1..24` (default 6); marks each hour cell where a matching event was logged; height 40 + 28/row; id falls back to `mar_grid` | `options` |

Fallback ids: `wave`, `vital`, `vital_group` and `infusion` use the bare `src` slug; `trend` uses `<src slug>_trend` and `trend_table` `<src slug>_table` (e.g. `hr_trend`, `bed2_hr_trend`, `hr_spo2_table`) so a vital and a trend on one signal do not collide. The signal part is truncated to keep the 24-character cap. Text and `#id` still win.

Any of the medical kinds in a document reserves the monitoring footer band.

## 3D view (2026-11-28)

`view3d` draws a shaded 3D model inside its own box, next to any other
widget. It is a software rasterizer (`ui_view3d.rs`): the same picture on
QEMU and on the board, no GPU needed, and it never takes over the screen the
way the `gl` module does.

```
window "Part" accent=blue
  view3d #view "Preview" model=torus h=320 spin=on accent=green
  row
    button #left "<"
    button #right ">"
```

- **Textured example (2026-12-06):** `model=bladder` is a urinary bladder
  drawn with a generated tissue surface: mottled mucosa, a branching vessel
  pattern and a wet highlight, lit smoothly from per-vertex normals. The
  colour is a function of the point on the model (a solid texture), so it
  needs no image file and no texture coordinates and it turns with the
  model; `accent` does not apply to it, and `style=wire` shows the plain
  wireframe. It is an illustration generated in code, not an anatomical
  reference and not patient data. Try it by typing `write a gui 3d viewer app that shows a bladder` at the console
  or pick it in the `viewer3d` model list.

```
window "Bladder" accent=blue
  view3d #view "Bladder (illustration)" model=bladder h=400 spin=on
```

- **Inside view (2026-12-06):** `model=colon` puts the eye inside a piece of
  colon and looks along the lumen, the way an endoscope does: haustral folds,
  the lining's own generated colours and vessels, a light at the eye that
  fades with distance and a bend that hides the far end. The controls mean
  something else here: left/right (and the spin) roll the view about the
  lumen's axis, up/down tilt it by at most 15 degrees, and zoom narrows the
  field of view between 100 and 200 %; values outside those limits are held
  at the limit, so the lining always fills the box. `style=wire` shows the
  tube's wireframe from outside. Generated in code like the bladder: an
  illustration, not an anatomical reference, not patient data and not an
  endoscopy image. Type `write a gui 3d viewer app that shows a colon`.

```
window "Colon" accent=blue
  view3d #view "Colon, inside view (illustration)" model=colon h=400 spin=on
```

- **How the two textured models are drawn (2026-12-13):** their surface is
  still generated in code, but once per model and boot into a texture
  (the first time a window shows the model there is a short pause while it
  is made), and every frame then samples that texture. A frame took 84 ms
  for the colon before and takes about 8 ms on the same development
  machine; the board is not measured yet. The picture is a little softer
  than the per-pixel texture was where the near wall is large. Nothing in
  the document changes, and a mesh a script supplies is drawn flat as
  before. `gpu view3d status` at the console prints how long the last
  frame took.

  On a board with the Mali compute path the last step of a frame (texture
  and light into a colour) can run on the GPU. It is off unless someone types
  `gpu view3d on`. The device then checks first, at the next textured
  frame, that the GPU gives exactly the colours the processor gives for a
  fixed test block; if it does not, or a
  GPU job fails later, the processor does that step for the rest of the
  boot and the picture is the same. `gpu view3d status` shows `gpu=on`,
  `gpu=off`, `gpu=off (no mali)` or the reason it is off. The shape itself is still worked out
  by the processor - this is not 3D hardware acceleration - and none of it
  has been run on a board yet.

- **Operator:** the view takes focus like a field (its border turns to the
  accent colour). Arrow keys turn and tilt it, `+` and `-` zoom, SPACE or
  ENTER starts and stops the spin, TAB moves on. A mouse or touch drag turns
  it (2 px per degree); taking hold stops the spin.
- **Script:** `app.set(id, cmd)` with `left`, `right`, `up`, `down` (15
  degrees), `in`, `out` (20 %), `spin`, `stop`, `solid`, `wire`, `spin=on|off`, `wire=on|off`
  (a toggle's own value: `toggle "Spin" on=set:view:spin={value}`), `reset`
  (back to the document's view), or `yaw=N`, `pitch=N`, `zoom=N`,
  `model=<name>`. Anything else raises `ValueError(bad-value)` and changes
  nothing. `app.get(id)` returns `"yaw,pitch,zoom"`.
- **Your own mesh:** `app.mesh(id, verts, faces)` shows a mesh from Python
  lists (any unit; it is centred and scaled to fit), or pass Wavefront OBJ
  text directly with `app.set(id, 'obj:' + text)`. Only `v` and `f` lines
  are read; polygons are split into triangles. Limits: 2048 vertices, 4096
  triangles, 32 KiB of text.
- The view fires no events and is not part of a `save:` / `append:` record;
  a script that wants the angles saved reads them with `app.get`.
- Faces are flat shaded and hidden surfaces are resolved per pixel (a
  scanline depth buffer), so the nearest face always shows, also where a mesh
  passes through itself.

## Generic templates as NXUI data (2026-11-07)

The parameterized GUI templates (`gui_templates.rs`) are moving from compiled-in
`_gui` scripts to NXUI documents. A converted template is a data file,
`assets/gui_templates/<name>.py`: an `import ui` script holding an NXUI document in
a raw `r'''...'''` literal, `{{slot}}` placeholders, and a few Python handlers.
The slot table, validators, keyword routing and the trusted-render recheck stay in
Rust. Text slots inside the document use the `UiText` kind (NXUI string escapes; a
value containing three quotes falls back to the default), and a `timer seconds=`
slot uses `Seconds` (a millisecond interval shown as whole seconds, rounded up).

All 17 templates now ship this way: `confirm_dialog`, `counter`, `clock_panel`,
`alert_box`, `progress_demo`, `status_board`, `menu_dashboard`, `sysinfo_panel`,
`stopwatch`, `settings_toggles`, `echo_panel`, `list_viewer`, `text_logger`,
`form`, `text_editor`, `calculator` and `badge`. Five more were added on
2026-11-27, 22 in all: `checklist`, `countdown` (1 to 25 minutes), `poll`,
`selector` (a drop-down) and `keypad` (an on-screen number pad). Two 3D
windows followed on 2026-11-28, 24 in all: `viewer3d` (a `view3d` with turn,
tilt, zoom, spin, wireframe and model controls) and `form3d` (two fields and
a shape choice beside a live preview; Save appends a line). `scanner`
(2026-11-30, a camera view with a barcode reader) and `vision_overlay`
(2026-12-09, a `video` pane with the AI layers) bring it to 26. Their old key shortcuts became
buttons, and the windows use the standard NXUI look. Since 2026-11-27 every
template that takes input has a Close button (ESC still quits), its main action
is the one filled button, and `settings_toggles` saves on each change and has no
Save button. `confirm_dialog` takes `ok_label` / `cancel_label` so a dialog can
name its action, and `text_editor` asks once before closing with unsaved text. A template with a variable
number of rows or fields (status board, menu, settings, form, calculator, badge,
sysinfo, list viewer) builds its document from the slot values at run time and
escapes each one; the others write the document inline. Host tests render every
template, parse and lay out its document (`nxui_template_tests`; the run-time-built
ones run against a stub `ui` module, so `python3` is needed). `make
test-gui-templates` opens them in QEMU; `make test-gui-chat-badge` and `make
test-barcode` cover the badge and form. The form keeps entries (2026-11-28): each Save appends one line (the fields joined by a tab), clears the fields and puts the caret back in the first one; Previous / Next bring a saved entry back and Save then replaces that line (`tests/python/test_form_template.py`). The list viewer now shows the newest lines
of the file that fit. The compiled-in `CONSOLE_GUI_NATIVE_TEXT_APP` remains only as
the trusted fallback of the older console arms; it no longer has to equal the
`text_logger` render.

Two engine features came with this: `progress seconds=N` (the bar fills itself) and
`timer mode=up` (a stopwatch: `app.set('id', 'start' | 'stop' | 'reset')`, shows
`m:ss.t`, never fires).

A monitoring window fills the screen height (2026-11-07): `h=` and the kind defaults are the natural height, and when the screen is taller the spare height goes to the data widgets (`wave`, `vital`, `vital_group`, `trend`, imaging and multi-trace kinds, `bed_grid`) in proportion to their size. A `col` and a `grid` side by side end at the same line. The alarm bar, timers, labels and other one-line widgets keep their height; a window with a `scroll` is left alone. Large values in a taller `vital` tile are drawn at a proportionally larger text scale (at most 8). The height depends only on the screen, so rows still never shift when a value changes digits.

Runtime behaviour of the phase-2a kinds (native renderer, 2026-11-04):
`trend` redraws when its 5 s trend head advances or an event is pushed, with
the limit band (document `lo`/`hi`, else the catalog's), axis labels at the
scale's min/max, a break at every gap and a tick plus first letter per event;
a group trends its last part (MAP).  `events` pushes the pressed label to the
local bed's event log, then runs `on=`.  `case_timer` counts from the case
start (`Induction`, else the first event), the newest `Tourniquet`, or the
newest `Antibiotic`; with `seconds` it counts down to `DUE`.  `nibp_cycle`
shows `Next BP MM:SS` and a Start BP button.  `fluid_balance` sums the
`mL`-unit sources into OUT (rate sources such as `uo` are listed, not summed)
and takes IN mL typed into its box or set with `ui.set(id, "1200")`.
`ui.get` on any of them returns the text the widget shows.

## Layout

The window's children stack top-down inside a 16 px margin, under a title
bar when the window has text. An ordinary window keeps its content in a
centred column of at most 1248 px (the width it has on a 1280 px screen), so
buttons and inputs do not stretch across a 1080p or 4K panel; a monitoring
window, and a `window ... size=l`, use the whole width. A `label` whose text
is wider than its box wraps at spaces and is as tall as its lines; a label
that fits is one line, as before. A longer value set at run time fills the
lines the document text reserved. Rows split the width equally (the last child
takes the remainder), grids do the same per column and wrap, panels add a
caption and 8 px padding, and a scroll is a viewport over a column.
Everything is integer-exact, so both renderers agree to the pixel.

## Limits and errors

Limits: 16 KiB of source, 512 B per line, 128 widgets, depth 8, and text
values ≤ 64 B (UTF-8 bytes).

A rejected document reports `line N: code: detail`. The general codes:
`too-large`, `line-too-long`, `control-byte`, `tab-indent`, `odd-indent`,
`indent-jump`, `no-root`, `root-not-window`, `multiple-roots`,
`window-not-root`, `too-many-nodes`, `too-deep`, `unknown-type`, `bad-id`,
`bad-token`, `unterminated-string`, `bad-escape`, `placeholder`,
`text-too-long`, `unknown-attr`, `duplicate-attr`, `missing-attr`,
`bad-value`, `leaf-has-children`, `needs-id`, `duplicate-id`, `bad-handler`,
`bad-path`.

The codes of one feature are named with it above: `bad-set`, `set-target`,
`set-value`, `bad-say`, `say-value`, `bad-listen`, `listen-target`,
`speech-medical`, `ai-task`, `ai-mask`, `ai-text`, `ai-class`, `ai-label`
and `live-twice`.

Structure is checked for the whole document before any widget's
attributes. A structural error therefore wins even when an attribute error
sits on an earlier line.

## Running a document from Python

```python
import ui
app = ui.load_file('/var/vitals.nxui')

@app.on('check')
def check(ev):
    app.set('status', 'Pulse ' + app.get('pulse'))

app.run()
```

The kernel runs the window: focus, typing, clicks and the built-in
actions. Python receives only the events of widgets whose handler is a
Python name. API reference: [`docs/python_api/ui.md`](../python_api/ui.md).

## Checking documents on the host

```bash
python3 tools/nxui_check.py my_screen.nxui   # exit 0 = valid, 2 = errors listed
```

`tools/nxui_check.py` mirrors the kernel parser check-for-check. The corpus
in `tests/fixtures/nxui/` keeps the two in agreement (`tests/nxui_tests.rs`
and `tests/python/test_nxui_check.py`).

## Camera pixels (`camera`)

`camera` shows the latest picture a script pushes, scaled into its own box
(nearest neighbour, `ui_frame.rs`; the same picture on both renderers):

```
window "Scanner" accent=blue
  camera #cam h=240 mirror=on
```

```python
cap = camera.VideoCapture(0).open()
ok, frame = cap.read()              # packed RGB888
app.frame('cam', frame, 640, 480)   # one call per picture
```

The kernel copies the bytes and keeps one frame; a bad size, channel count
or byte count raises `ValueError('bad-value')`, a non-camera id
`ValueError('read-only')`. It is a viewer: no focus, no events. The scanner
template uses it for a live view while `barcode.scan` reads the same frames.

### Live picture and overlay (2026-12-18)

With `src=` the kernel shows the OPEN camera in the widget by itself, one
frame per step of the window, at any size up to the screen's. No
`app.frame` call and no 1280x800 limit: the pixels go from the camera's
buffer to the screen without passing through Python.

- `src=live`: whatever camera is open (HDMI input, USB, CSI).
- `src=hdmi`: the open camera only while it is the HDMI input; otherwise
  the box says that the HDMI input is not open.

The window never opens a camera. The script does (`camera.open_hdmi()`,
`camera.VideoCapture(0).open()`), or the operator at the console
(`camera hdmi`, `camera usb`). Until then the box says so. When the driver
has no camera picture and delivers its test pattern (no signal; always on
QEMU), the picture is marked `NO SIGNAL - test pattern`.

`app.overlay(id, shapes)` draws over the picture. The kernel keeps the
shapes and paints them into every frame before it reaches the screen, so
they stay on a live picture without flicker until the next call replaces
them; `app.overlay(id)` removes them. It works on a pushed picture too.

```python
import camera, ui

cap = camera.open_hdmi()
app = ui.load('''
window "Scope" size=l
  camera #cam src=hdmi h=900
  button "Close" on=quit
''')
app.overlay('cam', [
    ('rect', 420, 300, 180, 240, '#ff8800', 4),      # outline
    ('fill', 0, 930, 1000, 70, '#000000', 55),       # tinted bar, 55 %
    ('line', 500, 450, 500, 550, '#ffcc00', 3),
    ('text', 15, 945, 'Left kidney', '#ffffff', 2),  # size 1..4
])
app.run()
cap.release()
```

Positions and sizes are whole numbers in THOUSANDTHS of the camera picture
(0 = left / top edge, 1000 = right / bottom edge), so a box sits on the
same part of the picture whatever the widget's size, the screen mode or the
input's resolution. With `fit=cover` a shape outside the shown part is cut;
with `mirror=on` shapes flip with the picture (words are not mirrored, they
start at the flipped point). Colours are `#rgb` or `#rrggbb`; thickness is
1..16 screen pixels. Limits: 64 shapes, 64 bytes per text. A description
the kernel refuses raises `ValueError('bad-value')` and leaves the previous
drawing in place. Shapes are drawn in order, later over earlier; words are
drawn last, with a dark copy behind them.

To change the drawing while the picture runs, call `app.overlay` from the
function given to `app.idle` (a few times a second is enough; the picture
does not wait for it). A script that reads frames itself in that function
(`cap.read()`, to analyse them) is not raced: the window shows the frame
the script just read instead of taking another one, so the picture then
runs at the script's rate.

A document can carry a fixed drawing itself, for a window that runs with no
script: `camera src=live overlay="rect 560 250 260 320 #f80 4;text 570 160
#f80 2 Region A"` (same shapes, `;` between them, at most 1024 bytes; a
shape the kernel does not know refuses the window with `bad-value`). The
`monitor live_overlay` screen is such a document: the live input with a
fixed demo drawing beside HR and SpO2. `monitor` opens the camera for a
screen with a `camera src=` widget when none is open (the HDMI input when a
source is connected) and closes it again with the window. A line of words
that would start too close to the bottom edge is moved up to fit.

**Whole screen.** `camera src=live full=on` gives the picture the whole
screen: no title, no border, black bars only where the input's shape
differs from the screen's (`fit=cover` crops instead). Nothing else of the
window is drawn or can be clicked, so put the controls in the overlay or
leave them out; ESC closes. It is ignored in a window with a medical
widget, which keeps its alarm bar and footer. `monitor live_overlay` and
the `hdmi-overlay` example use it. The Python `gui` toolkit has the same
picture and overlay as `gui.LiveView` (`docs/python_api/gui.md`).

**Speed (2026-12-18, board-unverified).** Four routes, fastest first;
the kernel picks, the document and the script do not change:

0. The picture is the whole screen (`full=on`, or a `gui.LiveView` that
   covers it), HDMI input at its own size, not mirrored, RK3588 with the
   page-flip buffers live: the frame takes the path of `camera stream` -
   RGA2 scales the receiver's buffer once into the hidden screen buffer.
   The drawing is painted there over the picture, only the pixels of its
   shapes (a transparent layer: nothing else is touched and the frame is
   not copied for it), and the flip shows both. The window's own buffer is
   not presented for such a frame; the words are rasterised in it and only
   their pixels are copied over.
1. HDMI input at its own size, not mirrored, one live picture in the
   window, not the whole screen: the receiver's buffer is scaled by RGA2
   into the window's pixel buffer, the drawing is painted over it there and
   the frame's ordinary present shows both. No CPU pass over the picture
   (the copy with R/B swap alone was 23 ms a frame at 4K for `camera
   stream`). The first refusal by RGA2 keeps route 2 for the boot.
2. Any other camera or size: the camera's RGB frame is scaled and painted
   in place as 32-row bands on the worker pool (the cores the model runs
   on; while an inference holds the pool the bands run on one core).
3. A box that reaches past the screen: one clipped band at a time.

**The drawing as a display plane (2026-12-19, Orange Pi 5 Plus,
board-unverified).** On route 0, when the kernel set the display mode
itself and no second screen is in use, the drawing is not painted into the
frame at all. It goes into a transparent picture of its own that the
display controller blends over the camera picture. That picture is painted
only when the drawing changes (a script's few updates a second), into the
hidden one of two buffers, and shown at the next frame; a camera frame then
costs exactly what it costs under `camera stream`. The pointer is a plane
of its own in the same way. Words and shapes look the same as on the
painted route, to within rounding of translucent fills.

Both planes use display windows this project had not switched on before on
that board. If one does not show (no drawing, or no pointer), `gpu overlay
off` puts the drawing back into the frame and the pointer back into
software for this boot; `gpu overlay status` says what is in use, and `gpu
cursor-test` shows the pointer plane by itself. The planes need two
screen-sized buffers (66 MiB at 4K) below 4 GiB; without them the painted
route is used.

Still not built: the camera picture itself on a display window (no blit of
the frame at all).

Routes 1 to 3 put the picture in the window's pixel buffer, never in the
scanned buffer: a direct write there was overwritten by the frame's flush
and flickered (board 2026-12-18). Route 0 writes the hidden buffer and
holds that frame's GUI present instead. No rate has been measured on a board.

The text form behind `app.overlay` is `app.set(id, 'overlay:<shapes>')`,
one shape per line (or `;`): `rect x y w h [#color [thickness]]`,
`fill x y w h [#color [percent]]`, `line x1 y1 x2 y2 [#color [thickness]]`,
`text x y #color size words...`. Pure code: `src/kernel/ui_overlay.rs`.

This is the generic, non-medical widget: it shows what the script draws and
makes no statement about how old a result is. The medical `video src=live`
pane (above) is the one with the same-frame rule and the AI banners.

Demos: `examples/nxtools/hdmi-overlay` (NXUI) and
`examples/nxtools/hdmi-overlay-gui` (the `gui` toolkit); on the 5B / 5 Plus
images type `hdmi-overlay` or `hdmi-overlay-gui`. Tested in QEMU on the driver's test pattern (`make
test-nxui-overlay`); not yet run on a board, so the rate on a real HDMI
input is unmeasured. The frame is copied and scaled by the CPU (a 4K input
costs about 23 ms a frame in the copy alone, measured for `camera stream`);
open the input at the size you show (`camera.open_hdmi(1920, 1080)`) when
the source is larger than the widget.
