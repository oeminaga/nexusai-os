# Screen and console capture (screenshots + recordings) — design

Date: 2026-11-30. Status: approved by owner. Size: small project.

## Intent

One way to capture what NexusAI OS shows — a still or a recording — from both
the UART console and the graphical screen (HDMI / virtio-gpu). Main use:
sharing what the board shows (bug reports, documentation, site videos) while
staying safe for PHI on a HIPAA-bound device.

## Today

- `vga dump [path]` writes the framebuffer as uncompressed PPM
  (`src/kernel/cli.rs`, ACL + audit gated). No PNG, no recording.
- The console is teed to `/var/log/console.log` (`console_log.rs`); no
  snapshot/session verb.
- `/rec` + `rec export` already carry encrypted recordings off the board via
  the signed-in USB drive / MTP.

## Goals / non-goals / anti-goals

- Goals: PNG screenshot of the screen; console snapshot (text, optional PNG
  render); screen movie; console session recording; Python `gui.screenshot`.
- Non-goals: real-time 30 fps video, audio, hardware H.264.
- Anti-goals: a capture path that leaves PHI as a plain, unaudited file or
  leaves the board outside the signed-in export.

## Approaches

1. On-board PNG (stored-deflate zlib, no compression dependency) + a movie
   container of timestamped PNG frames, converted to MP4 on the host —
   **chosen**: no new libraries, works on QEMU and board; ~2–5 fps at 1080p.
2. RK3588 VEPU hardware H.264 — real 30 fps but a new encoder driver, board
   only, weeks of work. Rejected for now; revisit if 30 fps is needed.
3. Host-side capture (QEMU screendump / HDMI grabber) — no OS work but no
   on-board capability. Rejected.

## Design

- Pure leaf `kernel/png_enc.rs`: RGB/XRGB rows → PNG (IHDR, stored-deflate
  IDAT with adler32, CRC-32 chunks, IEND), streaming by row so a 4K frame is
  never buffered twice. Host-tested; output decoded by Python (zlib/PIL) in a
  host test.
- Pure leaf `kernel/screen_rec_fmt.rs`: movie container `NXSR0001` — header
  (w, h, nominal fps) then records `(t_ms, png_len, png bytes)`;
  `tools/nxsr_to_mp4.py` (ffmpeg) converts on the host.
- Console verbs (`cli.rs`, ACL `console_write_permitted` + `audit_fs_mutation`):
  - `shot screen [path]` → PNG, default `/rec/shots/screen-<n>.png`.
  - `shot console [lines] [path]` → last N lines of the console tee as `.txt`;
    `shot console png` renders them with the builtin font into a PNG.
  - `rec screen start [fps] | stop | status` → `.nxsr` in `/rec/`; frames
    captured from the main loop pump, frame skipped (counted) if the write
    is still busy; GUI thread only, no SMP secondary work.
  - `rec console start | stop` → timestamped text session in `/rec/`.
- Python: `gui.screenshot(path=None)` calls the same encoder through an FFI.
- Safety: captures land in `/rec` (encrypted EFS2, ACL rw), each is audited,
  and they leave the board only via the existing `rec export` / USB path.
- Tests: host tests for `png_enc` and `screen_rec_fmt`; QEMU
  `make test-screen-capture` (shot screen + console + short rec screen,
  file decoded on the host).

## Left to the builder

Default fps (proposal 2), frame cap per recording, default console line
count (proposal 200), exact audit row wording.

## Changes during implementation (2026-12-01)

- Owner: `shot` and `rec` run as background jobs; the console stays usable
  (`screen_capture::tick` from the service pump, notices from the main loop).
- PNG uses the Up filter + fixed-Huffman distance-1 runs instead of stored
  blocks: stored 1280x800 frames (3 MB) filled the QEMU volume after one
  frame; compressed they are ~110 KB.  A recording frame is buffered in RAM
  (compressed) because its length precedes it in the file.
- Shots live directly in `/rec` (`shot-screen-<n>.png`,
  `shot-console-<n>.txt`): `rec export` names cannot contain `/`.
