# Example & Demo Scripts — Device-Side MicroPython

- **Source:** `micropython_port/*.py` (the ten scripts below)
- **Import:** run on the device console / MicroPython REPL (or upload to the guest filesystem)
- **Native FFI:** varies per script (`_gui`, `_camera`, plus the kernel services each shim wraps)
- **Category:** Multimedia / GUI / Medical protocols / Agent & AI

## Overview

These scripts demonstrate NexusAI OS features from the sandboxed MicroPython VM. Most are
interactive GUI apps built on the `gui` widget toolkit; a few are CLI-style diagnostics or
protocol builders. Several are wired to kernel CLI launchers (e.g. `gui text-echo`,
`gui interactive <src>` in `cli.rs`) and several carry non-interactive `probe_*` entry
points used by the test harness. Two structural patterns recur: the **build/run split**
(`prebuild()` under a GC lock + `run_prebuilt()` with normal GC — needed because `gui`
widget construction allocates past MicroPython's 64 KiB auto-collect threshold), and
**compatibility wrappers** that re-export entry points from `gui_illustration` with a
safe recovery shell on failure.

---

## `demo_gui_customization.py` — Interactive theme/desktop customization lab

- **Source:** `micropython_port/demo_gui_customization.py`
- **Run:** `import demo_gui_customization; demo_gui_customization.run_demo()`
- **Modules exercised:** `gui` (App, Panel, Label, Button, TabView, ProgressBar,
  DesktopController, ui_scale/sc helpers, KEY_Q shortcut). Desktop window/icon
  management bridges into the kernel window manager (`wm.rs`).
- **Walkthrough:** Builds a full-screen app with a header (title, palette label,
  status line, accent swatches) and a three-tab TabView. The *Theme* tab applies one
  of four built-in palettes (Ocean/Emerald/Sunset/Arctic) via
  `DesktopController.set_wallpaper`/`set_color`, cycles or resets the built-in
  themes. The *Desktop* tab spawns real desktop windows and icons
  (`ctl.add_window`/`ctl.add_icon`, indexes >= 0 on success) and tracks them with
  counters and a ProgressBar. The *Help* tab lists key bindings; Ctrl+Q or the
  Exit button quits via `app.stop()`.

## `demo_medical_protocols.py` — End-to-end builder demo for all six medical protocol modules

- **Source:** `micropython_port/demo_medical_protocols.py`
- **Run:** `import demo_medical_protocols` (the module executes the whole demo at
  import time; no `run_demo()` entry point)
- **Modules exercised:** `fhir`, `hl7`, `mllp`, `ieee11073`, `dicom`, `smart_auth`.
  These correspond to the kernel services `fhir.rs`, `hl7.rs`, `mllp.rs` /
  `mllpd.rs`, `ieee11073.rs` / `ieee11073d.rs`, `dicom.rs` / `dicom_scp.rs`
  (feature-gated by `medical-device` / `fhir-r4` / `mllp` / `dicom` / etc.).
- **Walkthrough:** Six numbered sections print framed protocol payloads for a demo
  patient (Jane Doe, MRN-DEMO-001): FHIR R4 Observations (LOINC 8867-4 heart rate,
  59408-5 SpO2) bundled together; an HL7 v2 ORU^R01 with three OBX vitals; the same
  message wrapped in MLLP framing (0x0B SB / 0x1C 0x0D EB trailer) plus an AA ACK;
  IEEE 11073 AARQ / PRST measurements / RLRQ APDUs using the `MDC_PULS_OXIM_*`
  constants; a DICOM A-ASSOCIATE-RQ (PDU type 0x01) and C-ECHO-RQ; and a SMART on
  FHIR JWT client assertion (all-zeros demo key — wire-format only), token request
  body, and parsing of a mock token response. A summary section confirms all six
  modules imported. Note: the JWT build may return `None` when the crypto signer is
  absent from the build; the demo falls back to a mock string.

## `demo_native_rag.py` — Native OS-backed RAG (knowledge index) round-trip

- **Source:** `micropython_port/demo_native_rag.py`
- **Run:** `import demo_native_rag; demo_native_rag.run_demo()`
- **Modules exercised:** `agent_os` — specifically `agent_os.knowledge_index()`,
  bridging the kernel RAG service (`rag.rs`).
- **Walkthrough:** Creates a knowledge index with `auto_load=False`, clears it,
  adds two text chunks ("policy-demo", a firewall-baseline doc padded with filler
  tokens; "wifi-demo"), and saves it. It then clears the index and `load()`s it
  back to prove persistence, runs both a fuzzy keyword query (`query`, k=2) and a
  graph-expanded query (`query_graph`, k=4) against "firewalls auditing baseline",
  prints hit ids/text, and returns a result dict with saved/restored flags, chunk
  count, and both hit lists.

## `demo_video_interactive.py` — Media-player GUI with transport controls and telemetry

- **Source:** `micropython_port/demo_video_interactive.py`
- **Run:** `import demo_video_interactive; demo_video_interactive.run_demo()` —
  optional `source` argument; the CLI launcher also passes sources, e.g.
  `gui interactive 0` for a camera index (see below)
- **Modules exercised:** `gui` (App, VideoPlayer, Slider, CheckBox, Button, Label,
  Canvas, Separator, Timer, Widget subclassing), `_gui` (fill_rounded_rect,
  draw_hline/vline/text), `_camera` (camera backend probe), `os` (filesystem scan
  for uploaded videos). Bridges into the kernel video/camera pipeline (`video.rs`,
  camera drivers, MJPEG demo stream).
- **Walkthrough:** Auto-detects a source: first uploaded MJPEG files under
  `/videos/` (camera_stream, url_video, video_out, upload_video_out), else the
  embedded `"demo:mjpeg"` stream; explicit integer camera indices are validated by
  opening `_camera` at 160x120 and rejecting the synthetic `test-pattern` backend
  (each frame allocates w*h*3 on the MicroPython heap, which can fault in QEMU).
  Builds a player UI: title bar, `gui.VideoPlayer`, a custom `TimelineBar` widget,
  Play/Stop/Step transport buttons, a 1–120 FPS speed slider (rewires the player's
  timer via its private `_target_fps`/`_detach_timer`/`_attach_timer`), a Loop
  checkbox, four custom `TelemetryCard` widgets (FPS, frames, resolution, decode
  ms — decode time is simulated), and a status bar. A 250 ms timer ticks frame
  counters while playing; a 400 ms one-shot auto-starts playback. Shortcuts:
  Ctrl+Q quit, Space play/pause, Right step forward.

## `diag_video.py` — Deep video rendering pipeline diagnostics

- **Source:** `micropython_port/diag_video.py`
- **Run:** `python diag_video.py` on the device (the module executes at import
  time — `run()` is called at the bottom of the file)
- **Modules exercised:** `_gui` (screen_size, display_info, mouse, begin/end_frame,
  fill_rect, draw_text, draw_rgb), `_camera` (mjpeg_demo_stream_open/active/close,
  demo_stream_blit), `cv2` (VideoCapture with native blit), `time`.
- **Walkthrough:** A 14-step `[VDIAG]` transcript probes each layer of the render
  path: screen/display info, mouse event polling, a begin/end frame with a red
  full-screen fill (proves virtio-gpu flush), opening the MJPEG demo stream at
  320x240/4fps and waiting 2 s for the core-1 JPEG decoder, repeated
  `demo_stream_blit` calls with 500 ms gaps, direct `draw_rgb` tests (8x8 green and
  64x64 blue buffers bypassing the MJPEG pipeline), a `cv2.VideoCapture('demo:mjpeg')`
  read test, stream close, and finally an RGBW test pattern with a label drawn for
  visual confirmation in the QEMU window.

## `gpu_3d_probe_demo.py` — GPU 3D / OpenGL (VirGL) readiness probe

- **Source:** `micropython_port/gpu_3d_probe_demo.py`
- **Run:** upload to the guest filesystem, then
  `import os; exec(open('/tmp/gpu_3d_probe_demo.py').read())`
- **Modules exercised:** `cv2` — specifically `cv2.gpu_3d_status()` and
  `cv2.gpu_3d_probe()`, bridging the kernel GLES2/VirGL stack (`gles2.rs`, VirGL
  host-GPU backend).
- **Walkthrough:** Prints the 3D status dict (feature, capsets, guest_submit,
  virgl_capset, virgl_version, virgl_size) before and after calling
  `gpu_3d_probe()`, along with the probe result, and concludes with a READY / NOT
  READY verdict based on whether guest 3D submission became available (the
  feature/capset may exist while submission still fails).

## `gui_demo.py` — Widget Studio dashboard (compatibility wrapper with recovery shell)

- **Source:** `micropython_port/gui_demo.py`
- **Run:** device console `gui widgets` (cli.rs launches `gui_demo.run_demo()` in a
  foreground GUI session); or `import gui_demo; gui_demo.run_demo()` (runs
  `run_widget_demo`; also aliased as `run_dashboard`; auto-runs as `__main__`)
- **Modules exercised:** `gui_illustration` (the shared dashboard; re-exported
  entry points) and `gui` (used by the fallback recovery shell).
- **Walkthrough:** A thin compatibility layer. It tries to import `gui_illustration`;
  on success it re-exports the full probe suite (`run_video_player`/`pv`,
  `probe_demo_media_preview`/`pm`, `probe_widget_tab_switch`/`pwt`,
  `probe_widget_all_tabs`/`pwa`, `probe_widget_interactions`/`pwi`,
  `probe_widget_runtime`/`pwr`, `probe_widget_dialog_frame`/`pwd`, plus
  `*_summary` variants). `run_widget_demo(test_hook=None)` calls the real demo and,
  on any exception, prints the traceback and opens a "Widget Studio Recovery" shell
  (panel + error TextBox + Exit/Retry buttons + StatusBar) instead of crashing —
  unless a `test_hook` is supplied, in which case the exception re-raises so probes
  can fail loudly. If `gui_illustration` failed to import, every entry point is a
  stub that raises the original import error. `set_widget_runtime_autostop_ms(ms)`
  forwards an autostop timeout to both the local fallback and the shared module's
  `WIDGET_RUNTIME_AUTOSTOP_MS`.

## `gui_video_player.py` — Fullscreen MJPEG player (compatibility wrapper)

- **Source:** `micropython_port/gui_video_player.py`
- **Run:** device console `gui python` (cli.rs route to the fullscreen player); or
  `import gui_video_player; gui_video_player.run_demo()`
- **Modules exercised:** `gui_illustration` (re-exports `run_video_player`).
- **Walkthrough:** The smallest wrapper in the set: `run_demo` is bound directly to
  `gui_illustration.run_video_player`, so the fullscreen MJPEG video player lives
  entirely in the shared module; this file exists so callers have a stable
  `gui_video_player` name. The module calls `run_demo()` when executed as
  `__main__`.

## `text_echo.py` — Minimal GUI text-echo app (with GC-safe build/run split)

- **Source:** `micropython_port/text_echo.py`
- **Run:** kernel launcher `gui text-echo` on the device console; or
  `import text_echo; text_echo.run_text_echo()`. Non-interactive smoke check:
  `text_echo.probe_text_echo()` (alias `pte`).
- **Modules exercised:** `gui` (App, Panel, Label, TextBox, InputField, Button,
  StatusBar, Timer) over the native `_gui` FFI; also `gc` for the construction
  guard.
- **Walkthrough:** A single-window app: type into a bottom InputField, press Enter
  (or click Print), and the line is appended to a read-only TextBox "screen" with
  a rolling 500-line history (`MAX_HISTORY`) and a status-bar counter. Esc exits
  (App default). The module documents an important MicroPython constraint: `gui`
  import + widget construction allocates past the 64 KiB auto-collect threshold, and
  a GC collection mid-construction can free live state and fault the VM — so
  `prebuild()` (build under the launcher's GC lock) and `run_prebuilt()` (normal GC
  event loop) are separate, while `run_text_echo()` self-guards with
  `gc.disable()`/`gc.enable()` around `_build()`. `probe_text_echo()` runs headless,
  simulating typing "hello"/"world" through the emit closure and returning a
  PASS/FAIL summary string. Exposes `run`/`run_demo` aliases.

## `text_save.py` — Minimal GUI text-saver app (EFS2 persistence)

- **Source:** `micropython_port/text_save.py`
- **Run:** `import text_save; text_save.run_text_save()` (structure mirrors
  `text_echo.py`; no probe entry point)
- **Modules exercised:** `gui` (same widget set as text_echo) over native `_gui`;
  EFS2 filesystem via `_os.read_text`/`_os.write_text` (kernel `fs.rs`); `gc` for
  the construction guard.
- **Walkthrough:** Identical layout and GC discipline to `text_echo.py`, except
  each entered line is appended (whole-file read-modify-write) to `SAVE_PATH` —
  `/var/input_log.txt` on the EFS2 volume (`/var` is an ACL rw root; the volume
  root is read-only for scripts), surviving reboot when a persistent backend is
  mounted —
  in addition to being echoed into the on-screen TextBox (500-line rolling display
  history; the file keeps every line). Failed writes surface the exception repr in
  the status bar. Same build/run split: `prebuild()` / `run_prebuilt()` /
  `run_text_save(test_hook=None, autostop_ms=None)`, with `run`/`run_demo` aliases;
  `test_hook` gets `(app, app.ts_field, app.ts_screen, app.ts_emit)` for headless
  testing.
